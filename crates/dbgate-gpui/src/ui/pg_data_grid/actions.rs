use super::*;
use crate::backend::PgForeignKeyDirection;
use dbgate_core::{PgEditorKind, detect_pg_editor_kind, validate_and_format_json};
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

#[derive(Clone, Debug)]
pub(super) struct RelationTarget {
    pub direction: PgForeignKeyDirection,
    pub constraint_name: String,
    pub schema: String,
    pub table: String,
    pub local_columns: Vec<String>,
    pub target_columns: Vec<String>,
    pub filters: Vec<PgTableFilterInput>,
    pub where_clause: Option<String>,
    pub null_column: Option<String>,
    pub matched_selected_col: bool,
    pub search_text: String,
}

impl RelationTarget {
    pub(super) fn is_navigable(&self) -> bool {
        self.where_clause.is_some()
    }

    pub(super) fn direction_arrow(&self) -> &'static str {
        match self.direction {
            PgForeignKeyDirection::Outgoing => "→",
            PgForeignKeyDirection::Incoming => "←",
        }
    }

    pub(super) fn mapping_summary(&self) -> String {
        let arrow = self.direction_arrow();
        let local = self.local_columns.join(", ");
        let target = self.target_columns.join(", ");
        match &self.where_clause {
            Some(where_sql) => format!("{local} {arrow} {target}  ·  {where_sql}"),
            None => match &self.null_column {
                Some(col) => tr_fmt!(
                    "{local} {arrow} {target}  ·  '{col}' 값이 NULL",
                    "{local} {arrow} {target}  ·  '{col}' is NULL"
                ),
                None => format!("{local} {arrow} {target}"),
            },
        }
    }

    pub(super) fn menu_label(&self) -> String {
        let arrow = self.direction_arrow();
        match &self.where_clause {
            Some(where_sql) => {
                let preview = truncate_menu_preview(where_sql, 30);
                format!("{arrow} {}.{} ({preview})", self.schema, self.table)
            }
            None => format!("{arrow} {}.{}", self.schema, self.table),
        }
    }
}

