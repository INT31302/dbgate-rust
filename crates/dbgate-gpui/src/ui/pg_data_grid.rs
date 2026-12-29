mod actions;
mod where_filter;
use crate::backend::{
    CommandError, DbGateBackend, EngineKind, ExportFormat, PgCellValue, PgColumnMeta, PgDataRow,
    PgDeleteRowInput, PgFilterOperator, PgIdentityMode, PgInsertRowInput, PgRowIdentity,
    PgSortDirection, PgTableChangesInput, PgTableData, PgTableDataResponse, PgTableFilterInput,
    PgTableQueryOptions, PgTableSortInput, PgUpdateRowInput, TruncationReason,
    default_accent_for_engine,
};
use crate::export_flow::{
    ExportPayload, SqlExportCell, prepare_pg_table_cells_export, save_export_with_dialog,
};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use actions::RelationTarget;
use dbgate_core::{
    format_cell_display, normalize_custom_where_clause, validate_and_normalize_pg_cell,
    validate_and_normalize_table_changes,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState, Position};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_component::{ActiveTheme, Disableable, Icon, IconName, Sizable, Size, h_flex, v_flex};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
pub(crate) use where_filter::format_filters_to_where;
use where_filter::{
    CellFilterOp, SuggestionKind, WhereCombinator, WhereSuggestion, append_where_predicate,
    apply_snippet_replacement, build_open_in_sql_query, compute_where_suggestions,
    format_cell_filter_predicate, format_sql_ident,
    is_range_comparable_column, operator_menu_snippets,
};

#[derive(Clone, Debug)]
pub enum PgDataGridEvent {
    Related {
        connection_id: String,
        schema: String,
        table: String,
        filters: Vec<PgTableFilterInput>,
        where_clause: Option<String>,
    },
    BackendError {
        connection_id: String,
        error: CommandError,
    },
    OpenInSqlTab {
        connection_id: String,
        sql: String,
    },
    FilterChanged {
        where_clause: Option<String>,
    },
}

