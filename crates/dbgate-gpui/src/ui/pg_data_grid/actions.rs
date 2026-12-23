use super::*;
use gpui_component::date_picker::{DatePicker, DatePickerEvent, DatePickerState, DateTime};
use gpui_component::time_field::{TimeField, TimeFieldEvent, TimeFieldState, TimePrecision};

pub(super) enum TemporalPicker {
    Date(Entity<DatePickerState>),
    Time(Entity<TimeFieldState>),
}
impl TemporalPicker {
    fn render(&self) -> AnyElement {
        match self {
            Self::Date(v) => DatePicker::new(v)
                .cleanable(false)
                .placeholder("YYYY-MM-DD")
                .into_any_element(),
            Self::Time(v) => TimeField::new(v).into_any_element(),
        }
    }
}

use dbgate_core::{PgEditorKind, detect_pg_editor_kind, validate_and_format_json};

pub(super) struct RelationTarget {
    schema: String,
    table: String,
    label: String,
    filters: Vec<PgTableFilterInput>,
}

fn relation_targets(d: &PgGridDelegate, row: usize, col: usize) -> Vec<RelationTarget> {
    let Some(data) = &d.data else { return vec![] };
    let Some(selected) = d.col_meta.get(col) else {
        return vec![];
    };
    data.foreign_keys
        .iter()
        .filter_map(|fk| {
            if !fk.local_columns.contains(&selected.name)
                || fk.local_columns.len() != fk.target_columns.len()
            {
                return None;
            }
            let filters: Vec<_> = fk
                .local_columns
                .iter()
                .zip(&fk.target_columns)
                .map(|(local, target)| {
                    let i = d.col_meta.iter().position(|m| &m.name == local)?;
                    let GridCell::Text(value) = d.cell(row, i).0 else {
                        return None;
                    };
                    Some(PgTableFilterInput {
                        column: target.clone(),
                        operator: PgFilterOperator::Equals,
                        value: Some(value.to_owned()),
                    })
                })
                .collect::<Option<_>>()?;
            if filters.is_empty() {
                return None;
            }
            Some(RelationTarget {
                schema: fk.target_schema.clone(),
                table: fk.target_table.clone(),
                label: format!(
                    "{}.{} ({}) · {}",
                    fk.target_schema,
                    fk.target_table,
                    fk.target_columns.join(", "),
                    fk.constraint_name
                ),
                filters,
            })
        })
        .collect()
}

impl PgDataGridView {
    pub(super) fn prepare_picker(
        &mut self,
        edit: &ActiveEditCell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        let ty = &self.table_state.read(cx).delegate().col_meta[edit.data_col_ix].type_name;
        let kind = detect_pg_editor_kind(ty);
        if !kind.is_temporal() {
            return;
        }
        let tz = dbgate_core::is_pg_time_with_tz(ty);
        let value = dbgate_core::parse_pg_datetime_for_picker(Some(&edit.initial_text), kind);
        let update = move |s: &mut Self, choice: &str, w: &mut Window, cx: &mut Context<Self>| {
            if !s.expanded(cx) {
                return;
            }
            let merged = dbgate_core::apply_picker_value_to_pg_string(
                choice,
                Some(&s.editor_value(cx)),
                kind,
                tz,
                None,
            );
            s.set_inline_edit_text(merged, w, cx);
        };
        self.picker = Some(if kind == PgEditorKind::Time {
            let input = cx.new(|cx| {
                let mut picker = TimeFieldState::new(window, cx).precision(TimePrecision::Second);
                if let Ok(time) = value.parse() {
                    picker.set_time(time, window, cx);
                }
                picker
            });
            let sub = cx.subscribe_in(
                &input,
                window,
                move |s, _, TimeFieldEvent::Change(time), w, cx| {
                    update(s, &time.to_string(), w, cx);
                },
            );
            (TemporalPicker::Time(input), sub)
        } else {
            let picker = cx.new(|cx| {
                let mut picker = DatePickerState::new(window, cx);
                let text = if kind == PgEditorKind::Date {
                    format!("{value}T00:00:00")
                } else {
                    picker = picker.time_precision(TimePrecision::Second);
                    value
                };
                picker.set_date_time(DateTime::Single(text.parse().ok()), window, cx);
                picker
            });
            let sub = cx.subscribe_in(
                &picker,
                window,
                move |s, _, DatePickerEvent::Change(dt), w, cx| {
                    if let Some(date) = dt.start() {
                        let text = if kind == PgEditorKind::Date {
                            date.date().to_string()
                        } else {
                            date.to_string()
                        };
                        update(s, &text, w, cx);
                    }
                },
            );
            (TemporalPicker::Date(picker), sub)
        });
    }

