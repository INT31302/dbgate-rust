use crate::backend::{
    CommandError, DbGateBackend, ExportFormat, PgCellValue, PgColumnMeta, PgDataRow,
    PgDeleteRowInput, PgFilterOperator, PgIdentityMode, PgInsertRowInput, PgSortDirection,
    PgTableChangesInput, PgTableData, PgTableFilterInput, PgTableQueryOptions, PgTableSortInput,
    PgUpdateRowInput,
};
use crate::export_flow::{prepare_pg_table_export, save_export_with_dialog};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use dbgate_core::{
    format_cell_display, validate_and_normalize_pg_cell, validate_and_normalize_table_changes,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_component::{ActiveTheme, Disableable, IconName, Sizable, h_flex, v_flex};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum PgDataGridEvent {
    BackendError {
        connection_id: String,
        error: CommandError,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GridViewMode {
    Data,
    Ddl,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PageSizeOption {
    Page100,
    Page500,
    Page1000,
    Page5000,
    All50k,
}

impl PageSizeOption {
    pub fn as_limit(self) -> Option<usize> {
        match self {
            Self::Page100 => Some(100),
            Self::Page500 => Some(500),
            Self::Page1000 => Some(1_000),
            Self::Page5000 => Some(5_000),
            Self::All50k => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Page100 => "100행",
            Self::Page500 => "500행",
            Self::Page1000 => "1,000행",
            Self::Page5000 => "5,000행",
            Self::All50k => "전체 (50,000)",
        }
    }

    fn next(self, allow_all: bool) -> Self {
        match self {
            Self::Page100 => Self::Page500,
            Self::Page500 => Self::Page1000,
            Self::Page1000 => Self::Page5000,
            Self::Page5000 => {
                if allow_all {
                    Self::All50k
                } else {
                    Self::Page100
                }
            }
            Self::All50k => Self::Page100,
        }
    }
}

const FILTER_OPERATORS: &[(PgFilterOperator, &str)] = &[
    (PgFilterOperator::Contains, "포함"),
    (PgFilterOperator::Equals, "="),
    (PgFilterOperator::NotEquals, "!="),
    (PgFilterOperator::StartsWith, "시작"),
    (PgFilterOperator::EndsWith, "끝"),
    (PgFilterOperator::Gt, ">"),
    (PgFilterOperator::Gte, ">="),
    (PgFilterOperator::Lt, "<"),
    (PgFilterOperator::Lte, "<="),
    (PgFilterOperator::IsNull, "IS NULL"),
    (PgFilterOperator::IsNotNull, "IS NOT NULL"),
];

fn operator_label(op: PgFilterOperator) -> &'static str {
    FILTER_OPERATORS
        .iter()
        .find(|(o, _)| *o == op)
        .map(|(_, l)| *l)
        .unwrap_or("=")
}

fn operator_needs_value(op: PgFilterOperator) -> bool {
    !matches!(op, PgFilterOperator::IsNull | PgFilterOperator::IsNotNull)
}

#[derive(Clone, Debug)]
struct ActiveEditCell {
    row_ix: usize,
    row_id: String,
    data_col_ix: usize,
    col_name: String,
    nullable: bool,
    can_default: bool,
    initial_cell_value: PgCellValue,
    initial_text: String,
}

/// Resolves an inline text submission against the cell's initial value so leaving an
/// unmodified `NULL` or `DEFAULT` cell on Blur/Enter preserves `NULL`/`DEFAULT` instead of
/// coercing it into `""` (which would fail non-text validation or dirty a text column).
pub fn resolve_inline_text_commit(
    initial_cell: &PgCellValue,
    initial_text: &str,
    submitted_text: &str,
) -> PgCellValue {
    if submitted_text == initial_text
        && matches!(initial_cell, PgCellValue::Null | PgCellValue::Default)
    {
        return initial_cell.clone();
    }
    PgCellValue::Value {
        value: submitted_text.to_owned(),
    }
}

#[derive(Clone, Debug)]
pub struct StagedInsertRow {
    pub temp_id: String,
    pub values: BTreeMap<String, PgCellValue>,
}

pub struct PgGridDelegate {
    owner: WeakEntity<PgDataGridView>,
    columns: Vec<Column>,
    col_meta: Vec<PgColumnMeta>,
    rows: Vec<PgDataRow>,
    editable: bool,
    identity_mode: PgIdentityMode,
    read_only_reason: Option<String>,
    selected_cell: Option<(usize, usize)>,
    editing_cell: Option<ActiveEditCell>,
    inline_input: Entity<InputState>,
    /// Map of `row_id -> (column_name -> PgCellValue)`
    staged_updates: BTreeMap<String, BTreeMap<String, PgCellValue>>,
    staged_deletes: HashSet<String>,
    staged_inserts: Vec<StagedInsertRow>,
    /// Original row snapshots keyed by `row_id` so `PgRowIdentity` and `expected_cells`
    /// survive server-side pagination/sorting before Apply.
    staged_row_snapshots: HashMap<String, PgDataRow>,
    next_insert_seq: usize,
}

pub fn compute_dirty_change_count(
    staged_updates: &BTreeMap<String, BTreeMap<String, PgCellValue>>,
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

pub fn build_effective_updates(
    staged_updates: &BTreeMap<String, BTreeMap<String, PgCellValue>>,
    staged_deletes: &HashSet<String>,
) -> BTreeMap<String, BTreeMap<String, PgCellValue>> {
    staged_updates
        .iter()
        .filter(|(row_id, cols)| !staged_deletes.contains(row_id.as_str()) && !cols.is_empty())
        .map(|(row_id, cols)| (row_id.clone(), cols.clone()))
        .collect()
}

pub fn next_staged_insert_id(next_seq: &mut usize) -> String {
    let seq = *next_seq;
    *next_seq += 1;
    format!("new-{seq}")
}

/// Builds an optimistic-concurrency `expected_cells` snapshot from the originally loaded row.
pub fn build_expected_cells(
    col_meta: &[PgColumnMeta],
    row: &PgDataRow,
) -> HashMap<String, Option<String>> {
    col_meta
        .iter()
        .enumerate()
        .map(|(ix, col)| {
            let val = row.cells.get(ix).cloned().flatten();
            (col.name.clone(), val)
        })
        .collect()
}

/// Constructs a real [`PgTableChangesInput`] carrying `PgRowIdentity`, `expected_cells`,
/// and column-name-keyed cell changes, ready for `validate_and_normalize_table_changes`.
///
/// Looks up original rows in `row_snapshots` first (preserving staged edits across pagination)
/// and falls back to the currently loaded `rows` slice.
#[allow(clippy::too_many_arguments)]
pub fn build_pg_table_changes_input(
    schema: &str,
    name: &str,
    identity_mode: PgIdentityMode,
    col_meta: &[PgColumnMeta],
    rows: &[PgDataRow],
    row_snapshots: &HashMap<String, PgDataRow>,
    staged_updates: &BTreeMap<String, BTreeMap<String, PgCellValue>>,
    staged_deletes: &HashSet<String>,
    staged_inserts: &[StagedInsertRow],
) -> PgTableChangesInput {
    let find_orig = |row_id: &str| -> Option<&PgDataRow> {
        row_snapshots
            .get(row_id)
            .or_else(|| rows.iter().find(|r| r.row_id == row_id))
    };

    let effective_updates = build_effective_updates(staged_updates, staged_deletes);
    let mut updates = Vec::with_capacity(effective_updates.len());
    for (row_id, col_edits) in effective_updates {
        if let Some(orig_row) = find_orig(&row_id) {
            updates.push(PgUpdateRowInput {
                identity: orig_row.identity.clone(),
                expected_cells: build_expected_cells(col_meta, orig_row),
                changes: col_edits.into_iter().collect(),
            });
        }
    }

    let mut deletes = Vec::with_capacity(staged_deletes.len());
    for row_id in staged_deletes {
        if let Some(orig_row) = find_orig(row_id) {
            deletes.push(PgDeleteRowInput {
                identity: orig_row.identity.clone(),
                expected_cells: build_expected_cells(col_meta, orig_row),
            });
        }
    }

    let inserts: Vec<PgInsertRowInput> = staged_inserts
        .iter()
        .map(|ins| PgInsertRowInput {
            values: ins
                .values
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
        .collect();

    PgTableChangesInput {
        schema: schema.to_owned(),
        name: name.to_owned(),
        identity_mode,
        inserts,
        updates,
        deletes,
    }
}

impl PgGridDelegate {
    fn new(owner: WeakEntity<PgDataGridView>, inline_input: Entity<InputState>) -> Self {
        Self {
            owner,
            columns: Vec::new(),
            col_meta: Vec::new(),
            rows: Vec::new(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            read_only_reason: None,
            selected_cell: None,
            editing_cell: None,
            inline_input,
            staged_updates: BTreeMap::new(),
            staged_deletes: HashSet::new(),
            staged_inserts: Vec::new(),
            staged_row_snapshots: HashMap::new(),
            next_insert_seq: 1,
        }
    }

    fn set_table_data(&mut self, data: &PgTableData, active_sort: &[PgTableSortInput]) {
        self.editable = data.editable;
        self.identity_mode = data.identity_mode;
        self.read_only_reason = data.read_only_reason.clone();
        self.col_meta = data.columns.clone();
        self.rows = data.rows.clone();
        self.columns = build_table_columns(&data.columns, active_sort);
        if !self.rows.is_empty() && self.selected_cell.is_none() {
            self.selected_cell = Some((0, 0));
        } else if self.rows.is_empty() && self.staged_inserts.is_empty() {
            self.selected_cell = None;
        }
    }

    fn total_row_count(&self) -> usize {
        self.staged_inserts.len() + self.rows.len()
    }

    fn row_id_at(&self, visual_row_ix: usize) -> Option<(String, bool)> {
        if visual_row_ix < self.staged_inserts.len() {
            Some((self.staged_inserts[visual_row_ix].temp_id.clone(), true))
        } else {
            self.rows
                .get(visual_row_ix - self.staged_inserts.len())
                .map(|r| (r.row_id.clone(), false))
        }
    }

    fn effective_cell_value(
        &self,
        visual_row_ix: usize,
        data_col_ix: usize,
    ) -> (Option<PgCellValue>, bool) {
        let Some(meta) = self.col_meta.get(data_col_ix) else {
            return (None, false);
        };
        if visual_row_ix < self.staged_inserts.len() {
            let val = self.staged_inserts[visual_row_ix]
                .values
                .get(&meta.name)
                .cloned();
            return (val, true);
        }
        let Some(row) = self.rows.get(visual_row_ix - self.staged_inserts.len()) else {
            return (None, false);
        };
        if let Some(edit) = self
            .staged_updates
            .get(&row.row_id)
            .and_then(|cols| cols.get(&meta.name))
        {
            return (Some(edit.clone()), true);
        }
        let orig = row.cells.get(data_col_ix).cloned().flatten();
        let val = match orig {
            Some(s) => PgCellValue::Value { value: s },
            None => PgCellValue::Null,
        };
        (Some(val), false)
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
            "bigint" | "integer" | "boolean" | "int4" | "int8" | "int2" | "smallint" => px(108.),
            "jsonb" | "json" | "text" => px(220.),
            "timestamptz" | "timestamp" | "timestamp with time zone" => px(196.),
            _ => px(148.),
        },
    }
}

fn build_table_columns(
    col_meta: &[PgColumnMeta],
    active_sort: &[PgTableSortInput],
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
        let sort_state = match active_sort.iter().find(|s| s.column == meta.name) {
            Some(s) if s.direction == PgSortDirection::Asc => ColumnSort::Ascending,
            Some(_) => ColumnSort::Descending,
            None => ColumnSort::Default,
        };
        let mut col = Column::new(meta.name.clone(), meta.name.clone())
            .width(default_col_width(meta))
            .sort(sort_state)
            .resizable(true)
            .movable(false)
            .p_0();
        if dbgate_core::classify_pg_type(&meta.type_name).is_numeric() {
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
        let next_dir = match sort {
            ColumnSort::Ascending => Some(PgSortDirection::Asc),
            ColumnSort::Descending => Some(PgSortDirection::Desc),
            ColumnSort::Default => None,
        };
        if let Some(owner) = self.owner.upgrade() {
            owner.update(cx, |view, cx| {
                view.apply_column_sort(col_name, next_dir, window, cx);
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
        let Some((row_id, is_insert)) = self.row_id_at(row_ix) else {
            return div().into_any_element();
        };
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
                        .child(if is_insert {
                            "+"
                        } else if is_deleted {
                            "↺"
                        } else {
                            "×"
                        })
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
        let (cell_val, is_dirty) = self.effective_cell_value(row_ix, data_col_ix);

        if is_editing {
            let owner_null = self.owner.clone();
            let owner_def = self.owner.clone();
            let nullable = meta.nullable;
            let can_default = meta.has_default || meta.is_identity;
            let cell_elem_id = row_ix * 2048 + data_col_ix;
            return h_flex()
                .id(("cell-edit", cell_elem_id))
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
                            .id(("set-null", cell_elem_id))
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
                                        view.commit_inline_edit_special(
                                            PgCellValue::Null,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                    )
                })
                .when(can_default, |this| {
                    this.child(
                        div()
                            .id(("set-def", cell_elem_id))
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(palette.control)
                            .text_size(px(9.))
                            .text_color(palette.accent_blue)
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.control_hover).text_color(palette.text))
                            .child("DEF")
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                if let Some(owner) = owner_def.upgrade() {
                                    owner.update(cx, |view, cx| {
                                        view.commit_inline_edit_special(
                                            PgCellValue::Default,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                    )
                })
                .into_any_element();
        }

        let is_numeric = dbgate_core::classify_pg_type(&meta.type_name).is_numeric();
        let is_status = meta.name == "status";
        let is_json = matches!(
            dbgate_core::classify_pg_type(&meta.type_name),
            dbgate_core::PgTypeClass::Json | dbgate_core::PgTypeClass::Jsonb
        );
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

        let content = match cell_val {
            None | Some(PgCellValue::Null) => div()
                .italic()
                .text_size(px(11.5))
                .text_color(palette.null_fg)
                .child("NULL")
                .into_any_element(),
            Some(PgCellValue::Default) => div()
                .italic()
                .text_size(px(11.5))
                .text_color(palette.accent_blue)
                .child("DEFAULT")
                .into_any_element(),
            Some(PgCellValue::Value { ref value }) if is_status => {
                let (fg, bg) = match value.as_str() {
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
                    .child(value.clone())
                    .into_any_element()
            }
            Some(PgCellValue::Value { ref value }) => {
                let disp = format_cell_display(Some(value.as_str()), 160);
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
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
                            .child(disp.text),
                    )
                    .when(disp.truncated && !disp.size_label.is_empty(), |row| {
                        row.child(
                            div()
                                .px(px(4.))
                                .rounded(px(3.))
                                .bg(palette.control)
                                .text_size(px(9.5))
                                .text_color(palette.text_muted)
                                .flex_shrink_0()
                                .child(disp.size_label),
                        )
                    })
                    .into_any_element()
            }
        };

        h_flex()
            .id(("cell", row_ix * 2048 + data_col_ix))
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
    page_size: PageSizeOption,
    offset: usize,
    has_more: bool,
    truncated: bool,
    active_sort: Vec<PgTableSortInput>,
    active_filters: Vec<PgTableFilterInput>,
    filter_col_idx: usize,
    filter_op_idx: usize,
    total_rows: Option<usize>,
    shown_rows: usize,
    elapsed_ms: u64,
    loading: bool,
    exporting: bool,
    status_notice: Option<String>,
    error_message: Option<String>,
    last_loaded_data: Option<PgTableData>,
    table_state: Entity<TableState<PgGridDelegate>>,
    filter_input: Entity<InputState>,
    struct_filter_value_input: Entity<InputState>,
    inline_input: Entity<InputState>,
    ddl_input: Entity<EditorState>,
    ddl_loaded: bool,
    ddl_elapsed_ms: Option<u64>,
    demo_dirty_on_load: bool,
    _subscriptions: Vec<Subscription>,
    _load_task: Option<Task<()>>,
}

impl EventEmitter<PgDataGridEvent> for PgDataGridView {}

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
        let initial_page_size = match backend.default_table_limit() {
            None => PageSizeOption::All50k,
            Some(500) => PageSizeOption::Page500,
            Some(1000) => PageSizeOption::Page1000,
            Some(5000) => PageSizeOption::Page5000,
            _ => PageSizeOption::Page100,
        };
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("빠른 검색 (Enter로 필터 적용)...")
        });
        let struct_filter_value_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("필터 값")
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
                    this.offset = 0;
                    this.reload_data(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &struct_filter_value_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_structured_filter(window, cx);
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
            page_size: initial_page_size,
            offset: 0,
            has_more: false,
            truncated: false,
            active_sort: Vec::new(),
            active_filters: Vec::new(),
            filter_col_idx: 0,
            filter_op_idx: 0,
            total_rows: None,
            shown_rows: 0,
            elapsed_ms: 0,
            loading: true,
            exporting: false,
            status_notice: None,
            error_message: None,
            last_loaded_data: None,
            table_state,
            filter_input,
            struct_filter_value_input,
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

    pub fn table_selection_config(
        &self,
        cx: &App,
    ) -> (bool, bool, Option<(usize, usize)>, usize) {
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

    /// Demo / test helper to stage realistic dirty cell edits and open an inline editor.
    pub fn trigger_demo_dirty_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            if delegate.rows.len() >= 4 {
                let r0 = delegate.rows[0].clone();
                let r1 = delegate.rows[1].clone();
                let r2 = delegate.rows[2].clone();
                delegate
                    .staged_row_snapshots
                    .insert(r0.row_id.clone(), r0.clone());
                delegate
                    .staged_row_snapshots
                    .insert(r1.row_id.clone(), r1.clone());
                delegate
                    .staged_row_snapshots
                    .insert(r2.row_id.clone(), r2.clone());
                delegate
                    .staged_updates
                    .entry(r0.row_id)
                    .or_default()
                    .insert("status".into(), PgCellValue::Value { value: "delivered".into() });
                delegate
                    .staged_updates
                    .entry(r1.row_id)
                    .or_default()
                    .insert("amount_krw".into(), PgCellValue::Value { value: "79500".into() });
                delegate.staged_updates.entry(r2.row_id).or_default().insert(
                    "memo".into(),
                    PgCellValue::Value {
                        value: "GPUI 네이티브 인라인 편집 확인".into(),
                    },
                );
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
        let opts = PgTableQueryOptions {
            limit: self.page_size.as_limit(),
            offset: self.offset,
            quick_filter: if quick_filter.trim().is_empty() {
                None
            } else {
                Some(quick_filter)
            },
            filters: self.active_filters.clone(),
            sort: self.active_sort.clone(),
        };

        let task = TokioBridge::spawn(cx, async move {
            backend
                .pg_load_table_data(&conn_id, &schema, &table, opts)
                .await
        });

        self._load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.loading = false;
                match result {
                    Ok(data) => {
                        view.total_rows = data.total_rows;
                        view.shown_rows = data.rows.len();
                        view.offset = data.offset;
                        view.has_more = data.has_more;
                        view.truncated = data.truncated;
                        view.elapsed_ms = data.elapsed_ms;
                        view.error_message = None;
                        if view.filter_col_idx >= data.columns.len() {
                            view.filter_col_idx = 0;
                        }
                        let active_sort = view.active_sort.clone();
                        view.table_state.update(cx, |table, cx| {
                            table.delegate_mut().editing_cell = None;
                            table.delegate_mut().set_table_data(&data, &active_sort);
                            let initial_cell = table.delegate().selected_cell;
                            table.refresh(cx);
                            if let Some((row_ix, data_col_ix)) = initial_cell {
                                table.set_selected_cell(row_ix, data_col_ix + 1, cx);
                            }
                            cx.notify();
                        });
                        view.last_loaded_data = Some(data);
                        if view.demo_dirty_on_load {
                            view.demo_dirty_on_load = false;
                            view.trigger_demo_dirty_edits(window, cx);
                        }
                    }
                    Err(err) => {
                        view.error_message = Some(format!("데이터 로드 실패: {}", err.message));
                        cx.emit(PgDataGridEvent::BackendError {
                            connection_id: view.connection_id.clone(),
                            error: err,
                        });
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
        let task = TokioBridge::spawn(cx, async move {
            backend.pg_get_ddl(&conn_id, &schema, &table).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(ddl) => {
                        view.ddl_loaded = true;
                        view.ddl_elapsed_ms = Some(ddl.elapsed_ms);
                        let notes_block = if ddl.notes.is_empty() {
                            String::new()
                        } else {
                            let joined = ddl
                                .notes
                                .iter()
                                .map(|n| format!("-- 참고: {n}"))
                                .collect::<Vec<_>>()
                                .join("\n");
                            format!("\n{joined}")
                        };
                        view.ddl_input.update(cx, |input, cx| {
                            input.set_value(
                                format!(
                                    "-- {}.{} ({}) DDL{notes_block}\n{}",
                                    ddl.schema, ddl.name, ddl.kind, ddl.ddl
                                ),
                                window,
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        view.error_message = Some(format!("DDL 조회 실패: {}", err.message));
                        cx.emit(PgDataGridEvent::BackendError {
                            connection_id: view.connection_id.clone(),
                            error: err,
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_column_sort(
        &mut self,
        col_name: String,
        direction: Option<PgSortDirection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_sort.retain(|s| s.column != col_name);
        if let Some(dir) = direction {
            self.active_sort.insert(
                0,
                PgTableSortInput {
                    column: col_name,
                    direction: dir,
                },
            );
            // Keep up to 3 stacked sort columns cleanly.
            self.active_sort.truncate(3);
        }
        self.offset = 0;
        self.reload_data(window, cx);
    }

    fn clear_sort_column(&mut self, col_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.active_sort.retain(|s| s.column != col_name);
        self.offset = 0;
        self.reload_data(window, cx);
    }

    fn add_structured_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let col_name = {
            let table = self.table_state.read(cx);
            table
                .delegate()
                .col_meta
                .get(self.filter_col_idx)
                .map(|c| c.name.clone())
        };
        let Some(column) = col_name else {
            return;
        };
        let (operator, _) = FILTER_OPERATORS
            .get(self.filter_op_idx)
            .copied()
            .unwrap_or((PgFilterOperator::Contains, "포함"));
        let raw_val = self.struct_filter_value_input.read(cx).value().to_string();
        if operator_needs_value(operator) && raw_val.trim().is_empty() {
            self.error_message = Some("필터 조건 값을 입력하세요.".into());
            cx.notify();
            return;
        }
        self.active_filters.push(PgTableFilterInput {
            column,
            operator,
            value: if operator_needs_value(operator) {
                Some(raw_val)
            } else {
                None
            },
        });
        self.struct_filter_value_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.offset = 0;
        self.reload_data(window, cx);
    }

    fn remove_structured_filter(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx < self.active_filters.len() {
            self.active_filters.remove(idx);
            self.offset = 0;
            self.reload_data(window, cx);
        }
    }

    fn go_prev_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(limit) = self.page_size.as_limit() {
            self.offset = self.offset.saturating_sub(limit);
            self.reload_data(window, cx);
        }
    }

    fn go_next_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_more
            && let Some(limit) = self.page_size.as_limit()
        {
            self.offset = self.offset.saturating_add(limit);
            self.reload_data(window, cx);
        }
    }

    fn export_current_table(
        &mut self,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.exporting {
            return;
        }
        let Some(ref data) = self.last_loaded_data else {
            self.error_message = Some("내보낼 데이터가 아직 로드되지 않았습니다.".into());
            cx.notify();
            return;
        };
        let payload = prepare_pg_table_export(data, format);
        self.exporting = true;
        self.error_message = None;
        let label = format.label();
        let task = TokioBridge::spawn(cx, save_export_with_dialog(payload));

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.exporting = false;
                match res {
                    Ok(Some(path)) => {
                        view.status_notice = Some(format!("{label} 내보내기 완료: {path}"));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        view.error_message = Some(format!("내보내기 실패: {}", err.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
            let Some((row_id, is_insert)) = delegate.row_id_at(row_ix) else {
                return;
            };
            if !is_insert && delegate.staged_deletes.contains(&row_id) {
                return;
            }
            let (current_val, _) = delegate.effective_cell_value(row_ix, data_col_ix);
            let initial_cell_value = current_val.unwrap_or(PgCellValue::Null);
            let initial_text = match &initial_cell_value {
                PgCellValue::Value { value } => value.clone(),
                PgCellValue::Null | PgCellValue::Default => String::new(),
            };
            (
                ActiveEditCell {
                    row_ix,
                    row_id,
                    data_col_ix,
                    col_name: meta.name.clone(),
                    nullable: meta.nullable,
                    can_default: meta.has_default || meta.is_identity,
                    initial_cell_value,
                    initial_text: initial_text.clone(),
                },
                initial_text,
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

    fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_val = self.inline_input.read(cx).value().to_string();
        let candidate = {
            let table = self.table_state.read(cx);
            let Some(active) = table.delegate().editing_cell.as_ref() else {
                return;
            };
            resolve_inline_text_commit(&active.initial_cell_value, &active.initial_text, &new_val)
        };
        self.commit_inline_edit_value(candidate, window, cx);
    }

    fn commit_inline_edit_special(
        &mut self,
        val: PgCellValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_inline_edit_value(val, window, cx);
    }

    fn commit_inline_edit_value(
        &mut self,
        candidate: PgCellValue,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut validation_error: Option<String> = None;

        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            let Some(active) = delegate.editing_cell.clone() else {
                return;
            };
            let Some(meta) = delegate.col_meta.get(active.data_col_ix).cloned() else {
                delegate.editing_cell = None;
                return;
            };

            if matches!(candidate, PgCellValue::Null) && !active.nullable {
                validation_error = Some(format!("열 '{}': NOT NULL 열에는 NULL을 저장할 수 없습니다.", meta.name));
                return;
            }
            if matches!(candidate, PgCellValue::Default) && !active.can_default {
                validation_error = Some(format!("열 '{}': DEFAULT를 사용할 수 없는 열입니다.", meta.name));
                return;
            }

            let normalized = match validate_and_normalize_pg_cell(&meta, &candidate) {
                Ok(norm) => norm,
                Err(err) => {
                    validation_error = Some(err.to_string());
                    return;
                }
            };

            delegate.editing_cell = None;

            if active.row_ix < delegate.staged_inserts.len() {
                if let Some(ins) = delegate.staged_inserts.get_mut(active.row_ix) {
                    ins.values.insert(active.col_name, normalized);
                }
            } else if let Some(orig_row) = delegate
                .rows
                .iter()
                .find(|r| r.row_id == active.row_id)
                .cloned()
            {
                let orig_cell = orig_row.cells.get(active.data_col_ix).cloned().flatten();
                let matches_original = match (&orig_cell, &normalized) {
                    (None, PgCellValue::Null) => true,
                    (Some(orig), PgCellValue::Value { value }) => orig == value,
                    _ => false,
                };
                if matches_original {
                    if let Some(cols) = delegate.staged_updates.get_mut(&active.row_id) {
                        cols.remove(&active.col_name);
                        if cols.is_empty() {
                            delegate.staged_updates.remove(&active.row_id);
                            if !delegate.staged_deletes.contains(&active.row_id) {
                                delegate.staged_row_snapshots.remove(&active.row_id);
                            }
                        }
                    }
                } else {
                    delegate
                        .staged_row_snapshots
                        .entry(active.row_id.clone())
                        .or_insert(orig_row);
                    delegate
                        .staged_updates
                        .entry(active.row_id)
                        .or_default()
                        .insert(active.col_name, normalized);
                }
            }
            cx.notify();
        });

        if let Some(err_msg) = validation_error {
            self.error_message = Some(format!("셀 유효성 오류: {err_msg}"));
        } else {
            self.error_message = None;
        }
        cx.notify();
    }

    fn cancel_inline_edit(&mut self, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().editing_cell = None;
            cx.notify();
        });
        self.error_message = None;
        cx.notify();
    }

    fn add_staged_insert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut first_editable_col = 0usize;
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            if !delegate.editable {
                return;
            }
            let temp_id = next_staged_insert_id(&mut delegate.next_insert_seq);
            let mut values = BTreeMap::new();
            let mut found_editable = false;
            for (ix, col) in delegate.col_meta.iter().enumerate() {
                if col.editable && !found_editable {
                    first_editable_col = ix;
                    found_editable = true;
                }
                if !col.editable {
                    continue;
                }
                if col.has_default || col.is_identity {
                    values.insert(col.name.clone(), PgCellValue::Default);
                } else if col.nullable {
                    values.insert(col.name.clone(), PgCellValue::Null);
                } else {
                    values.insert(
                        col.name.clone(),
                        PgCellValue::Value {
                            value: String::new(),
                        },
                    );
                }
            }
            delegate
                .staged_inserts
                .insert(0, StagedInsertRow { temp_id, values });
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
                delegate.staged_inserts.retain(|r| r.temp_id != row_id);
            } else if delegate.staged_deletes.contains(row_id) {
                delegate.staged_deletes.remove(row_id);
                if !delegate.staged_updates.contains_key(row_id) {
                    delegate.staged_row_snapshots.remove(row_id);
                }
            } else {
                if let Some(orig_row) = delegate.rows.iter().find(|r| r.row_id == row_id).cloned() {
                    delegate
                        .staged_row_snapshots
                        .entry(row_id.to_string())
                        .or_insert(orig_row);
                }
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
            delegate.staged_row_snapshots.clear();
            cx.notify();
        });
        self.error_message = None;
        self.status_notice = Some("보류 중인 변경 사항을 모두 취소했습니다.".into());
        cx.notify();
    }

    fn apply_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_inline_edit(window, cx);
        if self.error_message.is_some() {
            return;
        }
        let validated = {
            let table = self.table_state.read(cx);
            let delegate = table.delegate();
            if delegate.dirty_change_count() == 0 {
                return;
            }
            let raw = build_pg_table_changes_input(
                &self.schema,
                &self.table_name,
                delegate.identity_mode,
                &delegate.col_meta,
                &delegate.rows,
                &delegate.staged_row_snapshots,
                &delegate.staged_updates,
                &delegate.staged_deletes,
                &delegate.staged_inserts,
            );
            validate_and_normalize_table_changes(&delegate.col_meta, &raw)
        };

        let changes = match validated {
            Ok(norm) => norm,
            Err(errs) => {
                let msg = errs
                    .iter()
                    .take(3)
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join(" / ");
                self.error_message = Some(format!("적용 전 유효성 검증 실패: {msg}"));
                cx.notify();
                return;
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
                            d.staged_row_snapshots.clear();
                            cx.notify();
                        });
                        view.error_message = None;
                        view.status_notice = Some(format!(
                            "트랜잭션 적용 완료: 수정 {} · 추가 {} · 삭제 {} ({} ms)",
                            res.updated, res.inserted, res.deleted, res.elapsed_ms
                        ));
                        view.reload_data(window, cx);
                    }
                    Err(err) => {
                        view.error_message = Some(format!("변경 사항 적용 실패: {}", err.message));
                        cx.emit(PgDataGridEvent::BackendError {
                            connection_id: view.connection_id.clone(),
                            error: err,
                        });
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
        let (editable, read_only_reason, selected_cell, is_editing, filter_col_names) = {
            let table = self.table_state.read(cx);
            let d = table.delegate();
            (
                d.editable,
                d.read_only_reason.clone(),
                d.selected_cell,
                d.editing_cell.is_some(),
                d.col_meta.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
            )
        };
        let allow_all = self.backend.is_mock();
        let current_filter_col = filter_col_names
            .get(self.filter_col_idx)
            .cloned()
            .unwrap_or_else(|| "열".into());
        let (current_op, current_op_label) = FILTER_OPERATORS
            .get(self.filter_op_idx)
            .copied()
            .unwrap_or((PgFilterOperator::Contains, "포함"));

        let page_range_label = if self.shown_rows == 0 {
            "0행".to_string()
        } else {
            let start = self.offset + 1;
            let end = self.offset + self.shown_rows;
            match self.total_rows {
                Some(total) => format!(
                    "{}–{} / {}행",
                    format_count(start),
                    format_count(end),
                    format_count(total)
                ),
                None => format!(
                    "{}–{}행{}",
                    format_count(start),
                    format_count(end),
                    if self.has_more {
                        "+"
                    } else if self.truncated {
                        " (5,000행 미리보기 한도)"
                    } else {
                        ""
                    }
                ),
            }
        };

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && is_editing {
                    // Pre-GPUI F-02 guard: let Escape cancel active Korean IME preedit
                    // composition instead of discarding the inline cell editor.
                    let ime_composing = this
                        .inline_input
                        .update(cx, |input, cx| input.marked_text_range(window, cx).is_some());
                    if !ime_composing {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cancel_inline_edit(cx);
                    }
                } else if event.keystroke.key == "enter"
                    && !event.keystroke.modifiers.modified()
                    && !is_editing
                    && this.view_mode == GridViewMode::Data
                    && let Some((row_ix, col_ix)) = selected_cell
                {
                    let filter_focused = this
                        .filter_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                        || this
                            .struct_filter_value_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                    if !filter_focused {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.begin_edit_cell(row_ix, col_ix, window, cx);
                    }
                }
            }))
            // Row 1: Relation header + Data/DDL toggle + Export + Add Row + Refresh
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
                                        if self.kind == "view" {
                                            "뷰"
                                        } else {
                                            "테이블"
                                        }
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
                                            .when(self.view_mode == GridViewMode::Data, |b| {
                                                b.primary()
                                            })
                                            .when(self.view_mode != GridViewMode::Data, |b| {
                                                b.ghost()
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.view_mode = GridViewMode::Data;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("mode-ddl")
                                            .label("DDL")
                                            .xsmall()
                                            .when(self.view_mode == GridViewMode::Ddl, |b| {
                                                b.primary()
                                            })
                                            .when(self.view_mode != GridViewMode::Ddl, |b| {
                                                b.ghost()
                                            })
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
                            .gap_1p5()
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
                                    } else {
                                        format!("{page_range_label} · {} ms", self.elapsed_ms)
                                    }),
                            )
                            .when(self.view_mode == GridViewMode::Data, |row| {
                                row.child(
                                    Button::new("export-pg-csv")
                                        .label("CSV")
                                        .xsmall()
                                        .ghost()
                                        .disabled(self.last_loaded_data.is_none() || self.exporting)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.export_current_table(
                                                ExportFormat::Csv,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("export-pg-json")
                                        .label("JSON")
                                        .xsmall()
                                        .ghost()
                                        .disabled(self.last_loaded_data.is_none() || self.exporting)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.export_current_table(
                                                ExportFormat::Json,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("export-pg-sql")
                                        .label("SQL")
                                        .xsmall()
                                        .ghost()
                                        .disabled(self.last_loaded_data.is_none() || self.exporting)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.export_current_table(
                                                ExportFormat::SqlInsert,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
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
            // Read-only reason banner (when applicable)
            .when_some(
                if !editable && self.view_mode == GridViewMode::Data {
                    read_only_reason
                } else {
                    None
                },
                |this, reason| {
                    this.child(
                        div()
                            .px_3()
                            .py_1()
                            .bg(palette.control)
                            .border_b_1()
                            .border_color(palette.line_subtle)
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!("읽기 전용: {reason}")),
                    )
                },
            )
            // Pending changes bar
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
            // Row 2: Quick filter + structured filter + pagination controls
            .when(self.view_mode == GridViewMode::Data, |this| {
                let col_count = filter_col_names.len();
                this.child(
                    v_flex()
                        .w_full()
                        .bg(palette.canvas)
                        .border_b_1()
                        .border_color(palette.line)
                        .child(
                            h_flex()
                                .w_full()
                                .px_3()
                                .py_1p5()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(230.))
                                        .child(Input::new(&self.filter_input).small().cleanable(true)),
                                )
                                .child(
                                    Button::new("run-filter")
                                        .icon(IconName::Search)
                                        .label("검색")
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.offset = 0;
                                            this.reload_data(window, cx);
                                        })),
                                )
                                // Structured filter builder
                                .when(col_count > 0, |row| {
                                    row.child(
                                        div()
                                            .h(px(16.))
                                            .w(px(1.))
                                            .bg(palette.line),
                                    )
                                    .child(
                                        Button::new("sf-col-cycle")
                                            .label(current_filter_col)
                                            .xsmall()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if col_count > 0 {
                                                    this.filter_col_idx =
                                                        (this.filter_col_idx + 1) % col_count;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("sf-op-cycle")
                                            .label(current_op_label)
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.filter_op_idx = (this.filter_op_idx + 1)
                                                    % FILTER_OPERATORS.len();
                                                cx.notify();
                                            })),
                                    )
                                    .when(operator_needs_value(current_op), |r| {
                                        r.child(
                                            div().w(px(120.)).child(
                                                Input::new(&self.struct_filter_value_input).small(),
                                            ),
                                        )
                                    })
                                    .child(
                                        Button::new("sf-add-btn")
                                            .label("+ 필터")
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add_structured_filter(window, cx);
                                            })),
                                    )
                                })
                                .child(div().flex_1())
                                // Pagination controls (Prev / Page Size / Next)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new("pg-prev-page")
                                                .label("← 이전")
                                                .xsmall()
                                                .disabled(
                                                    self.loading
                                                        || self.offset == 0
                                                        || self.page_size.as_limit().is_none(),
                                                )
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.go_prev_page(window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("limit-toggle")
                                                .label(self.page_size.label())
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.page_size = this.page_size.next(allow_all);
                                                    this.offset = 0;
                                                    this.reload_data(window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("pg-next-page")
                                                .label("다음 →")
                                                .xsmall()
                                                .disabled(
                                                    self.loading
                                                        || !self.has_more
                                                        || self.page_size.as_limit().is_none(),
                                                )
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.go_next_page(window, cx);
                                                })),
                                        ),
                                ),
                        )
                        // Active sort + structured filter chips + status notice row
                        .when(
                            !self.active_sort.is_empty()
                                || !self.active_filters.is_empty()
                                || self.status_notice.is_some(),
                            |bar| {
                                bar.child(
                                    h_flex()
                                        .px_3()
                                        .pb_1p5()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .items_center()
                                        .children(self.active_sort.iter().enumerate().map(
                                            |(ix, s)| {
                                                let col_clear = s.column.clone();
                                                let arrow = match s.direction {
                                                    PgSortDirection::Asc => "↑",
                                                    PgSortDirection::Desc => "↓",
                                                };
                                                h_flex()
                                                    .px_2()
                                                    .py(px(2.))
                                                    .gap_1()
                                                    .rounded(px(4.))
                                                    .bg(palette.accent_blue_bg)
                                                    .text_color(palette.accent_blue)
                                                    .text_size(px(11.))
                                                    .child(format!("정렬: {} {arrow}", s.column))
                                                    .child(
                                                        div()
                                                            .id(("clear-sort", ix))
                                                            .cursor_pointer()
                                                            .px(px(2.))
                                                            .child("×")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        this.clear_sort_column(
                                                                            &col_clear, window, cx,
                                                                        );
                                                                    },
                                                                ),
                                                            ),
                                                    )
                                            },
                                        ))
                                        .children(self.active_filters.iter().enumerate().map(
                                            |(ix, flt)| {
                                                let label = match &flt.value {
                                                    Some(v) => format!(
                                                        "{} {} '{}'",
                                                        flt.column,
                                                        operator_label(flt.operator),
                                                        v
                                                    ),
                                                    None => format!(
                                                        "{} {}",
                                                        flt.column,
                                                        operator_label(flt.operator)
                                                    ),
                                                };
                                                h_flex()
                                                    .px_2()
                                                    .py(px(2.))
                                                    .gap_1()
                                                    .rounded(px(4.))
                                                    .bg(palette.control)
                                                    .border_1()
                                                    .border_color(palette.line)
                                                    .text_color(palette.text_secondary)
                                                    .text_size(px(11.))
                                                    .child(label)
                                                    .child(
                                                        div()
                                                            .id(("rm-flt", ix))
                                                            .cursor_pointer()
                                                            .px(px(2.))
                                                            .child("×")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        this.remove_structured_filter(
                                                                            ix, window, cx,
                                                                        );
                                                                    },
                                                                ),
                                                            ),
                                                    )
                                            },
                                        ))
                                        .when_some(self.status_notice.clone(), |row, msg| {
                                            row.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(palette.success_fg)
                                                    .child(msg),
                                            )
                                        }),
                                )
                            },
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
            // Main body: Virtualized Table or SQL DDL Editor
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