#[derive(Clone, Debug)]
struct PendingGridQuery {
    where_clause: String,
    quick_filter: String,
    sort: Vec<PgTableSortInput>,
    offset: usize,
    page_size: PageSizeOption,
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
            Self::Page100 => tr!("100행", "100 rows"),
            Self::Page500 => tr!("500행", "500 rows"),
            Self::Page1000 => tr!("1,000행", "1,000 rows"),
            Self::Page5000 => tr!("5,000행", "5,000 rows"),
            Self::All50k => tr!("전체 (50,000)", "All (50,000)"),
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

const MAX_WHERE_HISTORY: usize = 10;

fn truncate_menu_preview(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        .collect();
    if single_line.chars().count() <= max_chars {
        single_line
    } else {
        let cut: String = single_line.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

#[derive(Clone, Debug)]
struct ActiveEditCell {
    expanded: bool,
    json: bool,
    uuid: bool,
    row_ix: usize,
    row_key: String,
    data_col_ix: usize,
    col_name: String,
    nullable: bool,
    can_default: bool,
    initial_cell_value: PgCellValue,
    initial_text: String,
}

pub fn stable_row_edit_key(row: &PgDataRow) -> String {
    match &row.identity {
        PgRowIdentity::PrimaryKey { values } => {
            let mut out = String::from("pk:");
            for val in values {
                out.push_str(&val.len().to_string());
                out.push(':');
                out.push_str(val);
                out.push(';');
            }
            out
        }
        PgRowIdentity::Ctid { ctid } => format!("ctid:{ctid}"),
        PgRowIdentity::None => format!("row:{}", row.row_id),
    }
}

pub fn format_page_range_label(
    shown_rows: usize,
    offset: usize,
    total_rows: Option<usize>,
    has_more: bool,
    truncated: bool,
    truncation_reason: Option<TruncationReason>,
) -> String {
    if shown_rows == 0 {
        return match (truncated, truncation_reason) {
            (true, Some(TruncationReason::Bytes)) => tr!(
                "0행 표시 (4 MiB 미리보기 용량 한도 초과)",
                "0 rows shown (4 MiB preview limit exceeded)"
            )
            .to_string(),
            (true, Some(TruncationReason::Rows)) => {
                tr!("0행 (5,000행 미리보기 한도)", "0 rows (5,000 row limit)").to_string()
            }
            _ => tr!("0행", "0 rows").to_string(),
        };
    }

    let start = offset + 1;
    let end = offset + shown_rows;
    if truncated && truncation_reason == Some(TruncationReason::Bytes) {
        return match total_rows {
            Some(total) => tr_fmt!(
                "{}–{} / {}행 (4 MiB 미리보기 용량 한도)",
                "{}–{} / {} rows (4 MiB limit)",
                format_count(start),
                format_count(end),
                format_count(total)
            ),
            None => tr_fmt!(
                "{}–{}행 (4 MiB 미리보기 용량 한도)",
                "{}–{} rows (4 MiB limit)",
                format_count(start),
                format_count(end),
            ),
        };
    }

    match total_rows {
        Some(total) => tr_fmt!(
            "{}–{} / {}행",
            "{}–{} / {} rows",
            format_count(start),
            format_count(end),
            format_count(total)
        ),
        None => tr_fmt!(
            "{}–{}행{}",
            "{}–{} rows{}",
            format_count(start),
            format_count(end),
            if has_more {
                "+"
            } else if truncated {
                tr!(" (5,000행 미리보기 한도)", " (5,000 row limit)")
            } else {
                ""
            }
        ),
    }
}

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

pub fn preserve_column_order(
    prev_meta: &[PgColumnMeta],
    prev_order: &[usize],
    next_meta: &[PgColumnMeta],
) -> Vec<usize> {
    if prev_meta.is_empty() || prev_order.len() != prev_meta.len() {
        return (0..next_meta.len()).collect();
    }
    let next_index_by_name: HashMap<&str, usize> = next_meta
        .iter()
        .enumerate()
        .map(|(ix, col)| (col.name.as_str(), ix))
        .collect();
    let mut order = Vec::with_capacity(next_meta.len());
    let mut seen = HashSet::with_capacity(next_meta.len());
    for &prev_data_ix in prev_order {
        if let Some(prev_col) = prev_meta.get(prev_data_ix)
            && let Some(&next_ix) = next_index_by_name.get(prev_col.name.as_str())
            && seen.insert(next_ix)
        {
            order.push(next_ix);
        }
    }
    for next_ix in 0..next_meta.len() {
        if seen.insert(next_ix) {
            order.push(next_ix);
        }
    }
    order
}

pub struct PgGridDelegate {
    owner: WeakEntity<PgDataGridView>,
    columns: Vec<Column>,
    col_meta: Vec<PgColumnMeta>,
    column_order: Vec<usize>,
    /// Canonical `data_col_ix` sets participating in Outgoing / Incoming foreign key relations.
    outgoing_fk_cols: HashSet<usize>,
    incoming_fk_cols: HashSet<usize>,
    data: Option<Arc<PgTableData>>,
    editable: bool,
    locked: bool,
    identity_mode: PgIdentityMode,
    read_only_reason: Option<String>,
    selected_cell: Option<(usize, usize)>,
    editing_cell: Option<ActiveEditCell>,
    inline_input: Entity<InputState>,
    staged_updates: BTreeMap<String, BTreeMap<String, PgCellValue>>,
    staged_deletes: HashSet<String>,
    staged_inserts: Vec<StagedInsertRow>,
    staged_insert_initial_values: HashMap<String, BTreeMap<String, PgCellValue>>,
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

#[allow(clippy::too_many_arguments)]
pub fn build_pg_table_changes_input(
    schema: &str,
    name: &str,
    identity_mode: PgIdentityMode,
    primary_key_columns: &[String],
    col_meta: &[PgColumnMeta],
    rows: &[PgDataRow],
    row_snapshots: &HashMap<String, PgDataRow>,
    staged_updates: &BTreeMap<String, BTreeMap<String, PgCellValue>>,
    staged_deletes: &HashSet<String>,
    staged_inserts: &[StagedInsertRow],
) -> PgTableChangesInput {
    let find_orig = |row_key: &str| -> Option<&PgDataRow> {
        row_snapshots
            .get(row_key)
            .or_else(|| rows.iter().find(|r| stable_row_edit_key(r) == row_key))
    };

    let effective_updates = build_effective_updates(staged_updates, staged_deletes);
    let mut updates = Vec::with_capacity(effective_updates.len());
    for (row_key, col_edits) in effective_updates {
        if let Some(orig_row) = find_orig(&row_key) {
            updates.push(PgUpdateRowInput {
                identity: orig_row.identity.clone(),
                expected_cells: build_expected_cells(col_meta, orig_row),
                changes: col_edits.into_iter().collect(),
            });
        }
    }

    let mut deletes = Vec::with_capacity(staged_deletes.len());
    for row_key in staged_deletes {
        if let Some(orig_row) = find_orig(row_key) {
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
        primary_key_columns: primary_key_columns.to_vec(),
        inserts,
        updates,
        deletes,
    }
}

enum GridCell<'a> {
    Text(&'a str),
    Null,
    Default,
}

impl PgGridDelegate {
    fn new(owner: WeakEntity<PgDataGridView>, inline_input: Entity<InputState>) -> Self {
        Self {
            owner,
            columns: Vec::new(),
            col_meta: Vec::new(),
            column_order: Vec::new(),
            outgoing_fk_cols: HashSet::new(),
            incoming_fk_cols: HashSet::new(),
            data: None,
            editable: true,
            locked: false,
            identity_mode: PgIdentityMode::PrimaryKey,
            read_only_reason: None,
            selected_cell: None,
            editing_cell: None,
            inline_input,
            staged_updates: BTreeMap::new(),
            staged_deletes: HashSet::new(),
            staged_inserts: Vec::new(),
            staged_insert_initial_values: HashMap::new(),
            staged_row_snapshots: HashMap::new(),
            next_insert_seq: 1,
        }
    }

    fn data_col_ix_for_visual(&self, visual_data_col_ix: usize) -> Option<usize> {
        self.column_order
            .get(visual_data_col_ix)
            .copied()
            .filter(|&ix| ix < self.col_meta.len())
    }

    fn visual_col_ix_for_data(&self, data_col_ix: usize) -> Option<usize> {
        self.column_order.iter().position(|&ix| ix == data_col_ix)
    }

    fn has_custom_column_order(&self) -> bool {
        self.column_order
            .iter()
            .enumerate()
            .any(|(visual_ix, &data_ix)| visual_ix != data_ix)
    }

    fn set_table_data(&mut self, data: &Arc<PgTableData>, active_sort: &[PgTableSortInput]) {
        self.editable = data.editable;
        self.identity_mode = data.identity_mode;
        self.read_only_reason = data.read_only_reason.clone();
        let next_order = preserve_column_order(&self.col_meta, &self.column_order, &data.columns);
        self.col_meta = data.columns.clone();
        self.column_order = next_order;
        self.outgoing_fk_cols.clear();
        self.incoming_fk_cols.clear();
        for fk in &data.foreign_keys {
            for local in &fk.local_columns {
                if let Some(ix) = self.col_meta.iter().position(|c| &c.name == local) {
                    match fk.direction {
                        crate::backend::PgForeignKeyDirection::Outgoing => {
                            self.outgoing_fk_cols.insert(ix);
                        }
                        crate::backend::PgForeignKeyDirection::Incoming => {
                            self.incoming_fk_cols.insert(ix);
                        }
                    }
                }
            }
        }
        self.data = Some(Arc::clone(data));
        self.columns = build_table_columns(&data.columns, &self.column_order, active_sort);
        if !self.rows().is_empty() && self.selected_cell.is_none() {
            let first_data_col = self.data_col_ix_for_visual(0).unwrap_or(0);
            self.selected_cell = Some((0, first_data_col));
        } else if self.rows().is_empty() && self.staged_inserts.is_empty() {
            self.selected_cell = None;
        }
    }

    fn rows(&self) -> &[PgDataRow] {
        self.data.as_ref().map_or(&[], |data| data.rows.as_slice())
    }

    fn total_row_count(&self) -> usize {
        self.staged_inserts.len() + self.rows().len()
    }

    fn row_key_at(&self, visual_row_ix: usize) -> Option<(String, bool)> {
        if visual_row_ix < self.staged_inserts.len() {
            Some((self.staged_inserts[visual_row_ix].temp_id.clone(), true))
        } else {
            self.rows()
                .get(visual_row_ix - self.staged_inserts.len())
                .map(|r| (stable_row_edit_key(r), false))
        }
    }

    fn cell(&self, row_ix: usize, ix: usize) -> (GridCell<'_>, bool) {
        let name = &self.col_meta[ix].name;
        let staged = if let Some(insert) = self.staged_inserts.get(row_ix) {
            insert.values.get(name)
        } else {
            let Some(row) = self.rows().get(row_ix - self.staged_inserts.len()) else {
                return (GridCell::Null, false);
            };
            let edit = if self.staged_updates.is_empty() {
                None
            } else {
                self.staged_updates
                    .get(&stable_row_edit_key(row))
                    .and_then(|cols| cols.get(name))
            };
            if edit.is_none() {
                let value = row.cells.get(ix).and_then(Option::as_deref);
                return (value.map_or(GridCell::Null, GridCell::Text), false);
            }
            edit
        };
        match staged {
            Some(PgCellValue::Value { value }) => (GridCell::Text(value), true),
            Some(PgCellValue::Default) => (GridCell::Default, true),
            _ => (GridCell::Null, true),
        }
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
    if dbgate_core::detect_pg_editor_kind(&col.type_name).is_temporal() {
        return px(if col.type_name == "date" { 128. } else { 284. });
    }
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
            "uuid" => px(284.),
            "timestamptz" | "timestamp" | "timestamp with time zone" => px(196.),
            _ => px(148.),
        },
    }
}

fn build_table_columns(
    col_meta: &[PgColumnMeta],
    column_order: &[usize],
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

    for &data_col_ix in column_order {
        let Some(meta) = col_meta.get(data_col_ix) else {
            continue;
        };
        let sort_state = match active_sort.iter().find(|s| s.column == meta.name) {
            Some(s) if s.direction == PgSortDirection::Asc => ColumnSort::Ascending,
            Some(_) => ColumnSort::Descending,
            None => ColumnSort::Default,
        };
        let mut col = Column::new(meta.name.clone(), meta.name.clone())
            .width(
                default_col_width(meta).max(px((meta.name.chars().count() as f32 * 8.
                    + if meta.is_foreign_key || meta.is_primary_key {
                        74.
                    } else {
                        44.
                    })
                .min(380.))),
            )
            .sort(sort_state)
            .min_width(px(64.))
            .max_width(px(1200.))
            .resizable(true)
            .movable(true)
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

    fn fit_column(
        &mut self,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        use super::column_fit::{fit, measure};
        let ix = self.data_col_ix_for_visual(col_ix.checked_sub(1)?)?;
        let meta = self.col_meta.get(ix)?;
        let size = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
        let mut name = measure(
            window,
            &meta.name,
            size.clamp(12., 16.),
            FontWeight::SEMIBOLD,
            None,
        );
        for (show, label) in [
            (meta.is_primary_key, "PK"),
            (meta.is_foreign_key, "FK"),
            (!meta.editable, "RO"),
        ] {
            if show {
                name += measure(window, label, 10., FontWeight::BOLD, None) + px(12.);
            }
        }
        let ty = measure(
            window,
            &meta.type_name,
            (size - 1.5).clamp(11., 14.),
            FontWeight::NORMAL,
            None,
        );
        let header = name.max(ty) + window.rem_size() * 0.75 + px(4.);
        let values = (0..self.total_row_count()).map(|row| match self.cell(row, ix).0 {
            GridCell::Text(value) => value,
            GridCell::Null => "NULL",
            GridCell::Default => "DEFAULT",
        });
        Some(fit(
            window,
            cx,
            header,
            values,
            size,
            160,
            meta.name == "status",
        ))
    }

    fn move_column(
        &mut self,
        col_ix: usize,
        to_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) {
        if col_ix == 0
            || to_ix == 0
            || col_ix == to_ix
            || col_ix >= self.columns.len()
            || to_ix >= self.columns.len()
        {
            return;
        }
        let col = self.columns.remove(col_ix);
        self.columns.insert(to_ix, col);
        let from_data = col_ix - 1;
        let to_data = to_ix - 1;
        if from_data < self.column_order.len() && to_data < self.column_order.len() {
            let orig_ix = self.column_order.remove(from_data);
            self.column_order.insert(to_data, orig_ix);
        }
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
        let Some(data_col_ix) = self.data_col_ix_for_visual(col_ix - 1) else {
            return;
        };
        let Some(meta) = self.col_meta.get(data_col_ix) else {
            return;
        };
        let col_name = meta.name.clone();
        let next_dir = match sort {
            ColumnSort::Ascending => Some(PgSortDirection::Asc),
            ColumnSort::Descending => Some(PgSortDirection::Desc),
            ColumnSort::Default => None,
        };
        let owner = self.owner.clone();
        window.defer(cx, move |window, cx| {
            if let Some(owner) = owner.upgrade() {
                owner.update(cx, |view, cx| {
                    view.apply_column_sort(col_name, next_dir, window, cx);
                });
            }
        });
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let data_px = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
        let header_name_px = data_px.clamp(12., 16.);
        let header_type_px = (data_px - 1.5).clamp(11., 14.);

        if col_ix == 0 {
            return h_flex()
                .size_full()
                .justify_center()
                .items_center()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("#")
                .into_any_element();
        }

        let Some(data_col_ix) = self.data_col_ix_for_visual(col_ix - 1) else {
            return div().into_any_element();
        };
        let Some(meta) = self.col_meta.get(data_col_ix) else {
            return div().into_any_element();
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .size_full()
            .px_2()
            .justify_center()
            .gap(px(2.))
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(header_name_px))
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
                                .text_size(px(10.))
                                .font_weight(FontWeight::BOLD)
                                .flex_shrink_0()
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
                                .text_size(px(10.))
                                .font_weight(FontWeight::BOLD)
                                .flex_shrink_0()
                                .child("FK"),
                        )
                    })
                    .when(!meta.editable, |this| {
                        this.child(
                            div()
                                .text_size(px(10.))
                                .text_color(palette.text_muted)
                                .flex_shrink_0()
                                .child("RO"),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(header_type_px))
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
        let data_px = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
        let Some((row_key, is_insert)) = self.row_key_at(row_ix) else {
            return div().into_any_element();
        };
        let is_deleted = !is_insert && self.staged_deletes.contains(&row_key);

        if col_ix == 0 {
            let owner = self.owner.clone();
            let row_key_btn = row_key.clone();
            let locked = self.locked;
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
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(format!("{}", row_ix + 1))
                        .into_any_element()
                } else {
                    div()
                        .id(("row-del", row_ix))
                        .w(px(22.))
                        .h(px(22.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!locked, |d| d.cursor_pointer())
                        .when(locked, |d| d.opacity(0.5))
                        .text_size(px(12.))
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
                        .hover(|s| {
                            if locked {
                                s
                            } else {
                                s.bg(palette.control_hover).text_color(palette.text)
                            }
                        })
                        .child(if is_insert {
                            "+"
                        } else if is_deleted {
                            "↺"
                        } else {
                            "×"
                        })
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            if locked {
                                return;
                            }
                            if let Some(owner) = owner.upgrade() {
                                owner.update(cx, |view, cx| {
                                    view.toggle_row_delete(&row_key_btn, is_insert, window, cx);
                                });
                            }
                        })
                        .into_any_element()
                })
                .into_any_element();
        }

        let Some(data_col_ix) = self.data_col_ix_for_visual(col_ix - 1) else {
            return div().into_any_element();
        };
        let Some(meta) = self.col_meta.get(data_col_ix) else {
            return div().into_any_element();
        };
        let is_selected = self.selected_cell == Some((row_ix, data_col_ix));
        let is_editing = self
            .editing_cell
            .as_ref()
            .is_some_and(|ed| ed.row_ix == row_ix && ed.data_col_ix == data_col_ix);
        let (cell_val, is_dirty) = self.cell(row_ix, data_col_ix);

        if is_editing && !self.editing_cell.as_ref().is_some_and(|e| e.expanded) {
            let owner_uuid = self.owner.clone();
            let owner_null = self.owner.clone();
            let owner_def = self.owner.clone();
            let is_uuid =
                dbgate_core::classify_pg_type(&meta.type_name) == dbgate_core::PgTypeClass::Uuid;
            let nullable = meta.nullable;
            let can_default = meta.has_default || meta.is_identity;
            let cell_elem_id = row_ix * 2048 + data_col_ix;
            return h_flex()
                .id(("cell-edit", cell_elem_id))
                .size_full()
                .px_1()
                .gap_1()
                .items_center()
                .bg(palette.field)
                .border_1()
                .border_color(palette.selected_cell_border)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.inline_input).small().appearance(false)),
                )
                .when(is_uuid, |this| {
                    this.child(
                        div()
                            .id(("gen-uuidv7", cell_elem_id))
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(palette.accent_blue_bg)
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.accent_blue)
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.control_hover).text_color(palette.text))
                            .child("v7")
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                window.prevent_default();
                                if let Some(owner) = owner_uuid.upgrade() {
                                    owner.update(cx, |view, cx| {
                                        view.fill_inline_edit_uuid_v7(window, cx);
                                    });
                                }
                            }),
                    )
                })
                .when(nullable, |this| {
                    this.child(
                        div()
                            .id(("set-null", cell_elem_id))
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(palette.control)
                            .text_size(px(10.))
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
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(palette.control)
                            .text_size(px(10.))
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
        let can_edit_cell = self.editable && !self.locked && meta.editable && !is_deleted;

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
            GridCell::Null => div()
                .italic()
                .text_size(px((data_px - 1.).max(11.)))
                .text_color(palette.null_fg)
                .child("NULL")
                .into_any_element(),
            GridCell::Default => div()
                .italic()
                .text_size(px((data_px - 1.).max(11.)))
                .text_color(palette.accent_blue)
                .child("DEFAULT")
                .into_any_element(),
            GridCell::Text(value)
                if dbgate_core::detect_pg_editor_kind(&meta.type_name)
                    == dbgate_core::PgEditorKind::Boolean =>
            {
                let yes = matches!(value, "t" | "true");
                div()
                    .rounded_full()
                    .px_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(if yes {
                        palette.success_bg
                    } else {
                        palette.control
                    })
                    .text_color(if yes {
                        palette.success_fg
                    } else {
                        palette.text_secondary
                    })
                    .child(if yes { "true" } else { "false" })
                    .into_any_element()
            }
            GridCell::Text(value) if is_status => {
                let (fg, bg) = match value {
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
                    .text_size(px((data_px - 1.).max(11.)))
                    .font_weight(FontWeight::MEDIUM)
                    .child(format_cell_display(Some(value), 160).text)
                    .into_any_element()
            }
            GridCell::Text(value) => {
                let disp = format_cell_display(Some(value), 160);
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
                            .text_size(px(data_px))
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
                                .text_size(px(10.))
                                .text_color(palette.text_muted)
                                .flex_shrink_0()
                                .child(disp.size_label),
                        )
                    })
                    .into_any_element()
            }
        };

        let owner_menu = self.owner.clone();
        let owner_cmd_jump = self.owner.clone();
        let owner_btn_jump = self.owner.clone();
        let locked_menu = self.locked;
        let meta_menu = meta.clone();
        let is_uuid_cell =
            dbgate_core::classify_pg_type(&meta.type_name) == dbgate_core::PgTypeClass::Uuid;
        let (cell_val_menu, is_default_menu) = match cell_val {
            GridCell::Text(v) => (Some(v.to_owned()), false),
            GridCell::Null => (None, false),
            GridCell::Default => (None, true),
        };
        let has_outgoing_fk = self.outgoing_fk_cols.contains(&data_col_ix);
        let has_incoming_fk = self.incoming_fk_cols.contains(&data_col_ix);
        let can_jump_cell = !self.locked
            && cell_val_menu.is_some()
            && (has_outgoing_fk || has_incoming_fk);
        let jump_symbol = match (has_outgoing_fk, has_incoming_fk) {
            (true, true) => "⇄",
            (true, false) => "→",
            (false, true) => "←",
            (false, false) => "",
        };
        let menu_relations = actions::resolve_relation_targets(self, row_ix, data_col_ix);
        let cell_elem_id = row_ix * 2048 + data_col_ix;

        h_flex()
            .id(("cell", cell_elem_id))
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
            .when(can_jump_cell, |this| {
                this.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                    if ev.modifiers.platform && !ev.modifiers.alt && !ev.modifiers.control {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(owner) = owner_cmd_jump.upgrade() {
                            owner.update(cx, |view, cx| {
                                view.open_relations_for_cell(row_ix, data_col_ix, window, cx);
                            });
                        }
                    }
                })
            })
            .child(div().flex_1().min_w_0().overflow_hidden().child(content))
            .when(can_jump_cell, |this| {
                this.child(
                    div()
                        .id(("rel-jump", cell_elem_id))
                        .px(px(4.))
                        .py(px(1.))
                        .rounded(px(3.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .bg(if is_selected {
                            if has_outgoing_fk {
                                palette.pg_badge_bg
                            } else {
                                palette.success_bg
                            }
                        } else {
                            Hsla::transparent_black()
                        })
                        .text_color(if is_selected {
                            if has_outgoing_fk {
                                palette.fk_fg
                            } else {
                                palette.success_fg
                            }
                        } else {
                            palette.text_muted.opacity(0.75)
                        })
                        .hover(|s| {
                            s.bg(if has_outgoing_fk {
                                palette.pg_badge_bg
                            } else {
                                palette.success_bg
                            })
                            .text_color(if has_outgoing_fk {
                                palette.fk_fg
                            } else {
                                palette.success_fg
                            })
                        })
                        .child(jump_symbol)
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            if let Some(owner) = owner_btn_jump.upgrade() {
                                owner.update(cx, |view, cx| {
                                    view.open_relations_for_cell(row_ix, data_col_ix, window, cx);
                                });
                            }
                        }),
                )
            })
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
            .context_menu(move |mut menu, _, cx| {
                let has_existing_where = owner_menu
                    .upgrade()
                    .is_some_and(|v| !v.read(cx).where_text(cx).trim().is_empty());
                let col_ident = format_sql_ident(&meta_menu.name);

                let add_filter_item =
                    |menu: gpui_component::menu::PopupMenu,
                     label: String,
                     op: CellFilterOp,
                     combinator: WhereCombinator| {
                        let owner = owner_menu.clone();
                        menu.item(
                            PopupMenuItem::new(label)
                                .disabled(locked_menu)
                                .on_click(move |_, window, cx| {
                                    if let Some(owner) = owner.upgrade() {
                                        owner.update(cx, |view, cx| {
                                            view.filter_by_cell(
                                                row_ix,
                                                data_col_ix,
                                                op,
                                                combinator,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                        )
                    };

                if !is_default_menu {
                    match &cell_val_menu {
                        None => {
                            menu = add_filter_item(
                                menu,
                                tr_fmt!(
                                    "NULL만 보기 ({col_ident} IS NULL)",
                                    "Filter NULL ({col_ident} IS NULL)"
                                ),
                                CellFilterOp::IsNull,
                                WhereCombinator::Replace,
                            );
                            menu = add_filter_item(
                                menu,
                                tr_fmt!(
                                    "NULL 제외 ({col_ident} IS NOT NULL)",
                                    "Exclude NULL ({col_ident} IS NOT NULL)"
                                ),
                                CellFilterOp::IsNotNull,
                                WhereCombinator::Replace,
                            );
                            if has_existing_where {
                                menu = menu.separator();
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "AND로 추가 ({col_ident} IS NULL)",
                                        "Add AND ({col_ident} IS NULL)"
                                    ),
                                    CellFilterOp::IsNull,
                                    WhereCombinator::And,
                                );
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "AND로 제외 ({col_ident} IS NOT NULL)",
                                        "Add AND ({col_ident} IS NOT NULL)"
                                    ),
                                    CellFilterOp::IsNotNull,
                                    WhereCombinator::And,
                                );
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "OR로 추가 ({col_ident} IS NULL)",
                                        "Add OR ({col_ident} IS NULL)"
                                    ),
                                    CellFilterOp::IsNull,
                                    WhereCombinator::Or,
                                );
                            }
                        }
                        Some(raw) => {
                            let val_preview = truncate_menu_preview(raw, 24);
                            menu = add_filter_item(
                                menu,
                                tr_fmt!(
                                    "이 값으로 필터 ({col_ident} = {val_preview})",
                                    "Filter by value ({col_ident} = {val_preview})"
                                ),
                                CellFilterOp::Equals,
                                WhereCombinator::Replace,
                            );
                            menu = add_filter_item(
                                menu,
                                tr_fmt!(
                                    "이 값 제외 ({col_ident} != {val_preview})",
                                    "Exclude value ({col_ident} != {val_preview})"
                                ),
                                CellFilterOp::NotEquals,
                                WhereCombinator::Replace,
                            );
                            if is_range_comparable_column(&meta_menu) {
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "이 값 이상 ({col_ident} >= {val_preview})",
                                        "Greater or equal ({col_ident} >= {val_preview})"
                                    ),
                                    CellFilterOp::Gte,
                                    WhereCombinator::Replace,
                                );
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "이 값 이하 ({col_ident} <= {val_preview})",
                                        "Less or equal ({col_ident} <= {val_preview})"
                                    ),
                                    CellFilterOp::Lte,
                                    WhereCombinator::Replace,
                                );
                            }
                            if has_existing_where {
                                menu = menu.separator();
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "AND 조건 추가 ({col_ident} = {val_preview})",
                                        "Add AND ({col_ident} = {val_preview})"
                                    ),
                                    CellFilterOp::Equals,
                                    WhereCombinator::And,
                                );
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "AND 제외 추가 ({col_ident} != {val_preview})",
                                        "Add AND ({col_ident} != {val_preview})"
                                    ),
                                    CellFilterOp::NotEquals,
                                    WhereCombinator::And,
                                );
                                menu = add_filter_item(
                                    menu,
                                    tr_fmt!(
                                        "OR 조건 추가 ({col_ident} = {val_preview})",
                                        "Add OR ({col_ident} = {val_preview})"
                                    ),
                                    CellFilterOp::Equals,
                                    WhereCombinator::Or,
                                );
                            }
                        }
                    }
                    menu = menu.separator();
                }

                if can_edit_cell && is_uuid_cell {
                    let owner_uuid = owner_menu.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr!("UUIDv7 자동 생성 및 입력", "Generate UUIDv7"))
                            .disabled(locked_menu)
                            .on_click(move |_, window, cx| {
                                if let Some(owner) = owner_uuid.upgrade() {
                                    owner.update(cx, |view, cx| {
                                        view.generate_uuid_v7_for_cell(
                                            row_ix,
                                            data_col_ix,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                    );
                    menu = menu.separator();
                }

                let owner_copy = owner_menu.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr!("셀 복사 (⌘C)", "Copy cell (⌘C)")).on_click(
                        move |_, _, cx| {
                            if let Some(owner) = owner_copy.upgrade() {
                                owner.update(cx, |view, cx| {
                                    view.copy_cell_at(row_ix, data_col_ix, cx);
                                    view.status_notice = Some(crate::locale::Notice::new(
                                        "셀 값을 클립보드에 복사했습니다.",
                                        "Copied cell value to clipboard.",
                                    ));
                                    cx.notify();
                                });
                            }
                        },
                    ),
                );

                let navigable_rels: Vec<_> = menu_relations
                    .iter()
                    .filter(|t| t.is_navigable())
                    .cloned()
                    .collect();
                if !navigable_rels.is_empty() {
                    menu = menu.separator();
                    menu = menu.label(tr!("PK / FK 참조 이동", "Navigate PK / FK"));
                    for rel in navigable_rels.iter().take(6) {
                        let target = rel.clone();
                        let label = rel.menu_label();
                        let owner_rel = owner_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .disabled(locked_menu)
                                .on_click(move |_, _, cx| {
                                    if let Some(owner) = owner_rel.upgrade() {
                                        owner.update(cx, |view, cx| {
                                            view.jump_to_target(target.clone(), cx);
                                        });
                                    }
                                }),
                        );
                    }
                    if navigable_rels.len() > 1 {
                        let owner_all = owner_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr!(
                                "관계 탐색기 열기… (⌘↓)",
                                "Open relation picker… (⌘↓)"
                            ))
                            .disabled(locked_menu)
                            .on_click(move |_, window, cx| {
                                if let Some(owner) = owner_all.upgrade() {
                                    owner.update(cx, |view, cx| {
                                        view.open_relations_for_cell(
                                            row_ix,
                                            data_col_ix,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                menu
            })
            .into_any_element()
    }
}

pub struct PgDataGridView {
    backend: Arc<dyn DbGateBackend>,
    connection_id: String,
    expected_database: Option<String>,
    is_production: bool,
    accent_hex: u32,
    reconnect_required: bool,
    schema: String,
    table_name: String,
    kind: String,
    view_mode: GridViewMode,
    page_size: PageSizeOption,
    offset: usize,
    has_more: bool,
    truncated: bool,
    truncation_reason: Option<TruncationReason>,
    active_sort: Vec<PgTableSortInput>,
    applied_where_clause: String,
    applied_quick_filter: String,
    where_history: Vec<String>,
    where_suggestions_open: bool,
    where_suggestions_force: bool,
    where_suggestion_idx: Option<usize>,
    suppress_next_where_change: bool,
    picker: Option<(actions::TemporalPicker, Subscription)>,
    large_input: Entity<TextareaState>,
    relations: Vec<RelationTarget>,
    relation_source_summary: String,
    relation_selected_idx: usize,
    relation_search: Entity<InputState>,
    pending_cancel_insert: Option<String>,
    confirm_dialog_focus: FocusHandle,
    total_rows: Option<usize>,
    shown_rows: usize,
    elapsed_ms: u64,
    loading: bool,
    applying: bool,
    pending_post_apply_reload: bool,
    load_interrupted: bool,
    db_switching: bool,
    disconnected: bool,
    session_generation: u64,
    load_seq: u64,
    settled_loads: u64,
    ddl_seq: u64,
    ddl_loading: bool,
    exporting: bool,
    status_notice: Option<crate::locale::Notice>,
    error_message: Option<String>,
    last_loaded_data: Option<Arc<PgTableData>>,
    table_state: Entity<TableState<PgGridDelegate>>,
    filter_input: Entity<InputState>,
    where_input: Entity<InputState>,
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
        Self::new_with_session_state(
            backend,
            connection_id,
            None,
            false,
            default_accent_for_engine(EngineKind::Postgres, false),
            schema,
            table_name,
            kind,
            demo_dirty_on_load,
            false,
            0,
            vec![],
            None,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_session_state(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        expected_database: Option<String>,
        is_production: bool,
        accent_hex: u32,
        schema: String,
        table_name: String,
        kind: String,
        demo_dirty_on_load: bool,
        initial_db_switching: bool,
        initial_session_generation: u64,
        initial_filters: Vec<PgTableFilterInput>,
        initial_where: Option<String>,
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
        let initial_where = initial_where
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format_filters_to_where(&initial_filters));
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("빠른 검색… (⇧⌘F)", "Quick search… (⇧⌘F)"))
        });
        let where_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(tr!(
                "SQL WHERE 조건 입력… (예: status = 'paid' AND id > 10) · ⌘F",
                "SQL WHERE clause… (e.g. status = 'paid' AND id > 10) · ⌘F"
            ));
            if !initial_where.is_empty() {
                input = input.default_value(initial_where.clone());
            }
            input
        });
        let inline_input = cx.new(|cx| InputState::new(window, cx));
        let ddl_input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .soft_wrap(false)
                .default_value(tr!("-- DDL 불러오는 중...", "-- Loading DDL..."))
        });

        let weak = cx.entity().downgrade();
        let mut delegate = PgGridDelegate::new(weak, inline_input.clone());
        delegate.locked = true;
        let table_state = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .col_resizable(true)
                .col_movable(true)
                .sortable(true)
                .row_selectable(true)
                .cell_selectable(true)
                .row_header(false)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &table_state,
            window,
            |this, table, event: &TableEvent, window, cx| match *event {
                TableEvent::SelectCell(row_ix, col_ix) if col_ix >= 1 => {
                    let Some(data_col_ix) =
                        table.read(cx).delegate().data_col_ix_for_visual(col_ix - 1)
                    else {
                        return;
                    };
                    this.handle_cell_click(row_ix, data_col_ix, false, window, cx);
                }
                TableEvent::DoubleClickedCell(row_ix, col_ix) if col_ix >= 1 => {
                    let Some(data_col_ix) =
                        table.read(cx).delegate().data_col_ix_for_visual(col_ix - 1)
                    else {
                        return;
                    };
                    this.handle_cell_click(row_ix, data_col_ix, true, window, cx);
                }
                TableEvent::MoveColumn(_, _) => {
                    let selected_visual = {
                        let d = table.read(cx).delegate();
                        d.selected_cell.and_then(|(row_ix, data_col_ix)| {
                            d.visual_col_ix_for_data(data_col_ix)
                                .map(|visual_ix| (row_ix, visual_ix + 1))
                        })
                    };
                    if let Some((row_ix, visual_col_ix)) = selected_visual {
                        this.table_state.update(cx, |tbl, cx| {
                            tbl.set_selected_cell(row_ix, visual_col_ix, cx);
                        });
                    }
                    cx.notify();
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
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.run_quick_filter(window, cx);
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &where_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.apply_where_filter(window, cx);
                }
                InputEvent::Change => {
                    if this.suppress_next_where_change {
                        this.suppress_next_where_change = false;
                        cx.notify();
                        return;
                    }
                    this.where_suggestions_open = true;
                    this.where_suggestions_force = false;
                    this.where_suggestion_idx = None;
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.where_suggestions_open = false;
                    this.where_suggestions_force = false;
                    this.where_suggestion_idx = None;
                    cx.notify();
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &inline_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    if this.pending_cancel_insert.is_none() {
                        this.commit_inline_edit(window, cx);
                    }
                }
                InputEvent::Blur => {
                    if this.pending_cancel_insert.is_none() {
                        this.commit_inline_edit(window, cx);
                    }
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        ));

        let large_input = cx.new(|cx| TextareaState::new(window, cx).rows(12));
        let relation_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("관련 테이블 검색", "Search related tables"))
        });
        subscriptions.push(cx.subscribe(&large_input, |_, _, _: &InputEvent, cx| cx.notify()));
        subscriptions.push(cx.subscribe_in(
            &relation_search,
            window,
            |this, _, event: &InputEvent, _, cx| {
                match event {
                    InputEvent::PressEnter { .. } => {
                        let indices = this.relation_indices(cx);
                        if !indices.is_empty() {
                            let pos = this.relation_selected_idx.min(indices.len() - 1);
                            this.jump_to(indices[pos], cx);
                        }
                    }
                    InputEvent::Change => {
                        this.relation_selected_idx = 0;
                    }
                    _ => {}
                }
                cx.notify();
            },
        ));
        let weak_esc = cx.entity().downgrade();
        subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key != "escape" || event.keystroke.modifiers.modified() {
                return;
            }
            let Some(entity) = weak_esc.upgrade() else {
                return;
            };
            let should_intercept = entity.update(cx, |view, cx| {
                if view.view_mode != GridViewMode::Data {
                    return false;
                }
                if view.pending_cancel_insert.is_some()
                    && view.confirm_dialog_focus.is_focused(window)
                {
                    return true;
                }
                if !view.relations.is_empty()
                    && view
                        .relation_search
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                {
                    return view
                        .relation_search
                        .update(cx, |s, cx| s.marked_text_range(window, cx).is_none());
                }
                if view.where_input.read(cx).focus_handle(cx).is_focused(window) {
                    return view
                        .where_input
                        .update(cx, |s, cx| s.marked_text_range(window, cx).is_none());
                }
                if view
                    .filter_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                {
                    return view
                        .filter_input
                        .update(cx, |s, cx| s.marked_text_range(window, cx).is_none());
                }
                let (editing_expanded, selected_is_insert) = {
                    let d = view.table_state.read(cx).delegate();
                    (
                        d.editing_cell.as_ref().map(|e| e.expanded),
                        d.selected_cell
                            .is_some_and(|(r, _)| r < d.staged_inserts.len()),
                    )
                };
                match editing_expanded {
                    Some(true)
                        if view.large_input.read(cx).focus_handle(cx).is_focused(window) =>
                    {
                        view.large_input
                            .update(cx, |s, cx| s.marked_text_range(window, cx).is_none())
                    }
                    Some(false)
                        if view
                            .inline_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window) =>
                    {
                        view.inline_input
                            .update(cx, |s, cx| s.marked_text_range(window, cx).is_none())
                    }
                    None if selected_is_insert
                        && view
                            .table_state
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window) =>
                    {
                        true
                    }
                    _ => false,
                }
            });
            if should_intercept {
                cx.stop_propagation();
            }
        }));

        let mut view = Self {
            backend,
            connection_id,
            expected_database,
            is_production,
            accent_hex,
            reconnect_required: false,
            schema,
            table_name,
            kind,
            view_mode: GridViewMode::Data,
            page_size: initial_page_size,
            offset: 0,
            has_more: false,
            truncated: false,
            truncation_reason: None,
            active_sort: Vec::new(),
            applied_where_clause: initial_where,
            applied_quick_filter: String::new(),
            where_history: Vec::new(),
            where_suggestions_open: false,
            where_suggestions_force: false,
            where_suggestion_idx: None,
            suppress_next_where_change: false,
            picker: None,
            large_input,
            relation_search,
            relations: Vec::new(),
            relation_source_summary: String::new(),
            relation_selected_idx: 0,
            pending_cancel_insert: None,
            confirm_dialog_focus: cx.focus_handle(),
            total_rows: None,
            shown_rows: 0,
            elapsed_ms: 0,
            loading: !initial_db_switching,
            applying: false,
            pending_post_apply_reload: false,
            load_interrupted: initial_db_switching,
            db_switching: initial_db_switching,
            disconnected: false,
            session_generation: initial_session_generation,
            load_seq: 0,
            settled_loads: 0,
            ddl_seq: 0,
            ddl_loading: false,
            exporting: false,
            status_notice: None,
            error_message: None,
            last_loaded_data: None,
            table_state,
            filter_input,
            where_input,
            inline_input,
            ddl_input,
            ddl_loaded: false,
            ddl_elapsed_ms: None,
            demo_dirty_on_load,
            _subscriptions: subscriptions,
            _load_task: None,
        };
        if !initial_db_switching {
            view.reload_data(window, cx);
        }
        view
    }

    pub(super) fn localize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_input.update(cx, |i, cx| {
            i.set_placeholder(tr!("빠른 검색… (⇧⌘F)", "Quick search… (⇧⌘F)"), window, cx)
        });
        self.where_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr!(
                    "SQL WHERE 조건 입력… (예: status = 'paid' AND id > 10) · ⌘F",
                    "SQL WHERE clause… (e.g. status = 'paid' AND id > 10) · ⌘F"
                ),
                window,
                cx,
            )
        });
        self.relation_search.update(cx, |i, cx| {
            i.set_placeholder(tr!("관련 테이블 검색", "Search related tables"), window, cx)
        });
        cx.notify();
    }

    pub fn table_state(&self) -> Entity<TableState<PgGridDelegate>> {
        self.table_state.clone()
    }

    pub fn column_order_names(&self, cx: &App) -> Vec<String> {
        let table = self.table_state.read(cx);
        let d = table.delegate();
        d.column_order
            .iter()
            .filter_map(|&ix| d.col_meta.get(ix).map(|c| c.name.clone()))
            .collect()
    }

    pub fn reset_column_order(&mut self, cx: &mut Context<Self>) {
        let active_sort = self.active_sort.clone();
        self.table_state.update(cx, |table, cx| {
            let d = table.delegate_mut();
            d.column_order = (0..d.col_meta.len()).collect();
            d.columns = build_table_columns(&d.col_meta, &d.column_order, &active_sort);
            let selected = d.selected_cell;
            table.refresh(cx);
            if let Some((row_ix, data_col_ix)) = selected
                && let Some(visual_ix) = table.delegate().visual_col_ix_for_data(data_col_ix)
            {
                table.set_selected_cell(row_ix, visual_ix + 1, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn sync_delegate_lock(&mut self, cx: &mut Context<Self>) {
        let locked = self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected;
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().locked = locked;
            cx.notify();
        });
    }

    pub fn set_db_switching(
        &mut self,
        switching: bool,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.db_switching = switching;
        self.session_generation = generation;
        if switching {
            if self.loading {
                self.load_interrupted = true;
            }
            self.load_seq = self.load_seq.wrapping_add(1);
            self.ddl_seq = self.ddl_seq.wrapping_add(1);
            self._load_task = None;
            self.loading = false;
            self.ddl_loading = false;
            let locked = self.applying
                || self.loading
                || self.pending_post_apply_reload
                || self.db_switching
                || self.disconnected;
            self.table_state.update(cx, |table, cx| {
                table.delegate_mut().locked = locked;
                table.delegate_mut().editing_cell = None;
                cx.notify();
            });
            cx.notify();
            return;
        }
        if !self.disconnected && (self.pending_post_apply_reload || self.load_interrupted) {
            self.reload_data(window, cx);
            return;
        }
        self.sync_delegate_lock(cx);
        cx.notify();
    }

    pub fn mark_disconnected(&mut self, cx: &mut Context<Self>) {
        self.disconnected = true;
        self.db_switching = false;
        self.loading = false;
        self.applying = false;
        self.pending_post_apply_reload = false;
        self.load_interrupted = false;
        self.ddl_loading = false;
        self.load_seq = self.load_seq.wrapping_add(1);
        self.ddl_seq = self.ddl_seq.wrapping_add(1);
        self._load_task = None;
        self.sync_delegate_lock(cx);
        cx.notify();
    }

    pub fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    pub fn is_applying(&self) -> bool {
        self.applying
    }

    pub fn is_pending_post_apply_reload(&self) -> bool {
        self.pending_post_apply_reload
    }

    pub fn is_production(&self) -> bool {
        self.is_production
    }

    pub fn accent_hex(&self) -> u32 {
        self.accent_hex
    }

    pub fn reconnect_required(&self) -> bool {
        self.reconnect_required
    }

    pub fn settled_load_count(&self) -> u64 {
        self.settled_loads
    }

    pub fn export_disabled(&self) -> bool {
        self.exporting
            || self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.last_loaded_data.is_none()
    }

    pub fn update_session_metadata(
        &mut self,
        is_production: bool,
        accent_hex: u32,
        cx: &mut Context<Self>,
    ) {
        self.is_production = is_production;
        self.accent_hex = accent_hex;
        self.reconnect_required = false;
        cx.notify();
    }

    pub fn set_reconnect_required(&mut self, reconnect_required: bool, cx: &mut Context<Self>) {
        self.reconnect_required = reconnect_required;
        cx.notify();
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn is_db_switching(&self) -> bool {
        self.db_switching
    }

    pub fn truncation_reason(&self) -> Option<TruncationReason> {
        self.truncation_reason
    }

    pub fn ddl_text(&self, cx: &App) -> String {
        self.ddl_input.read(cx).value().to_string()
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    pub fn has_uncommitted_inline_edit(&self, cx: &App) -> bool {
        let table = self.table_state.read(cx);
        let Some(active) = table.delegate().editing_cell.as_ref() else {
            return false;
        };
        let current = self.editor_value(cx);
        current.as_str() != active.initial_text.as_str()
    }

    pub fn dirty_count(&self, cx: &App) -> usize {
        let table = self.table_state.read(cx);
        let delegate = table.delegate();
        let base = delegate.dirty_change_count();
        let extra = match delegate.editing_cell.as_ref() {
            Some(active) if self.editor_value(cx).as_str() != active.initial_text.as_str() => {
                let already_counted = active.row_ix < delegate.staged_inserts.len()
                    || delegate.staged_deletes.contains(&active.row_key)
                    || delegate
                        .staged_updates
                        .get(&active.row_key)
                        .is_some_and(|cols| cols.contains_key(&active.col_name));
                usize::from(!already_counted)
            }
            _ => 0,
        };
        base + extra
    }

    pub fn has_dirty_changes(&self, cx: &App) -> bool {
        self.dirty_count(cx) > 0
    }

    pub fn set_inline_edit_text(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = text.into();
        if self.expanded(cx) {
            self.large_input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        } else {
            self.inline_input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    pub fn build_pending_changes_preview(&self, cx: &App) -> PgTableChangesInput {
        let table = self.table_state.read(cx);
        let delegate = table.delegate();
        let pk_cols = delegate
            .data
            .as_ref()
            .map(|d| d.primary_key_columns.as_slice())
            .unwrap_or(&[]);
        build_pg_table_changes_input(
            &self.schema,
            &self.table_name,
            delegate.identity_mode,
            pk_cols,
            &delegate.col_meta,
            delegate.rows(),
            &delegate.staged_row_snapshots,
            &delegate.staged_updates,
            &delegate.staged_deletes,
            &delegate.staged_inserts,
        )
    }

    pub fn switch_to_ddl_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view_mode = GridViewMode::Ddl;
        self.load_ddl_if_needed(window, cx);
        cx.notify();
    }

    pub fn refresh_current_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying || self.db_switching || self.disconnected {
            return;
        }
        match self.view_mode {
            GridViewMode::Ddl => {
                if self.ddl_loading {
                    return;
                }
                self.reload_ddl(window, cx);
            }
            GridViewMode::Data => {
                if self.loading || !self.guard_reload_for_dirty_state(window, cx) {
                    return;
                }
                self.ddl_loaded = false;
                self.reload_data(window, cx);
            }
        }
    }

    fn guard_reload_for_dirty_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.applying || self.db_switching || self.disconnected {
            return false;
        }
        let identity_mode = self.table_state.read(cx).delegate().identity_mode;
        if identity_mode != PgIdentityMode::PrimaryKey && self.dirty_count(cx) > 0 {
            self.error_message = Some(
                tr!("기본 키(PK)가 없는 테이블에 저장되지 않은 변경 사항이 있습니다. 정렬·필터·페이지 이동·새로고침 전에 적용(Apply) 또는 변경 취소(Discard)를 먼저 수행하세요.", "Apply or discard changes to this table without a primary key before sorting, filtering, paging or refreshing.")
                    .into(),
            );
            cx.notify();
            return false;
        }
        self.table_state.read(cx).delegate().editing_cell.is_none()
            || self.commit_inline_edit(window, cx)
    }

    fn current_query(&self) -> PendingGridQuery {
        PendingGridQuery {
            where_clause: self.applied_where_clause.clone(),
            quick_filter: self.applied_quick_filter.clone(),
            sort: self.active_sort.clone(),
            offset: self.offset,
            page_size: self.page_size,
        }
    }

    fn run_quick_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        let mut req = self.current_query();
        req.quick_filter = self.filter_input.read(cx).value().trim().to_owned();
        req.offset = 0;
        self.reload_data_with_query(req, window, cx);
    }

    pub fn where_text(&self, cx: &App) -> String {
        self.where_input.read(cx).value().to_string()
    }

    pub fn quick_filter_text(&self, cx: &App) -> String {
        self.filter_input.read(cx).value().to_string()
    }

    pub fn applied_where_clause(&self) -> &str {
        &self.applied_where_clause
    }

    pub fn applied_quick_filter(&self) -> &str {
        &self.applied_quick_filter
    }

    pub fn where_history(&self) -> &[String] {
        &self.where_history
    }

    pub fn is_where_focused(&self, window: &Window, cx: &App) -> bool {
        self.where_input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub fn is_quick_search_focused(&self, window: &Window, cx: &App) -> bool {
        self.filter_input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub fn focus_where_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.where_input.update(cx, |input, cx| {
            input.focus(window, cx);
            if !input.value().is_empty() {
                input.select_all(window, cx);
            }
        });
        cx.notify();
    }

    pub fn focus_quick_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.where_suggestions_open = false;
        self.where_suggestions_force = false;
        self.where_suggestion_idx = None;
        self.filter_input.update(cx, |input, cx| {
            input.focus(window, cx);
            if !input.value().is_empty() {
                input.select_all(window, cx);
            }
        });
        cx.notify();
    }

    pub fn apply_where_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        self.where_suggestions_open = false;
        self.where_suggestions_force = false;
        self.where_suggestion_idx = None;
        let raw = self.where_input.read(cx).value().to_string();
        let next_where = match normalize_custom_where_clause(&raw) {
            Ok(Some(cleaned)) => {
                if cleaned != raw {
                    self.where_input
                        .update(cx, |input, cx| input.set_value(cleaned.clone(), window, cx));
                }
                cleaned
            }
            Ok(None) => {
                if !raw.is_empty() {
                    self.where_input
                        .update(cx, |input, cx| input.set_value("", window, cx));
                }
                String::new()
            }
            Err(err) => {
                self.error_message = Some(err.message);
                cx.notify();
                return;
            }
        };
        let mut req = self.current_query();
        req.where_clause = next_where;
        req.quick_filter = self.filter_input.read(cx).value().trim().to_owned();
        req.offset = 0;
        self.reload_data_with_query(req, window, cx);
    }

    pub fn set_where_text_and_apply(
        &mut self,
        sql: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = sql.into();
        self.where_input
            .update(cx, |input, cx| input.set_value(sql, window, cx));
        self.apply_where_filter(window, cx);
    }

    pub fn set_quick_filter_text_and_apply(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = query.into();
        self.filter_input
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.run_quick_filter(window, cx);
    }

    pub fn clear_where_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.where_suggestions_open = false;
        self.where_suggestions_force = false;
        self.where_suggestion_idx = None;
        let had_applied = !self.applied_where_clause.is_empty();
        if had_applied && !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        self.where_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.error_message = None;
        if had_applied {
            let mut req = self.current_query();
            req.where_clause.clear();
            req.offset = 0;
            self.reload_data_with_query(req, window, cx);
        } else {
            cx.notify();
        }
    }

    pub fn clear_quick_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_applied = !self.applied_quick_filter.is_empty();
        if had_applied && !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        self.filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        if had_applied {
            let mut req = self.current_query();
            req.quick_filter.clear();
            req.offset = 0;
            self.reload_data_with_query(req, window, cx);
        } else {
            cx.notify();
        }
    }

    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.where_suggestions_open = false;
        self.where_suggestions_force = false;
        self.where_suggestion_idx = None;
        let had_applied =
            !self.applied_where_clause.is_empty() || !self.applied_quick_filter.is_empty();
        if had_applied && !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        self.where_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.error_message = None;
        if had_applied {
            let mut req = self.current_query();
            req.where_clause.clear();
            req.quick_filter.clear();
            req.offset = 0;
            self.reload_data_with_query(req, window, cx);
        } else {
            cx.notify();
        }
    }

    fn record_where_history(&mut self, clause: &str) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            return;
        }
        self.where_history.retain(|h| h != trimmed);
        self.where_history.insert(0, trimmed.to_owned());
        self.where_history.truncate(MAX_WHERE_HISTORY);
    }

    fn current_where_suggestions(&self, cx: &App) -> Vec<WhereSuggestion> {
        let input = self.where_input.read(cx);
        let text = input.value();
        let cursor = input.cursor();
        let table = self.table_state.read(cx);
        compute_where_suggestions(
            text.as_str(),
            cursor,
            &table.delegate().col_meta,
            self.where_suggestions_force,
        )
    }

    fn accept_where_suggestion(
        &mut self,
        suggestion: &WhereSuggestion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.where_input.read(cx).value().to_string();
        let (next_text, cursor_chars) = apply_snippet_replacement(
            &current,
            suggestion.replace_range.clone(),
            &suggestion.insert,
            suggestion.cursor_back_chars,
        );
        self.suppress_next_where_change = true;
        self.where_input.update(cx, |input, cx| {
            input.replace_all(next_text, window, cx);
            input.set_cursor_position(Position::new(0, cursor_chars as u32), window, cx);
        });
        if suggestion.kind == SuggestionKind::Column {
            self.where_suggestions_open = true;
            self.where_suggestions_force = true;
            self.where_suggestion_idx = None;
        } else {
            self.where_suggestions_open = false;
            self.where_suggestions_force = false;
            self.where_suggestion_idx = None;
        }
        cx.notify();
    }

    fn insert_where_column(&mut self, col_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let ident = format_sql_ident(col_name);
        let (current, cursor) = {
            let input = self.where_input.read(cx);
            let val = input.value().to_string();
            let raw_cursor = input.cursor();
            let focused = input.focus_handle(cx).is_focused(window);
            let cursor = if !focused && raw_cursor == 0 && !val.is_empty() {
                val.len()
            } else {
                raw_cursor
            };
            (val, cursor)
        };
        let (next_text, cursor_chars) =
            apply_snippet_replacement(&current, cursor..cursor, &format!("{ident} "), 0);
        self.suppress_next_where_change = true;
        self.where_input.update(cx, |input, cx| {
            input.replace_all(next_text, window, cx);
            input.set_cursor_position(Position::new(0, cursor_chars as u32), window, cx);
        });
        self.where_suggestions_open = true;
        self.where_suggestions_force = true;
        self.where_suggestion_idx = None;
        cx.notify();
    }

    fn insert_where_snippet(
        &mut self,
        insert: &str,
        cursor_back_chars: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (current, cursor) = {
            let input = self.where_input.read(cx);
            let val = input.value().to_string();
            let raw_cursor = input.cursor();
            let focused = input.focus_handle(cx).is_focused(window);
            let cursor = if !focused && raw_cursor == 0 && !val.is_empty() {
                val.len()
            } else {
                raw_cursor
            };
            (val, cursor)
        };
        let (next_text, cursor_chars) =
            apply_snippet_replacement(&current, cursor..cursor, insert, cursor_back_chars);
        self.suppress_next_where_change = true;
        self.where_input.update(cx, |input, cx| {
            input.replace_all(next_text, window, cx);
            input.set_cursor_position(Position::new(0, cursor_chars as u32), window, cx);
        });
        self.where_suggestions_open = false;
        self.where_suggestions_force = false;
        self.where_suggestion_idx = None;
        cx.notify();
    }

    fn filter_by_cell(
        &mut self,
        row_ix: usize,
        data_col_ix: usize,
        op: CellFilterOp,
        combinator: WhereCombinator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        let predicate = {
            let table = self.table_state.read(cx);
            let d = table.delegate();
            let Some(meta) = d.col_meta.get(data_col_ix) else {
                return;
            };
            let cell = match d.cell(row_ix, data_col_ix).0 {
                GridCell::Text(v) => Some(v),
                GridCell::Null => None,
                GridCell::Default => return,
            };
            format_cell_filter_predicate(meta, cell, op)
        };
        let existing = self.where_input.read(cx).value().to_string();
        let next_where = append_where_predicate(&existing, combinator, &predicate);
        self.set_where_text_and_apply(next_where, window, cx);
    }

    pub fn filter_by_selected_cell(
        &mut self,
        append_and: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.table_state.read(cx).delegate().selected_cell;
        let Some((row_ix, data_col_ix)) = selected else {
            return;
        };
        let combinator = if append_and {
            WhereCombinator::And
        } else {
            WhereCombinator::Replace
        };
        self.filter_by_cell(row_ix, data_col_ix, CellFilterOp::Equals, combinator, window, cx);
    }

    pub fn table_selection_config(&self, cx: &App) -> (bool, bool, Option<(usize, usize)>, usize) {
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
            if delegate.rows().len() >= 4 {
                let r0 = delegate.rows()[0].clone();
                let r1 = delegate.rows()[1].clone();
                let r2 = delegate.rows()[2].clone();
                let k0 = stable_row_edit_key(&r0);
                let k1 = stable_row_edit_key(&r1);
                let k2 = stable_row_edit_key(&r2);
                delegate.staged_row_snapshots.insert(k0.clone(), r0);
                delegate.staged_row_snapshots.insert(k1.clone(), r1);
                delegate.staged_row_snapshots.insert(k2.clone(), r2);
                delegate.staged_updates.entry(k0).or_default().insert(
                    "status".into(),
                    PgCellValue::Value {
                        value: "delivered".into(),
                    },
                );
                delegate.staged_updates.entry(k1).or_default().insert(
                    "amount_krw".into(),
                    PgCellValue::Value {
                        value: "79500".into(),
                    },
                );
                delegate.staged_updates.entry(k2).or_default().insert(
                    "memo".into(),
                    PgCellValue::Value {
                        value: tr!(
                            "GPUI 네이티브 인라인 편집 확인",
                            "Check GPUI inline editing"
                        )
                        .into(),
                    },
                );
                delegate.selected_cell = Some((0, 7));
            }
            cx.notify();
        });
        self.begin_edit_cell(0, 7, window, cx);
        self.status_notice = Some(crate::locale::Notice::new(
            "인라인 셀 편집 활성화됨 (Enter 확정 · Esc 취소)",
            "Editing cell (Enter to confirm · Esc to cancel)",
        ));
        cx.notify();
    }

    pub fn reload_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_data_with_query(self.current_query(), window, cx);
    }

    fn reload_data_with_query(
        &mut self,
        req: PendingGridQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.db_switching || self.disconnected {
            return;
        }
        self.load_seq = self.load_seq.wrapping_add(1);
        let req_seq = self.load_seq;
        let expected_gen = self.session_generation;
        self.loading = true;
        self.load_interrupted = false;
        self.error_message = None;
        self.sync_delegate_lock(cx);
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();
        let schema = self.schema.clone();
        let table = self.table_name.clone();
        let opts = PgTableQueryOptions {
            limit: req.page_size.as_limit(),
            offset: req.offset,
            quick_filter: if req.quick_filter.trim().is_empty() {
                None
            } else {
                Some(req.quick_filter.clone())
            },
            where_clause: if req.where_clause.trim().is_empty() {
                None
            } else {
                Some(req.where_clause.clone())
            },
            filters: Vec::new(),
            sort: req.sort.clone(),
        };

        let task = TokioBridge::spawn(cx, async move {
            backend
                .pg_load_table_data_in_database(
                    &conn_id,
                    expected_db.as_deref(),
                    &schema,
                    &table,
                    opts,
                )
                .await
        });

        self._load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.settled_loads = view.settled_loads.wrapping_add(1);
                if view.load_seq != req_seq || view.session_generation != expected_gen {
                    cx.notify();
                    return;
                }
                view.loading = false;
                match result {
                    Ok(data) => {
                        let data = Arc::new(data);
                        let prev_where = view.applied_where_clause.clone();
                        view.applied_where_clause = req.where_clause.clone();
                        view.applied_quick_filter = req.quick_filter;
                        view.active_sort = req.sort;
                        view.page_size = req.page_size;
                        view.pending_post_apply_reload = false;
                        view.load_interrupted = false;
                        view.total_rows = data.total_rows;
                        view.shown_rows = data.rows.len();
                        view.offset = data.offset;
                        view.has_more = data.has_more;
                        view.truncated = data.truncated;
                        view.truncation_reason = data.truncation_reason;
                        view.elapsed_ms = data.elapsed_ms;
                        view.error_message = None;
                        if !req.where_clause.trim().is_empty() {
                            view.record_where_history(&req.where_clause);
                        }
                        let active_sort = view.active_sort.clone();
                        view.table_state.update(cx, |table, cx| {
                            table.delegate_mut().editing_cell = None;
                            table.delegate_mut().set_table_data(&data, &active_sort);
                            let initial_cell = table.delegate().selected_cell;
                            table.refresh(cx);
                            if let Some((row_ix, data_col_ix)) = initial_cell
                                && let Some(visual_ix) =
                                    table.delegate().visual_col_ix_for_data(data_col_ix)
                            {
                                table.set_selected_cell(row_ix, visual_ix + 1, cx);
                            }
                            cx.notify();
                        });
                        view.last_loaded_data = Some(data);
                        view.sync_delegate_lock(cx);
                        if view.applied_where_clause != prev_where {
                            let next_where = (!view.applied_where_clause.trim().is_empty())
                                .then(|| view.applied_where_clause.clone());
                            cx.emit(PgDataGridEvent::FilterChanged {
                                where_clause: next_where,
                            });
                        }
                        if view.demo_dirty_on_load {
                            view.demo_dirty_on_load = false;
                            view.trigger_demo_dirty_edits(window, cx);
                        }
                    }
                    Err(err) => {
                        let active_sort = view.active_sort.clone();
                        view.table_state.update(cx, |table, cx| {
                            let col_meta = table.delegate().col_meta.clone();
                            let column_order = table.delegate().column_order.clone();
                            if !col_meta.is_empty() {
                                table.delegate_mut().columns =
                                    build_table_columns(&col_meta, &column_order, &active_sort);
                                table.refresh(cx);
                                cx.notify();
                            }
                        });
                        view.sync_delegate_lock(cx);
                        if view.pending_post_apply_reload {
                            view.error_message = Some(tr_fmt!("데이터 로드 실패: {} (적용 후 최신 데이터를 다시 불러온 뒤 내보낼 수 있습니다.)", "Load failed. {} Refresh after applying changes before exporting.",
                                err.message
                            ));
                        } else {
                            view.error_message = Some(tr_fmt!("데이터 로드 실패: {}", "Load failed. {}", err.message));
                        }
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
        if self.ddl_loaded || self.ddl_loading || self.db_switching || self.disconnected {
            return;
        }
        self.reload_ddl(window, cx);
    }

    fn reload_ddl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.db_switching || self.disconnected {
            return;
        }
        self.ddl_loaded = false;
        self.ddl_loading = true;
        self.ddl_seq = self.ddl_seq.wrapping_add(1);
        let req_seq = self.ddl_seq;
        let expected_gen = self.session_generation;
        self.error_message = None;

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();
        let schema = self.schema.clone();
        let table = self.table_name.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .pg_get_ddl_in_database(&conn_id, expected_db.as_deref(), &schema, &table)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.ddl_seq != req_seq || view.session_generation != expected_gen {
                    return;
                }
                view.ddl_loading = false;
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
                                .map(|n| tr_fmt!("-- 참고: {n}", "-- Note: {n}"))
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
                        view.error_message = Some(tr_fmt!(
                            "DDL 조회 실패: {}",
                            "Could not load DDL. {}",
                            err.message
                        ));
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
        cx.notify();
    }

    pub fn apply_column_sort(
        &mut self,
        col_name: String,
        direction: Option<PgSortDirection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            let active_sort = self.active_sort.clone();
            self.table_state.update(cx, |table, cx| {
                let col_meta = table.delegate().col_meta.clone();
                let column_order = table.delegate().column_order.clone();
                table.delegate_mut().columns =
                    build_table_columns(&col_meta, &column_order, &active_sort);
                table.refresh(cx);
                cx.notify();
            });
            return;
        }
        let mut req = self.current_query();
        req.sort.retain(|s| s.column != col_name);
        if let Some(dir) = direction {
            req.sort.insert(
                0,
                PgTableSortInput {
                    column: col_name,
                    direction: dir,
                },
            );
            req.sort.truncate(3);
        }
        req.offset = 0;
        self.reload_data_with_query(req, window, cx);
    }

    fn clear_sort_column(&mut self, col_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        let mut req = self.current_query();
        req.sort.retain(|s| s.column != col_name);
        req.offset = 0;
        self.reload_data_with_query(req, window, cx);
    }

    fn render_where_suggestions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.where_suggestions_open {
            return None;
        }
        let suggestions = self.current_where_suggestions(cx);
        if suggestions.is_empty() {
            return None;
        }
        let palette = DbGatePalette::for_cx(cx);
        let selected_idx = self.where_suggestion_idx;
        let mono_font = cx.theme().mono_font_family.clone();

        Some(
            deferred(
                v_flex()
                    .id("where-suggestions-popup")
                    .absolute()
                    .top_full()
                    .left_0()
                    .mt_1()
                    .min_w(px(300.))
                    .max_w(px(480.))
                    .rounded_md()
                    .bg(palette.panel)
                    .border_1()
                    .border_color(palette.line)
                    .shadow_lg()
                    .occlude()
                    .py_1()
                    .child(
                        div()
                            .px_2p5()
                            .pb_1()
                            .border_b_1()
                            .border_color(palette.line_subtle)
                            .text_size(px(10.5))
                            .text_color(palette.text_muted)
                            .child(tr!(
                                "Tab 완성 · ↑↓ 선택 · Enter 적용 · Esc 닫기",
                                "Tab complete · ↑↓ select · Enter apply · Esc close"
                            )),
                    )
                    .children(suggestions.into_iter().enumerate().map(|(ix, item)| {
                        let is_selected = selected_idx == Some(ix);
                        let is_default_tab = selected_idx.is_none() && ix == 0;
                        let item_click = item.clone();
                        h_flex()
                            .id(("where-sugg", ix))
                            .w_full()
                            .px_2p5()
                            .py_1()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .bg(if is_selected {
                                palette.accent_blue_bg
                            } else if is_default_tab {
                                palette.control
                            } else {
                                Hsla::transparent_black()
                            })
                            .hover(|s| s.bg(palette.control_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    this.accept_where_suggestion(&item_click, window, cx);
                                }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_family(mono_font.clone())
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if is_selected {
                                                palette.accent_blue
                                            } else {
                                                palette.text
                                            })
                                            .truncate()
                                            .child(item.label),
                                    )
                                    .when_some(item.badge, |row, badge| {
                                        row.child(
                                            div()
                                                .px(px(4.))
                                                .rounded(px(3.))
                                                .bg(if badge == "PK" {
                                                    palette.dirty_bg
                                                } else {
                                                    palette.pg_badge_bg
                                                })
                                                .text_color(if badge == "PK" {
                                                    palette.pk_fg
                                                } else {
                                                    palette.fk_fg
                                                })
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .child(badge),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .flex_shrink_0()
                                    .child(item.detail),
                            )
                    })),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn go_prev_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        if let Some(limit) = self.page_size.as_limit() {
            let mut req = self.current_query();
            req.offset = req.offset.saturating_sub(limit);
            self.reload_data_with_query(req, window, cx);
        }
    }

    fn go_next_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_reload_for_dirty_state(window, cx) {
            return;
        }
        if self.has_more
            && let Some(limit) = self.page_size.as_limit()
        {
            let mut req = self.current_query();
            req.offset = req.offset.saturating_add(limit);
            self.reload_data_with_query(req, window, cx);
        }
    }

    pub fn build_effective_export_cells(
        &self,
        cx: &App,
    ) -> Option<(PgTableDataResponse, Vec<Vec<SqlExportCell>>)> {
        let base = self.last_loaded_data.as_ref()?;
        let resp = base.to_core_response();
        let col_count = resp.columns.len();

        let loaded_row_to_cells = |row: &PgDataRow| -> Vec<SqlExportCell> {
            let mut cells: Vec<SqlExportCell> = (0..col_count)
                .map(|idx| match row.cells.get(idx).and_then(|c| c.as_ref()) {
                    Some(v) => SqlExportCell::Value(v.clone()),
                    None => SqlExportCell::Null,
                })
                .collect();
            cells.resize(col_count, SqlExportCell::Null);
            cells
        };

        if self.dirty_count(cx) == 0 {
            let rows = resp.rows.iter().map(loaded_row_to_cells).collect();
            return Some((resp, rows));
        }

        let table = self.table_state.read(cx);
        let delegate = table.delegate();
        let mut updates = delegate.staged_updates.clone();
        let deletes = &delegate.staged_deletes;
        let mut inserts = delegate.staged_inserts.clone();

        if let Some(active) = delegate.editing_cell.as_ref() {
            let current_text = self.editor_value(cx).to_string();
            if current_text.as_str() != active.initial_text.as_str() {
                let candidate = resolve_inline_text_commit(
                    &active.initial_cell_value,
                    &active.initial_text,
                    &current_text,
                );
                let resolved = delegate
                    .col_meta
                    .get(active.data_col_ix)
                    .and_then(|meta| validate_and_normalize_pg_cell(meta, &candidate).ok())
                    .unwrap_or(candidate);

                if active.row_ix < inserts.len() {
                    if let Some(ins) = inserts.get_mut(active.row_ix) {
                        ins.values.insert(active.col_name.clone(), resolved);
                    }
                } else if !deletes.contains(&active.row_key) {
                    updates
                        .entry(active.row_key.clone())
                        .or_default()
                        .insert(active.col_name.clone(), resolved);
                }
            }
        }

        let cell_to_export = |val: &PgCellValue| -> SqlExportCell {
            match val {
                PgCellValue::Value { value } => SqlExportCell::Value(value.clone()),
                PgCellValue::Null => SqlExportCell::Null,
                PgCellValue::Default => SqlExportCell::Default,
            }
        };

        let mut seen_keys = HashSet::new();
        let mut merged_rows = Vec::with_capacity(resp.rows.len() + inserts.len());

        for row in &resp.rows {
            let row_key = stable_row_edit_key(row);
            seen_keys.insert(row_key.clone());
            if deletes.contains(&row_key) {
                continue;
            }
            let mut cells = loaded_row_to_cells(row);
            if let Some(col_edits) = updates.get(&row_key) {
                for (col_ix, col) in resp.columns.iter().enumerate() {
                    if let Some(edit_val) = col_edits.get(&col.name) {
                        cells[col_ix] = cell_to_export(edit_val);
                    }
                }
            }
            merged_rows.push(cells);
        }

        for (row_key, col_edits) in &updates {
            if seen_keys.contains(row_key) || deletes.contains(row_key) {
                continue;
            }
            if let Some(snap_row) = delegate.staged_row_snapshots.get(row_key) {
                let mut cells = loaded_row_to_cells(snap_row);
                for (col_ix, col) in resp.columns.iter().enumerate() {
                    if let Some(edit_val) = col_edits.get(&col.name) {
                        cells[col_ix] = cell_to_export(edit_val);
                    }
                }
                merged_rows.push(cells);
            }
        }

        for ins in &inserts {
            let cells = resp
                .columns
                .iter()
                .map(|col| match ins.values.get(&col.name) {
                    Some(val) => cell_to_export(val),
                    None => {
                        if col.is_identity || col.has_default || !col.editable {
                            SqlExportCell::Default
                        } else {
                            SqlExportCell::Null
                        }
                    }
                })
                .collect();
            merged_rows.push(cells);
        }

        Some((resp, merged_rows))
    }

    pub fn build_effective_export_table_data(&self, cx: &App) -> Option<PgTableDataResponse> {
        let (mut resp, cell_rows) = self.build_effective_export_cells(cx)?;
        if self.dirty_count(cx) == 0 {
            return Some(resp);
        }
        resp.rows = cell_rows
            .into_iter()
            .enumerate()
            .map(|(ix, row)| PgDataRow {
                row_id: format!("export-{ix}"),
                identity: PgRowIdentity::None,
                cells: row
                    .into_iter()
                    .map(|c| match c {
                        SqlExportCell::Value(v) => Some(v),
                        SqlExportCell::Null | SqlExportCell::Default => None,
                    })
                    .collect(),
            })
            .collect();
        Some(resp)
    }

    pub fn prepare_export_payload(&self, format: ExportFormat, cx: &App) -> Option<ExportPayload> {
        if self.applying || self.loading || self.pending_post_apply_reload {
            return None;
        }
        let (table, rows) = self.build_effective_export_cells(cx)?;
        Some(prepare_pg_table_cells_export(&table, &rows, format))
    }

    pub fn export_data(
        &mut self,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_current_table(format, window, cx);
    }

    fn transfer(
        &mut self,
        action: super::transfer::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::transfer::Action;
        if self.export_disabled() {
            return;
        }
        let text = match action {
            Action::Save(format) => return self.export_current_table(format, window, cx),
            Action::Copy(format) => {
                let Some(payload) = self.prepare_export_payload(format, cx) else {
                    return;
                };
                payload.content
            }
            _ => {
                let d = self.table_state.read(cx).delegate();
                let Some((row, col)) = d.selected_cell else {
                    return;
                };
                let names = d
                    .column_order
                    .iter()
                    .map(|&i| d.col_meta[i].name.clone())
                    .collect::<Vec<_>>();
                let values = d
                    .column_order
                    .iter()
                    .map(|&i| match d.cell(row, i).0 {
                        GridCell::Null => None,
                        GridCell::Default => Some("DEFAULT".into()),
                        GridCell::Text(v) => Some(v.to_owned()),
                    })
                    .collect::<Vec<_>>();
                let Some(index) = d.visual_col_ix_for_data(col) else {
                    return;
                };
                super::transfer::selected(action, &names, &values, index)
            }
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status_notice = Some(crate::locale::Notice::new(
            "클립보드에 복사했습니다.",
            "Copied to clipboard.",
        ));
        cx.notify();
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
        if self.applying {
            self.error_message = Some(
                tr!(
                    "변경 사항 적용이 완료된 뒤 내보낼 수 있습니다.",
                    "Wait for changes to finish before exporting."
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self.pending_post_apply_reload {
            self.error_message = Some(
                tr!(
                    "적용 후 최신 데이터를 다시 불러온 뒤 내보낼 수 있습니다.",
                    "Reload the latest data after applying changes before exporting."
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self.loading {
            self.error_message = Some(
                tr!(
                    "데이터 로드가 완료된 뒤 내보낼 수 있습니다.",
                    "Wait for data to load before exporting."
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let Some(payload) = self.prepare_export_payload(format, cx) else {
            self.error_message = Some(
                tr!(
                    "내보낼 데이터가 아직 로드되지 않았습니다.",
                    "No data to export."
                )
                .into(),
            );
            cx.notify();
            return;
        };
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
                        view.status_notice = Some(notice_fmt!(
                            "{label} 내보내기 완료: {path}",
                            "Saved {label} to {path}"
                        ));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        view.error_message = Some(tr_fmt!(
                            "내보내기 실패: {}",
                            "Export failed. {}",
                            err.message
                        ));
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
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        let already_editing_other = self
            .table_state
            .read(cx)
            .delegate()
            .editing_cell
            .as_ref()
            .is_some_and(|ed| ed.row_ix != row_ix || ed.data_col_ix != data_col_ix);
        if already_editing_other && !self.commit_inline_edit(window, cx) {
            return;
        }

        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().selected_cell = Some((row_ix, data_col_ix));
            cx.notify();
        });

        if is_double_click {
            self.begin_edit_cell(row_ix, data_col_ix, window, cx);
        }
    }

    pub fn begin_edit_cell(
        &mut self,
        row_ix: usize,
        data_col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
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
            let Some((row_key, is_insert)) = delegate.row_key_at(row_ix) else {
                return;
            };
            if !is_insert && delegate.staged_deletes.contains(&row_key) {
                return;
            }
            let initial_cell_value = match delegate.cell(row_ix, data_col_ix).0 {
                GridCell::Null => PgCellValue::Null,
                GridCell::Default => PgCellValue::Default,
                GridCell::Text(value) => PgCellValue::Value {
                    value: value.to_owned(),
                },
            };
            let initial_text = match &initial_cell_value {
                PgCellValue::Value { value } => value.clone(),
                PgCellValue::Null | PgCellValue::Default => String::new(),
            };
            (
                ActiveEditCell {
                    expanded: dbgate_core::detect_pg_editor_kind(&meta.type_name).is_temporal()
                        || dbgate_core::detect_pg_editor_kind(&meta.type_name)
                            == dbgate_core::PgEditorKind::Json
                        || dbgate_core::is_long_or_multiline_text(Some(&initial_text), 160),
                    json: dbgate_core::detect_pg_editor_kind(&meta.type_name)
                        == dbgate_core::PgEditorKind::Json,
                    uuid: dbgate_core::classify_pg_type(&meta.type_name)
                        == dbgate_core::PgTypeClass::Uuid,
                    row_ix,
                    row_key,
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
        self.prepare_picker(&active, window, cx);
        if active.expanded {
            self.large_input.update(cx, |input, cx| {
                input.set_value(initial_text, window, cx);
                input.focus(window, cx);
            });
        } else {
            self.inline_input.update(cx, |input, cx| {
                input.set_value(initial_text, window, cx);
                input.focus(window, cx);
            });
        }
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().editing_cell = Some(active);
            table.delegate_mut().selected_cell = Some((row_ix, data_col_ix));
            if let Some(visual_ix) = table.delegate().visual_col_ix_for_data(data_col_ix) {
                table.set_selected_cell(row_ix, visual_ix + 1, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    pub fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return false;
        }
        let new_val = self.editor_value(cx).to_string();
        let candidate = {
            let table = self.table_state.read(cx);
            let Some(active) = table.delegate().editing_cell.as_ref() else {
                return true;
            };
            resolve_inline_text_commit(&active.initial_cell_value, &active.initial_text, &new_val)
        };
        self.commit_inline_edit_value(candidate, window, cx)
    }

    pub fn commit_inline_edit_special(
        &mut self,
        val: PgCellValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        let _ = self.commit_inline_edit_value(val, window, cx);
    }

    fn commit_inline_edit_value(
        &mut self,
        candidate: PgCellValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
                validation_error = Some(tr_fmt!(
                    "열 '{}': NOT NULL 열에는 NULL을 저장할 수 없습니다.",
                    "Column '{}' does not allow NULL.",
                    meta.name
                ));
                return;
            }
            if matches!(candidate, PgCellValue::Default) && !active.can_default {
                validation_error = Some(tr_fmt!(
                    "열 '{}': DEFAULT를 사용할 수 없는 열입니다.",
                    "Column '{}' does not allow DEFAULT.",
                    meta.name
                ));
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
                .rows()
                .iter()
                .find(|r| stable_row_edit_key(r) == active.row_key)
                .cloned()
            {
                let orig_cell = orig_row.cells.get(active.data_col_ix).cloned().flatten();
                let matches_original = match (&orig_cell, &normalized) {
                    (None, PgCellValue::Null) => true,
                    (Some(orig), PgCellValue::Value { value }) => orig == value,
                    _ => false,
                };
                if matches_original {
                    if let Some(cols) = delegate.staged_updates.get_mut(&active.row_key) {
                        cols.remove(&active.col_name);
                        if cols.is_empty() {
                            delegate.staged_updates.remove(&active.row_key);
                            if !delegate.staged_deletes.contains(&active.row_key) {
                                delegate.staged_row_snapshots.remove(&active.row_key);
                            }
                        }
                    }
                } else {
                    delegate
                        .staged_row_snapshots
                        .entry(active.row_key.clone())
                        .or_insert(orig_row);
                    delegate
                        .staged_updates
                        .entry(active.row_key)
                        .or_default()
                        .insert(active.col_name, normalized);
                }
            }
            cx.notify();
        });

        let ok = validation_error.is_none();
        if ok
            && (self
                .inline_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
                || self
                    .large_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                || self.picker.is_some())
        {
            self.picker = None;
            window.focus(&self.table_state.read(cx).focus_handle(cx), cx);
        }
        if let Some(err_msg) = validation_error {
            self.error_message = Some(tr_fmt!(
                "셀 유효성 오류: {err_msg}",
                "Invalid cell value. {err_msg}"
            ));
        } else {
            self.error_message = None;
        }
        cx.notify();
        ok
    }

    fn handle_inline_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.expanded(cx)
            || !self.relations.is_empty()
            || self.pending_cancel_insert.is_some()
            || self.table_state.read(cx).delegate().editing_cell.is_none()
        {
            return false;
        }
        let ime_composing = self
            .inline_input
            .update(cx, |input, cx| input.marked_text_range(window, cx).is_some());
        if ime_composing {
            self.inline_input
                .update(cx, |input, cx| input.unmark_text(window, cx));
        } else {
            let (row_ix, inserts_len) = {
                let d = self.table_state.read(cx).delegate();
                (
                    d.editing_cell.as_ref().map(|e| e.row_ix),
                    d.staged_inserts.len(),
                )
            };
            if let Some(row_ix) = row_ix
                && row_ix < inserts_len
            {
                self.request_cancel_staged_insert(row_ix, window, cx);
            } else {
                self.cancel_inline_edit(window, cx);
            }
        }
        true
    }

    fn cancel_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        window.focus(&self.table_state.read(cx).focus_handle(cx), cx);
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().editing_cell = None;
            cx.notify();
        });
        self.error_message = None;
        cx.notify();
    }

    pub fn is_cancel_insert_dialog_open(&self) -> bool {
        self.pending_cancel_insert.is_some()
    }

    fn staged_insert_has_user_edits(&self, row_ix: usize, cx: &App) -> bool {
        let table = self.table_state.read(cx);
        let d = table.delegate();
        let Some(ins) = d.staged_inserts.get(row_ix) else {
            return false;
        };
        if let Some(active) = d.editing_cell.as_ref()
            && active.row_ix == row_ix
            && self.editor_value(cx).as_str() != active.initial_text.as_str()
        {
            return true;
        }
        match d.staged_insert_initial_values.get(&ins.temp_id) {
            Some(initial) => &ins.values != initial,
            None => ins.values.values().any(|v| match v {
                PgCellValue::Value { value } => !value.is_empty(),
                PgCellValue::Null | PgCellValue::Default => false,
            }),
        }
    }

    fn remove_staged_insert_by_id(
        &mut self,
        temp_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        self.pending_cancel_insert = None;
        self.error_message = None;
        self.table_state.update(cx, |table, cx| {
            let d = table.delegate_mut();
            d.editing_cell = None;
            d.staged_inserts.retain(|r| r.temp_id != temp_id);
            d.staged_insert_initial_values.remove(temp_id);
            if d.total_row_count() == 0 {
                d.selected_cell = None;
            } else if let Some((r, c)) = d.selected_cell
                && r >= d.total_row_count()
            {
                d.selected_cell = Some((d.total_row_count() - 1, c));
            }
            cx.notify();
        });
        window.focus(&self.table_state.read(cx).focus_handle(cx), cx);
        self.status_notice = Some(crate::locale::Notice::new(
            "새 행 생성을 취소했습니다.",
            "Cancelled new row.",
        ));
        cx.notify();
    }

    pub(super) fn request_cancel_staged_insert(
        &mut self,
        row_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(temp_id) = self
            .table_state
            .read(cx)
            .delegate()
            .staged_inserts
            .get(row_ix)
            .map(|r| r.temp_id.clone())
        else {
            return;
        };
        if self.staged_insert_has_user_edits(row_ix, cx) {
            self.pending_cancel_insert = Some(temp_id);
            window.focus(&self.confirm_dialog_focus, cx);
            cx.notify();
        } else {
            self.remove_staged_insert_by_id(&temp_id, window, cx);
        }
    }

    pub fn confirm_cancel_insert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(temp_id) = self.pending_cancel_insert.take() else {
            return;
        };
        self.remove_staged_insert_by_id(&temp_id, window, cx);
    }

    pub fn dismiss_cancel_insert_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_cancel_insert = None;
        let active_expanded = self
            .table_state
            .read(cx)
            .delegate()
            .editing_cell
            .as_ref()
            .map(|e| e.expanded);
        match active_expanded {
            Some(true) => self.large_input.update(cx, |i, cx| i.focus(window, cx)),
            Some(false) => self.inline_input.update(cx, |i, cx| i.focus(window, cx)),
            None => window.focus(&self.table_state.read(cx).focus_handle(cx), cx),
        }
        cx.notify();
    }

    pub fn fill_inline_edit_uuid_v7(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        let generated = dbgate_core::generate_uuid_v7();
        self.set_inline_edit_text(generated, window, cx);
        if self.expanded(cx) {
            self.large_input.update(cx, |i, cx| i.focus(window, cx));
        } else {
            self.inline_input.update(cx, |i, cx| i.focus(window, cx));
        }
    }

    pub fn generate_uuid_v7_for_cell(
        &mut self,
        row_ix: usize,
        data_col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        let is_editable_uuid = {
            let d = self.table_state.read(cx).delegate();
            d.editable
                && d.col_meta.get(data_col_ix).is_some_and(|m| {
                    m.editable
                        && dbgate_core::classify_pg_type(&m.type_name)
                            == dbgate_core::PgTypeClass::Uuid
                })
        };
        if !is_editable_uuid {
            return;
        }
        let generated = dbgate_core::generate_uuid_v7();
        self.begin_edit_cell(row_ix, data_col_ix, window, cx);
        self.commit_inline_edit_special(PgCellValue::Value { value: generated }, window, cx);
        self.status_notice = Some(crate::locale::Notice::new(
            "UUIDv7 값을 자동 생성해 입력했습니다.",
            "Generated and applied a UUIDv7 value.",
        ));
        cx.notify();
    }

    pub fn add_staged_insert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        let mut first_editable_col = 0usize;
        let mut auto_generated_uuid = false;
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
                } else if dbgate_core::classify_pg_type(&col.type_name)
                    == dbgate_core::PgTypeClass::Uuid
                    && !col.nullable
                    && !col.is_foreign_key
                {
                    values.insert(
                        col.name.clone(),
                        PgCellValue::Value {
                            value: dbgate_core::generate_uuid_v7(),
                        },
                    );
                    auto_generated_uuid = true;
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
                .staged_insert_initial_values
                .insert(temp_id.clone(), values.clone());
            delegate
                .staged_inserts
                .insert(0, StagedInsertRow { temp_id, values });
            table.scroll_to_row(0, cx);
            cx.notify();
        });
        if auto_generated_uuid {
            self.status_notice = Some(crate::locale::Notice::new(
                "새 행의 필수 UUID 열에 UUIDv7을 자동 생성했습니다.",
                "Auto-generated UUIDv7 for required UUID column(s).",
            ));
        }
        self.begin_edit_cell(0, first_editable_col, window, cx);
        cx.notify();
    }

    pub fn toggle_row_delete(
        &mut self,
        row_key: &str,
        is_insert: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        let editing_other_row = {
            let table = self.table_state.read(cx);
            let d = table.delegate();
            d.editing_cell.as_ref().is_some_and(|ed| {
                d.row_key_at(ed.row_ix)
                    .is_none_or(|(k, ins)| k != row_key || ins != is_insert)
            })
        };
        if editing_other_row && !self.commit_inline_edit(window, cx) {
            return;
        }
        if is_insert {
            let insert_ix = self
                .table_state
                .read(cx)
                .delegate()
                .staged_inserts
                .iter()
                .position(|r| r.temp_id == row_key);
            if let Some(ix) = insert_ix {
                self.request_cancel_staged_insert(ix, window, cx);
            }
            return;
        }
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.editing_cell = None;
            if delegate.staged_deletes.contains(row_key) {
                delegate.staged_deletes.remove(row_key);
                if !delegate.staged_updates.contains_key(row_key) {
                    delegate.staged_row_snapshots.remove(row_key);
                }
            } else {
                if let Some(orig_row) = delegate
                    .rows()
                    .iter()
                    .find(|r| stable_row_edit_key(r) == row_key)
                    .cloned()
                {
                    delegate
                        .staged_row_snapshots
                        .entry(row_key.to_string())
                        .or_insert(orig_row);
                }
                delegate.staged_deletes.insert(row_key.to_string());
            }
            cx.notify();
        });
        cx.notify();
    }

    pub fn toggle_row_delete_at(
        &mut self,
        visual_row_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .table_state
            .read(cx)
            .delegate()
            .row_key_at(visual_row_ix);
        if let Some((row_key, is_insert)) = target {
            self.toggle_row_delete(&row_key, is_insert, window, cx);
        }
    }

    pub fn discard_changes(&mut self, cx: &mut Context<Self>) {
        if self.applying || self.db_switching || self.loading || self.pending_post_apply_reload {
            return;
        }
        self.table_state.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.editing_cell = None;
            delegate.staged_updates.clear();
            delegate.staged_deletes.clear();
            delegate.staged_inserts.clear();
            delegate.staged_insert_initial_values.clear();
            delegate.staged_row_snapshots.clear();
            cx.notify();
        });
        self.pending_cancel_insert = None;
        self.error_message = None;
        self.status_notice = Some(crate::locale::Notice::new(
            "보류 중인 변경 사항을 모두 취소했습니다.",
            "Discarded all pending changes.",
        ));
        cx.notify();
    }

    pub fn apply_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying
            || self.loading
            || self.pending_post_apply_reload
            || self.db_switching
            || self.disconnected
        {
            return;
        }
        if !self.commit_inline_edit(window, cx) {
            return;
        }
        let (validated, submitted_updates, submitted_deletes, submitted_insert_ids) = {
            let table = self.table_state.read(cx);
            let delegate = table.delegate();
            if delegate.dirty_change_count() == 0 {
                return;
            }
            let pk_cols = delegate
                .data
                .as_ref()
                .map(|d| d.primary_key_columns.as_slice())
                .unwrap_or(&[]);
            let raw = build_pg_table_changes_input(
                &self.schema,
                &self.table_name,
                delegate.identity_mode,
                pk_cols,
                &delegate.col_meta,
                delegate.rows(),
                &delegate.staged_row_snapshots,
                &delegate.staged_updates,
                &delegate.staged_deletes,
                &delegate.staged_inserts,
            );
            let submitted_updates =
                build_effective_updates(&delegate.staged_updates, &delegate.staged_deletes);
            let submitted_deletes = delegate.staged_deletes.clone();
            let submitted_insert_ids: HashSet<String> = delegate
                .staged_inserts
                .iter()
                .map(|ins| ins.temp_id.clone())
                .collect();
            (
                validate_and_normalize_table_changes(&delegate.col_meta, &raw),
                submitted_updates,
                submitted_deletes,
                submitted_insert_ids,
            )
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
                self.error_message = Some(tr_fmt!(
                    "적용 전 유효성 검증 실패: {msg}",
                    "Validation failed. {msg}"
                ));
                cx.notify();
                return;
            }
        };

        self.applying = true;
        self.error_message = None;
        self.status_notice = Some(crate::locale::Notice::new(
            "변경 사항을 트랜잭션으로 적용하는 중...",
            "Applying changes in a transaction...",
        ));
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().locked = true;
            table.delegate_mut().editing_cell = None;
            cx.notify();
        });
        cx.notify();

        let expected_gen = self.session_generation;
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .pg_apply_table_changes_in_database(&conn_id, expected_db.as_deref(), changes)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.applying = false;
                view.sync_delegate_lock(cx);

                if view.session_generation != expected_gen {
                    cx.notify();
                    return;
                }

                match result {
                    Ok(res) => {
                        view.table_state.update(cx, |table, cx| {
                            let d = table.delegate_mut();
                            d.editing_cell = None;
                            for (row_key, cols) in &submitted_updates {
                                if let Some(staged_cols) = d.staged_updates.get_mut(row_key) {
                                    for (col_name, submitted_val) in cols {
                                        if staged_cols.get(col_name) == Some(submitted_val) {
                                            staged_cols.remove(col_name);
                                        }
                                    }
                                    if staged_cols.is_empty() {
                                        d.staged_updates.remove(row_key);
                                    }
                                }
                            }
                            for row_key in &submitted_deletes {
                                d.staged_deletes.remove(row_key);
                                d.staged_updates.remove(row_key);
                            }
                            d.staged_inserts
                                .retain(|ins| !submitted_insert_ids.contains(&ins.temp_id));
                            d.staged_insert_initial_values
                                .retain(|id, _| !submitted_insert_ids.contains(id));
                            d.staged_row_snapshots.retain(|k, _| {
                                d.staged_updates.contains_key(k) || d.staged_deletes.contains(k)
                            });
                            cx.notify();
                        });
                        view.error_message = None;
                        view.status_notice = Some(notice_fmt!(
                            "트랜잭션 적용 완료: 수정 {} · 추가 {} · 삭제 {} ({} ms)",
                            "Committed · {} updated · {} inserted · {} deleted ({} ms)",
                            res.updated,
                            res.inserted,
                            res.deleted,
                            res.elapsed_ms
                        ));
                        view.pending_post_apply_reload = true;
                        view.sync_delegate_lock(cx);
                        view.reload_data(window, cx);
                    }
                    Err(err) => {
                        view.error_message = Some(tr_fmt!(
                            "변경 사항 적용 실패: {}",
                            "Could not apply changes. {}",
                            err.message
                        ));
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
        let data_px = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
        let header_row_h = (data_px * 2.0 + 20.0).round().max(46.0);
        let data_row_h = (data_px * 1.45 + 15.0).round().max(30.0);
        let dirty_count = self.dirty_count(cx);
        let (
            editable,
            read_only_reason,
            selected_cell,
            is_editing,
            col_meta_snapshot,
            has_custom_columns,
        ) = {
            let table = self.table_state.read(cx);
            let d = table.delegate();
            (
                d.editable,
                d.read_only_reason.clone(),
                d.selected_cell,
                d.editing_cell.is_some(),
                d.col_meta.clone(),
                d.has_custom_column_order(),
            )
        };
        let allow_all = self.backend.is_mock();
        let where_draft = self.where_input.read(cx).value().to_string();
        let quick_draft = self.filter_input.read(cx).value().to_string();
        let where_active = !self.applied_where_clause.trim().is_empty();
        let quick_active = !self.applied_quick_filter.trim().is_empty();
        let where_has_unapplied_edit = where_draft.trim() != self.applied_where_clause.trim();
        let has_any_active_filter = where_active || quick_active;

        let page_range_label = format_page_range_label(
            self.shown_rows,
            self.offset,
            self.total_rows,
            self.has_more,
            self.truncated,
            self.truncation_reason,
        );
        let controls_locked = self.applying || self.db_switching || self.disconnected;
        let edit_locked = controls_locked || self.loading || self.pending_post_apply_reload;
        let discard_disabled =
            self.applying || self.db_switching || self.loading || self.pending_post_apply_reload;
        let export_disabled = self.export_disabled();
        let refresh_disabled = controls_locked
            || (self.view_mode == GridViewMode::Data && self.loading)
            || (self.view_mode == GridViewMode::Ddl && self.ddl_loading);

        v_flex()
            .size_full().relative()
            .bg(palette.canvas)
            .capture_action(cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                if this.handle_inline_escape(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &gpui_component::dialog::Cancel, window, cx| {
                if this.handle_inline_escape(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if this.pending_cancel_insert.is_some() {
                    if this.handle_cancel_insert_modal_key(event, window, cx) {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    return;
                }
                if this.expanded(cx) {
                    if this.handle_escape_key(event, window, cx) {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    return;
                }
                if !this.relations.is_empty() {
                    if this.handle_relation_modal_key(event, window, cx) {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    return;
                }
                if this.handle_filter_key(event, window, cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if this.handle_escape_key(event, window, cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if matches!(event.keystroke.key.as_str(), "enter" | "f2")
                    && !event.keystroke.modifiers.modified()
                    && !is_editing
                    && !this.applying
                    && !this.loading
                    && !this.pending_post_apply_reload
                    && !this.db_switching
                    && !this.disconnected
                    && this.view_mode == GridViewMode::Data
                    && let Some((row_ix, col_ix)) = selected_cell
                {
                    let filter_focused = this
                        .filter_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                        || this
                            .where_input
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
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child(format!(
                                        "{}.{} ({})",
                                        self.schema,
                                        self.table_name,
                                        if self.kind == "view" {
                                            tr!("뷰", "View")
                                        } else {
                                            tr!("테이블", "Table")
                                        }
                                    )),
                            )
                            .when(self.is_production, |row| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.prod_bg)
                                        .border_1()
                                        .border_color(palette.prod_fg.opacity(0.45))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.prod_fg)
                                        .child(tr!("▲ 운영", "▲ Production")),
                                )
                            })
                            .when(!self.disconnected && self.reconnect_required, |row| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.dirty_bg)
                                        .border_1()
                                        .border_color(palette.dirty_border)
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.dirty_fg)
                                        .child(tr!("재연결 필요", "Reconnect required")),
                                )
                            })
                            .child(
                                h_flex()
                                    .p(px(2.))
                                    .rounded(px(6.))
                                    .bg(palette.canvas)
                                    .border_1()
                                    .border_color(palette.line)
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .id("mode-data")
                                            .px(px(9.))
                                            .py(px(3.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .bg(if self.view_mode == GridViewMode::Data {
                                                palette.control
                                            } else {
                                                Hsla::transparent_black()
                                            })
                                            .text_color(if self.view_mode == GridViewMode::Data {
                                                palette.text
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(tr!("데이터", "Data"))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.view_mode = GridViewMode::Data;
                                                    cx.notify();
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("mode-ddl")
                                            .px(px(9.))
                                            .py(px(3.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .bg(if self.view_mode == GridViewMode::Ddl {
                                                palette.control
                                            } else {
                                                Hsla::transparent_black()
                                            })
                                            .text_color(if self.view_mode == GridViewMode::Ddl {
                                                palette.text
                                            } else {
                                                palette.text_muted
                                            })
                                            .child("DDL")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    this.view_mode = GridViewMode::Ddl;
                                                    this.load_ddl_if_needed(window, cx);
                                                    cx.notify();
                                                }),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(if self.disconnected {
                                        tr!("연결 끊김", "Disconnected").to_string()
                                    } else if self.db_switching {
                                        tr!("DB 전환 중...", "Switching database...").to_string()
                                    } else if self.view_mode == GridViewMode::Ddl {
                                        if self.ddl_loading {
                                            tr!("DDL 로딩 중...", "Loading DDL...").to_string()
                                        } else {
                                            match self.ddl_elapsed_ms {
                                                Some(ms) => format!("DDL · {ms} ms"),
                                                None => tr!("DDL 로딩 중...", "Loading DDL...").to_string(),
                                            }
                                        }
                                    } else if self.loading {
                                        tr!("로딩 중...", "Loading...").to_string()
                                    } else {
                                        format!("{page_range_label} · {} ms", self.elapsed_ms)
                                    }),
                            )
                            .when(self.view_mode == GridViewMode::Data, |row| {
                                row.child(super::transfer::menus(cx,export_disabled,selected_cell.is_some(),true,Self::transfer))
                            })
                            .when(editable && self.view_mode == GridViewMode::Data, |this| {
                                this.child(
                                    Button::new("add-row")
                                        .label(tr!("+ 행 추가", "+ Add row"))
                                        .small()
                                        .disabled(edit_locked)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_staged_insert(window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("refresh-grid")
                                    .label(tr!("새로고침", "Refresh"))
                                    .small()
                                    .disabled(refresh_disabled)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_current_view(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("open-in-sql-tab")
                                    .label(tr!("SQL 탭으로 열기", "Open in SQL tab"))
                                    .small()
                                    .when(dirty_count == 0, |b| b.primary())
                                    .disabled(self.disconnected)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let sql = if this.view_mode == GridViewMode::Ddl {
                                            this.ddl_input.read(cx).value().to_string()
                                        } else {
                                            let cols = this.table_state.read(cx).delegate().col_meta.clone();
                                            build_open_in_sql_query(
                                                &this.schema,
                                                &this.table_name,
                                                (!this.applied_where_clause.trim().is_empty())
                                                    .then_some(this.applied_where_clause.as_str()),
                                                (!this.applied_quick_filter.trim().is_empty())
                                                    .then_some(this.applied_quick_filter.as_str()),
                                                &cols,
                                                &this.active_sort,
                                                this.page_size.as_limit().unwrap_or(100),
                                            )
                                        };
                                        if !sql.trim().is_empty() {
                                            cx.emit(PgDataGridEvent::OpenInSqlTab {
                                                connection_id: this.connection_id.clone(),
                                                sql,
                                            });
                                        }
                                    })),
                            ),
                    ),
            )
            .when(!self.disconnected && self.reconnect_required, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .bg(palette.dirty_bg)
                        .border_b_1()
                        .border_color(palette.dirty_border)
                        .text_xs()
                        .text_color(palette.dirty_fg)
                        .child(tr!("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요.", "Connection settings changed. Reconnect to use the new server.")),
                )
            })
            .when(
                !self.disconnected
                    && !self.loading
                    && !self.applying
                    && self.pending_post_apply_reload,
                |this| {
                    this.child(
                        div()
                            .px_3()
                            .py_1p5()
                            .bg(palette.dirty_bg)
                            .border_b_1()
                            .border_color(palette.dirty_border)
                            .text_xs()
                            .text_color(palette.dirty_fg)
                            .child(tr!("적용 후 최신 데이터를 다시 불러온 뒤 내보낼 수 있습니다.", "Reload the latest data after applying changes before exporting.")),
                    )
                },
            )
            .when(self.disconnected, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .bg(palette.prod_bg)
                        .border_b_1()
                        .border_color(palette.prod_fg.opacity(0.4))
                        .text_xs()
                        .text_color(palette.prod_fg)
                        .child(tr!("서버 연결이 끊어졌습니다. 저장되지 않은 편집 내용은 검토·내보내기·취소(Discard)를 위해 안전하게 유지됩니다.", "Disconnected. Your unsaved edits are available for review, export or discard.")),
                )
            })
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
                            .child(tr_fmt!("읽기 전용: {reason}", "Read only · {reason}")),
                    )
                },
            )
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
                                        .child(tr_fmt!("{dirty_count}건 변경 대기 중 · Apply로 트랜잭션 커밋 또는 Discard로 취소", "{dirty_count} pending · Apply to commit or discard changes"
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("discard-changes")
                                        .label(tr!("변경 취소 (Discard)", "Discard"))
                                        .small()
                                        .ghost()
                                        .disabled(discard_disabled)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.discard_changes(cx);
                                            window.focus(
                                                &this.table_state.read(cx).focus_handle(cx),
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("apply-changes")
                                        .label(if self.applying {
                                            tr!("적용 중...", "Applying...").to_string()
                                        } else {
                                            tr_fmt!("적용 (Apply {dirty_count})", "Apply ({dirty_count})")
                                        })
                                        .small()
                                        .primary()
                                        .disabled(edit_locked)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_changes(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .when(self.view_mode == GridViewMode::Data, |this| {
                let owner_cols = cx.weak_entity();
                let owner_ops = cx.weak_entity();
                let owner_hist = cx.weak_entity();
                let cols_for_menu = col_meta_snapshot.clone();
                let history_for_menu = self.where_history.clone();
                let mono_font = cx.theme().mono_font_family.clone();
                let suggestions_popup = self.render_where_suggestions(cx);

                let where_prefix = div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(3.))
                    .font_family(mono_font.clone())
                    .text_size(px(10.5))
                    .font_weight(FontWeight::BOLD)
                    .bg(if where_active {
                        palette.accent_blue_bg
                    } else {
                        palette.control
                    })
                    .text_color(if where_active {
                        palette.accent_blue
                    } else {
                        palette.text_muted
                    })
                    .child("WHERE");

                let where_clear_btn = (!where_draft.is_empty()).then(|| {
                    Button::new("clear-where-btn")
                        .icon(IconName::Close)
                        .text()
                        .xsmall()
                        .tab_stop(false)
                        .disabled(controls_locked)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_where_filter(window, cx);
                        }))
                });

                let quick_clear_btn = (!quick_draft.is_empty()).then(|| {
                    Button::new("clear-quick-filter-btn")
                        .icon(IconName::Close)
                        .text()
                        .xsmall()
                        .tab_stop(false)
                        .disabled(controls_locked)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_quick_filter(window, cx);
                        }))
                });

                let mut where_field = Input::new(&self.where_input)
                    .small()
                    .prefix(where_prefix);
                if let Some(btn) = where_clear_btn {
                    where_field = where_field.suffix(btn);
                }

                let mut quick_field = Input::new(&self.filter_input)
                    .small()
                    .prefix(
                        div()
                            .id("run-quick-search-icon")
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .child(Icon::new(IconName::Search).xsmall().text_color(
                                if quick_active {
                                    palette.accent_blue
                                } else {
                                    palette.text_muted
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.run_quick_filter(window, cx);
                                }),
                            ),
                    );
                if let Some(btn) = quick_clear_btn {
                    quick_field = quick_field.suffix(btn);
                }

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
                                // DataGrip-style SQL WHERE bar with floating autocomplete
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(240.))
                                        .relative()
                                        .font_family(mono_font.clone())
                                        .child(where_field)
                                        .children(suggestions_popup),
                                )
                                .child(
                                    Button::new("apply-where-btn")
                                        .label(tr!("적용", "Apply"))
                                        .small()
                                        .when(where_has_unapplied_edit, |b| b.primary())
                                        .disabled(controls_locked)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_where_filter(window, cx);
                                        })),
                                )
                                .when(!cols_for_menu.is_empty(), |row| {
                                    let mono_col = mono_font.clone();
                                    let mono_op = mono_font.clone();
                                    row.child(
                                        Button::new("where-insert-col")
                                            .label(tr!("열 ▾", "Col ▾"))
                                            .small()
                                            .disabled(controls_locked)
                                            .dropdown_menu_with_anchor(
                                                Anchor::TopLeft,
                                                move |mut menu, _, _| {
                                                    menu = menu
                                                        .scrollable(true)
                                                        .max_h(px(320.))
                                                        .min_w(px(230.))
                                                        .label(tr!(
                                                            "열 이름 삽입",
                                                            "Insert column"
                                                        ));
                                                    for col in &cols_for_menu {
                                                        let name = col.name.clone();
                                                        let name_disp = col.name.clone();
                                                        let ty_disp = col.type_name.clone();
                                                        let is_pk = col.is_primary_key;
                                                        let is_fk = col.is_foreign_key;
                                                        let mono = mono_col.clone();
                                                        let owner = owner_cols.clone();
                                                        menu = menu.item(
                                                            PopupMenuItem::element(move |_, cx| {
                                                                let p = DbGatePalette::for_cx(cx);
                                                                h_flex()
                                                                    .w_full()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_3()
                                                                    .child(
                                                                        h_flex()
                                                                            .items_center()
                                                                            .gap_1()
                                                                            .child(
                                                                                div()
                                                                                    .font_family(
                                                                                        mono.clone(),
                                                                                    )
                                                                                    .text_xs()
                                                                                    .font_weight(
                                                                                        FontWeight::MEDIUM,
                                                                                    )
                                                                                    .text_color(
                                                                                        p.text,
                                                                                    )
                                                                                    .child(
                                                                                        name_disp
                                                                                            .clone(),
                                                                                    ),
                                                                            )
                                                                            .when(is_pk, |r| {
                                                                                r.child(
                                                                                    div()
                                                                                        .px(px(3.))
                                                                                        .rounded(
                                                                                            px(3.),
                                                                                        )
                                                                                        .bg(p.dirty_bg)
                                                                                        .text_color(
                                                                                            p.pk_fg,
                                                                                        )
                                                                                        .text_size(
                                                                                            px(9.5),
                                                                                        )
                                                                                        .font_weight(
                                                                                            FontWeight::BOLD,
                                                                                        )
                                                                                        .child("PK"),
                                                                                )
                                                                            })
                                                                            .when(is_fk, |r| {
                                                                                r.child(
                                                                                    div()
                                                                                        .px(px(3.))
                                                                                        .rounded(
                                                                                            px(3.),
                                                                                        )
                                                                                        .bg(p.pg_badge_bg)
                                                                                        .text_color(
                                                                                            p.fk_fg,
                                                                                        )
                                                                                        .text_size(
                                                                                            px(9.5),
                                                                                        )
                                                                                        .font_weight(
                                                                                            FontWeight::BOLD,
                                                                                        )
                                                                                        .child("FK"),
                                                                                )
                                                                            }),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(10.5))
                                                                            .text_color(
                                                                                p.text_muted,
                                                                            )
                                                                            .child(ty_disp.clone()),
                                                                    )
                                                            })
                                                            .on_click(move |_, window, cx| {
                                                                let _ = owner.update(
                                                                    cx,
                                                                    |view, cx| {
                                                                        view.insert_where_column(
                                                                            &name, window, cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                        );
                                                    }
                                                    menu
                                                },
                                            ),
                                    )
                                    .child(
                                        Button::new("where-insert-op")
                                            .label(tr!("연산자 ▾", "Ops ▾"))
                                            .small()
                                            .disabled(controls_locked)
                                            .dropdown_menu_with_anchor(
                                                Anchor::TopLeft,
                                                move |mut menu, _, _| {
                                                    menu = menu
                                                        .scrollable(true)
                                                        .max_h(px(340.))
                                                        .min_w(px(250.))
                                                        .label(tr!(
                                                            "SQL 연산자 삽입",
                                                            "Insert SQL operator"
                                                        ));
                                                    for snip in operator_menu_snippets() {
                                                        if snip.separator_before {
                                                            menu = menu.separator();
                                                        }
                                                        let label = snip.label;
                                                        let detail = snip.detail;
                                                        let insert = snip.insert;
                                                        let back = snip.cursor_back_chars;
                                                        let mono = mono_op.clone();
                                                        let owner = owner_ops.clone();
                                                        menu = menu.item(
                                                            PopupMenuItem::element(move |_, cx| {
                                                                let p = DbGatePalette::for_cx(cx);
                                                                h_flex()
                                                                    .w_full()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_3()
                                                                    .child(
                                                                        div()
                                                                            .font_family(
                                                                                mono.clone(),
                                                                            )
                                                                            .text_xs()
                                                                            .font_weight(
                                                                                FontWeight::SEMIBOLD,
                                                                            )
                                                                            .text_color(p.text)
                                                                            .child(label),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(10.5))
                                                                            .text_color(
                                                                                p.text_muted,
                                                                            )
                                                                            .child(detail),
                                                                    )
                                                            })
                                                            .on_click(move |_, window, cx| {
                                                                let _ = owner.update(
                                                                    cx,
                                                                    |view, cx| {
                                                                        view.insert_where_snippet(
                                                                            &insert, back, window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                        );
                                                    }
                                                    menu
                                                },
                                            ),
                                    )
                                })
                                .when(!history_for_menu.is_empty(), |row| {
                                    let mono_hist = mono_font.clone();
                                    row.child(
                                        Button::new("where-history-menu")
                                            .label(tr!("최근 ▾", "Recent ▾"))
                                            .small()
                                            .disabled(controls_locked)
                                            .dropdown_menu_with_anchor(
                                                Anchor::TopLeft,
                                                move |mut menu, _, _| {
                                                    menu = menu
                                                        .scrollable(true)
                                                        .max_h(px(260.))
                                                        .min_w(px(280.))
                                                        .max_w(px(460.))
                                                        .label(tr!(
                                                            "최근 WHERE 조건",
                                                            "Recent WHERE clauses"
                                                        ));
                                                    for entry in &history_for_menu {
                                                        let clause = entry.clone();
                                                        let preview =
                                                            truncate_menu_preview(entry, 56);
                                                        let mono = mono_hist.clone();
                                                        let owner = owner_hist.clone();
                                                        menu = menu.item(
                                                            PopupMenuItem::element(move |_, cx| {
                                                                let p = DbGatePalette::for_cx(cx);
                                                                div()
                                                                    .font_family(mono.clone())
                                                                    .text_xs()
                                                                    .text_color(p.text)
                                                                    .truncate()
                                                                    .child(preview.clone())
                                                            })
                                                            .on_click(move |_, window, cx| {
                                                                let _ = owner.update(
                                                                    cx,
                                                                    |view, cx| {
                                                                        view.set_where_text_and_apply(
                                                                            clause.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                        );
                                                    }
                                                    menu
                                                },
                                            ),
                                    )
                                })
                                .child(div().h(px(16.)).w(px(1.)).bg(palette.line))
                                .child(div().w(px(175.)).child(quick_field))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .when(has_custom_columns, |row| {
                                            row.child(
                                                Button::new("pg-reset-col-order")
                                                    .label(tr!("열 초기화", "Reset columns"))
                                                    .small()
                                                    .ghost()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.reset_column_order(cx);
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new("pg-prev-page")
                                                .label(tr!("← 이전", "← Previous"))
                                                .small()
                                                .disabled(
                                                    controls_locked
                                                        || self.loading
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
                                                .small()
                                                .disabled(controls_locked)
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    if !this.guard_reload_for_dirty_state(window, cx)
                                                    {
                                                        return;
                                                    }
                                                    let mut req = this.current_query();
                                                    req.page_size = req.page_size.next(allow_all);
                                                    req.offset = 0;
                                                    this.reload_data_with_query(req, window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("pg-next-page")
                                                .label(tr!("다음 →", "Next →"))
                                                .small()
                                                .disabled(
                                                    controls_locked
                                                        || self.loading
                                                        || !self.has_more
                                                        || self.page_size.as_limit().is_none(),
                                                )
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.go_next_page(window, cx);
                                                })),
                                        ),
                                ),
                        )
                        .when(
                            !self.active_sort.is_empty()
                                || has_any_active_filter
                                || self.status_notice.is_some(),
                            |bar| {
                                bar.child(
                                    h_flex()
                                        .px_3()
                                        .pb_1p5()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .items_center()
                                        .when(has_any_active_filter, |row| {
                                            row.child(
                                                h_flex()
                                                    .px_2()
                                                    .py(px(2.))
                                                    .gap_1()
                                                    .rounded(px(4.))
                                                    .bg(palette.accent_blue_bg)
                                                    .text_color(palette.accent_blue)
                                                    .text_size(px(11.))
                                                    .child(tr!("필터 적용 중", "Filter active"))
                                                    .child(
                                                        div()
                                                            .id("clear-all-filters")
                                                            .cursor_pointer()
                                                            .px(px(2.))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child(tr!("초기화 ×", "Reset ×"))
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.clear_all_filters(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                ),
                                                            ),
                                                    ),
                                            )
                                        })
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
                                                    .child(tr_fmt!(
                                                        "정렬: {} {arrow}",
                                                        "Sort by {} {arrow}",
                                                        s.column
                                                    ))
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
                                        .when_some(
                                            self.status_notice.as_ref().map(|n| n.text().to_owned()),
                                            |row, msg| {
                                                row.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(palette.success_fg)
                                                        .child(msg),
                                                )
                                            },
                                        ),
                                )
                            },
                        ),
                )
            })
            .when(
                self.view_mode == GridViewMode::Data
                    && (self.has_more || self.truncated),
                |this| {
                    let msg = if self.truncation_reason!=Some(TruncationReason::Bytes) {
                        tr!("현재 페이지의 행만 표시합니다. 다음 페이지로 이동하거나 표시할 행 수를 변경하세요.", "Showing one page. Select Next or increase the row limit to see more.")
                    } else if self.shown_rows == 0 {
                        tr!("첫 번째 행이 4 MiB 미리보기 용량 한도를 초과하여 행을 표시하지 못했습니다. 필터 또는 SQL 편집기에서 필요한 열만 조회하세요.", "The first row exceeds 4 MiB. Filter the rows or query fewer columns in the SQL editor.")
                    } else {
                        tr!("응답 데이터가 4 MiB 미리보기 용량 한도에 도달하여 나머지 행이 생략되었습니다.", "Preview limited to 4 MiB. Additional rows are hidden.")
                    };
                    this.child(
                        div()
                            .px_3()
                            .py_1p5()
                            .bg(palette.dirty_bg)
                            .border_b_1()
                            .border_color(palette.dirty_border)
                            .text_color(palette.dirty_fg)
                            .text_xs()
                            .child(msg),
                    )
                },
            )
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
            .child(div().flex_1().min_h_0().w_full().child(match self.view_mode {
                GridViewMode::Data => DataTable::new(&self.table_state)
                    .header_row_height(px(header_row_h))
                    .stripe(true)
                    .bordered(false)
                    .with_size(Size::Size(px(data_row_h)))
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
            .when(self.view_mode == GridViewMode::Data, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .bg(palette.canvas)
                        .border_t_1()
                        .border_color(palette.line)
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child(tr!("⌘F WHERE · ⇧⌘F 검색 · ⌘N 행 추가 · 셀 우클릭/⌥⌘F 필터 · ⌘클릭/⌘↓ PK·FK 이동 · ⌘⌫ 삭제 · ⌘↵ 저장", "⌘F WHERE · ⇧⌘F Search · ⌘N Add row · Right-click/⌥⌘F Filter · ⌘Click/⌘↓ PK·FK jump · ⌘⌫ Delete · ⌘↵ Save")),
                )
            })
            .when_some(self.render_dialog(cx), |root, dialog| root.child(dialog))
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

#[cfg(test)]
mod tests {
    use super::PgDataGridView;
    use crate::backend::mock::MockBackend;
    use crate::backend::{DbGateBackend, PgSortDirection};
    use crate::tokio_bridge::TokioBridge;
    use gpui::EntityInputHandler as _;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[gpui::test]
    fn multi_column_sort_caps_at_three_and_escape_preserves_editor_during_ime_preedit(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        for col in ["id", "order_no", "status", "amount_krw"] {
            vcx.update(|window, cx| {
                grid.update(cx, |g, cx| {
                    g.apply_column_sort(col.into(), Some(PgSortDirection::Asc), window, cx);
                });
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let active_cols: Vec<String> = vcx.update(|_, cx| {
            grid.read(cx)
                .active_sort
                .iter()
                .map(|s| s.column.clone())
                .collect()
        });
        assert_eq!(active_cols, vec!["amount_krw", "status", "order_no"]);

        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 1, window, cx);
            });
        });
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| {
                grid.read(cx)
                    .table_state()
                    .read(cx)
                    .delegate()
                    .editing_cell
                    .is_some()
            }),
            "editing_cell must be active before IME preedit"
        );
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.inline_input.update(cx, |input, cx| {
                    input.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| {
                grid.read(cx)
                    .table_state()
                    .read(cx)
                    .delegate()
                    .editing_cell
                    .is_some()
            }),
            "first Escape during IME preedit must keep inline editor open"
        );
        assert!(vcx.update(|window, cx| {
            let input = grid.read(cx).inline_input.clone();
            input.update(cx, |input, cx| input.marked_text_range(window, cx).is_none())
        }));

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            grid.read(cx)
                .table_state()
                .read(cx)
                .delegate()
                .editing_cell
                .is_none()
        }));
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    }
}