    pub(crate) fn handle_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform && !mods.alt && !mods.control && !mods.shift;
        if self.view_mode != GridViewMode::Data {
            return false;
        }
        if !self.relations.is_empty() {
            if key == "escape"
                && self
                    .relation_search
                    .update(cx, |s, cx| s.marked_text_range(window, cx).is_none())
            {
                self.relations.clear();
                cx.notify();
                return true;
            }
            return false;
        }
        if [&self.filter_input, &self.struct_filter_value_input]
            .iter()
            .any(|e| e.read(cx).focus_handle(cx).is_focused(window))
        {
            return false;
        }
        let d = self.table_state.read(cx).delegate();
        let editing = d.editing_cell.is_some();
        let selected = d.selected_cell;
        if self.expanded(cx) {
            if key != "escape" && !(cmd && key == "enter") {
                return false;
            }
            if self
                .large_input
                .update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
            {
                return false;
            }
            if key == "escape" {
                self.cancel_inline_edit(window, cx);
            } else {
                self.commit_inline_edit(window, cx);
            }
            return true;
        }
        if cmd && key == "enter" {
            if editing
                && self
                    .inline_input
                    .update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
            {
                return false;
            }
            if !event.is_held {
                self.apply_changes(window, cx);
            }
            return true;
        }
        if editing
            || self.loading
            || self.db_switching
            || self.disconnected
            || self.applying
            || self.pending_post_apply_reload
        {
            return false;
        }
        let Some((row, col)) = selected else {
            return false;
        };
        let Some(meta) = d.col_meta.get(col) else {
            return false;
        };
        if cmd && key == "backspace" && d.editable {
            if !event.is_held {
                self.toggle_row_delete_at(row, window, cx);
            }
        } else if cmd && key == "down" {
            if event.is_held {
                return true;
            }
            self.relations = relation_targets(d, row, col);
            match self.relations.len() {
                0 => {
                    self.status_notice = Some(crate::locale::Notice::new(
                        "이 셀에 연결된 테이블이나 키 값이 없습니다.",
                        "No related table or key value for this cell.",
                    ))
                }
                1 => self.jump_to(0, cx),
                _ => self.relation_search.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.focus(window, cx);
                }),
            }
            cx.notify();
        } else if cmd && key == "c" {
            let text = match d.cell(row, col).0 {
                GridCell::Null => "NULL",
                GridCell::Default => "DEFAULT",
                GridCell::Text(v) => v,
            };
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        } else if !mods.modified()
            && matches!(key, "space" | "t" | "f")
            && detect_pg_editor_kind(&meta.type_name) == PgEditorKind::Boolean
            && d.editable
            && meta.editable
        {
            let next = match key {
                "t" => true,
                "f" => false,
                _ => !matches!(d.cell(row, col).0, GridCell::Text("true" | "t")),
            };
            self.begin_edit_cell(row, col, window, cx);
            self.commit_inline_edit_special(
                PgCellValue::Value {
                    value: next.to_string(),
                },
                window,
                cx,
            );
        } else {
            return false;
        }
        true
    }

    pub(super) fn expanded(&self, cx: &App) -> bool {
        self.table_state
            .read(cx)
            .delegate()
            .editing_cell
            .as_ref()
            .is_some_and(|e| e.expanded)
    }

    pub(super) fn editor_value(&self, cx: &App) -> SharedString {
        if self.expanded(cx) {
            self.large_input.read(cx).value()
        } else {
            self.inline_input.read(cx).value()
        }
    }

    pub(super) fn relation_indices(&self, cx: &App) -> Vec<usize> {
        let q = self.relation_search.read(cx).value().to_lowercase();
        self.relations
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.label.to_lowercase().contains(&q).then_some(i))
            .collect()
    }

    pub(super) fn jump_to(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.relations.len() {
            return;
        }
        let target = self.relations.remove(i);
        self.relations.clear();
        cx.emit(PgDataGridEvent::Related {
            connection_id: self.connection_id.clone(),
            schema: target.schema,
            table: target.table,
            filters: target.filters,
        });
        cx.notify();
    }

    fn format_json(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        let result = validate_and_format_json(&self.editor_value(cx));
        if let Some(text) = if pretty { result.pretty } else { result.minify } {
            self.set_inline_edit_text(text, window, cx);
        }
    }

    pub(super) fn render_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = DbGatePalette::for_cx(cx);
        let body = v_flex()
            .w(relative(0.82))
            .max_w(px(830.))
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(p.panel)
            .border_1()
            .border_color(p.line);
        let body = if !self.relations.is_empty() {
            body.child(
                h_flex()
                    .justify_between()
                    .child(tr!("관련 테이블", "Related tables"))
                    .child(
                        Button::new("close-rel")
                            .small()
                            .label(tr!("취소", "Cancel"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.relations.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(Input::new(&self.relation_search))
            .child(
                v_flex()
                    .id("relations")
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(self.relation_indices(cx).into_iter().map(|i| {
                        Button::new(("relation", i))
                            .ghost()
                            .label(self.relations[i].label.clone())
                            .on_click(cx.listener(move |s, _, _, cx| s.jump_to(i, cx)))
                    })),
            )
        } else {
            let e = self
                .table_state
                .read(cx)
                .delegate()
                .editing_cell
                .as_ref()
                .filter(|a| a.expanded)?;
            let json = e.json;
            let title = format!(
                "{} · {}",
                if self.picker.is_some() {
                    tr!("날짜 및 시간 편집", "Edit date and time")
                } else if json {
                    tr!("JSON 편집", "Edit JSON")
                } else {
                    tr!("텍스트 편집", "Edit text")
                },
                e.col_name
            );
            let nullable = e.nullable;
            let can_default = e.can_default;
            let error = if json {
                dbgate_core::validate_json(&self.editor_value(cx)).err()
            } else {
                None
            };
            body.child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(title))
                    .when(json, |r| {
                        r.child(
                            div()
                                .text_color(if error.is_some() {
                                    p.prod_fg
                                } else {
                                    p.success_fg
                                })
                                .child(if error.is_some() {
                                    tr!("JSON 오류", "Invalid JSON")
                                } else {
                                    tr!("유효한 JSON", "Valid JSON")
                                }),
                        )
                        .child(
                            Button::new("pretty")
                                .small()
                                .label(tr!("정렬", "Format"))
                                .disabled(error.is_some())
                                .on_click(cx.listener(|s, _, w, cx| s.format_json(true, w, cx))),
                        )
                        .child(
                            Button::new("compact")
                                .small()
                                .label(tr!("압축", "Minify"))
                                .disabled(error.is_some())
                                .on_click(cx.listener(|s, _, w, cx| s.format_json(false, w, cx))),
                        )
                    })
                    .when(nullable, |r| {
                        r.child(Button::new("set-null").small().label("NULL").on_click(
                            cx.listener(|s, _, w, cx| {
                                s.commit_inline_edit_special(PgCellValue::Null, w, cx)
                            }),
                        ))
                    })
                    .when(can_default, |r| {
                        r.child(
                            Button::new("set-default")
                                .small()
                                .label("DEFAULT")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.commit_inline_edit_special(PgCellValue::Default, w, cx)
                                })),
                        )
                    }),
            )
            .when_some(self.picker.as_ref(), |r, (picker, _)| {
                r.child(picker.render())
            })
            .child(
                Textarea::new(&self.large_input).h(px(if self.picker.is_some() {
                    54.
                } else {
                    270.
                })),
            )
            .when_some(
                error.clone().or_else(|| self.error_message.clone()),
                |r, msg| r.child(div().text_color(p.prod_fg).child(msg)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-editor")
                            .label(tr!("취소 (Esc)", "Cancel (Esc)"))
                            .on_click(cx.listener(|s, _, w, cx| s.cancel_inline_edit(w, cx))),
                    )
                    .child(
                        Button::new("apply-editor")
                            .primary()
                            .label(tr!("적용 (⌘↵)", "Apply (⌘↵)"))
                            .disabled(error.is_some())
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.commit_inline_edit(w, cx);
                            })),
                    ),
            )
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.55))
                .flex()
                .items_center()
                .justify_center()
                .child(body)
                .into_any_element(),
        )
    }
}