/// Resolves PK/FK relation targets for `(row, col)` using a two-tier algorithm:
///
/// 1. **Cell-column tier**: all Outgoing FKs and Incoming PK/Unique references involving the
///    selected column (including NULL-blocked links so the UI can explain why navigation is
///    unavailable instead of silently dropping them).
/// 2. **Row-level fallback tier**: when the selected column has no direct FK/PK links (e.g.
///    cursor is on `status` or `memo`), falls back to all PK/FK links defined on the current row.
///
/// Deduplicates identical link mappings and sorts deterministically: navigable before NULL,
/// Outgoing (FK -> parent) before Incoming (PK <- child), then by schema/table/constraint.
pub(super) fn resolve_relation_targets(
    d: &PgGridDelegate,
    row: usize,
    col: usize,
) -> Vec<RelationTarget> {
    let Some(data) = &d.data else {
        return Vec::new();
    };
    let Some(selected) = d.col_meta.get(col) else {
        return Vec::new();
    };

    type RelationDedupKey = (
        PgForeignKeyDirection,
        String,
        String,
        Vec<String>,
        Vec<String>,
    );
    let mut seen: HashSet<RelationDedupKey> = HashSet::new();
    let mut direct: Vec<RelationTarget> = Vec::new();
    let mut row_fallback: Vec<RelationTarget> = Vec::new();

    for fk in &data.foreign_keys {
        if fk.local_columns.is_empty() || fk.local_columns.len() != fk.target_columns.len() {
            continue;
        }
        let dedup_key = (
            fk.direction,
            fk.target_schema.clone(),
            fk.target_table.clone(),
            fk.local_columns.clone(),
            fk.target_columns.clone(),
        );
        if !seen.insert(dedup_key) {
            continue;
        }

        let matched_selected_col = fk.local_columns.iter().any(|c| c == &selected.name);
        let mut filters = Vec::with_capacity(fk.local_columns.len());
        let mut where_parts = Vec::with_capacity(fk.local_columns.len());
        let mut null_column: Option<String> = None;
        let mut missing_local_col = false;

        for (local, target) in fk.local_columns.iter().zip(&fk.target_columns) {
            let Some(col_ix) = d.col_meta.iter().position(|m| &m.name == local) else {
                missing_local_col = true;
                break;
            };
            let local_meta = &d.col_meta[col_ix];
            match d.cell(row, col_ix).0 {
                GridCell::Text(value) => {
                    let target_meta = PgColumnMeta {
                        name: target.clone(),
                        type_name: local_meta.type_name.clone(),
                        type_oid: local_meta.type_oid,
                        nullable: true,
                        has_default: false,
                        is_primary_key: false,
                        is_foreign_key: false,
                        is_generated: false,
                        is_identity: false,
                        editable: true,
                    };
                    where_parts.push(format_cell_filter_predicate(
                        &target_meta,
                        Some(value),
                        CellFilterOp::Equals,
                    ));
                    filters.push(PgTableFilterInput {
                        column: target.clone(),
                        operator: PgFilterOperator::Equals,
                        value: Some(value.to_owned()),
                    });
                }
                GridCell::Null | GridCell::Default => {
                    null_column.get_or_insert_with(|| local.clone());
                }
            }
        }
        if missing_local_col {
            continue;
        }

        let where_clause = if null_column.is_none() && !where_parts.is_empty() {
            Some(where_parts.join(" AND "))
        } else {
            None
        };
        let search_text = format!(
            "{}.{} {} {} {} {}",
            fk.target_schema,
            fk.target_table,
            fk.local_columns.join(" "),
            fk.target_columns.join(" "),
            fk.constraint_name,
            where_clause.as_deref().unwrap_or("")
        )
        .to_lowercase();

        let item = RelationTarget {
            direction: fk.direction,
            constraint_name: fk.constraint_name.clone(),
            schema: fk.target_schema.clone(),
            table: fk.target_table.clone(),
            local_columns: fk.local_columns.clone(),
            target_columns: fk.target_columns.clone(),
            filters,
            where_clause,
            null_column,
            matched_selected_col,
            search_text,
        };
        if matched_selected_col {
            direct.push(item);
        } else {
            row_fallback.push(item);
        }
    }

    let mut targets = if !direct.is_empty() {
        direct
    } else {
        row_fallback
    };

    targets.sort_by(|a, b| {
        let nav_ord = b.is_navigable().cmp(&a.is_navigable());
        let dir_rank = |d: PgForeignKeyDirection| match d {
            PgForeignKeyDirection::Outgoing => 0u8,
            PgForeignKeyDirection::Incoming => 1u8,
        };
        nav_ord
            .then_with(|| dir_rank(a.direction).cmp(&dir_rank(b.direction)))
            .then_with(|| a.schema.cmp(&b.schema))
            .then_with(|| a.table.cmp(&b.table))
            .then_with(|| a.constraint_name.cmp(&b.constraint_name))
    });
    targets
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

    pub(super) fn trigger_add_row_shortcut(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (editable, editing) = {
            let d = self.table_state.read(cx).delegate();
            (d.editable, d.editing_cell.is_some())
        };
        if self.loading
            || self.applying
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        if !editable {
            self.status_notice = Some(crate::locale::Notice::new(
                "읽기 전용 테이블에는 행을 추가할 수 없습니다.",
                "Cannot add rows to a read-only table.",
            ));
            cx.notify();
            return;
        }
        if editing && !self.commit_inline_edit(window, cx) {
            return;
        }
        self.where_suggestions_open = false;
        self.where_suggestions_force = false;
        self.where_suggestion_idx = None;
        self.add_staged_insert(window, cx);
    }

    pub(super) fn handle_filter_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.view_mode != GridViewMode::Data
            || !self.relations.is_empty()
            || self.expanded(cx)
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform && !mods.alt && !mods.control && !mods.shift;
        let cmd_shift = mods.platform && mods.shift && !mods.alt && !mods.control;
        let cmd_alt = mods.platform && mods.alt && !mods.control && !mods.shift;
        let cmd_alt_shift = mods.platform && mods.alt && mods.shift && !mods.control;
        let ctrl_space = mods.control && !mods.platform && !mods.alt && !mods.shift && key == "space";

        if cmd && key == "n" {
            let inline_ime = self
                .table_state
                .read(cx)
                .delegate()
                .editing_cell
                .is_some()
                && self
                    .inline_input
                    .update(cx, |s, cx| s.marked_text_range(window, cx).is_some());
            if inline_ime {
                return false;
            }
            if !event.is_held {
                self.trigger_add_row_shortcut(window, cx);
            }
            return true;
        }

        if cmd && key == "f" {
            if !event.is_held {
                self.focus_where_bar(window, cx);
            }
            return true;
        }
        if cmd_shift && key == "f" {
            if !event.is_held {
                self.focus_quick_search(window, cx);
            }
            return true;
        }

        let where_focused = self.where_input.read(cx).focus_handle(cx).is_focused(window);
        if where_focused {
            let ime_composing = self
                .where_input
                .update(cx, |s, cx| s.marked_text_range(window, cx).is_some());
            if ime_composing {
                return false;
            }
            if ctrl_space {
                self.where_suggestions_open = true;
                self.where_suggestions_force = true;
                let count = self.current_where_suggestions(cx).len();
                self.where_suggestion_idx = if count > 0 { Some(0) } else { None };
                cx.notify();
                return true;
            }
            if cmd && key == "enter" {
                if !event.is_held {
                    self.apply_where_filter(window, cx);
                }
                return true;
            }
            let suggestions = self.current_where_suggestions(cx);
            if self.where_suggestions_open && !suggestions.is_empty() {
                if !mods.modified() && key == "down" {
                    let next = match self.where_suggestion_idx {
                        None => 0,
                        Some(i) => (i + 1) % suggestions.len(),
                    };
                    self.where_suggestion_idx = Some(next);
                    cx.notify();
                    return true;
                }
                if !mods.modified() && key == "up" {
                    let prev = match self.where_suggestion_idx {
                        None | Some(0) => suggestions.len() - 1,
                        Some(i) => i - 1,
                    };
                    self.where_suggestion_idx = Some(prev);
                    cx.notify();
                    return true;
                }
                if !mods.modified() && key == "tab" {
                    let idx = self
                        .where_suggestion_idx
                        .unwrap_or(0)
                        .min(suggestions.len() - 1);
                    let chosen = suggestions[idx].clone();
                    self.accept_where_suggestion(&chosen, window, cx);
                    return true;
                }
                if !mods.modified()
                    && key == "enter"
                    && let Some(idx) = self.where_suggestion_idx
                    && let Some(chosen) = suggestions.get(idx).cloned()
                {
                    self.accept_where_suggestion(&chosen, window, cx);
                    return true;
                }
                if !mods.modified() && key == "escape" {
                    self.where_suggestions_open = false;
                    self.where_suggestions_force = false;
                    self.where_suggestion_idx = None;
                    cx.notify();
                    return true;
                }
            } else if !mods.modified() && key == "escape" {
                window.focus(&self.table_state.read(cx).focus_handle(cx), cx);
                cx.notify();
                return true;
            }
            return false;
        }

        let quick_focused = self.filter_input.read(cx).focus_handle(cx).is_focused(window);
        if quick_focused {
            let ime_composing = self
                .filter_input
                .update(cx, |s, cx| s.marked_text_range(window, cx).is_some());
            if !ime_composing && !mods.modified() && key == "escape" {
                window.focus(&self.table_state.read(cx).focus_handle(cx), cx);
                cx.notify();
                return true;
            }
            return false;
        }

        if (cmd_alt || cmd_alt_shift) && key == "f" {
            let editing = self.table_state.read(cx).delegate().editing_cell.is_some();
            if !editing && !event.is_held {
                self.filter_by_selected_cell(cmd_alt_shift, window, cx);
            }
            return true;
        }

        false
    }

    pub(super) fn handle_relation_modal_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.relations.is_empty() {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let ime_composing = self
            .relation_search
            .update(cx, |s, cx| s.marked_text_range(window, cx).is_some());
        if ime_composing {
            return false;
        }
        if !mods.modified() && key == "escape" {
            self.close_relation_picker(window, cx);
            return true;
        }
        let indices = self.relation_indices(cx);
        if indices.is_empty() {
            return false;
        }
        if !mods.modified() && key == "down" {
            self.relation_selected_idx = (self.relation_selected_idx + 1) % indices.len();
            cx.notify();
            return true;
        }
        if !mods.modified() && key == "up" {
            self.relation_selected_idx = if self.relation_selected_idx == 0 {
                indices.len() - 1
            } else {
                self.relation_selected_idx - 1
            };
            cx.notify();
            return true;
        }
        if !mods.modified() && key == "enter" {
            let picked = self.relation_selected_idx.min(indices.len() - 1);
            let target_idx = indices[picked];
            if self.relations[target_idx].is_navigable() {
                self.jump_to(target_idx, cx);
            }
            return true;
        }
        false
    }

    pub(super) fn handle_cancel_insert_modal_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_cancel_insert.is_none() {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if !mods.modified() && key == "escape" {
            if !event.is_held {
                self.dismiss_cancel_insert_dialog(window, cx);
            }
            return true;
        }
        if !mods.modified() && key == "enter" {
            if !event.is_held {
                self.confirm_cancel_insert(window, cx);
            }
            return true;
        }
        // Block underlying table/workbench shortcuts while the confirmation dialog is open.
        true
    }

    pub(super) fn handle_escape_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.view_mode != GridViewMode::Data
            || event.keystroke.key != "escape"
            || event.keystroke.modifiers.modified()
        {
            return false;
        }
        if [&self.filter_input, &self.where_input]
            .iter()
            .any(|e| e.read(cx).focus_handle(cx).is_focused(window))
        {
            return false;
        }
        let (editing_row, editing_expanded, selected_row, inserts_len) = {
            let d = self.table_state.read(cx).delegate();
            (
                d.editing_cell.as_ref().map(|e| e.row_ix),
                d.editing_cell.as_ref().is_some_and(|e| e.expanded),
                d.selected_cell.map(|(r, _)| r),
                d.staged_inserts.len(),
            )
        };
        if let Some(row_ix) = editing_row {
            let ime_composing = if editing_expanded {
                self.large_input
                    .update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
            } else {
                self.inline_input
                    .update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
            };
            if ime_composing {
                return false;
            }
            if row_ix < inserts_len {
                if !event.is_held {
                    self.request_cancel_staged_insert(row_ix, window, cx);
                }
            } else if !event.is_held {
                self.cancel_inline_edit(window, cx);
            }
            return true;
        }
        if let Some(row_ix) = selected_row
            && row_ix < inserts_len
            && !self.loading
            && !self.applying
            && !self.pending_post_apply_reload
            && !self.db_switching
            && !self.disconnected
        {
            if !event.is_held {
                self.request_cancel_staged_insert(row_ix, window, cx);
            }
            return true;
        }
        false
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
        if self.pending_cancel_insert.is_some() {
            return self.handle_cancel_insert_modal_key(event, window, cx);
        }
        if !self.relations.is_empty() {
            return self.handle_relation_modal_key(event, window, cx);
        }
        if self.handle_filter_key(event, window, cx) {
            return true;
        }
        if [&self.filter_input, &self.where_input]
            .iter()
            .any(|e| e.read(cx).focus_handle(cx).is_focused(window))
        {
            return false;
        }
        if self.handle_escape_key(event, window, cx) {
            return true;
        }
        let d = self.table_state.read(cx).delegate();
        let editing = d.editing_cell.is_some();
        let selected = d.selected_cell;
        if self.expanded(cx) {
            if !(cmd && key == "enter") {
                return false;
            }
            if self
                .large_input
                .update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
            {
                return false;
            }
            self.commit_inline_edit(window, cx);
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
            self.open_relations_for_cell(row, col, window, cx);
        } else if cmd && key == "c" {
            self.copy_cell_at(row, col, cx);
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

    pub(super) fn close_relation_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.relations.clear();
        self.relation_source_summary.clear();
        self.relation_selected_idx = 0;
        window.focus(&self.table_state.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn open_relations_for_cell(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (targets, summary) = {
            let d = self.table_state.read(cx).delegate();
            let targets = resolve_relation_targets(d, row, col);
            let col_summary = d.col_meta.get(col).map(|meta| {
                let cell_disp = match d.cell(row, col).0 {
                    GridCell::Text(v) => truncate_menu_preview(v, 28),
                    GridCell::Null => "NULL".to_owned(),
                    GridCell::Default => "DEFAULT".to_owned(),
                };
                format!("{}.{} · {} = {cell_disp}", self.schema, self.table_name, meta.name)
            });
            let summary = if targets.first().is_some_and(|t| t.matched_selected_col) {
                col_summary.unwrap_or_else(|| format!("{}.{}", self.schema, self.table_name))
            } else {
                tr_fmt!(
                    "{}.{} · 현재 행 #{} 관계",
                    "{}.{} · Row #{} relations",
                    self.schema,
                    self.table_name,
                    row + 1
                )
            };
            (targets, summary)
        };

        let navigable_count = targets.iter().filter(|t| t.is_navigable()).count();
        if targets.is_empty() {
            self.status_notice = Some(crate::locale::Notice::new(
                "이 테이블에는 연결된 PK/FK 참조 관계가 없습니다.",
                "No PK/FK foreign key relations on this table.",
            ));
            cx.notify();
            return;
        }
        if navigable_count == 0 {
            if let Some(blocked) = targets.first() {
                let null_col = blocked
                    .null_column
                    .as_deref()
                    .or_else(|| blocked.local_columns.first().map(String::as_str))
                    .unwrap_or("key");
                self.status_notice = Some(notice_fmt!(
                    "'{null_col}' 값이 NULL이어서 {}.{} 참조로 이동할 수 없습니다.",
                    "Cannot follow relation to {}.{} because '{null_col}' is NULL.",
                    blocked.schema,
                    blocked.table
                ));
            }
            cx.notify();
            return;
        }

        // Single direct match on the selected key column -> jump immediately without modal friction!
        if targets.len() == 1 && targets[0].matched_selected_col && targets[0].is_navigable() {
            self.jump_to_target(targets.into_iter().next().unwrap(), cx);
            return;
        }

        self.relations = targets;
        self.relation_source_summary = summary;
        self.relation_selected_idx = 0;
        self.relation_search.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn jump_to_target(&mut self, target: RelationTarget, cx: &mut Context<Self>) {
        if !target.is_navigable() {
            return;
        }
        self.relations.clear();
        self.relation_source_summary.clear();
        self.relation_selected_idx = 0;
        cx.emit(PgDataGridEvent::Related {
            connection_id: self.connection_id.clone(),
            schema: target.schema,
            table: target.table,
            filters: target.filters,
            where_clause: target.where_clause,
        });
        cx.notify();
    }

    pub(super) fn copy_cell_at(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        let text = {
            let d = self.table_state.read(cx).delegate();
            match d.cell(row, col).0 {
                GridCell::Null => "NULL".to_owned(),
                GridCell::Default => "DEFAULT".to_owned(),
                GridCell::Text(v) => v.to_owned(),
            }
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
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
        let q = self.relation_search.read(cx).value().trim().to_lowercase();
        self.relations
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (q.is_empty() || t.search_text.contains(&q)).then_some(i))
            .collect()
    }

    pub(super) fn jump_to(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.relations.len() || !self.relations[i].is_navigable() {
            return;
        }
        let target = self.relations.remove(i);
        self.jump_to_target(target, cx);
    }

    pub fn open_relation_picker_count(&self) -> usize {
        self.relations.len()
    }

    fn format_json(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        let result = validate_and_format_json(&self.editor_value(cx));
        if let Some(text) = if pretty { result.pretty } else { result.minify } {
            self.set_inline_edit_text(text, window, cx);
        }
    }

    pub(super) fn render_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = DbGatePalette::for_cx(cx);
        let mono_font = cx.theme().mono_font_family.clone();

        if self.pending_cancel_insert.is_some() {
            return Some(
                div()
                    .id("cancel-insert-backdrop")
                    .track_focus(&self.confirm_dialog_focus)
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(black().opacity(0.56))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.dismiss_cancel_insert_dialog(w, cx)),
                    )
                    .child(
                        v_flex()
                            .w(px(400.))
                            .rounded(px(12.))
                            .overflow_hidden()
                            .bg(p.panel)
                            .border_1()
                            .border_color(p.control_line)
                            .shadow_lg()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                h_flex()
                                    .px(px(20.))
                                    .py(px(18.))
                                    .gap(px(14.))
                                    .items_start()
                                    .child(
                                        div()
                                            .w(px(36.))
                                            .h(px(36.))
                                            .rounded(px(9.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .flex_shrink_0()
                                            .bg(p.prod_bg)
                                            .border_1()
                                            .border_color(p.prod_fg.opacity(0.24))
                                            .child(
                                                Icon::new(IconName::TriangleAlert)
                                                    .size(px(18.))
                                                    .text_color(p.prod_fg),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(5.))
                                            .child(
                                                div()
                                                    .text_size(px(14.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.text)
                                                    .child(tr!(
                                                        "새 행 생성을 취소할까요?",
                                                        "Discard new row?"
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .line_height(px(18.5))
                                                    .text_color(p.text_muted)
                                                    .child(tr!(
                                                        "입력한 내용이 저장되지 않고 바로 삭제됩니다.",
                                                        "Your unsaved edits in this row will be permanently discarded."
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .px(px(20.))
                                    .py(px(12.))
                                    .items_center()
                                    .justify_between()
                                    .bg(p.field)
                                    .border_t_1()
                                    .border_color(p.line_subtle)
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(p.text_muted)
                                            .child(tr!(
                                                "Esc 계속 · ↵ 삭제",
                                                "Esc keep · ↵ discard"
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Button::new("cancel-insert-keep-btn")
                                                    .small()
                                                    .label(tr!("계속 편집", "Keep editing"))
                                                    .on_click(cx.listener(|s, _, w, cx| {
                                                        s.dismiss_cancel_insert_dialog(w, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("cancel-insert-discard-btn")
                                                    .small()
                                                    .danger()
                                                    .label(tr!("행 삭제", "Discard"))
                                                    .on_click(cx.listener(|s, _, w, cx| {
                                                        s.confirm_cancel_insert(w, cx);
                                                    })),
                                            ),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let body = v_flex()
            .w(relative(0.82))
            .max_w(px(760.))
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(p.panel)
            .border_1()
            .border_color(p.line)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let is_relation_modal = !self.relations.is_empty();
        let body = if is_relation_modal {
            let indices = self.relation_indices(cx);
            let selected_pos = if indices.is_empty() {
                None
            } else {
                Some(self.relation_selected_idx.min(indices.len() - 1))
            };
            body.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(tr!("PK / FK 참조 테이블 이동", "Navigate PK / FK relations")),
                            )
                            .when(!self.relation_source_summary.is_empty(), |r| {
                                r.child(
                                    div()
                                        .px_2()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(p.control)
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .truncate()
                                        .child(self.relation_source_summary.clone()),
                                )
                            }),
                    )
                    .child(
                        Button::new("close-rel")
                            .small()
                            .ghost()
                            .label(tr!("닫기 (Esc)", "Close (Esc)"))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.close_relation_picker(w, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.relation_search).small().cleanable(true))
            .child(
                v_flex()
                    .id("relations")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .gap_1()
                    .when(indices.is_empty(), |list| {
                        list.child(
                            div()
                                .py_4()
                                .text_center()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(tr!(
                                    "검색어와 일치하는 참조 관계가 없습니다.",
                                    "No matching PK/FK relations."
                                )),
                        )
                    })
                    .children(indices.into_iter().enumerate().map(|(pos, i)| {
                        let target = &self.relations[i];
                        let is_selected = selected_pos == Some(pos);
                        let navigable = target.is_navigable();
                        let is_outgoing = target.direction == PgForeignKeyDirection::Outgoing;
                        let badge_text = if is_outgoing {
                            tr!("→ FK 참조", "→ FK parent")
                        } else {
                            tr!("← 역참조", "← Referenced by")
                        };
                        let qualified = format!("{}.{}", target.schema, target.table);
                        let mapping = target.mapping_summary();
                        let constraint = target.constraint_name.clone();
                        let mono = mono_font.clone();

                        v_flex()
                            .id(("relation", i))
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .gap_1()
                            .rounded_md()
                            .border_1()
                            .border_color(if is_selected {
                                p.selected_cell_border
                            } else {
                                p.line_subtle
                            })
                            .bg(if is_selected {
                                p.accent_blue_bg
                            } else {
                                p.canvas
                            })
                            .when(!navigable, |row| row.opacity(0.55))
                            .when(navigable, |row| {
                                row.cursor_pointer()
                                    .hover(|s| s.bg(p.control_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |s, _, _, cx| {
                                            cx.stop_propagation();
                                            s.jump_to(i, cx);
                                        }),
                                    )
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .flex_shrink_0()
                                                    .bg(if is_outgoing {
                                                        p.pg_badge_bg
                                                    } else {
                                                        p.success_bg
                                                    })
                                                    .text_color(if is_outgoing {
                                                        p.fk_fg
                                                    } else {
                                                        p.success_fg
                                                    })
                                                    .child(badge_text),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.text)
                                                    .truncate()
                                                    .child(qualified),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_size(px(10.5))
                                            .text_color(p.text_muted)
                                            .flex_shrink_0()
                                            .child(constraint),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family(mono)
                                    .text_xs()
                                    .text_color(if navigable {
                                        p.text_secondary
                                    } else {
                                        p.prod_fg
                                    })
                                    .truncate()
                                    .child(mapping),
                            )
                    })),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(p.text_muted)
                    .child(tr!(
                        "↑↓ 이동 · Enter 열기 · Esc 닫기 · 테이블 내 ⌘클릭 또는 셀 우측 →/← 아이콘으로도 이동 가능",
                        "↑↓ Navigate · Enter open · Esc close · Tip: ⌘Click or use →/← icons on key cells"
                    )),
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
            let uuid = e.uuid;
            let title = format!(
                "{} · {}",
                if self.picker.is_some() {
                    tr!("날짜 및 시간 편집", "Edit date and time")
                } else if json {
                    tr!("JSON 편집", "Edit JSON")
                } else if uuid {
                    tr!("UUID 편집", "Edit UUID")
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
                    .when(uuid, |r| {
                        r.child(
                            Button::new("gen-uuid-v7-modal")
                                .small()
                                .label(tr!("UUIDv7 생성", "Generate UUIDv7"))
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.set_inline_edit_text(dbgate_core::generate_uuid_v7(), w, cx);
                                })),
                        )
                    })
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
                .id("grid-modal-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.55))
                .flex()
                .items_center()
                .justify_center()
                .when(is_relation_modal, |el| {
                    el.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.close_relation_picker(w, cx)),
                    )
                })
                .child(body)
                .into_any_element(),
        )
    }
}
