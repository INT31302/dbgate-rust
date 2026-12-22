use crate::backend::{
    DbGateBackend, PgCellEditValue, PgColumnMeta, PgDataRow, PgSortDirection, PgTableChanges,
    PgTableData, PgTableQueryOptions,
};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_component::{ActiveTheme, Disableable, IconName, Sizable, h_flex, v_flex};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GridViewMode {
    Data,
    Ddl,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowLimitOption {
    All50k,
    Limit5000,
    Limit500,
}

impl RowLimitOption {
    fn as_limit(self) -> Option<usize> {
        match self {
            Self::All50k => None,
            Self::Limit5000 => Some(5_000),
            Self::Limit500 => Some(500),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All50k => "전체 (50,000)",
            Self::Limit5000 => "5,000행",
            Self::Limit500 => "500행",
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveEditCell {
    row_ix: usize,
    row_id: String,
    data_col_ix: usize,
    nullable: bool,
}

pub struct PgGridDelegate {
    owner: WeakEntity<PgDataGridView>,
    columns: Vec<Column>,
    col_meta: Vec<PgColumnMeta>,
    rows: Vec<PgDataRow>,
    editable: bool,
    selected_cell: Option<(usize, usize)>,
    editing_cell: Option<ActiveEditCell>,
    inline_input: Entity<InputState>,
    staged_updates: BTreeMap<String, BTreeMap<usize, PgCellEditValue>>,
    staged_deletes: HashSet<String>,
    staged_inserts: Vec<PgDataRow>,
    next_insert_seq: usize,
}

pub(crate) fn compute_dirty_change_count(
    staged_updates: &BTreeMap<String, BTreeMap<usize, PgCellEditValue>>,
    staged_deletes: &HashSet<String>,
    staged_inserts_len: usize,
) -> usize {
    let cell_updates: usize = staged_updates
        .iter()
        .filter(|(row_id, _)| !staged_deletes.contains(row_id.as_str()))
        .map(|(_, cols)| cols.len())
        .sum();
    cell_updates + staged_deletes.len() + staged_inserts_len
}

pub(crate) fn build_effective_updates(
    staged_updates: &BTreeMap<String, BTreeMap<usize, PgCellEditValue>>,
    staged_deletes: &HashSet<String>,
) -> BTreeMap<String, BTreeMap<usize, PgCellEditValue>> {
    staged_updates
        .iter()
        .filter(|(row_id, cols)| !staged_deletes.contains(row_id.as_str()) && !cols.is_empty())
        .map(|(row_id, cols)| (row_id.clone(), cols.clone()))
        .collect()
}

pub(crate) fn next_staged_insert_id(next_seq: &mut usize) -> String {
    let seq = *next_seq;
    *next_seq += 1;
    format!("new-{seq}")
}

impl PgGridDelegate {
    fn new(
        owner: WeakEntity<PgDataGridView>,
        inline_input: Entity<InputState>,
    ) -> Self {
        Self {
            owner,
            columns: Vec::new(),
            col_meta: Vec::new(),
            rows: Vec::new(),
            editable: true,
            selected_cell: None,
            editing_cell: None,
            inline_input,
            staged_updates: BTreeMap::new(),
            staged_deletes: HashSet::new(),
            staged_inserts: Vec::new(),
            next_insert_seq: 1,
        }
    }

    fn set_table_data(
        &mut self,
        data: PgTableData,
        active_sort: Option<(String, PgSortDirection)>,
    ) {
        self.editable = data.editable;
        self.col_meta = data.columns.clone();
        self.rows = data.rows;
        self.columns = build_table_columns(&data.columns, active_sort.as_ref());
        if !self.rows.is_empty() && self.selected_cell.is_none() {
            self.selected_cell = Some((0, 0));
        }
    }

    fn total_row_count(&self) -> usize {
        self.staged_inserts.len() + self.rows.len()
    }

    fn row_at(&self, visual_row_ix: usize) -> Option<(&PgDataRow, bool)> {
        if visual_row_ix < self.staged_inserts.len() {
            Some((&self.staged_inserts[visual_row_ix], true))
        } else {
            self.rows
                .get(visual_row_ix - self.staged_inserts.len())
                .map(|r| (r, false))
        }
    }

    fn effective_cell_value(
        &self,
        row: &PgDataRow,
        is_insert: bool,
        data_col_ix: usize,
    ) -> (Option<String>, bool) {
        if is_insert {
            let val = row.cells.get(data_col_ix).cloned().flatten();
            return (val, true);
        }
        if let Some(edit) = self
            .staged_updates
            .get(&row.row_id)
            .and_then(|cols| cols.get(&data_col_ix))
        {
            return match edit {
                PgCellEditValue::Null => (None, true),
                PgCellEditValue::Value(s) => (Some(s.clone()), true),
            };
        }
        (row.cells.get(data_col_ix).cloned().flatten(), false)
    }

    fn dirty_change_count(&self) -> usize {
        compute_dirty_change_count(
            &self.staged_updates,
            &self.staged_deletes,
            self.staged_inserts.len(),
        )
    }
}

fn default_col_width(col: &PgColumnMeta) -> Pixels {
    match col.name.as_str() {
        "id" => px(92.),
        "order_no" => px(176.),
        "customer_id" | "order_id" => px(114.),
        "status" => px(108.),
        "amount_krw" | "price_krw" | "unit_price_krw" | "approved_krw" => px(118.),
        "payment_method" | "pg_provider" | "carrier" => px(136.),
        "metadata" => px(240.),
        "memo" | "email" | "title" => px(198.),
        "created_at" | "last_seen_at" => px(196.),
        _ => match col.type_name.as_str() {
            "bigint" | "integer" | "boolean" => px(108.),
            "jsonb" | "json" | "text" => px(220.),
            "timestamptz" | "timestamp" => px(196.),
            _ => px(148.),
        },
    }
}

fn build_table_columns(
    col_meta: &[PgColumnMeta],
    active_sort: Option<&(String, PgSortDirection)>,
) -> Vec<Column> {
    let mut cols = Vec::with_capacity(col_meta.len() + 1);
    cols.push(
        Column::new("__row_action", "#")
            .width(px(44.))
            .resizable(false)
            .movable(false)
            .selectable(false)
            .fixed_left()
            .p_0(),
    );

    for meta in col_meta {
        let sort_state = match active_sort {
            Some((name, PgSortDirection::Asc)) if name == &meta.name => ColumnSort::Ascending,
            Some((name, PgSortDirection::Desc)) if name == &meta.name => ColumnSort::Descending,
            _ => ColumnSort::Default,
        };
        let mut col = Column::new(meta.name.clone(), meta.name.clone())
            .width(default_col_width(meta))
            .sort(sort_state)
            .resizable(true)
            .movable(false)
            .p_0();
        if matches!(
            meta.type_name.as_str(),
            "bigint" | "integer" | "numeric" | "int4" | "int8"
        ) {
            col = col.text_right();
        }
        cols.push(col);
    }
    cols
}

impl TableDelegate for PgGridDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.total_row_count()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if col_ix == 0 {
            return;
        }
        let Some(meta) = self.col_meta.get(col_ix - 1) else {
            return;
        };
        let col_name = meta.name.clone();
        let next_sort = match sort {
            ColumnSort::Ascending => Some((col_name, PgSortDirection::Asc)),
            ColumnSort::Descending => Some((col_name, PgSortDirection::Desc)),
            ColumnSort::Default => None,
        };
        if let Some(owner) = self.owner.upgrade() {
            owner.update(cx, |view, cx| {
                view.apply_sort(next_sort, window, cx);
            });
        }
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        if col_ix == 0 {
            return h_flex()
                .size_full()
                .justify_center()
                .items_center()
                .text_xs()
                .text_color(palette.text_muted)
                .child("#")
                .into_any_element();
        }

        let Some(meta) = self.col_meta.get(col_ix - 1) else {
            return div().into_any_element();
        };

        v_flex()
            .size_full()
            .px_2()
            .justify_center()
            .gap(px(1.))
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text)
                            .truncate()
                            .child(meta.name.clone()),
                    )
                    .when(meta.is_primary_key, |this| {
                        this.child(
                            div()
                                .px(px(4.))
                                .rounded(px(3.))
                                .bg(palette.dirty_bg)
                                .text_color(palette.pk_fg)
                                .text_size(px(9.))
                                .font_weight(FontWeight::BOLD)
                                .child("PK"),
                        )
                    })
                    .when(meta.is_foreign_key, |this| {
                        this.child(
                            div()
                                .px(px(4.))
                                .rounded(px(3.))
                                .bg(palette.pg_badge_bg)
                                .text_color(palette.fk_fg)
                                .text_size(px(9.))
                                .font_weight(FontWeight::BOLD)
                                .child("FK"),
                        )
                    })
                    .when(!meta.editable, |this| {
                        this.child(
                            div()
                                .text_size(px(9.))
                                .text_color(palette.text_muted)
                                .child("RO"),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(palette.text_muted)
                    .truncate()
                    .child(meta.type_name.clone()),
            )
            .into_any_element()
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let Some((row, is_insert)) = self.row_at(row_ix) else {
            return div().into_any_element();
        };
        let row_id = row.row_id.clone();
        let is_deleted = !is_insert && self.staged_deletes.contains(&row_id);

        if col_ix == 0 {
            let owner = self.owner.clone();
            let row_id_btn = row_id.clone();
            return h_flex()
                .size_full()
                .justify_center()
                .items_center()
                .border_r_1()
                .border_color(palette.line_subtle)
                .when(is_deleted, |this| this.bg(palette.deleted_bg))
                .when(is_insert, |this| this.bg(palette.inserted_bg))
                .child(if !self.editable {
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child(format!("{}", row_ix + 1))
                        .into_any_element()
                } else {
                    div()
                        .id(("row-del", row_ix))
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .bg(if is_deleted {
                            palette.prod_bg
                        } else if is_insert {
                            palette.success_bg
                        } else {
                            palette.control
                        })
                        .text_color(if is_deleted {
                            palette.prod_fg
                        } else if is_insert {
                            palette.success_fg
                        } else {
                            palette.text_muted
                        })
                        .hover(|s| s.bg(palette.control_hover).text_color(palette.text))
                        .child(if is_insert { "+" } else if is_deleted { "↺" } else { "×" })
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            if let Some(owner) = owner.upgrade() {
                                owner.update(cx, |view, cx| {
                                    view.toggle_row_delete(&row_id_btn, is_insert, window, cx);
                                });
                            }
                        })
                        .into_any_element()
                })
                .into_any_element();
        }

        let data_col_ix = col_ix - 1;
        let Some(meta) = self.col_meta.get(data_col_ix) else {
            return div().into_any_element();
        };
        let is_selected = self.selected_cell == Some((row_ix, data_col_ix));
        let is_editing = self
            .editing_cell
            .as_ref()
            .is_some_and(|ed| ed.row_ix == row_ix && ed.data_col_ix == data_col_ix);
        let (cell_value, is_dirty) = self.effective_cell_value(row, is_insert, data_col_ix);

        if is_editing {
            let owner_null = self.owner.clone();
            let nullable = meta.nullable;
            return h_flex()
                .id(("cell-edit", row_ix * 64 + data_col_ix))
                .size_full()
                .px_1()
                .gap_1()
                .items_center()
                .bg(palette.selected_cell_bg)
                .border_1()
                .border_color(palette.selected_cell_border)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.inline_input)
                            .xsmall()
                            .appearance(false),
                    ),
                )
                .when(nullable, |this| {
                    this.child(
                        div()
                            .id(("set-null", row_ix * 32 + data_col_ix))
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(palette.control)
                            .text_size(px(9.))
                            .text_color(palette.text_muted)
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.control_hover).text_color(palette.text))
                            .child("NULL")
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                if let Some(owner) = owner_null.upgrade() {
                                    owner.update(cx, |view, cx| {
                                        view.commit_inline_edit_null(window, cx);
                                    });
                                }
                            }),
                    )
                })
                .into_any_element();
        }

        let is_numeric = matches!(
            meta.type_name.as_str(),
            "bigint" | "integer" | "numeric" | "int4" | "int8"
        );
        let is_status = meta.name == "status";
        let is_json = matches!(meta.type_name.as_str(), "jsonb" | "json");
        let can_edit_cell = self.editable && meta.editable && !is_deleted;

        let cell_bg = if is_deleted {
            Some(palette.deleted_bg)
        } else if is_dirty {
            Some(palette.dirty_bg)
        } else if is_selected {
            Some(palette.selected_cell_bg)
        } else {
            None
        };

        let content = match cell_value {
            None => div()
                .italic()
                .text_size(px(11.5))
                .text_color(palette.null_fg)
                .child("NULL")
                .into_any_element(),
            Some(ref text) if is_status => {
                let (fg, bg) = match text.as_str() {
                    "paid" | "delivered" => (palette.success_fg, palette.success_bg),
                    "shipping" => (palette.pg_color, palette.pg_badge_bg),
                    "pending" => (palette.dirty_fg, palette.dirty_bg),
                    "refunded" => (palette.prod_fg, palette.prod_bg),
                    _ => (palette.text, palette.control),
                };
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(bg)
                    .text_color(fg)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child(text.clone())
                    .into_any_element()
            }
            Some(ref text) => div()
                .w_full()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(12.5))
                .text_color(if is_deleted {
                    palette.text_muted
                } else if is_dirty {
                    palette.dirty_fg
                } else if is_json {
                    palette.text_secondary
                } else {
                    palette.text
                })
                .when(is_numeric, |this| this.text_right())
                .child(text.clone())
                .into_any_element(),
        };

        h_flex()
            .id(("cell", row_ix * 64 + data_col_ix))
            .size_full()
            .px_2()
            .items_center()
            .justify_between()
            .gap_1()
            .border_r_1()
            .border_color(palette.line_subtle)
            .when_some(cell_bg, |this, bg| this.bg(bg))
            .when(is_dirty, |this| {
                this.border_l_2().border_color(palette.dirty_border)
            })
            .when(can_edit_cell, |this| this.cursor_pointer())
            .child(div().flex_1().min_w_0().overflow_hidden().child(content))
            .when(is_dirty && !is_insert, |this| {
                this.child(
                    div()
                        .w(px(5.))
                        .h(px(5.))
                        .rounded(px(99.))
                        .bg(palette.dirty_border)
                        .flex_shrink_0(),
                )
            })
            .into_any_element()
    }
}

pub struct PgDataGridView {
    backend: Arc<dyn DbGateBackend>,
    connection_id: String,
    schema: String,
    table_name: String,
    kind: String,
    view_mode: GridViewMode,
    limit: RowLimitOption,
    active_sort: Option<(String, PgSortDirection)>,
    total_rows: usize,
    shown_rows: usize,
    elapsed_ms: u64,
    loading: bool,
    status_notice: Option<String>,
    error_message: Option<String>,
    table_state: Entity<TableState<PgGridDelegate>>,
    filter_input: Entity<InputState>,
    inline_input: Entity<InputState>,
    ddl_input: Entity<EditorState>,
    ddl_loaded: bool,
    ddl_elapsed_ms: Option<u64>,
    demo_dirty_on_load: bool,
    _subscriptions: Vec<Subscription>,
    _load_task: Option<Task<()>>,
}

impl PgDataGridView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        schema: String,
        table_name: String,
        kind: String,
        demo_dirty_on_load: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("전체 열 빠른 검색 (Enter로 필터 적용, 예: kakao_pay, 문 앞, NULL)...")
        });
        let inline_input = cx.new(|cx| InputState::new(window, cx));
        let ddl_input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .soft_wrap(false)
                .default_value("-- DDL 불러오는 중...")
        });

        let weak = cx.entity().downgrade();
        let delegate = PgGridDelegate::new(weak, inline_input.clone());
        let table_state = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .col_resizable(true)
                .col_movable(false)
                .sortable(true)
                .row_selectable(true)
                .cell_selectable(true)
                .row_header(false)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &table_state,
            window,
            |this, _, event: &TableEvent, window, cx| match *event {
                TableEvent::SelectCell(row_ix, col_ix) if col_ix >= 1 => {
                    this.handle_cell_click(row_ix, col_ix - 1, false, window, cx);
                }
                TableEvent::DoubleClickedCell(row_ix, col_ix) if col_ix >= 1 => {
                    this.handle_cell_click(row_ix, col_ix - 1, true, window, cx);
                }
                TableEvent::ClearSelection => {
                    this.commit_inline_edit(window, cx);
                    this.table_state.update(cx, |table, cx| {
                        table.delegate_mut().selected_cell = None;
                        cx.notify();
                    });
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &filter_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.reload_data(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &inline_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.commit_inline_edit(window, cx);
                }
                InputEvent::Blur => {
                    this.commit_inline_edit(window, cx);
                }
                _ => {}
            },
        ));

        let mut view = Self {
            backend,
            connection_id,
            schema,
            table_name,
            kind,
            view_mode: GridViewMode::Data,
            limit: RowLimitOption::All50k,
            active_sort: None,
            total_rows: 0,
            shown_rows: 0,
            elapsed_ms: 0,
            loading: true,
            status_notice: None,
            error_message: None,
            table_state,
            filter_input,
            inline_input,
            ddl_input,
            ddl_loaded: false,
            ddl_elapsed_ms: None,
            demo_dirty_on_load,
            _subscriptions: subscriptions,
            _load_task: None,
        };
        view.reload_data(window, cx);
        view
    }

    pub fn dirty_count(&self, cx: &App) -> usize {
        self.table_state.read(cx).delegate().dirty_change_count()
    }

    #[cfg(test)]
    pub(crate) fn table_selection_config(&self, cx: &App) -> (bool, bool, Option<(usize, usize)>, usize) {
        let state = self.table_state.read(cx);
        (
            state.cell_selectable,
            state.row_header,
            state.selected_cell(),
            self.shown_rows,
        )
    }

    pub fn kind_badge(&self) -> &'static str {
        if self.kind == "view" {
            "V"
        } else if self.kind == "materialized_view" {
            "MV"
        } else {
            "T"
        }
    }

    /// Demo helper to stage realistic dirty cell edits and open an inline editor for verification.
    pub fn trigger_demo_dirty_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            if delegate.rows.len() >= 4 {
                let row0 = delegate.rows[0].row_id.clone();
                let row1 = delegate.rows[1].row_id.clone();
                let row2 = delegate.rows[2].row_id.clone();
                delegate
                    .staged_updates
                    .entry(row0)
                    .or_default()
                    .insert(3, PgCellEditValue::Value("delivered".into()));
                delegate
                    .staged_updates
                    .entry(row1)
                    .or_default()
                    .insert(4, PgCellEditValue::Value("79500".into()));
                delegate
                    .staged_updates
                    .entry(row2)
                    .or_default()
                    .insert(7, PgCellEditValue::Value("GPUI 네이티브 인라인 편집 확인".into()));
                delegate.selected_cell = Some((0, 7));
            }
            cx.notify();
        });
        self.begin_edit_cell(0, 7, window, cx);
        self.status_notice = Some("인라인 셀 편집 활성화됨 (Enter 확정 · Esc 취소)".into());
        cx.notify();
    }

    pub fn reload_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error_message = None;
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let schema = self.schema.clone();
        let table = self.table_name.clone();
        let quick_filter = self.filter_input.read(cx).value().to_string();
        let sort = self.active_sort.clone();
        let limit = self.limit.as_limit();

        let opts = PgTableQueryOptions {
            limit,
            quick_filter: if quick_filter.trim().is_empty() {
                None
            } else {
                Some(quick_filter)
            },
            sort_column: sort.as_ref().map(|(c, _)| c.clone()),
            sort_direction: sort.as_ref().map(|(_, d)| *d),
        };

        let task = TokioBridge::spawn(cx, async move {
            backend.pg_load_table_data(&conn_id, &schema, &table, opts).await
        });

        self._load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.loading = false;
                match result {
                    Ok(data) => {
                        view.total_rows = data.total_rows;
                        view.shown_rows = data.rows.len();
                        view.elapsed_ms = data.elapsed_ms;
                        view.error_message = None;
                        let active_sort = view.active_sort.clone();
                        view.table_state.update(cx, |table, cx| {
                            table.delegate_mut().editing_cell = None;
                            table.delegate_mut().set_table_data(data, active_sort);
                            let initial_cell = table.delegate().selected_cell;
                            table.refresh(cx);
                            if let Some((row_ix, data_col_ix)) = initial_cell {
                                table.set_selected_cell(row_ix, data_col_ix + 1, cx);
                            }
                            cx.notify();
                        });
                        if view.demo_dirty_on_load {
                            view.demo_dirty_on_load = false;
                            view.trigger_demo_dirty_edits(window, cx);
                        }
                    }
                    Err(err) => {
                        view.error_message = Some(format!("데이터 로드 실패: {err}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_ddl_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ddl_loaded {
            return;
        }
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let schema = self.schema.clone();
        let table = self.table_name.clone();
        let task =
            TokioBridge::spawn(cx, async move { backend.pg_get_ddl(&conn_id, &schema, &table).await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(ddl) = task.await {
                let _ = this.update_in(cx, |view, window, cx| {
                    view.ddl_loaded = true;
                    view.ddl_elapsed_ms = Some(ddl.elapsed_ms);
                    view.ddl_input.update(cx, |input, cx| {
                        input.set_value(
                            format!("-- {}.{} DDL\n{}", ddl.schema, ddl.name, ddl.ddl),
                            window,
                            cx,
                        );
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply_sort(
        &mut self,
        next_sort: Option<(String, PgSortDirection)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_sort = next_sort;
        self.reload_data(window, cx);
    }

    fn handle_cell_click(
        &mut self,
        row_ix: usize,
        data_col_ix: usize,
        is_double_click: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_editing_other = self
            .table_state
            .read(cx)
            .delegate()
            .editing_cell
            .as_ref()
            .is_some_and(|ed| ed.row_ix != row_ix || ed.data_col_ix != data_col_ix);
        if already_editing_other {
            self.commit_inline_edit(window, cx);
        }

        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().selected_cell = Some((row_ix, data_col_ix));
            cx.notify();
        });

        if is_double_click {
            self.begin_edit_cell(row_ix, data_col_ix, window, cx);
        }
    }

    fn begin_edit_cell(
        &mut self,
        row_ix: usize,
        data_col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edit_info = {
            let table = self.table_state.read(cx);
            let delegate = table.delegate();
            if !delegate.editable {
                return;
            }
            let Some(meta) = delegate.col_meta.get(data_col_ix) else {
                return;
            };
            if !meta.editable {
                return;
            }
            let Some((row, is_insert)) = delegate.row_at(row_ix) else {
                return;
            };
            if !is_insert && delegate.staged_deletes.contains(&row.row_id) {
                return;
            }
            let (current_val, _) = delegate.effective_cell_value(row, is_insert, data_col_ix);
            (
                ActiveEditCell {
                    row_ix,
                    row_id: row.row_id.clone(),
                    data_col_ix,
                    nullable: meta.nullable,
                },
                current_val.unwrap_or_default(),
            )
        };

        let (active, initial_text) = edit_info;
        self.inline_input.update(cx, |input, cx| {
            input.set_value(initial_text, window, cx);
            input.focus(window, cx);
        });
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().editing_cell = Some(active);
            table.delegate_mut().selected_cell = Some((row_ix, data_col_ix));
            table.set_selected_cell(row_ix, data_col_ix + 1, cx);
            cx.notify();
        });
    }

    fn commit_inline_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let new_val = self.inline_input.read(cx).value().to_string();
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            let Some(active) = delegate.editing_cell.take() else {
                return;
            };
            if active.row_ix < delegate.staged_inserts.len() {
                if let Some(row) = delegate.staged_inserts.get_mut(active.row_ix)
                    && active.data_col_ix < row.cells.len() {
                        row.cells[active.data_col_ix] = Some(new_val);
                    }
            } else if let Some(orig_row) = delegate.rows.iter().find(|r| r.row_id == active.row_id) {
                let orig = orig_row
                    .cells
                    .get(active.data_col_ix)
                    .cloned()
                    .flatten();
                if orig.as_deref() == Some(new_val.as_str()) {
                    if let Some(cols) = delegate.staged_updates.get_mut(&active.row_id) {
                        cols.remove(&active.data_col_ix);
                        if cols.is_empty() {
                            delegate.staged_updates.remove(&active.row_id);
                        }
                    }
                } else {
                    delegate
                        .staged_updates
                        .entry(active.row_id)
                        .or_default()
                        .insert(active.data_col_ix, PgCellEditValue::Value(new_val));
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    fn commit_inline_edit_null(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            let Some(active) = delegate.editing_cell.take() else {
                return;
            };
            if !active.nullable {
                return;
            }
            if active.row_ix < delegate.staged_inserts.len() {
                if let Some(row) = delegate.staged_inserts.get_mut(active.row_ix)
                    && active.data_col_ix < row.cells.len() {
                        row.cells[active.data_col_ix] = None;
                    }
            } else if let Some(orig_row) = delegate.rows.iter().find(|r| r.row_id == active.row_id) {
                let orig = orig_row.cells.get(active.data_col_ix).cloned().flatten();
                if orig.is_none() {
                    if let Some(cols) = delegate.staged_updates.get_mut(&active.row_id) {
                        cols.remove(&active.data_col_ix);
                        if cols.is_empty() {
                            delegate.staged_updates.remove(&active.row_id);
                        }
                    }
                } else {
                    delegate
                        .staged_updates
                        .entry(active.row_id)
                        .or_default()
                        .insert(active.data_col_ix, PgCellEditValue::Null);
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    fn cancel_inline_edit(&mut self, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().editing_cell = None;
            cx.notify();
        });
        cx.notify();
    }

    fn add_staged_insert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut first_editable_col = 1usize;
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            if !delegate.editable {
                return;
            }
            let temp_id = next_staged_insert_id(&mut delegate.next_insert_seq);
            let mut cells = Vec::with_capacity(delegate.col_meta.len());
            for (ix, col) in delegate.col_meta.iter().enumerate() {
                if col.editable && first_editable_col == 1 && ix > 0 {
                    first_editable_col = ix;
                }
                let default = match col.name.as_str() {
                    "id" => None,
                    "order_no" => Some("ORD-20261222-NEW1".into()),
                    "customer_id" => Some("1042".into()),
                    "status" => Some("pending".into()),
                    "amount_krw" => Some("55000".into()),
                    "payment_method" => Some("card".into()),
                    "created_at" => Some("2026-12-22 14:35:00+09".into()),
                    _ => None,
                };
                cells.push(default);
            }
            delegate.staged_inserts.insert(
                0,
                PgDataRow {
                    row_id: temp_id,
                    cells,
                },
            );
            table.scroll_to_row(0, cx);
            cx.notify();
        });
        self.begin_edit_cell(0, first_editable_col, window, cx);
        cx.notify();
    }

    fn toggle_row_delete(
        &mut self,
        row_id: &str,
        is_insert: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.editing_cell = None;
            if is_insert {
                delegate.staged_inserts.retain(|r| r.row_id != row_id);
            } else if delegate.staged_deletes.contains(row_id) {
                delegate.staged_deletes.remove(row_id);
            } else {
                delegate.staged_deletes.insert(row_id.to_string());
            }
            cx.notify();
        });
        cx.notify();
    }

    fn discard_changes(&mut self, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.editing_cell = None;
            delegate.staged_updates.clear();
            delegate.staged_deletes.clear();
            delegate.staged_inserts.clear();
            cx.notify();
        });
        self.status_notice = Some("보류 중인 변경 사항을 모두 취소했습니다.".into());
        cx.notify();
    }

    fn apply_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_inline_edit(window, cx);
        let changes = {
            let table = self.table_state.read(cx);
            let delegate = table.delegate();
            if delegate.dirty_change_count() == 0 {
                return;
            }
            PgTableChanges {
                schema: self.schema.clone(),
                name: self.table_name.clone(),
                updates: build_effective_updates(
                    &delegate.staged_updates,
                    &delegate.staged_deletes,
                ),
                inserts: delegate
                    .staged_inserts
                    .iter()
                    .map(|r| r.cells.clone())
                    .collect(),
                deletes: delegate.staged_deletes.iter().cloned().collect(),
            }
        };

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend.pg_apply_table_changes(&conn_id, changes).await
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match result {
                    Ok(res) => {
                        view.table_state.update(cx, |table, cx| {
                            let d = table.delegate_mut();
                            d.editing_cell = None;
                            d.staged_updates.clear();
                            d.staged_deletes.clear();
                            d.staged_inserts.clear();
                            cx.notify();
                        });
                        view.status_notice = Some(format!(
                            "트랜잭션 적용 완료: 수정 {} · 추가 {} · 삭제 {} ({} ms)",
                            res.updated, res.inserted, res.deleted, res.elapsed_ms
                        ));
                        view.reload_data(window, cx);
                    }
                    Err(err) => {
                        view.error_message = Some(format!("변경 사항 적용 실패: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for PgDataGridView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let dirty_count = self.dirty_count(cx);
        let editable = self.table_state.read(cx).delegate().editable;
        let selected_cell = self.table_state.read(cx).delegate().selected_cell;
        let is_editing = self.table_state.read(cx).delegate().editing_cell.is_some();

        let sort_chip = self.active_sort.as_ref().map(|(col, dir)| {
            let arrow = match dir {
                PgSortDirection::Asc => "↑",
                PgSortDirection::Desc => "↓",
            };
            format!("정렬: {col} {arrow}")
        });

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && is_editing {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.cancel_inline_edit(cx);
                } else if event.keystroke.key == "enter"
                    && !event.keystroke.modifiers.modified()
                    && !is_editing
                    && this.view_mode == GridViewMode::Data
                    && let Some((row_ix, col_ix)) = selected_cell {
                        // Only trigger cell edit when filter input is not focused.
                        if !this.filter_input.read(cx).focus_handle(cx).is_focused(window) {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.begin_edit_cell(row_ix, col_ix, window, cx);
                        }
                    }
            }))
            // Row 1: Relation header + Data/DDL segmented toggle + stats + action buttons
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .bg(if self.kind == "view" {
                                        palette.pg_view_bg
                                    } else {
                                        palette.pg_badge_bg
                                    })
                                    .text_color(if self.kind == "view" {
                                        palette.pg_view_color
                                    } else {
                                        palette.pg_color
                                    })
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.kind_badge()),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child(format!(
                                        "{}.{} ({})",
                                        self.schema,
                                        self.table_name,
                                        if self.kind == "view" { "뷰" } else { "테이블" }
                                    )),
                            )
                            .child(
                                h_flex()
                                    .p(px(2.))
                                    .rounded(px(6.))
                                    .bg(palette.canvas)
                                    .border_1()
                                    .border_color(palette.line)
                                    .gap(px(2.))
                                    .child(
                                        Button::new("mode-data")
                                            .label("데이터")
                                            .xsmall()
                                            .when(self.view_mode == GridViewMode::Data, |b| b.primary())
                                            .when(self.view_mode != GridViewMode::Data, |b| b.ghost())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.view_mode = GridViewMode::Data;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("mode-ddl")
                                            .label("DDL")
                                            .xsmall()
                                            .when(self.view_mode == GridViewMode::Ddl, |b| b.primary())
                                            .when(self.view_mode != GridViewMode::Ddl, |b| b.ghost())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.view_mode = GridViewMode::Ddl;
                                                this.load_ddl_if_needed(window, cx);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_muted)
                                    .child(if self.view_mode == GridViewMode::Ddl {
                                        match self.ddl_elapsed_ms {
                                            Some(ms) => format!("DDL · {ms} ms"),
                                            None => "DDL 로딩 중...".to_string(),
                                        }
                                    } else if self.loading {
                                        "로딩 중...".to_string()
                                    } else if self.shown_rows == self.total_rows {
                                        format!("{}행 · {} ms", format_count(self.shown_rows), self.elapsed_ms)
                                    } else {
                                        format!(
                                            "{} / {}행 · {} ms",
                                            format_count(self.shown_rows),
                                            format_count(self.total_rows),
                                            self.elapsed_ms
                                        )
                                    }),
                            )
                            .when(editable && self.view_mode == GridViewMode::Data, |this| {
                                this.child(
                                    Button::new("add-row")
                                        .label("+ 행 추가")
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_staged_insert(window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("refresh-grid")
                                    .label("새로고침")
                                    .xsmall()
                                    .disabled(self.loading)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reload_data(window, cx);
                                    })),
                            ),
                    ),
            )
            // Pending changes bar (highlighted when dirty edits exist)
            .when(dirty_count > 0 && self.view_mode == GridViewMode::Data, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .bg(palette.dirty_bg)
                        .border_b_1()
                        .border_color(palette.dirty_border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(8.))
                                        .h(px(8.))
                                        .rounded(px(99.))
                                        .bg(palette.dirty_border),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.dirty_fg)
                                        .child(format!(
                                            "{dirty_count}건 변경 대기 중 · Apply로 트랜잭션 커밋 또는 Discard로 취소"
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("discard-changes")
                                        .label("변경 취소 (Discard)")
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.discard_changes(cx);
                                        })),
                                )
                                .child(
                                    Button::new("apply-changes")
                                        .label(format!("적용 (Apply {dirty_count})"))
                                        .xsmall()
                                        .primary()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_changes(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            // Row 2: Quick filter + sort indicator + row limit switcher (Data mode only)
            .when(self.view_mode == GridViewMode::Data, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(palette.canvas)
                        .border_b_1()
                        .border_color(palette.line)
                        .child(
                            div()
                                .flex_1()
                                .max_w(px(420.))
                                .child(Input::new(&self.filter_input).small().cleanable(true)),
                        )
                        .child(
                            Button::new("run-filter")
                                .icon(IconName::Search)
                                .label("필터")
                                .xsmall()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reload_data(window, cx);
                                })),
                        )
                        .when_some(sort_chip, |row, chip| {
                            row.child(
                                h_flex()
                                    .px_2()
                                    .py(px(3.))
                                    .gap_1()
                                    .rounded(px(4.))
                                    .bg(palette.accent_blue_bg)
                                    .text_color(palette.accent_blue)
                                    .text_xs()
                                    .child(chip)
                                    .child(
                                        div()
                                            .id("clear-sort")
                                            .cursor_pointer()
                                            .px(px(2.))
                                            .child("×")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    this.apply_sort(None, window, cx);
                                                }),
                                            ),
                                    ),
                            )
                        })
                        .child(div().flex_1())
                        .when_some(self.status_notice.clone(), |row, msg| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.success_fg)
                                    .child(msg),
                            )
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.text_muted)
                                        .child("최대 행"),
                                )
                                .child(
                                    Button::new("limit-toggle")
                                        .label(self.limit.label())
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.limit = match this.limit {
                                                RowLimitOption::All50k => RowLimitOption::Limit5000,
                                                RowLimitOption::Limit5000 => RowLimitOption::Limit500,
                                                RowLimitOption::Limit500 => RowLimitOption::All50k,
                                            };
                                            this.reload_data(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .when_some(self.error_message.clone(), |this, err| {
                this.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .bg(palette.prod_bg)
                        .text_color(palette.prod_fg)
                        .text_xs()
                        .child(err),
                )
            })
            // Main body: Virtualized 50k Table or SQL DDL Editor
            .child(div().flex_1().min_h_0().w_full().child(match self.view_mode {
                GridViewMode::Data => DataTable::new(&self.table_state)
                    .stripe(true)
                    .bordered(false)
                    .small()
                    .into_any_element(),
                GridViewMode::Ddl => div()
                    .size_full()
                    .p_2()
                    .child(
                        Editor::new(&self.ddl_input)
                            .h_full()
                            .bordered(true)
                            .readonly(true),
                    )
                    .into_any_element(),
            }))
    }
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}
