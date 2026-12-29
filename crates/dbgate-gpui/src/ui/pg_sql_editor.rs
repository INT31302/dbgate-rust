use crate::backend::{
    CommandError, DbGateBackend, ExplainMode, ExportFormat, PgExplainPlan, PgQueryResult,
    PgSchemaCatalog, QueryResult, ScriptExecutionResult, SqlStatement, StatementExecutionOutcome,
    StatementExecutionStatus, char_pos_to_byte_offset, format_sql, format_sql_selection,
    is_offset_in_comment_or_string, is_potentially_mutating_sql, offset_to_line_col,
    resolve_statement_at_cursor, split_sql_statements, summarize_sql_preview,
};
use crate::export_flow::{prepare_pg_query_export, save_export_with_dialog};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use crate::ui::pg_explain_view::{ExplainViewMode, render_explain_panel};
use crate::ui::sql_lang::{
    SharedPgCatalog, SqlCompletionProvider, SqlHoverProvider,
    collect_editor_diagnostics_with_statements, compute_sql_completions_with_trigger,
    sql_completion_trigger_range,
};
use dbgate_core::format_cell_display;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{
    Editor, EditorState, GutterDecoration, GutterDecorationCollection, LineDecoration,
    LineDecorationCollection, LineDecorationProvider, RopeExt as _, default_context_menu,
};
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use gpui_component::resizable::{resizable_panel, v_resizable};
use gpui_component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_component::{ActiveTheme, Disableable, Sizable, Size, h_flex, v_flex};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

actions!(
    pg_sql_editor,
    [
        RunCurrentSql,
        RunAllSql,
        FormatSql,
        TriggerSqlCompletions,
        ExplainCurrentSql,
        ExplainAnalyzeCurrentSql
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PgRebindTarget {
    pub connection_id: String,
    pub label: String,
    pub is_production: bool,
    pub reconnect_required: bool,
}

#[derive(Clone, Debug)]
pub enum PgSqlEditorEvent {
    BackendError {
        connection_id: String,
        error: CommandError,
    },
    RequestRebindSession {
        target_connection_id: String,
    },
}

/// Resolved execution target for `⌘+Enter` (`execute_sql`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlExecutionTarget {
    /// Non-whitespace selection runs first (single or multi-statement).
    Selection {
        sql: String,
        byte_range: Range<usize>,
        statement_count: usize,
    },
    /// Statement under the cursor (or the lone statement in a 1-statement buffer).
    CurrentStatement {
        statement: SqlStatement,
        total_statements: usize,
    },
    /// Buffer has 2+ statements and the cursor sits on a blank line or detached comment.
    NoStatementAtCursor { total_statements: usize },
    /// Buffer contains no executable SQL statements.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultTabSelection {
    Summary,
    Statement(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorLocation {
    pub statement_index: usize,
    pub editor_byte_range: Range<usize>,
    pub editor_jump_byte: usize,
    pub editor_line: usize,
    pub editor_col: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveLineBand {
    rows: Range<usize>,
    is_error: bool,
}

struct StatementLineBandProvider {
    band: Rc<RefCell<Option<ActiveLineBand>>>,
}

impl LineDecorationProvider for StatementLineBandProvider {
    fn line_decorations(&self, visible_rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let Some(band) = self.band.borrow().clone() else {
            return Vec::new();
        };
        let palette = DbGatePalette::for_cx(cx);
        let color = if band.is_error {
            palette
                .prod_fg
                .opacity(if palette.is_dark { 0.12 } else { 0.09 })
        } else {
            palette
                .accent_blue
                .opacity(if palette.is_dark { 0.08 } else { 0.06 })
        };
        let start = band.rows.start.max(visible_rows.start);
        let end = band.rows.end.min(visible_rows.end);
        (start..end)
            .map(|row| LineDecoration::new(row).with_background(color))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DecorationSignature {
    active_range: Option<Range<usize>>,
    error_range: Option<Range<usize>>,
    band: Option<ActiveLineBand>,
    is_dark: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiagnosticSignature {
    sql: SharedString,
    server_error: Option<(Range<usize>, String)>,
    server_version_num: Option<u32>,
    catalog_fn_count: usize,
    english: bool,
}

#[derive(Clone, Debug)]
struct PendingExplainConfirm {
    sql: String,
    preview: String,
    is_mutating: bool,
    is_production: bool,
}

#[derive(Clone, Debug)]
struct ExecutedScriptState {
    script: Arc<ScriptExecutionResult>,
    /// Starting UTF-8 byte offset in the editor buffer for the executed slice.
    base_byte_offset: usize,
    /// 1-based starting line in the editor buffer for the executed slice.
    base_line: usize,
}

impl ExecutedScriptState {
    fn editor_line_range(&self, outcome: &StatementExecutionOutcome) -> (usize, usize) {
        let offset = self.base_line.saturating_sub(1);
        (outcome.start_line + offset, outcome.end_line + offset)
    }

    fn editor_byte_range(&self, outcome: &StatementExecutionOutcome) -> Range<usize> {
        (self.base_byte_offset + outcome.byte_start)..(self.base_byte_offset + outcome.byte_end)
    }
}

pub const DEFAULT_SQL_QUERY: &str = r#"-- 고객 세그먼트별 매출 집계 (⌘+Enter 실행 · 한글 주석/리터럴 IME 테스트)
SELECT
  c.segment,
  COUNT(o.id) AS order_count,
  TO_CHAR(SUM(o.amount_krw), 'FM999,999,999') AS paid_revenue_krw,
  TO_CHAR(ROUND(AVG(o.amount_krw)), 'FM999,999,999') AS avg_order_krw,
  MAX(o.created_at) AS latest_order_at
FROM public.orders o
JOIN public.customers c ON c.id = o.customer_id
WHERE o.status IN ('paid', 'shipping', 'delivered')
GROUP BY c.segment
ORDER BY SUM(o.amount_krw) DESC;"#;

pub const MULTI_QUERY_PRESET: &str = r#"-- 1. 고객 세그먼트별 매출 집계 (⌘Enter: 현재 쿼리 · ⌘⇧Enter: 전체 실행)
SELECT
  c.segment,
  COUNT(o.id) AS order_count,
  TO_CHAR(SUM(o.amount_krw), 'FM999,999,999') AS paid_revenue_krw,
  TO_CHAR(ROUND(AVG(o.amount_krw)), 'FM999,999,999') AS avg_order_krw
FROM public.orders o
JOIN public.customers c ON c.id = o.customer_id
WHERE o.status IN ('paid', 'shipping', 'delivered')
GROUP BY c.segment
ORDER BY SUM(o.amount_krw) DESC;

-- 2. 최근 주문 20건 조회
SELECT id, order_no, status, amount_krw, memo, created_at
FROM public.orders
ORDER BY id DESC
LIMIT 20;

-- 3. 전체 주문 건수 확인
SELECT COUNT(*) AS total_orders
FROM public.orders;"#;

const LIVE_DEFAULT_SQL: &str = r#"-- SQL 쿼리를 입력하고 ⌘+Enter(현재 쿼리/선택) 또는 ⌘+Shift+Enter(전체 실행)를 누르세요.
SELECT current_database() AS database, current_user AS user_name, version();"#;

const LIVE_DEFAULT_SQL_EN: &str = r#"-- Enter SQL and press ⌘Enter (current/selection) or ⌘⇧Enter (run all).
SELECT current_database() AS database, current_user AS user_name, version();"#;

const KOREAN_SQL_PRESET: &str = r#"-- 한글 IME 조합 테스트 쿼리 (가나다라마바사 · 주문 메모 검색)
SELECT
  id,
  order_no AS "주문번호",
  status AS "상태",
  amount_krw AS "결제금액",
  memo AS "배송메모",
  created_at
FROM public.orders
WHERE memo LIKE '%문 앞%'
ORDER BY id DESC
LIMIT 20;"#;

const COUNT_50K_PRESET: &str = r#"-- 50,000건 주문 테이블 전체 건수 확인
SELECT COUNT(*) AS total_orders
FROM public.orders;"#;

/// Returns the selected text when it contains non-whitespace characters, or falls back to
/// the full editor buffer.
pub fn resolve_execution_text(full_text: &str, selected_text: &str) -> String {
    if !selected_text.trim().is_empty() {
        selected_text.to_owned()
    } else {
        full_text.to_owned()
    }
}

fn format_query_result_summary(qr: &QueryResult) -> String {
    if !qr.columns.is_empty() {
        if qr.truncated {
            tr_fmt!(
                "{}행 (제한)",
                "{} rows (limited)",
                qr.rows.len()
            )
        } else {
            tr_fmt!("{}행", "{} rows", qr.rows.len())
        }
    } else if qr.count > 0 {
        tr_fmt!("{}행 영향", "{} affected", qr.count)
    } else {
        tr!("완료", "Done").to_string()
    }
}

fn format_query_result_summary_long(qr: &QueryResult) -> String {
    if !qr.columns.is_empty() {
        if qr.truncated {
            tr_fmt!(
                "{}행 (미리보기 제한)",
                "{} rows (preview limited)",
                qr.rows.len()
            )
        } else {
            tr_fmt!("{}행", "{} rows", qr.rows.len())
        }
    } else if qr.count > 0 {
        tr_fmt!("{}행 영향받음", "{} rows affected", qr.count)
    } else {
        tr!("실행 완료", "Completed").to_string()
    }
}

fn make_pg_query_result(qr: &QueryResult, elapsed_ms: u64) -> PgQueryResult {
    PgQueryResult {
        summary: format_query_result_summary_long(qr),
        result: qr.clone(),
        elapsed_ms,
    }
}

pub struct QueryResultDelegate {
    base_columns: Vec<Column>,
    columns: Vec<Column>,
    column_order: Vec<usize>,
    result: Option<Arc<PgQueryResult>>,
}

impl QueryResultDelegate {
    fn empty() -> Self {
        Self {
            base_columns: Vec::new(),
            columns: Vec::new(),
            column_order: Vec::new(),
            result: None,
        }
    }

    fn clear(&mut self) {
        self.base_columns.clear();
        self.columns.clear();
        self.column_order.clear();
        self.result = None;
    }

    fn set_result(&mut self, qr: &Arc<PgQueryResult>) {
        self.base_columns = qr
            .result
            .columns
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let width = match name.as_str() {
                    "id" | "order_count" | "total_orders" => px(110.),
                    "created_at" | "latest_order_at" => px(200.),
                    "metadata" | "memo" | "sql_preview" | "version" => px(260.),
                    _ => px(160.),
                };
                Column::new(format!("qcol-{ix}-{name}"), name.clone())
                    .width(width)
                    .min_width(px(64.))
                    .max_width(px(1200.))
                    .resizable(true)
                    .movable(true)
                    .p_0()
            })
            .collect();
        self.columns = self.base_columns.clone();
        self.column_order = (0..self.columns.len()).collect();
        self.result = Some(Arc::clone(qr));
    }

    fn has_custom_column_order(&self) -> bool {
        self.column_order
            .iter()
            .enumerate()
            .any(|(visual_ix, &orig_ix)| visual_ix != orig_ix)
    }

    fn reset_column_order(&mut self) {
        self.columns = self.base_columns.clone();
        self.column_order = (0..self.columns.len()).collect();
    }
}

impl TableDelegate for QueryResultDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.result.as_ref().map_or(0, |qr| qr.result.rows.len())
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
        let result = &self.result.as_ref()?.result;
        let ix = *self.column_order.get(col_ix)?;
        let size = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
        let header = super::column_fit::measure(
            window,
            result.columns.get(ix)?,
            size.clamp(12., 16.),
            FontWeight::SEMIBOLD,
            None,
        );
        let values = result
            .rows
            .iter()
            .map(|row| row.get(ix).and_then(Option::as_deref).unwrap_or("NULL"));
        Some(super::column_fit::fit(
            window, cx, header, values, size, 200, false,
        ))
    }

    fn move_column(
        &mut self,
        col_ix: usize,
        to_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) {
        if col_ix == to_ix || col_ix >= self.columns.len() || to_ix >= self.columns.len() {
            return;
        }
        let col = self.columns.remove(col_ix);
        self.columns.insert(to_ix, col);
        let orig = self.column_order.remove(col_ix);
        self.column_order.insert(to_ix, orig);
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let data_px = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
        let name = self
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        h_flex()
            .flex_1()
            .min_w_0()
            .size_full()
            .px_2()
            .items_center()
            .text_size(px(data_px.clamp(12., 16.)))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text)
            .child(div().truncate().child(name))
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
        let orig_ix = self.column_order.get(col_ix).copied().unwrap_or(col_ix);
        let val = self
            .result
            .as_ref()
            .and_then(|qr| qr.result.rows.get(row_ix))
            .and_then(|r| r.get(orig_ix))
            .and_then(Option::as_deref);

        h_flex()
            .size_full()
            .px_2()
            .items_center()
            .border_r_1()
            .border_color(palette.line_subtle)
            .child(match val {
                Some(text) => {
                    let disp = format_cell_display(Some(text), 200);
                    div()
                        .w_full()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(data_px))
                        .text_color(palette.text)
                        .child(disp.text)
                        .into_any_element()
                }
                None => div()
                    .italic()
                    .text_size(px((data_px - 1.).max(11.)))
                    .text_color(palette.null_fg)
                    .child("NULL")
                    .into_any_element(),
            })
    }
}

pub struct KoreanImeProbeResult {
    pub inserted_ok: bool,
    pub sel_overshoot_bug: bool,
    pub marked_1: Option<Range<usize>>,
    pub sel_1: Option<Range<usize>>,
    pub marked_2: Option<Range<usize>>,
    pub sel_2: Option<Range<usize>>,
    pub final_marked: Option<Range<usize>>,
    pub summary: String,
}

/// Runs a macOS 2-set Korean IME preedit/commit sequence (`ㅎ -> 하 -> 한 -> commit 한 -> 글`)
/// directly against `EditorState`'s `EntityInputHandler` implementation.
pub fn run_korean_ime_sequence(
    input: &mut EditorState,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> KoreanImeProbeResult {
    let doc_utf16_end = input.value().encode_utf16().count();
    let before_len = input.value().len();
    let prefix = "\n-- IME 테스트: ";
    input.replace_text_in_range(Some(doc_utf16_end..doc_utf16_end), prefix, window, cx);
    input.replace_and_mark_text_in_range(None, "ㅎ", Some(0..1), window, cx);
    let marked_1 = input.marked_text_range(window, cx);
    let sel_1 = input
        .selected_text_range(false, window, cx)
        .map(|s| s.range);
    input.replace_and_mark_text_in_range(None, "하", Some(0..1), window, cx);
    let marked_2 = input.marked_text_range(window, cx);
    let sel_2 = input
        .selected_text_range(false, window, cx)
        .map(|s| s.range);
    input.replace_and_mark_text_in_range(None, "한", Some(0..1), window, cx);
    input.replace_text_in_range(None, "한", window, cx);
    input.replace_and_mark_text_in_range(None, "글", Some(0..1), window, cx);
    input.replace_text_in_range(None, "글", window, cx);
    let final_marked = input.marked_text_range(window, cx);
    let after_val = input.value();
    let inserted_ok = after_val.ends_with("-- IME 테스트: 한글");
    let sel_overshoot_bug = marked_1
        .as_ref()
        .zip(sel_1.as_ref())
        .is_some_and(|(m, s)| s.end > m.end)
        || marked_2
            .as_ref()
            .zip(sel_2.as_ref())
            .is_some_and(|(m, s)| s.end > m.end);
    let summary = format!(
        "IME(ㅎ→하→한→글): {} | marked2={marked_2:?} sel2={sel_2:?}{} | +{}B",
        if inserted_ok {
            "텍스트 OK"
        } else {
            "MISMATCH"
        },
        if sel_overshoot_bug {
            " [!]sel_end초과"
        } else {
            " · UTF-16 sel OK"
        },
        after_val.len().saturating_sub(before_len)
    );
    input.set_highlighter("sql", cx);
    KoreanImeProbeResult {
        inserted_ok,
        sel_overshoot_bug,
        marked_1,
        sel_1,
        marked_2,
        sel_2,
        final_marked,
        summary,
    }
}

pub struct PgSqlEditorView {
    backend: Arc<dyn DbGateBackend>,
    connection_id: String,
    expected_database: Option<String>,
    target_label: String,
    is_production: bool,
    reconnect_required: bool,
    sql_input: Entity<EditorState>,
    schema_catalog: SharedPgCatalog,
    catalog_request_seq: u64,
    gutter_decorations: GutterDecorationCollection,
    _line_decorations: LineDecorationCollection,
    active_line_band: Rc<RefCell<Option<ActiveLineBand>>>,
    last_decoration_sig: Option<DecorationSignature>,
    last_diag_sig: Option<DiagnosticSignature>,
    diagnostic_count: usize,
    diagnostic_error_count: usize,
    first_diagnostic_byte: Option<usize>,
    cached_sql: SharedString,
    cached_statements: Vec<SqlStatement>,
    result_table: Entity<TableState<QueryResultDelegate>>,
    last_result: Option<Arc<PgQueryResult>>,
    last_script: Option<ExecutedScriptState>,
    last_explain: Option<Arc<PgExplainPlan>>,
    explain_view_mode: ExplainViewMode,
    pending_explain_confirm: Option<PendingExplainConfirm>,
    active_result_tab: ResultTabSelection,
    last_summary: Option<String>,
    last_elapsed_ms: Option<u64>,
    has_result: bool,
    running: bool,
    cancelling: bool,
    active_cancel_request_id: Option<String>,
    exporting: bool,
    db_switching: bool,
    disconnected: bool,
    available_pg_targets: Vec<PgRebindTarget>,
    request_seq: u64,
    settled_responses: u64,
    session_generation: u64,
    status_notice: Option<crate::locale::Notice>,
    error_message: Option<String>,
    last_error_location: Option<ErrorLocation>,
    ime_probe_note: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PgSqlEditorEvent> for PgSqlEditorView {}

impl PgSqlEditorView {
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        target_label: String,
        is_production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_session_state(
            backend,
            connection_id,
            None,
            target_label,
            is_production,
            false,
            0,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_session_state(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        expected_database: Option<String>,
        target_label: String,
        is_production: bool,
        initial_db_switching: bool,
        initial_session_generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_mock = backend.is_mock();
        let initial_sql = if is_mock {
            DEFAULT_SQL_QUERY
        } else if crate::locale::english() {
            LIVE_DEFAULT_SQL_EN
        } else {
            LIVE_DEFAULT_SQL
        };
        let active_line_band: Rc<RefCell<Option<ActiveLineBand>>> = Rc::new(RefCell::new(None));
        let band_for_provider = Rc::clone(&active_line_band);
        let schema_catalog: SharedPgCatalog = Rc::new(RefCell::new(Arc::new(PgSchemaCatalog::default())));
        let sql_input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .default_value(initial_sql)
        });
        let (gutter_decorations, line_decorations) = sql_input.update(cx, |state, cx| {
            state.lsp_mut().completion_provider = Some(Rc::new(SqlCompletionProvider::new(
                Rc::clone(&schema_catalog),
            )));
            state.lsp_mut().hover_provider = Some(Rc::new(SqlHoverProvider::new(Rc::clone(
                &schema_catalog,
            ))));
            state.lsp_mut().completion_menu.max_width = px(440.);
            let gutter = state.create_gutter_decorations_collection(Vec::new(), cx);
            let lines = state.create_line_decorations_collection(
                Rc::new(StatementLineBandProvider {
                    band: band_for_provider,
                }),
                cx,
            );
            (gutter, lines)
        });

        let result_table = cx.new(|cx| {
            TableState::new(QueryResultDelegate::empty(), window, cx)
                .col_resizable(true)
                .col_movable(true)
                .row_selectable(true)
                .cell_selectable(true)
                .row_header(false)
        });
        let observe_sql = cx.observe(&sql_input, |this, _, cx| {
            this.sync_statement_cache_and_decorations(cx);
            cx.notify();
        });
        let observe_table = cx.subscribe(&result_table, |_, _, event: &TableEvent, cx| {
            if matches!(
                event,
                TableEvent::MoveColumn(_, _)
                    | TableEvent::SelectCell(_, _)
                    | TableEvent::ClearSelection
            ) {
                cx.notify();
            }
        });

        let initial_cached_sql: SharedString = initial_sql.into();
        let initial_statements = split_sql_statements(initial_sql);
        if let Some(first_stmt) = initial_statements.first()
            && first_stmt.range.start > 0
        {
            let start = first_stmt.range.start;
            sql_input.update(cx, |state, cx| {
                state.set_selected_range(start..start, cx);
            });
        }

        let mut view = Self {
            backend,
            connection_id,
            expected_database,
            target_label,
            is_production,
            reconnect_required: false,
            sql_input,
            schema_catalog,
            catalog_request_seq: 0,
            gutter_decorations,
            _line_decorations: line_decorations,
            active_line_band,
            last_decoration_sig: None,
            last_diag_sig: None,
            diagnostic_count: 0,
            diagnostic_error_count: 0,
            first_diagnostic_byte: None,
            cached_sql: initial_cached_sql,
            cached_statements: initial_statements,
            result_table,
            last_result: None,
            last_script: None,
            last_explain: None,
            explain_view_mode: ExplainViewMode::Tree,
            pending_explain_confirm: None,
            active_result_tab: ResultTabSelection::Statement(0),
            last_summary: None,
            last_elapsed_ms: None,
            has_result: false,
            running: false,
            cancelling: false,
            active_cancel_request_id: None,
            exporting: false,
            db_switching: initial_db_switching,
            disconnected: false,
            available_pg_targets: Vec::new(),
            request_seq: 0,
            settled_responses: 0,
            session_generation: initial_session_generation,
            status_notice: None,
            error_message: None,
            last_error_location: None,
            ime_probe_note: None,
            _subscriptions: vec![observe_sql, observe_table],
        };
        view.sync_statement_cache_and_decorations(cx);
        if !initial_db_switching {
            view.refresh_schema_catalog(cx);
        }
        // Only auto-execute the demo SQL in mock mode when the connection is not switching DBs.
        if is_mock && !initial_db_switching {
            view.execute_sql(window, cx);
        }
        view
    }

    /// Loads or refreshes PostgreSQL schema/table/column metadata for SQL autocomplete & hover.
    pub fn refresh_schema_catalog(&mut self, cx: &mut Context<Self>) {
        if self.db_switching || self.disconnected {
            return;
        }
        self.catalog_request_seq = self.catalog_request_seq.wrapping_add(1);
        let req_seq = self.catalog_request_seq;
        let expected_gen = self.session_generation;
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();

        let task = TokioBridge::spawn(cx, async move {
            backend
                .pg_schema_catalog_in_database(&conn_id, expected_db.as_deref())
                .await
        });

        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |view, cx| {
                if view.catalog_request_seq != req_seq
                    || view.session_generation != expected_gen
                    || view.disconnected
                {
                    return;
                }
                match res {
                    Ok(catalog) => {
                        *view.schema_catalog.borrow_mut() = Arc::new(catalog);
                        view.sync_diagnostics(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        if err.disconnected {
                            cx.emit(PgSqlEditorEvent::BackendError {
                                connection_id: view.connection_id.clone(),
                                error: err,
                            });
                        } else if view.status_notice.is_none() {
                            view.status_notice = Some(crate::locale::Notice::new(
                                "스키마 메타데이터 조회에 실패해 기본 SQL 문법만 사용합니다.",
                                "Schema catalog lookup failed; using built-in SQL grammar.",
                            ));
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub fn schema_catalog(&self) -> Arc<PgSchemaCatalog> {
        self.schema_catalog.borrow().clone()
    }

    pub fn apply_schema_catalog(&mut self, catalog: PgSchemaCatalog, cx: &mut Context<Self>) {
        *self.schema_catalog.borrow_mut() = Arc::new(catalog);
        self.sync_diagnostics(cx);
        cx.notify();
    }

    /// Seeds initial server version / relation metadata from the active connection session
    /// so autocomplete and the version badge work immediately before `pg_schema_catalog()` returns.
    pub fn seed_schema_catalog(&mut self, seed: PgSchemaCatalog, cx: &mut Context<Self>) {
        let already_rich = {
            let cur = self.schema_catalog.borrow();
            !cur.functions.is_empty()
                || !cur.keywords.is_empty()
                || cur.relations.iter().any(|r| !r.columns.is_empty())
        };
        if !already_rich {
            *self.schema_catalog.borrow_mut() = Arc::new(seed);
            self.sync_diagnostics(cx);
            cx.notify();
        }
    }

    pub fn diagnostic_count(&self) -> usize {
        self.diagnostic_count
    }

    fn sync_diagnostics(&mut self, cx: &mut Context<Self>) {
        let server_error = self.last_error_location.as_ref().and_then(|loc| {
            let msg = self.error_message.as_ref()?.clone();
            Some((loc.editor_jump_byte..loc.editor_byte_range.end.max(loc.editor_jump_byte), msg))
        });
        let catalog = self.schema_catalog.borrow().clone();
        let sig = DiagnosticSignature {
            sql: self.cached_sql.clone(),
            server_error: server_error.clone(),
            server_version_num: catalog
                .server_version_num
                .or_else(|| catalog.pg_major_version().map(|m| m * 10_000)),
            catalog_fn_count: catalog.functions.len(),
            english: crate::locale::english(),
        };
        if self.last_diag_sig.as_ref() == Some(&sig) {
            return;
        }
        self.last_diag_sig = Some(sig);

        let full = self.cached_sql.clone();
        let stmts = self.cached_statements.clone();
        let (count, err_count, first_byte) = self.sql_input.update(cx, |input, cx| {
            let rope = input.text().clone();
            let diags = collect_editor_diagnostics_with_statements(
                &full,
                &stmts,
                &rope,
                &catalog,
                server_error,
            );
            let count = diags.len();
            let err_count = diags
                .iter()
                .filter(|d| d.severity == gpui_component::highlighter::DiagnosticSeverity::Error)
                .count();
            let first_byte = diags
                .first()
                .map(|d| rope.position_to_offset(&d.range.start));
            if let Some(ds) = input.diagnostics_mut() {
                ds.reset(&rope);
                ds.extend(diags);
                cx.notify();
            }
            (count, err_count, first_byte)
        });
        self.diagnostic_count = count;
        self.diagnostic_error_count = err_count;
        self.first_diagnostic_byte = first_byte;
    }

    fn sync_statement_cache_and_decorations(&mut self, cx: &mut Context<Self>) {
        let (full, cursor, has_selection) = {
            let state = self.sql_input.read(cx);
            (
                state.value(),
                state.cursor(),
                !state.selected_value().trim().is_empty(),
            )
        };
        if full != self.cached_sql {
            self.cached_sql = full.clone();
            self.cached_statements = split_sql_statements(&full);
            // Editing the buffer invalidates stale error line markers and pending explain guards.
            self.last_error_location = None;
            self.pending_explain_confirm = None;
        }
        if let Some(ref pending) = self.pending_explain_confirm {
            let current_target_sql = match self.execution_target(cx) {
                SqlExecutionTarget::Selection { sql, .. } => Some(sql),
                SqlExecutionTarget::CurrentStatement { statement, .. } => Some(statement.text),
                _ => None,
            };
            if current_target_sql.as_deref() != Some(pending.sql.as_str()) {
                self.pending_explain_confirm = None;
            }
        }
        let active_stmt = if !has_selection && self.cached_statements.len() > 1 {
            resolve_statement_at_cursor(&self.cached_statements, &full, cursor).cloned()
        } else {
            None
        };
        let error_range = self
            .last_error_location
            .as_ref()
            .map(|loc| loc.editor_byte_range.clone());
        let active_range = active_stmt.as_ref().map(|s| s.range.clone());

        let band = if let Some(ref err_loc) = self.last_error_location {
            let err_rows = (err_loc.editor_line.saturating_sub(1))..(err_loc.editor_line);
            if let Some(ref stmt) = active_stmt {
                if stmt.range == err_loc.editor_byte_range {
                    Some(ActiveLineBand {
                        rows: (stmt.start_line.saturating_sub(1))..stmt.end_line,
                        is_error: true,
                    })
                } else {
                    Some(ActiveLineBand {
                        rows: (stmt.start_line.saturating_sub(1))..stmt.end_line,
                        is_error: false,
                    })
                }
            } else {
                Some(ActiveLineBand {
                    rows: err_rows,
                    is_error: true,
                })
            }
        } else {
            active_stmt.as_ref().map(|stmt| ActiveLineBand {
                rows: (stmt.start_line.saturating_sub(1))..stmt.end_line,
                is_error: false,
            })
        };

        let palette = DbGatePalette::for_cx(cx);
        let sig = DecorationSignature {
            active_range: active_range.clone(),
            error_range: error_range.clone(),
            band: band.clone(),
            is_dark: palette.is_dark,
        };
        if self.last_decoration_sig.as_ref() == Some(&sig) {
            self.sync_diagnostics(cx);
            return;
        }
        self.last_decoration_sig = Some(sig);
        *self.active_line_band.borrow_mut() = band;

        let mut marks = Vec::new();
        if let Some(range) = active_range {
            let is_err_stmt = error_range.as_ref() == Some(&range);
            if !is_err_stmt {
                marks.push(GutterDecoration::new(range).with_color(palette.accent_blue));
            }
        }
        if let Some(err_range) = error_range {
            marks.push(GutterDecoration::new(err_range).with_color(palette.prod_fg));
        }
        self.gutter_decorations.set(marks, cx);
        self.sync_diagnostics(cx);
    }

    pub fn sql_editor_state(&self) -> Entity<EditorState> {
        self.sql_input.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn result_table_state(&self) -> Entity<TableState<QueryResultDelegate>> {
        self.result_table.clone()
    }

    pub fn result_column_names(&self, cx: &App) -> Vec<String> {
        self.result_table
            .read(cx)
            .delegate()
            .columns
            .iter()
            .map(|c| c.name.to_string())
            .collect()
    }

    pub fn reset_result_column_order(&mut self, cx: &mut Context<Self>) {
        self.result_table.update(cx, |table, cx| {
            table.delegate_mut().reset_column_order();
            table.refresh(cx);
            cx.notify();
        });
        cx.notify();
    }

    pub fn sql_text(&self, cx: &App) -> String {
        self.sql_input.read(cx).value().to_string()
    }

    pub fn statements(&self, cx: &App) -> Vec<SqlStatement> {
        let full = self.sql_input.read(cx).value();
        if full == self.cached_sql {
            self.cached_statements.clone()
        } else {
            split_sql_statements(&full)
        }
    }

    pub fn execution_target(&self, cx: &App) -> SqlExecutionTarget {
        let state = self.sql_input.read(cx);
        let full = state.value();
        let selected = state.selected_value();
        if !selected.trim().is_empty() {
            let sel_range = state.selected_range();
            let stmt_count = split_sql_statements(&selected).len();
            return SqlExecutionTarget::Selection {
                sql: selected.to_string(),
                byte_range: sel_range,
                statement_count: stmt_count,
            };
        }
        let stmts = if full == self.cached_sql {
            &self.cached_statements
        } else {
            // Fallback when read before observer ran
            return Self::resolve_target_from_parts(&full, state.cursor());
        };
        if stmts.is_empty() {
            return SqlExecutionTarget::Empty;
        }
        let cursor = state.cursor();
        match resolve_statement_at_cursor(stmts, &full, cursor) {
            Some(stmt) => SqlExecutionTarget::CurrentStatement {
                statement: stmt.clone(),
                total_statements: stmts.len(),
            },
            None => SqlExecutionTarget::NoStatementAtCursor {
                total_statements: stmts.len(),
            },
        }
    }

    fn resolve_target_from_parts(full: &str, cursor: usize) -> SqlExecutionTarget {
        let stmts = split_sql_statements(full);
        if stmts.is_empty() {
            return SqlExecutionTarget::Empty;
        }
        match resolve_statement_at_cursor(&stmts, full, cursor) {
            Some(stmt) => SqlExecutionTarget::CurrentStatement {
                statement: stmt.clone(),
                total_statements: stmts.len(),
            },
            None => SqlExecutionTarget::NoStatementAtCursor {
                total_statements: stmts.len(),
            },
        }
    }

    /// Returns the exact SQL that `execute_sql` (`⌘+Enter`) will execute:
    /// selected text if non-whitespace, otherwise the statement at the cursor.
    pub fn active_sql_to_execute(&self, cx: &App) -> String {
        match self.execution_target(cx) {
            SqlExecutionTarget::Selection { sql, .. } => sql,
            SqlExecutionTarget::CurrentStatement { statement, .. } => statement.text,
            SqlExecutionTarget::NoStatementAtCursor { .. } | SqlExecutionTarget::Empty => {
                String::new()
            }
        }
    }

    pub fn has_result(&self) -> bool {
        self.has_result
            && self
                .last_script
                .as_ref()
                .is_some_and(|s| s.script.succeeded_count > 0)
    }

    pub fn active_result_tab(&self) -> ResultTabSelection {
        self.active_result_tab
    }

    pub fn script_result(&self) -> Option<&ScriptExecutionResult> {
        self.last_script.as_ref().map(|s| s.script.as_ref())
    }

    pub fn error_location(&self) -> Option<&ErrorLocation> {
        self.last_error_location.as_ref()
    }

    pub fn last_summary(&self) -> Option<&str> {
        self.last_summary.as_deref()
    }

    pub fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    pub fn is_db_switching(&self) -> bool {
        self.db_switching
    }

    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    pub fn is_production(&self) -> bool {
        self.is_production
    }

    pub fn reconnect_required(&self) -> bool {
        self.reconnect_required
    }

    pub fn settled_response_count(&self) -> u64 {
        self.settled_responses
    }

    pub fn target_label(&self) -> &str {
        &self.target_label
    }

    pub fn available_pg_targets(&self) -> &[PgRebindTarget] {
        &self.available_pg_targets
    }

    /// Updates display metadata (profile name label and production flag) without disturbing
    /// query results, editor state, or in-flight execution.
    pub fn update_session_metadata(
        &mut self,
        target_label: String,
        is_production: bool,
        cx: &mut Context<Self>,
    ) {
        self.target_label = target_label;
        self.is_production = is_production;
        self.reconnect_required = false;
        cx.notify();
    }

    pub fn set_reconnect_required(&mut self, reconnect_required: bool, cx: &mut Context<Self>) {
        self.reconnect_required = reconnect_required;
        cx.notify();
    }

    pub fn set_available_pg_targets(
        &mut self,
        targets: Vec<PgRebindTarget>,
        cx: &mut Context<Self>,
    ) {
        self.available_pg_targets = targets;
        cx.notify();
    }

    pub fn request_rebind_session(&mut self, target_connection_id: String, cx: &mut Context<Self>) {
        if !self.disconnected {
            return;
        }
        cx.emit(PgSqlEditorEvent::RequestRebindSession {
            target_connection_id,
        });
    }

    fn clear_result(&mut self, cx: &mut Context<Self>) {
        self.last_result = None;
        self.last_script = None;
        self.last_explain = None;
        self.pending_explain_confirm = None;
        self.active_result_tab = ResultTabSelection::Statement(0);
        self.last_summary = None;
        self.last_elapsed_ms = None;
        self.has_result = false;
        self.status_notice = None;
        self.last_error_location = None;
        self.result_table.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
            cx.notify();
        });
        self.sync_statement_cache_and_decorations(cx);
    }

    pub fn set_db_switching(&mut self, switching: bool, generation: u64, cx: &mut Context<Self>) {
        self.db_switching = switching;
        self.session_generation = generation;
        if switching {
            self.request_seq = self.request_seq.wrapping_add(1);
            self.running = false;
            self.cancelling = false;
            self.active_cancel_request_id = None;
        }
        cx.notify();
    }

    pub fn on_database_switched(
        &mut self,
        expected_database: Option<String>,
        target_label: String,
        is_production: bool,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.expected_database = expected_database;
        self.target_label = target_label;
        self.is_production = is_production;
        self.session_generation = generation;
        self.db_switching = false;
        self.request_seq = self.request_seq.wrapping_add(1);
        self.running = false;
        self.cancelling = false;
        self.active_cancel_request_id = None;
        self.error_message = None;
        self.clear_result(cx);
        *self.schema_catalog.borrow_mut() = Arc::new(PgSchemaCatalog::default());
        self.sync_diagnostics(cx);
        self.refresh_schema_catalog(cx);
        cx.notify();
    }

    pub fn set_target_label(
        &mut self,
        target_label: String,
        is_production: bool,
        cx: &mut Context<Self>,
    ) {
        let next_gen = self.session_generation.wrapping_add(1);
        let current_expected = self.expected_database.clone();
        self.on_database_switched(current_expected, target_label, is_production, next_gen, cx);
    }

    /// Marks the editor disconnected, clears stale query results, and preserves the SQL buffer.
    pub fn mark_disconnected(&mut self, cx: &mut Context<Self>) {
        self.disconnected = true;
        self.db_switching = false;
        self.running = false;
        self.cancelling = false;
        self.active_cancel_request_id = None;
        self.request_seq = self.request_seq.wrapping_add(1);
        self.clear_result(cx);
        cx.notify();
    }

    /// Rebinds a preserved SQL editor tab to a connected session without auto-executing.
    #[allow(clippy::too_many_arguments)]
    pub fn reconnect_to_session(
        &mut self,
        connection_id: String,
        expected_database: Option<String>,
        target_label: String,
        is_production: bool,
        reconnect_required: bool,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.connection_id = connection_id;
        self.expected_database = expected_database;
        self.target_label = target_label;
        self.is_production = is_production;
        self.reconnect_required = reconnect_required;
        self.disconnected = false;
        self.db_switching = false;
        self.running = false;
        self.cancelling = false;
        self.active_cancel_request_id = None;
        self.session_generation = generation;
        self.request_seq = self.request_seq.wrapping_add(1);
        self.error_message = None;
        self.clear_result(cx);
        self.status_notice = Some(crate::locale::Notice::new(
            "다시 연결되었습니다. 준비되면 ⌘Enter 또는 실행 버튼으로 수동 실행하세요.",
            "Reconnected. Press ⌘Enter or Run when ready.",
        ));
        *self.schema_catalog.borrow_mut() = Arc::new(PgSchemaCatalog::default());
        self.sync_diagnostics(cx);
        self.refresh_schema_catalog(cx);
        cx.notify();
    }

    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sql_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
    }

    pub(super) fn localize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (old, new) = if crate::locale::english() {
            (LIVE_DEFAULT_SQL, LIVE_DEFAULT_SQL_EN)
        } else {
            (LIVE_DEFAULT_SQL_EN, LIVE_DEFAULT_SQL)
        };
        if self.sql_input.read(cx).value().as_str() == old {
            self.set_sql_text(new, window, cx);
        }
        self.sync_diagnostics(cx);
        cx.notify();
    }

    /// Manually invokes the SQL autocomplete popup at the current caret (`⌃+Space`, `⌥+Space`, `⌥+Esc`).
    pub fn trigger_completions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.schema_catalog.borrow().clone();
        let (items_empty, in_comment_or_string) = self.sql_input.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                input.unmark_text(window, cx);
            }
            input.focus(window, cx);
            let offset = input.cursor();
            let rope = input.text().clone();
            let full = rope.to_string();
            let in_cs = is_offset_in_comment_or_string(&full, offset);
            let items = compute_sql_completions_with_trigger(&full, &rope, offset, &catalog, true);
            let is_empty = items.is_empty();
            if !is_empty {
                let (trigger_start, query) = sql_completion_trigger_range(&full, offset);
                input.present_completion_items(trigger_start, query, items, cx);
            } else {
                input.dismiss_completion_overlay(cx);
            }
            (is_empty, in_cs)
        });
        if items_empty && in_comment_or_string {
            self.status_notice = Some(crate::locale::Notice::new(
                "주석 또는 문자열 안에서는 SQL 자동완성을 표시하지 않습니다.",
                "SQL autocomplete is disabled inside comments and string literals.",
            ));
            cx.notify();
        }
    }

    /// Accepts the currently highlighted autocomplete suggestion when the completion menu is open.
    pub fn accept_selected_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.sql_input.read(cx).completion_menu_state().open {
            return false;
        }
        self.sql_input.update(cx, |input, cx| {
            input.route_overlay_action(
                Box::new(gpui_component::input::Enter {
                    secondary: false,
                    shift: false,
                }),
                window,
                cx,
            )
        })
    }

    /// Handles manual completion trigger shortcuts (`⌃+Space`, `⌥+Space`, `⌥+Esc`).
    pub fn handle_completion_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let ctrl_space =
            key == "space" && mods.control && !mods.platform && !mods.alt && !mods.shift;
        let opt_space =
            key == "space" && mods.alt && !mods.platform && !mods.control && !mods.shift;
        let opt_escape =
            key == "escape" && mods.alt && !mods.platform && !mods.control && !mods.shift;
        if ctrl_space || opt_space || opt_escape {
            self.trigger_completions(window, cx);
            return true;
        }
        false
    }

    /// Formats the selected SQL text (when non-whitespace is selected) or the entire SQL buffer (`⌘+Shift+F`).
    pub fn format_sql_buffer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let (full, selected, sel_range, prev_cursor) = {
            let state = self.sql_input.read(cx);
            (
                state.value(),
                state.selected_value(),
                state.selected_range(),
                state.cursor(),
            )
        };
        if !selected.trim().is_empty() {
            let formatted = format_sql_selection(&full, sel_range.clone());
            if formatted != selected.as_str() {
                let start_utf16 = full[..sel_range.start].encode_utf16().count();
                let end_utf16 = full[..sel_range.end].encode_utf16().count();
                self.sql_input.update(cx, |input, cx| {
                    input.replace_text_in_range(
                        Some(start_utf16..end_utf16),
                        &formatted,
                        window,
                        cx,
                    );
                });
                self.sync_statement_cache_and_decorations(cx);
            }
            self.status_notice = Some(crate::locale::Notice::new(
                "선택한 SQL을 정렬했습니다.",
                "Formatted selected SQL.",
            ));
            cx.notify();
            return;
        }
        if full.trim().is_empty() {
            return;
        }
        let prev_stmt_index =
            resolve_statement_at_cursor(&self.cached_statements, &full, prev_cursor)
                .map(|s| s.index);
        let formatted = format_sql(&full);
        if formatted != full.as_str() {
            let new_stmts = split_sql_statements(&formatted);
            let mut next_cursor = prev_stmt_index
                .and_then(|idx| new_stmts.get(idx))
                .map(|s| s.range.start)
                .unwrap_or_else(|| prev_cursor.min(formatted.len()));
            while next_cursor > 0 && !formatted.is_char_boundary(next_cursor) {
                next_cursor -= 1;
            }
            self.sql_input.update(cx, |input, cx| {
                input.replace_all(formatted, window, cx);
                input.set_selected_range(next_cursor..next_cursor, cx);
            });
            self.sync_statement_cache_and_decorations(cx);
        }
        self.status_notice = Some(crate::locale::Notice::new(
            "SQL을 정렬했습니다.",
            "Formatted SQL.",
        ));
        cx.notify();
    }

    pub fn jump_to_first_diagnostic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(byte) = self.first_diagnostic_byte {
            self.jump_to_byte_offset(byte, window, cx);
        }
    }

    pub fn last_explain_plan(&self) -> Option<&PgExplainPlan> {
        self.last_explain.as_deref()
    }

    pub fn has_pending_explain_confirm(&self) -> bool {
        self.pending_explain_confirm.is_some()
    }

    pub fn set_explain_view_mode(&mut self, mode: ExplainViewMode, cx: &mut Context<Self>) {
        self.explain_view_mode = mode;
        cx.notify();
    }

    pub fn copy_explain_plan(&mut self, cx: &mut Context<Self>) {
        let Some(ref plan) = self.last_explain else {
            return;
        };
        let text = match self.explain_view_mode {
            ExplainViewMode::Json => plan.raw_json.clone(),
            ExplainViewMode::Tree | ExplainViewMode::Text => plan.summary_text.clone(),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status_notice = Some(crate::locale::Notice::new(
            "실행 계획을 클립보드에 복사했습니다.",
            "Copied execution plan to clipboard.",
        ));
        cx.notify();
    }

    /// Runs PostgreSQL `EXPLAIN` (Estimate) or `EXPLAIN ANALYZE` on the active SQL statement or selection.
    /// Prompts for confirmation when `ExplainMode::Analyze` targets a production DB or mutating SQL.
    pub fn explain_sql(&mut self, mode: ExplainMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.db_switching || self.disconnected {
            return;
        }
        let target_sql = match self.execution_target(cx) {
            SqlExecutionTarget::Selection {
                sql,
                statement_count,
                ..
            } => {
                if statement_count > 1 {
                    self.status_notice = Some(crate::locale::Notice::new(
                        "실행 계획(EXPLAIN)은 한 번에 하나의 SQL 문만 분석할 수 있습니다.",
                        "EXPLAIN supports one SQL statement at a time.",
                    ));
                    cx.notify();
                    return;
                }
                sql
            }
            SqlExecutionTarget::CurrentStatement { statement, .. } => statement.text,
            SqlExecutionTarget::NoStatementAtCursor { .. } => {
                self.status_notice = Some(crate::locale::Notice::new(
                    "실행 계획을 보려면 커서를 하나의 SQL 문 안에 두거나 쿼리를 선택하세요.",
                    "Place the cursor inside a statement or select one query to EXPLAIN.",
                ));
                cx.notify();
                return;
            }
            SqlExecutionTarget::Empty => {
                self.status_notice = Some(crate::locale::Notice::new(
                    "실행 계획을 분석할 SQL 문이 없습니다.",
                    "No executable SQL statement found.",
                ));
                cx.notify();
                return;
            }
        };

        let is_mutating = is_potentially_mutating_sql(&target_sql);
        if mode == ExplainMode::Analyze && (self.is_production || is_mutating) {
            let preview = summarize_sql_preview(&target_sql, 72);
            self.pending_explain_confirm = Some(PendingExplainConfirm {
                sql: target_sql,
                preview,
                is_mutating,
                is_production: self.is_production,
            });
            cx.notify();
            return;
        }

        self.run_explain_confirmed(target_sql, mode, window, cx);
    }

    pub fn confirm_pending_explain(
        &mut self,
        mode: ExplainMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_explain_confirm.take() else {
            return;
        };
        self.run_explain_confirmed(pending.sql, mode, window, cx);
    }

    pub fn cancel_pending_explain(&mut self, cx: &mut Context<Self>) {
        self.pending_explain_confirm = None;
        cx.notify();
    }

    fn run_explain_confirmed(
        &mut self,
        sql: String,
        mode: ExplainMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_seq = self.request_seq.wrapping_add(1);
        let req_seq = self.request_seq;
        let expected_gen = self.session_generation;
        let cancel_req_id = format!("pg-ed-{}-{req_seq}", cx.entity_id().as_u64());
        self.running = true;
        self.cancelling = false;
        self.active_cancel_request_id = Some(cancel_req_id.clone());
        self.error_message = None;
        self.clear_result(cx);

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .explain_in_database_with_request(
                    &conn_id,
                    expected_db.as_deref(),
                    &sql,
                    mode,
                    Some(&cancel_req_id),
                )
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.settled_responses = view.settled_responses.wrapping_add(1);
                if view.request_seq != req_seq || view.session_generation != expected_gen {
                    cx.notify();
                    return;
                }
                view.running = false;
                view.cancelling = false;
                view.active_cancel_request_id = None;
                match res {
                    Ok(plan) => {
                        view.last_elapsed_ms = Some(plan.elapsed_ms);
                        view.last_summary = Some(match plan.mode {
                            ExplainMode::Estimate => tr_fmt!(
                                "EXPLAIN · Cost {:.2} · {} 노드",
                                "EXPLAIN · Cost {:.2} · {} nodes",
                                plan.total_cost,
                                plan.node_count
                            ),
                            ExplainMode::Analyze => tr_fmt!(
                                "EXPLAIN ANALYZE · {:.2} ms · {} 노드",
                                "EXPLAIN ANALYZE · {:.2} ms · {} nodes",
                                plan.execution_time_ms.unwrap_or(plan.elapsed_ms as f64),
                                plan.node_count
                            ),
                        });
                        view.last_explain = Some(Arc::new(plan));
                        view.explain_view_mode = ExplainViewMode::Tree;
                        view.error_message = None;
                    }
                    Err(err) => {
                        view.clear_result(cx);
                        view.error_message = Some(tr_fmt!(
                            "실행 계획 오류: {}",
                            "EXPLAIN error. {}",
                            err.message
                        ));
                        cx.emit(PgSqlEditorEvent::BackendError {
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

    pub fn set_sql_text(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = sql.to_string();
        self.sql_input.update(cx, |input, cx| {
            input.set_value(owned, window, cx);
        });
        self.sync_statement_cache_and_decorations(cx);
        cx.notify();
    }

    pub fn set_sql_and_run(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = sql.to_string();
        self.sql_input.update(cx, |input, cx| {
            input.set_value(owned, window, cx);
        });
        self.sync_statement_cache_and_decorations(cx);
        self.execute_sql(window, cx);
    }

    fn jump_to_byte_offset(
        &mut self,
        byte_offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sql_input.update(cx, |input, cx| {
            let clamped = byte_offset.min(input.text().len());
            let pos = input.text().offset_to_position(clamped);
            input.set_cursor_position(pos, window, cx);
        });
        self.sync_statement_cache_and_decorations(cx);
        cx.notify();
    }

    pub fn jump_to_statement(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stmts = self.statements(cx);
        if let Some(stmt) = stmts.get(index) {
            self.jump_to_byte_offset(stmt.range.start, window, cx);
        }
    }

    pub fn jump_to_adjacent_statement(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let full = self.sql_input.read(cx).value();
        let cursor = self.sql_input.read(cx).cursor();
        let stmts = self.statements(cx);
        if stmts.is_empty() {
            return;
        }
        let target_ix = if let Some(active) = resolve_statement_at_cursor(&stmts, &full, cursor) {
            if delta < 0 {
                active.index.saturating_sub(delta.unsigned_abs())
            } else {
                (active.index + delta as usize).min(stmts.len() - 1)
            }
        } else if delta < 0 {
            stmts
                .iter()
                .rposition(|s| s.range.start < cursor)
                .unwrap_or(0)
        } else {
            stmts
                .iter()
                .position(|s| s.range.start > cursor)
                .unwrap_or(stmts.len() - 1)
        };
        self.jump_to_byte_offset(stmts[target_ix].range.start, window, cx);
    }

    pub fn jump_to_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(loc) = self.last_error_location.clone() {
            self.jump_to_byte_offset(loc.editor_jump_byte, window, cx);
        }
    }

    pub fn select_result_tab(&mut self, tab: ResultTabSelection, cx: &mut Context<Self>) {
        self.active_result_tab = tab;
        self.sync_result_table_for_active_tab(cx);
        cx.notify();
    }

    fn sync_result_table_for_active_tab(&mut self, cx: &mut Context<Self>) {
        let next_qr = match (self.active_result_tab, self.last_script.as_ref()) {
            (ResultTabSelection::Statement(ix), Some(exec)) => exec
                .script
                .statements
                .get(ix)
                .and_then(|stmt| {
                    stmt.result
                        .as_ref()
                        .map(|qr| Arc::new(make_pg_query_result(qr, stmt.elapsed_ms)))
                }),
            _ => None,
        };

        self.last_result = next_qr.clone();
        self.result_table.update(cx, |table, cx| {
            if let Some(ref qr) = next_qr
                && !qr.result.columns.is_empty()
            {
                table.delegate_mut().set_result(qr);
            } else {
                table.delegate_mut().clear();
            }
            table.refresh(cx);
            cx.notify();
        });
    }

    fn active_tabular_result(&self) -> Option<Arc<PgQueryResult>> {
        self.last_result
            .as_ref()
            .filter(|qr| !qr.result.columns.is_empty())
            .cloned()
    }

    /// Runs the selected SQL (if non-whitespace) or the single statement at the cursor (`⌘+Enter`).
    pub fn execute_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.db_switching || self.disconnected {
            return;
        }
        let full = self.sql_input.read(cx).value();
        match self.execution_target(cx) {
            SqlExecutionTarget::Selection {
                sql, byte_range, ..
            } => {
                let (base_line, _) = offset_to_line_col(&full, byte_range.start);
                self.run_sql_batch(sql, byte_range.start, base_line, window, cx);
            }
            SqlExecutionTarget::CurrentStatement { statement, .. } => {
                self.run_sql_batch(
                    statement.text,
                    statement.range.start,
                    statement.start_line,
                    window,
                    cx,
                );
            }
            SqlExecutionTarget::NoStatementAtCursor { .. } => {
                self.status_notice = Some(crate::locale::Notice::new(
                    "커서를 실행할 SQL 문 안에 두거나 영역을 선택하세요. 전체 실행은 ⌘⇧Enter입니다.",
                    "Place the cursor inside a statement or select SQL. Press ⌘⇧Enter to run all.",
                ));
                cx.notify();
            }
            SqlExecutionTarget::Empty => {
                self.status_notice = Some(crate::locale::Notice::new(
                    "실행할 SQL 문이 없습니다.",
                    "No executable SQL statement found.",
                ));
                cx.notify();
            }
        }
    }

    /// Runs all SQL statements in the editor sequentially (`⌘+Shift+Enter`).
    pub fn execute_all_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.db_switching || self.disconnected {
            return;
        }
        let full = self.sql_input.read(cx).value().to_string();
        if split_sql_statements(&full).is_empty() {
            self.status_notice = Some(crate::locale::Notice::new(
                "실행할 SQL 문이 없습니다.",
                "No executable SQL statement found.",
            ));
            cx.notify();
            return;
        }
        self.run_sql_batch(full, 0, 1, window, cx);
    }

    /// Runs a specific statement by its 0-based index in the editor buffer.
    pub fn execute_statement_at(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running || self.db_switching || self.disconnected {
            return;
        }
        let stmts = self.statements(cx);
        if let Some(stmt) = stmts.get(index) {
            self.jump_to_byte_offset(stmt.range.start, window, cx);
            self.run_sql_batch(
                stmt.text.clone(),
                stmt.range.start,
                stmt.start_line,
                window,
                cx,
            );
        }
    }

    /// Requests cancellation of the active PostgreSQL execution owned by this editor tab.
    pub fn cancel_execution(&mut self, cx: &mut Context<Self>) {
        if !self.running || self.cancelling {
            return;
        }
        let req_seq = self.request_seq;
        let Some(cancel_req_id) = self.active_cancel_request_id.clone() else {
            self.status_notice = Some(crate::locale::Notice::new(
                "취소할 활성 실행을 찾지 못했습니다.",
                "No active execution found to cancel.",
            ));
            cx.notify();
            return;
        };
        self.cancelling = true;
        self.status_notice = Some(crate::locale::Notice::new(
            "실행 취소를 요청했습니다...",
            "Cancellation requested...",
        ));
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            Ok(backend.cancel_pg_request(&conn_id, &cancel_req_id).await)
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |view, cx| {
                if view.running && view.request_seq == req_seq && matches!(res, Ok(false) | Err(_))
                {
                    view.cancelling = false;
                    view.status_notice = Some(crate::locale::Notice::new(
                        "취소할 활성 실행을 찾지 못했습니다. 이미 종료되었거나 서버 응답 대기 중입니다.",
                        "No active execution found to cancel.",
                    ));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run_sql_batch(
        &mut self,
        sql: String,
        base_byte_offset: usize,
        base_line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_seq = self.request_seq.wrapping_add(1);
        let req_seq = self.request_seq;
        let expected_gen = self.session_generation;
        let cancel_req_id = format!("pg-ed-{}-{req_seq}", cx.entity_id().as_u64());
        let submitted_buffer: SharedString = self.sql_input.read(cx).value();
        self.running = true;
        self.cancelling = false;
        self.active_cancel_request_id = Some(cancel_req_id.clone());
        self.error_message = None;
        self.clear_result(cx);

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .execute_script_in_database_with_request(
                    &conn_id,
                    expected_db.as_deref(),
                    &sql,
                    Some(&cancel_req_id),
                )
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.settled_responses = view.settled_responses.wrapping_add(1);
                if view.request_seq != req_seq || view.session_generation != expected_gen {
                    cx.notify();
                    return;
                }
                view.running = false;
                view.cancelling = false;
                view.active_cancel_request_id = None;
                match res {
                    Ok(script) => {
                        view.apply_script_result(
                            script,
                            base_byte_offset,
                            base_line,
                            &submitted_buffer,
                            cx,
                        );
                    }
                    Err(err) => {
                        view.clear_result(cx);
                        view.error_message =
                            Some(tr_fmt!("SQL 실행 오류: {}", "SQL error. {}", err.message));
                        cx.emit(PgSqlEditorEvent::BackendError {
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

    fn apply_script_result(
        &mut self,
        script: ScriptExecutionResult,
        base_byte_offset: usize,
        base_line: usize,
        submitted_buffer: &SharedString,
        cx: &mut Context<Self>,
    ) {
        let total = script.statements.len();
        let succeeded = script.succeeded_count;
        let disconnected = script.disconnected;
        let failed_outcome = script
            .failed_index
            .and_then(|ix| script.statements.get(ix))
            .cloned();

        if disconnected {
            self.clear_result(cx);
            if let Some(ref failed) = failed_outcome
                && let Some(err) = failed.error.clone()
            {
                self.error_message =
                    Some(tr_fmt!("SQL 실행 오류: {}", "SQL error. {}", err.message));
                cx.emit(PgSqlEditorEvent::BackendError {
                    connection_id: self.connection_id.clone(),
                    error: err,
                });
            }
            return;
        }

        // Compute exact editor error location ONLY when the buffer matches what was submitted,
        // preventing delayed responses from underlining/jumping into newly edited SQL.
        let mut next_error_loc = None;
        let mut next_error_msg = None;
        let mut backend_err_to_emit = None;

        if let Some(ref failed) = failed_outcome
            && let Some(err) = failed.error.clone()
        {
            let full = self.sql_input.read(cx).value();
            let buffer_unchanged = full == *submitted_buffer;
            let (err_line, err_col) = if buffer_unchanged {
                let stmt_start_byte = (base_byte_offset + failed.byte_start).min(full.len());
                let stmt_end_byte = (base_byte_offset + failed.byte_end).min(full.len());
                let (jump_byte, l, c) = if let Some(pos) = failed.error_position {
                    let rel = char_pos_to_byte_offset(&failed.sql, pos);
                    let abs = (stmt_start_byte + rel).min(full.len());
                    let (line, col) = offset_to_line_col(&full, abs);
                    (abs, line, Some(col))
                } else {
                    let line = failed.start_line + base_line.saturating_sub(1);
                    (stmt_start_byte, line, None)
                };
                next_error_loc = Some(ErrorLocation {
                    statement_index: failed.index,
                    editor_byte_range: stmt_start_byte..stmt_end_byte.max(stmt_start_byte),
                    editor_jump_byte: jump_byte,
                    editor_line: l,
                    editor_col: c,
                });
                (l, c)
            } else {
                (failed.start_line + base_line.saturating_sub(1), None)
            };

            let loc_prefix = match (total > 1, err_col) {
                (true, Some(col)) => tr_fmt!(
                    "쿼리 #{} (Ln {}, Col {}): ",
                    "Query #{} (Ln {}, Col {}): ",
                    failed.index + 1,
                    err_line,
                    col
                ),
                (true, None) => tr_fmt!(
                    "쿼리 #{} (Ln {}): ",
                    "Query #{} (Ln {}): ",
                    failed.index + 1,
                    err_line
                ),
                (false, Some(col)) => tr_fmt!("Ln {}, Col {}: ", "Ln {}, Col {}: ", err_line, col),
                (false, None) => String::new(),
            };
            next_error_msg = Some(tr_fmt!(
                "SQL 실행 오류 · {loc_prefix}{}",
                "SQL error · {loc_prefix}{}",
                err.message
            ));
            if total > 1 && succeeded > 0 {
                self.status_notice = Some(notice_fmt!(
                    "앞선 {succeeded}개 문장은 이미 반영되었습니다. 원자적 실행이 필요하면 BEGIN; ... COMMIT;으로 감싸세요.",
                    "{succeeded} earlier statement(s) already committed. Wrap in BEGIN; ... COMMIT; for atomic execution."
                ));
            }
            backend_err_to_emit = Some(err);
        } else if script.cancelled {
            self.status_notice = Some(notice_fmt!(
                "실행이 취소되었습니다 ({succeeded}/{total}문 완료).",
                "Execution canceled ({succeeded}/{total} completed)."
            ));
        }

        // Single-statement failure: clear prior results cleanly (preserves single-query error contract).
        if total == 1 && succeeded == 0 {
            self.clear_result(cx);
            self.error_message = next_error_msg;
            self.last_error_location = next_error_loc;
            self.sync_statement_cache_and_decorations(cx);
            if let Some(err) = backend_err_to_emit {
                cx.emit(PgSqlEditorEvent::BackendError {
                    connection_id: self.connection_id.clone(),
                    error: err,
                });
            }
            return;
        }

        // Choose default tab:
        // - Single statement: Statement(0)
        // - Multi-statement with error or cancellation: Summary (shows pass/error/skip breakdown)
        // - Multi-statement all succeeded: first statement with columns, else Summary.
        let initial_tab = if total == 1 {
            ResultTabSelection::Statement(0)
        } else if script.failed_index.is_some() || script.cancelled {
            ResultTabSelection::Summary
        } else if let Some(first_tabular) = script.statements.iter().find(|s| {
            s.status == StatementExecutionStatus::Success
                && s.result.as_ref().is_some_and(|r| !r.columns.is_empty())
        }) {
            ResultTabSelection::Statement(first_tabular.index)
        } else {
            ResultTabSelection::Summary
        };

        let summary_text = if total == 1 {
            script
                .statements
                .first()
                .and_then(|s| s.result.as_ref())
                .map(format_query_result_summary_long)
        } else if script.failed_index.is_some() {
            Some(tr_fmt!(
                "{succeeded}/{total}문 완료 · 오류 1",
                "{succeeded}/{total} completed · 1 error"
            ))
        } else if script.cancelled {
            Some(tr_fmt!(
                "{succeeded}/{total}문 완료 · 취소됨",
                "{succeeded}/{total} completed · canceled"
            ))
        } else {
            Some(tr_fmt!(
                "{succeeded}/{total}문 완료",
                "{succeeded}/{total} statements completed"
            ))
        };

        self.last_elapsed_ms = Some(script.total_elapsed_ms);
        self.last_summary = summary_text;
        self.has_result = succeeded > 0;
        self.error_message = next_error_msg;
        self.last_error_location = next_error_loc;
        self.last_script = Some(ExecutedScriptState {
            script: Arc::new(script),
            base_byte_offset,
            base_line,
        });
        self.active_result_tab = initial_tab;
        self.sync_result_table_for_active_tab(cx);
        self.sync_statement_cache_and_decorations(cx);

        if let Some(err) = backend_err_to_emit {
            cx.emit(PgSqlEditorEvent::BackendError {
                connection_id: self.connection_id.clone(),
                error: err,
            });
        }
    }

    fn transfer(
        &mut self,
        action: super::transfer::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::transfer::Action;
        let Some(qr) = self.active_tabular_result() else {
            return;
        };
        let text = match action {
            Action::Save(format) => return self.export_result(format, window, cx),
            Action::Copy(format) => prepare_pg_query_export(&qr, "query_result", format).content,
            _ => {
                let table = self.result_table.read(cx);
                let Some((row, col)) = table.selected_cell() else {
                    return;
                };
                let Some(values) = qr.result.rows.get(row) else {
                    return;
                };
                let order = &table.delegate().column_order;
                let names = order
                    .iter()
                    .map(|&i| qr.result.columns[i].clone())
                    .collect::<Vec<_>>();
                let cells = order
                    .iter()
                    .map(|&i| values.get(i).cloned().flatten())
                    .collect::<Vec<_>>();
                super::transfer::selected(action, &names, &cells, col)
            }
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status_notice = Some(crate::locale::Notice::new(
            "클립보드에 복사했습니다.",
            "Copied to clipboard.",
        ));
        cx.notify();
    }

    fn export_result(&mut self, format: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        if self.exporting {
            return;
        }
        let Some(qr) = self.active_tabular_result() else {
            return;
        };
        let base_name = match self.active_result_tab {
            ResultTabSelection::Statement(ix)
                if self
                    .last_script
                    .as_ref()
                    .is_some_and(|s| s.script.statements.len() > 1) =>
            {
                format!("query_result_{}", ix + 1)
            }
            _ => "query_result".to_string(),
        };
        let payload = prepare_pg_query_export(&qr, &base_name, format);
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

    pub fn run_korean_ime_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let probe = self
            .sql_input
            .update(cx, |input, cx| run_korean_ime_sequence(input, window, cx));
        let probe_ok = probe.inserted_ok && !probe.sel_overshoot_bug;
        self.ime_probe_note = Some((probe.summary, probe_ok));
        cx.notify();
    }

    fn render_multi_result_tabs(
        &self,
        exec: &ExecutedScriptState,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let script = &exec.script;
        let total = script.statements.len();
        let succeeded = script.succeeded_count;
        let has_error = script.failed_index.is_some();
        let summary_active = self.active_result_tab == ResultTabSelection::Summary;

        let summary_label = if has_error {
            tr_fmt!("요약 ({succeeded}/{total} · 오류)", "Summary ({succeeded}/{total} · err)")
        } else if script.cancelled {
            tr_fmt!("요약 ({succeeded}/{total} · 취소)", "Summary ({succeeded}/{total} · canceled)")
        } else {
            tr_fmt!("요약 ({succeeded}/{total})", "Summary ({succeeded}/{total})")
        };

        h_flex()
            .id("sql-multi-result-tabs")
            .w_full()
            .overflow_x_scroll()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .bg(palette.toolbar)
            .border_b_1()
            .border_color(palette.line)
            .child(
                div()
                    .id("result-tab-summary")
                    .flex_shrink_0()
                    .px_2()
                    .py(px(3.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(if summary_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if summary_active {
                        palette.control_hover
                    } else {
                        gpui::transparent_black()
                    })
                    .border_1()
                    .border_color(if summary_active {
                        palette.accent_blue.opacity(0.6)
                    } else {
                        gpui::transparent_black()
                    })
                    .text_color(if has_error {
                        palette.prod_fg
                    } else if summary_active {
                        palette.text
                    } else {
                        palette.text_secondary
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.select_result_tab(ResultTabSelection::Summary, cx);
                    }))
                    .child(summary_label),
            )
            .children(script.statements.iter().map(|stmt| {
                let ix = stmt.index;
                let active = self.active_result_tab == ResultTabSelection::Statement(ix);
                let (dot_color, badge_text) = match stmt.status {
                    StatementExecutionStatus::Success => {
                        let summary = stmt
                            .result
                            .as_ref()
                            .map(format_query_result_summary)
                            .unwrap_or_else(|| tr!("완료", "Done").to_string());
                        (palette.success_fg, format!("#{} · {summary}", ix + 1))
                    }
                    StatementExecutionStatus::Error => (
                        palette.prod_fg,
                        tr_fmt!("#{} · 오류", "#{} · Error", ix + 1),
                    ),
                    StatementExecutionStatus::Skipped => (
                        palette.text_muted,
                        tr_fmt!("#{} · 건너뜀", "#{} · Skipped", ix + 1),
                    ),
                };

                h_flex()
                    .id(("result-tab-stmt", ix))
                    .flex_shrink_0()
                    .px_2()
                    .py(px(3.))
                    .gap_1p5()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if active {
                        palette.control_hover
                    } else {
                        gpui::transparent_black()
                    })
                    .border_1()
                    .border_color(if active {
                        palette.accent_blue.opacity(0.6)
                    } else {
                        gpui::transparent_black()
                    })
                    .text_color(if active {
                        palette.text
                    } else {
                        palette.text_secondary
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_result_tab(ResultTabSelection::Statement(ix), cx);
                    }))
                    .child(div().size(px(6.)).rounded_full().bg(dot_color))
                    .child(badge_text)
            }))
            .into_any_element()
    }

    fn render_summary_view(
        &self,
        exec: &ExecutedScriptState,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("sql-script-summary-list")
            .size_full()
            .overflow_y_scroll()
            .bg(palette.canvas)
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(palette.line)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_muted)
                    .child(div().w(px(36.)).child("#"))
                    .child(div().w(px(72.)).child(tr!("상태", "Status")))
                    .child(div().w(px(78.)).child(tr!("위치", "Lines")))
                    .child(div().flex_1().min_w_0().child(tr!("SQL", "SQL")))
                    .child(div().w(px(170.)).child(tr!("결과", "Outcome")))
                    .child(div().w(px(64.)).text_right().child(tr!("시간", "Time"))),
            )
            .children(exec.script.statements.iter().map(|stmt| {
                let ix = stmt.index;
                let (line_start, line_end) = exec.editor_line_range(stmt);
                let line_label = if line_start == line_end {
                    format!("Ln {line_start}")
                } else {
                    format!("Ln {line_start}–{line_end}")
                };
                let (status_label, status_fg, status_bg, outcome_text) = match stmt.status {
                    StatementExecutionStatus::Success => (
                        tr!("완료", "OK"),
                        palette.success_fg,
                        palette.success_bg,
                        stmt.result
                            .as_ref()
                            .map(format_query_result_summary_long)
                            .unwrap_or_else(|| tr!("실행 완료", "Completed").to_string()),
                    ),
                    StatementExecutionStatus::Error => (
                        tr!("오류", "Error"),
                        palette.prod_fg,
                        palette.prod_bg,
                        stmt.error
                            .as_ref()
                            .map(|e| e.message.clone())
                            .unwrap_or_else(|| tr!("실행 오류", "Execution error").to_string()),
                    ),
                    StatementExecutionStatus::Skipped => (
                        tr!("건너뜀", "Skipped"),
                        palette.text_muted,
                        palette.control,
                        tr!("이전 오류/취소로 건너뜀", "Skipped after prior error/cancel")
                            .to_string(),
                    ),
                };
                let time_label = if stmt.status == StatementExecutionStatus::Skipped {
                    "-".to_string()
                } else {
                    format!("{} ms", stmt.elapsed_ms)
                };
                let stmt_byte_start = exec.editor_byte_range(stmt).start;
                let is_error = stmt.status == StatementExecutionStatus::Error;
                let is_success = stmt.status == StatementExecutionStatus::Success;

                h_flex()
                    .id(("summary-row", ix))
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.line_subtle)
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.panel))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if is_success {
                            this.select_result_tab(ResultTabSelection::Statement(ix), cx);
                        } else if is_error {
                            this.jump_to_error(window, cx);
                        } else {
                            this.jump_to_byte_offset(stmt_byte_start, window, cx);
                        }
                    }))
                    .child(
                        div()
                            .w(px(36.))
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette.text_muted)
                            .child(format!("#{}", ix + 1)),
                    )
                    .child(
                        div().w(px(72.)).child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(status_bg)
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(status_fg)
                                .child(status_label),
                        ),
                    )
                    .child(
                        div()
                            .w(px(78.))
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette.accent_blue)
                            .child(line_label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette.text)
                            .child(stmt.preview.clone()),
                    )
                    .child(
                        div()
                            .w(px(170.))
                            .truncate()
                            .text_xs()
                            .text_color(if is_error {
                                palette.prod_fg
                            } else {
                                palette.text_secondary
                            })
                            .child(outcome_text),
                    )
                    .child(
                        div()
                            .w(px(64.))
                            .text_right()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette.text_muted)
                            .child(time_label),
                    )
            }))
            .into_any_element()
    }

    fn render_statement_result_body(
        &self,
        exec: &ExecutedScriptState,
        stmt_index: usize,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(stmt) = exec.script.statements.get(stmt_index) else {
            return div().size_full().into_any_element();
        };
        let is_multi = exec.script.statements.len() > 1;
        let (line_start, line_end) = exec.editor_line_range(stmt);
        let line_label = if line_start == line_end {
            format!("Ln {line_start}")
        } else {
            format!("Ln {line_start}–{line_end}")
        };
        let jump_byte = exec.editor_byte_range(stmt).start;

        v_flex()
            .size_full()
            .when(is_multi, |col| {
                col.child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .bg(palette.panel)
                        .border_b_1()
                        .border_color(palette.line_subtle)
                        .text_xs()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(palette.accent_blue)
                                        .child(format!("#{} · {line_label}", stmt_index + 1)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(palette.text_secondary)
                                        .child(stmt.preview.clone()),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_color(palette.text_muted)
                                        .child(format!("{} ms", stmt.elapsed_ms)),
                                )
                                .child(
                                    Button::new(("reveal-stmt-in-editor", stmt_index))
                                        .label(tr!("편집기로 이동", "Reveal in editor"))
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.jump_to_byte_offset(jump_byte, window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(match stmt.status {
                StatementExecutionStatus::Success => {
                    if stmt.result.as_ref().is_some_and(|r| !r.columns.is_empty()) {
                        let data_px = f32::from(cx.theme().mono_font_size).clamp(10., 22.);
                        let header_h = (data_px + 20.0).round().max(34.0);
                        let row_h = (data_px * 1.45 + 15.0).round().max(30.0);
                        DataTable::new(&self.result_table)
                            .header_row_height(px(header_h))
                            .stripe(true)
                            .bordered(false)
                            .with_size(Size::Size(px(row_h)))
                            .into_any_element()
                    } else {
                        let summary = stmt
                            .result
                            .as_ref()
                            .map(format_query_result_summary_long)
                            .unwrap_or_else(|| tr!("실행 완료", "Completed").to_string());
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .px_4()
                            .child(
                                div()
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .bg(palette.success_bg)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.success_fg)
                                    .child(format!("✓ {summary} · {} ms", stmt.elapsed_ms)),
                            )
                            .child(
                                div()
                                    .max_w(px(560.))
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(palette.text_muted)
                                    .child(stmt.preview.clone()),
                            )
                            .into_any_element()
                    }
                }
                StatementExecutionStatus::Error => {
                    let msg = stmt
                        .error
                        .as_ref()
                        .map(|e| e.message.clone())
                        .unwrap_or_else(|| tr!("실행 오류", "Execution error").to_string());
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .px_4()
                        .child(
                            div()
                                .max_w(px(640.))
                                .px_3()
                                .py_2()
                                .rounded(px(6.))
                                .bg(palette.prod_bg)
                                .border_1()
                                .border_color(palette.prod_fg.opacity(0.4))
                                .text_xs()
                                .text_color(palette.prod_fg)
                                .child(msg),
                        )
                        .child(
                            Button::new(("jump-to-stmt-error", stmt_index))
                                .label(tr!("오류 위치로 이동", "Jump to error"))
                                .small()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.jump_to_error(window, cx);
                                })),
                        )
                        .into_any_element()
                }
                StatementExecutionStatus::Skipped => v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(tr!(
                        "이전 쿼리 오류 또는 취소로 인해 실행되지 않았습니다.",
                        "Skipped due to an earlier error or cancellation."
                    ))
                    .into_any_element(),
            }))
            .into_any_element()
    }
}

impl Render for PgSqlEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let is_mock = self.backend.is_mock();
        // Keep gutter colors synchronized when switching between Dark and Light themes.
        if self
            .last_decoration_sig
            .as_ref()
            .is_some_and(|sig| sig.is_dark != palette.is_dark)
        {
            self.sync_statement_cache_and_decorations(cx);
        }

        let (cursor_pos, char_count, byte_count, marked_range, selected_len) =
            self.sql_input.update(cx, |input, cx| {
                let val = input.value();
                let sel = input.selected_value();
                (
                    input.cursor_position(),
                    val.chars().count(),
                    val.len(),
                    input.marked_text_range(window, cx),
                    if sel.trim().is_empty() {
                        0
                    } else {
                        sel.chars().count()
                    },
                )
            });
        let is_composing = marked_range.is_some();
        let target = self.execution_target(cx);
        let all_statements = self.cached_statements.clone();
        let total_statements = all_statements.len();
        let has_selection = matches!(target, SqlExecutionTarget::Selection { .. });
        let is_multi_buffer = total_statements > 1;
        let run_base_disabled = self.running || self.db_switching || self.disconnected;
        let primary_run_disabled = run_base_disabled
            || matches!(
                target,
                SqlExecutionTarget::NoStatementAtCursor { .. } | SqlExecutionTarget::Empty
            );
        let run_all_disabled = run_base_disabled || total_statements == 0;

        let primary_btn_label = if self.running {
            if self.cancelling {
                tr!("취소 중...", "Canceling...").to_string()
            } else {
                tr!("실행 중...", "Running...").to_string()
            }
        } else if self.db_switching {
            tr!("전환 중...", "Switching...").to_string()
        } else if self.disconnected {
            tr!("연결 끊김", "Disconnected").to_string()
        } else {
            match &target {
                SqlExecutionTarget::Selection {
                    statement_count, ..
                } => {
                    if *statement_count > 1 {
                        tr_fmt!(
                            "▶ 선택 실행 ({statement_count}문)",
                            "▶ Run selection ({statement_count})"
                        )
                    } else {
                        tr!("▶ 선택 실행", "▶ Run selection").to_string()
                    }
                }
                SqlExecutionTarget::CurrentStatement {
                    statement,
                    total_statements,
                } if *total_statements > 1 => {
                    tr_fmt!(
                        "▶ 쿼리 #{} 실행",
                        "▶ Run #{}",
                        statement.index + 1
                    )
                }
                SqlExecutionTarget::NoStatementAtCursor { .. } => {
                    tr!("▶ 현재 쿼리", "▶ Run current").to_string()
                }
                _ => tr!("▶ 실행", "▶ Run").to_string(),
            }
        };

        let subtitle_text = if is_multi_buffer {
            tr!(
                "⌘⏎ 현재 쿼리/선택 · ⌘⇧⏎ 전체 · ⌃⌥↑↓ 이동",
                "⌘⏎ Current/Selection · ⌘⇧⏎ All · ⌃⌥↑↓ Jump"
            )
        } else {
            tr!(
                "선택 영역 또는 전체 실행 · ⌘ + Enter",
                "Run selection or all · ⌘ + Enter"
            )
        };

        let ctx_sql_input = self.sql_input.clone();
        let ctx_primary_label = if has_selection {
            tr!("선택한 SQL 실행 (⌘⏎)", "Run selected SQL (⌘⏎)").to_string()
        } else if is_multi_buffer {
            tr!("현재 쿼리 실행 (⌘⏎)", "Run current statement (⌘⏎)").to_string()
        } else {
            tr!("SQL 실행 (⌘⏎)", "Run SQL (⌘⏎)").to_string()
        };
        let ctx_run_all_label = tr_fmt!(
            "전체 쿼리 실행 ({total_statements}문 · ⌘⇧⏎)",
            "Run all statements ({total_statements} · ⌘⇧⏎)"
        );
        let ctx_format_label = if has_selection {
            tr!("선택한 SQL 정렬 (⌘⇧F)", "Format selected SQL (⌘⇧F)").to_string()
        } else {
            tr!("SQL 정렬 (⌘⇧F)", "Format SQL (⌘⇧F)").to_string()
        };
        let format_disabled = self.running || char_count == 0;
        let show_ctx_run_all = is_multi_buffer || has_selection;
        let (catalog_rel_count, catalog_fn_count, catalog_version_badge) = {
            let cat = self.schema_catalog.borrow();
            (cat.relations.len(), cat.functions.len(), cat.version_badge())
        };
        let diag_count = self.diagnostic_count;

        let has_tabular = self.active_tabular_result().is_some();
        let multi_script_len = self
            .last_script
            .as_ref()
            .map_or(0, |s| s.script.statements.len());

        // Dynamic localized result header summary
        let header_summary = if let Some(ref plan) = self.last_explain {
            match (plan.mode, plan.execution_time_ms) {
                (ExplainMode::Analyze, Some(exec_ms)) => tr_fmt!(
                    "실측 {exec_ms:.2} ms · Cost {:.2}",
                    "Actual {exec_ms:.2} ms · Cost {:.2}",
                    plan.total_cost
                ),
                _ => tr_fmt!(
                    "예상 Cost {:.2} · {} ms",
                    "Est. Cost {:.2} · {} ms",
                    plan.total_cost,
                    plan.elapsed_ms
                ),
            }
        } else {
            match (&self.last_script, self.last_elapsed_ms) {
                (Some(exec), Some(ms)) => {
                    let s = &exec.script;
                    let n = s.statements.len();
                    if n == 1 {
                        let text = s
                            .statements
                            .first()
                            .and_then(|st| st.result.as_ref())
                            .map(format_query_result_summary_long)
                            .unwrap_or_else(|| tr!("실행 완료", "Completed").to_string());
                        format!("{text} · {ms} ms")
                    } else if s.failed_index.is_some() {
                        tr_fmt!(
                            "{}/{n}문 완료 · 오류 1 · {ms} ms",
                            "{}/{n} completed · 1 error · {ms} ms",
                            s.succeeded_count
                        )
                    } else if s.cancelled {
                        tr_fmt!(
                            "{}/{n}문 완료 · 취소됨 · {ms} ms",
                            "{}/{n} completed · canceled · {ms} ms",
                            s.succeeded_count
                        )
                    } else {
                        tr_fmt!(
                            "{}/{n}문 완료 · {ms} ms",
                            "{}/{n} statements · {ms} ms",
                            s.succeeded_count
                        )
                    }
                }
                _ => tr!("실행 대기", "Ready").to_string(),
            }
        };
        let owner_for_explain_menu = cx.weak_entity();
        let explain_disabled = primary_run_disabled
            || matches!(
                target,
                SqlExecutionTarget::Selection {
                    statement_count, ..
                } if statement_count > 1
            );
        let ctx_explain_label = tr!("실행 계획 (EXPLAIN · ⌘E)", "Explain plan (⌘E)").to_string();
        let ctx_explain_analyze_label = tr!(
            "실행 계획 + 실측 (EXPLAIN ANALYZE · ⌘⇧E)",
            "Explain analyze (⌘⇧E)"
        )
        .to_string();

        let owner_for_stmt_menu = cx.weak_entity();
        let stmts_for_menu = all_statements.clone();
        let active_stmt_ix_for_menu = match &target {
            SqlExecutionTarget::CurrentStatement { statement, .. } => Some(statement.index),
            _ => None,
        };

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .on_action(cx.listener(|this, _: &RunCurrentSql, window, cx| {
                this.execute_sql(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RunAllSql, window, cx| {
                this.execute_all_sql(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| {
                this.format_sql_buffer(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TriggerSqlCompletions, window, cx| {
                this.trigger_completions(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExplainCurrentSql, window, cx| {
                this.explain_sql(ExplainMode::Estimate, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExplainAnalyzeCurrentSql, window, cx| {
                this.explain_sql(ExplainMode::Analyze, window, cx);
            }))
            .capture_action(cx.listener(
                |this, _: &gpui_component::input::IndentInline, window, cx| {
                    if this.accept_selected_completion(window, cx) {
                        cx.stop_propagation();
                    }
                },
            ))
            .capture_action(cx.listener(
                |this, _: &gpui_component::input::Replace, window, cx| {
                    this.format_sql_buffer(window, cx);
                    cx.stop_propagation();
                },
            ))
            .capture_action(cx.listener(
                |this, _: &gpui_component::input::ToggleCodeActions, _, cx| {
                    if this.running {
                        this.cancel_execution(cx);
                        cx.stop_propagation();
                    }
                },
            ))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                let key = event.keystroke.key.as_str();
                let cmd_only = mods.platform && !mods.control && !mods.alt;
                if key == "enter" && cmd_only {
                    cx.stop_propagation();
                    window.prevent_default();
                    if mods.shift {
                        this.execute_all_sql(window, cx);
                    } else {
                        this.execute_sql(window, cx);
                    }
                    return;
                }
                if key == "e" && cmd_only {
                    cx.stop_propagation();
                    window.prevent_default();
                    let mode = if mods.shift {
                        ExplainMode::Analyze
                    } else {
                        ExplainMode::Estimate
                    };
                    this.explain_sql(mode, window, cx);
                    return;
                }
                if key == "f" && cmd_only && mods.shift {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.format_sql_buffer(window, cx);
                    return;
                }
                if key == "tab" && !mods.control && !mods.platform && !mods.alt && !mods.shift
                    && this.accept_selected_completion(window, cx)
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if this.handle_completion_shortcut(event, window, cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if key == "." && cmd_only && !mods.shift && this.running {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.cancel_execution(cx);
                    return;
                }
                if mods.control && mods.alt && !mods.platform && !mods.shift {
                    if key == "up" {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.jump_to_adjacent_statement(-1, window, cx);
                    } else if key == "down" {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.jump_to_adjacent_statement(1, window, cx);
                    }
                }
            }))
            .child(
                v_resizable("pg-sql-vertical-split")
                    .child(
                        resizable_panel()
                            .size(px(360.))
                            .size_range(px(180.)..px(720.))
                            .child(
                                v_flex()
                                    .size_full()
                                    .bg(palette.canvas)
                                    .child(
                                        h_flex()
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
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.text)
                                                            .child(tr!("SQL 편집기", "SQL editor")),
                                                    )
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_xs()
                                                            .text_color(palette.text_muted)
                                                            .child(subtitle_text),
                                                    )
                                                    .when(is_mock, |row| {
                                                        row.child(
                                                            Button::new("preset-sales")
                                                                .label(tr!("매출 집계", "Revenue"))
                                                                .small()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.set_sql_and_run(
                                                                            DEFAULT_SQL_QUERY,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("preset-multi")
                                                                .label(tr!("다중 쿼리", "Multi-SQL"))
                                                                .small()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.set_sql_text(
                                                                            MULTI_QUERY_PRESET,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                        this.execute_all_sql(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("preset-korean")
                                                                .label(tr!("한글 쿼리", "Korean SQL"))
                                                                .small()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.set_sql_and_run(
                                                                            KOREAN_SQL_PRESET,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("preset-count")
                                                                .label(tr!("5만건 COUNT", "50k count"))
                                                                .small()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.set_sql_and_run(
                                                                            COUNT_50K_PRESET,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        h_flex()
                                                            .px_2()
                                                            .py(px(3.))
                                                            .gap_1()
                                                            .rounded(px(5.))
                                                            .bg(if self.is_production {
                                                                palette.prod_bg
                                                            } else {
                                                                palette.control
                                                            })
                                                            .border_1()
                                                            .border_color(if self.is_production {
                                                                palette.prod_fg.opacity(0.45)
                                                            } else {
                                                                palette.line
                                                            })
                                                            .text_xs()
                                                            .when(self.disconnected, |row| {
                                                                row.child(
                                                                    div()
                                                                        .text_color(palette.prod_fg)
                                                                        .font_weight(
                                                                            FontWeight::BOLD,
                                                                        )
                                                                        .child(tr!(
                                                                            "연결 끊김 ·",
                                                                            "Disconnected ·"
                                                                        )),
                                                                )
                                                            })
                                                            .when(
                                                                !self.disconnected
                                                                    && self.db_switching,
                                                                |row| {
                                                                    row.child(
                                                                        div()
                                                                            .text_color(
                                                                                palette.dirty_fg,
                                                                            )
                                                                            .font_weight(
                                                                                FontWeight::SEMIBOLD,
                                                                            )
                                                                            .child(tr!(
                                                                                "DB 전환 중 ·",
                                                                                "Switching database ·"
                                                                            )),
                                                                    )
                                                                },
                                                            )
                                                            .when(self.is_production, |row| {
                                                                row.child(
                                                                    div()
                                                                        .text_color(palette.prod_fg)
                                                                        .font_weight(
                                                                            FontWeight::SEMIBOLD,
                                                                        )
                                                                        .child(tr!(
                                                                            "▲ 운영",
                                                                            "▲ Production"
                                                                        )),
                                                                )
                                                            })
                                                            .when(
                                                                !self.disconnected
                                                                    && self.reconnect_required,
                                                                |row| {
                                                                    row.child(
                                                                        div()
                                                                            .text_color(
                                                                                palette.dirty_fg,
                                                                            )
                                                                            .font_weight(
                                                                                FontWeight::BOLD,
                                                                            )
                                                                            .child(tr!(
                                                                                "재연결 필요 ·",
                                                                                "Reconnect required ·"
                                                                            )),
                                                                    )
                                                                },
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_color(palette.text)
                                                                    .child(
                                                                        self.target_label.clone(),
                                                                    ),
                                                            ),
                                                    )
                                                    .child(
                                                        Button::new("format-sql-btn")
                                                            .label(tr!("정렬", "Format"))
                                                            .small()
                                                            .ghost()
                                                            .disabled(format_disabled)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.format_sql_buffer(
                                                                        window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .when(!self.running, |row| {
                                                        let owner_e =
                                                            owner_for_explain_menu.clone();
                                                        row.child(
                                                            Button::new("explain-sql-btn")
                                                                .label(tr!(
                                                                    "실행 계획 ▾",
                                                                    "Explain ▾"
                                                                ))
                                                                .small()
                                                                .ghost()
                                                                .disabled(explain_disabled)
                                                                .dropdown_menu_with_anchor(
                                                                    Anchor::TopRight,
                                                                    move |menu, _, _| {
                                                                        let o1 = owner_e.clone();
                                                                        let o2 = owner_e.clone();
                                                                        menu.item(
                                                                            PopupMenuItem::new(
                                                                                tr!(
                                                                                    "EXPLAIN · 예상 비용 (⌘E)",
                                                                                    "EXPLAIN · Estimate (⌘E)"
                                                                                ),
                                                                            )
                                                                            .on_click(
                                                                                move |_,
                                                                                      window,
                                                                                      cx| {
                                                                                    let _ = o1.update(
                                                                                        cx,
                                                                                        |v, cx| {
                                                                                            v.explain_sql(
                                                                                                ExplainMode::Estimate,
                                                                                                window,
                                                                                                cx,
                                                                                            );
                                                                                        },
                                                                                    );
                                                                                },
                                                                            ),
                                                                        )
                                                                        .item(
                                                                            PopupMenuItem::new(
                                                                                tr!(
                                                                                    "EXPLAIN ANALYZE · 실제 실행 + 버퍼 (⌘⇧E)",
                                                                                    "EXPLAIN ANALYZE · Actual + Buffers (⌘⇧E)"
                                                                                ),
                                                                            )
                                                                            .on_click(
                                                                                move |_,
                                                                                      window,
                                                                                      cx| {
                                                                                    let _ = o2.update(
                                                                                        cx,
                                                                                        |v, cx| {
                                                                                            v.explain_sql(
                                                                                                ExplainMode::Analyze,
                                                                                                window,
                                                                                                cx,
                                                                                            );
                                                                                        },
                                                                                    );
                                                                                },
                                                                            ),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                    })
                                                    .when(self.running, |row| {
                                                        row.child(
                                                            Button::new("cancel-sql-btn")
                                                                .label(tr!("■ 중지", "■ Stop"))
                                                                .small()
                                                                .danger()
                                                                .disabled(self.cancelling)
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.cancel_execution(cx);
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .when(
                                                        !self.running
                                                            && (is_multi_buffer || has_selection),
                                                        |row| {
                                                            row.child(
                                                                Button::new("run-all-sql-btn")
                                                                    .label(if is_multi_buffer {
                                                                        tr_fmt!(
                                                                            "전체 실행 ({total_statements})",
                                                                            "Run all ({total_statements})"
                                                                        )
                                                                    } else {
                                                                        tr!("전체 실행", "Run all")
                                                                            .to_string()
                                                                    })
                                                                    .small()
                                                                    .disabled(run_all_disabled)
                                                                    .on_click(cx.listener(
                                                                        |this, _, window, cx| {
                                                                            this.execute_all_sql(
                                                                                window, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    )
                                                    .child(
                                                        Button::new("run-sql-btn")
                                                            .label(primary_btn_label)
                                                            .small()
                                                            .primary()
                                                            .disabled(primary_run_disabled)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.execute_sql(window, cx);
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .when_some(self.pending_explain_confirm.clone(), |pane, pending| {
                                        let warn_msg = match (pending.is_production, pending.is_mutating) {
                                            (true, true) => tr!(
                                                "▲ 운영 DB에서 데이터 변경 SQL에 EXPLAIN ANALYZE를 실행하면 실제로 변경이 반영됩니다. 실행할까요?",
                                                "▲ EXPLAIN ANALYZE executes this mutating SQL on Production and applies changes. Continue?"
                                            ),
                                            (false, true) => tr!(
                                                "▲ EXPLAIN ANALYZE는 데이터 변경 SQL(INSERT/UPDATE/DELETE 등)을 실제로 실행합니다. 계속할까요?",
                                                "▲ EXPLAIN ANALYZE actually executes mutating SQL (INSERT/UPDATE/DELETE). Continue?"
                                            ),
                                            _ => tr!(
                                                "▲ 운영 DB에서 EXPLAIN ANALYZE는 쿼리를 실제로 실행합니다. 예상 비용만 보려면 EXPLAIN을 사용하세요.",
                                                "▲ EXPLAIN ANALYZE actually runs the query on Production. Use EXPLAIN for safe estimates."
                                            ),
                                        };
                                        pane.child(
                                            h_flex()
                                                .px_3()
                                                .py_1p5()
                                                .gap_2()
                                                .items_center()
                                                .justify_between()
                                                .bg(if pending.is_mutating {
                                                    palette.prod_bg
                                                } else {
                                                    palette.dirty_bg
                                                })
                                                .border_b_1()
                                                .border_color(if pending.is_mutating {
                                                    palette.prod_fg.opacity(0.45)
                                                } else {
                                                    palette.dirty_border
                                                })
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(if pending.is_mutating {
                                                                    palette.prod_fg
                                                                } else {
                                                                    palette.dirty_fg
                                                                })
                                                                .child(warn_msg),
                                                        )
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(11.))
                                                                .font_family(
                                                                    cx.theme()
                                                                        .mono_font_family
                                                                        .clone(),
                                                                )
                                                                .text_color(palette.text_secondary)
                                                                .child(tr_fmt!(
                                                                    "대상 SQL: {}",
                                                                    "Target SQL: {}",
                                                                    pending.preview
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_shrink_0()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .child(
                                                            Button::new("explain-confirm-estimate")
                                                                .label(tr!(
                                                                    "예상 계획 (EXPLAIN)",
                                                                    "Safe EXPLAIN"
                                                                ))
                                                                .xsmall()
                                                                .primary()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.confirm_pending_explain(
                                                                            ExplainMode::Estimate,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("explain-confirm-analyze")
                                                                .label(tr!(
                                                                    "실제 실행 (ANALYZE)",
                                                                    "Run ANALYZE"
                                                                ))
                                                                .xsmall()
                                                                .danger()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.confirm_pending_explain(
                                                                            ExplainMode::Analyze,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("explain-confirm-cancel")
                                                                .label(tr!("취소", "Cancel"))
                                                                .xsmall()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.cancel_pending_explain(
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        )
                                    })
                                    .when(!self.disconnected && self.reconnect_required, |pane| {
                                        pane.child(
                                            div()
                                                .px_3()
                                                .py_1p5()
                                                .bg(palette.dirty_bg)
                                                .border_b_1()
                                                .border_color(palette.dirty_border)
                                                .text_xs()
                                                .text_color(palette.dirty_fg)
                                                .child(tr!(
                                                    "프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요.",
                                                    "Connection settings changed. Reconnect to use the new server."
                                                )),
                                        )
                                    })
                                    .when(self.disconnected, |pane| {
                                        let targets = self.available_pg_targets.clone();
                                        pane.child(
                                            v_flex()
                                                .px_3()
                                                .py_1p5()
                                                .gap_1p5()
                                                .bg(palette.prod_bg)
                                                .border_b_1()
                                                .border_color(palette.prod_fg.opacity(0.4))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(palette.prod_fg)
                                                        .child(tr!(
                                                            "서버 연결이 끊어졌습니다. 작성한 SQL 내용은 안전하게 보존되며 이전 결과는 초기화되었습니다. 다시 연결한 뒤 수동으로 실행하세요.",
                                                            "Disconnected. Your SQL has been preserved and previous results cleared. Reconnect and run it manually."
                                                        )),
                                                )
                                                .when(!targets.is_empty(), |banner| {
                                                    banner.child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .flex_wrap()
                                                            .items_center()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_weight(
                                                                        FontWeight::SEMIBOLD,
                                                                    )
                                                                    .text_color(palette.text)
                                                                    .child(tr!(
                                                                        "연결 대상 선택:",
                                                                        "Connection"
                                                                    )),
                                                            )
                                                            .children(
                                                                targets.into_iter().enumerate().map(
                                                                    |(ix, target)| {
                                                                        let target_cid =
                                                                            target.connection_id;
                                                                        let mut btn_label =
                                                                            if target.is_production
                                                                            {
                                                                                format!(
                                                                                    "▲ {}",
                                                                                    target.label
                                                                                )
                                                                            } else {
                                                                                target.label
                                                                            };
                                                                        if target.reconnect_required
                                                                        {
                                                                            btn_label.push_str(tr!(
                                                                                " (재연결 필요)",
                                                                                " (reconnect required)"
                                                                            ));
                                                                        }
                                                                        Button::new((
                                                                            "rebind-pg-target",
                                                                            ix,
                                                                        ))
                                                                        .label(btn_label)
                                                                        .xsmall()
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                this.request_rebind_session(
                                                                                    target_cid.clone(),
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        ))
                                                                    },
                                                                ),
                                                            ),
                                                    )
                                                }),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h_0()
                                            .w_full()
                                            .p_1p5()
                                            .child(
                                                Editor::new(&self.sql_input)
                                                    .h_full()
                                                    .bordered(false)
                                                    .context_menu(move |mut menu, _, cx| {
                                                        menu = menu.menu_with_disabled(
                                                            ctx_primary_label.clone(),
                                                            primary_run_disabled,
                                                            Box::new(RunCurrentSql),
                                                        );
                                                        if show_ctx_run_all {
                                                            menu = menu.menu_with_disabled(
                                                                ctx_run_all_label.clone(),
                                                                run_all_disabled,
                                                                Box::new(RunAllSql),
                                                            );
                                                        }
                                                        menu = menu.menu_with_disabled(
                                                            ctx_explain_label.clone(),
                                                            explain_disabled,
                                                            Box::new(ExplainCurrentSql),
                                                        );
                                                        menu = menu.menu_with_disabled(
                                                            ctx_explain_analyze_label.clone(),
                                                            explain_disabled,
                                                            Box::new(ExplainAnalyzeCurrentSql),
                                                        );
                                                        menu = menu.menu_with_disabled(
                                                            ctx_format_label.clone(),
                                                            format_disabled,
                                                            Box::new(FormatSql),
                                                        );
                                                        menu = menu.menu(
                                                            tr!(
                                                                "자동완성 추천 (⌃Space / ⌥Space)",
                                                                "Autocomplete (⌃Space / ⌥Space)"
                                                            ),
                                                            Box::new(TriggerSqlCompletions),
                                                        );
                                                        menu = menu.separator();
                                                        let caps = ctx_sql_input
                                                            .read(cx)
                                                            .context_menu_capabilities();
                                                        default_context_menu(menu, caps)
                                                    }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .px_3()
                                            .py_1()
                                            .gap_2()
                                            .items_center()
                                            .justify_between()
                                            .bg(palette.panel)
                                            .border_t_1()
                                            .border_color(palette.line_subtle)
                                            .text_size(px(11.))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .min_w_0()
                                                    .text_color(palette.text_muted)
                                                    .child(
                                                        div().flex_shrink_0().child(format!(
                                                            "Ln {}, Col {}",
                                                            cursor_pos.line + 1,
                                                            cursor_pos.character + 1
                                                        )),
                                                    )
                                                    .when(is_multi_buffer && !has_selection, |row| {
                                                        let (pill_label, pill_active) = match &target {
                                                            SqlExecutionTarget::CurrentStatement {
                                                                statement,
                                                                total_statements,
                                                            } => {
                                                                let lines = if statement.start_line
                                                                    == statement.end_line
                                                                {
                                                                    format!(
                                                                        "Ln {}",
                                                                        statement.start_line
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "Ln {}–{}",
                                                                        statement.start_line,
                                                                        statement.end_line
                                                                    )
                                                                };
                                                                (
                                                                    tr_fmt!(
                                                                        "쿼리 {}/{total_statements} · {lines} ▾",
                                                                        "Query {}/{total_statements} · {lines} ▾",
                                                                        statement.index + 1
                                                                    ),
                                                                    true,
                                                                )
                                                            }
                                                            _ => (
                                                                tr_fmt!(
                                                                    "쿼리 {total_statements}개 · 커서 밖 ▾",
                                                                    "{total_statements} queries · outside ▾"
                                                                ),
                                                                false,
                                                            ),
                                                        };
                                                        let menu_stmts = stmts_for_menu.clone();
                                                        let menu_owner =
                                                            owner_for_stmt_menu.clone();
                                                        row.child(
                                                            Button::new("sql-stmt-picker")
                                                                .label(pill_label)
                                                                .xsmall()
                                                                .ghost()
                                                                .text_color(if pill_active {
                                                                    palette.accent_blue
                                                                } else {
                                                                    palette.text_muted
                                                                })
                                                                .dropdown_menu_with_anchor(
                                                                    Anchor::BottomLeft,
                                                                    move |mut menu, _, _| {
                                                                        for s in &menu_stmts {
                                                                            let idx = s.index;
                                                                            let owner =
                                                                                menu_owner.clone();
                                                                            let line_part = if s
                                                                                .start_line
                                                                                == s.end_line
                                                                            {
                                                                                format!(
                                                                                    "Ln {}",
                                                                                    s.start_line
                                                                                )
                                                                            } else {
                                                                                format!(
                                                                                    "Ln {}–{}",
                                                                                    s.start_line,
                                                                                    s.end_line
                                                                                )
                                                                            };
                                                                            let item_label = format!(
                                                                                "#{} ({line_part}) {}",
                                                                                idx + 1,
                                                                                s.preview
                                                                            );
                                                                            menu = menu.item(
                                                                                PopupMenuItem::new(
                                                                                    item_label,
                                                                                )
                                                                                .checked(
                                                                                    active_stmt_ix_for_menu
                                                                                        == Some(idx),
                                                                                )
                                                                                .on_click(
                                                                                    move |_,
                                                                                          window,
                                                                                          cx| {
                                                                                        let _ = owner.update(cx, |v, cx| {
                                                                                            v.jump_to_statement(idx, window, cx);
                                                                                        });
                                                                                    },
                                                                                ),
                                                                            );
                                                                        }
                                                                        menu
                                                                    },
                                                                ),
                                                        )
                                                        .child(
                                                            Button::new("sql-prev-stmt-btn")
                                                                .label("↑")
                                                                .xsmall()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.jump_to_adjacent_statement(
                                                                            -1, window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("sql-next-stmt-btn")
                                                                .label("↓")
                                                                .xsmall()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.jump_to_adjacent_statement(
                                                                            1, window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .when_some(
                                                        match &target {
                                                            SqlExecutionTarget::CurrentStatement {
                                                                statement,
                                                                total_statements,
                                                            } if *total_statements > 1 => {
                                                                Some(statement.preview.clone())
                                                            }
                                                            _ => None,
                                                        },
                                                        |row, preview| {
                                                            row.child(
                                                                div()
                                                                    .truncate()
                                                                    .max_w(px(340.))
                                                                    .font_family(
                                                                        cx.theme()
                                                                            .mono_font_family
                                                                            .clone(),
                                                                    )
                                                                    .text_color(
                                                                        palette.text_secondary,
                                                                    )
                                                                    .child(preview),
                                                            )
                                                        },
                                                    )
                                                    .when(has_selection, |row| {
                                                        let sel_badge = match &target {
                                                            SqlExecutionTarget::Selection {
                                                                statement_count,
                                                                ..
                                                            } if *statement_count > 1 => tr_fmt!(
                                                                "선택 영역 ({statement_count}문 · {selected_len}자)",
                                                                "Selection ({statement_count} queries · {selected_len} chars)"
                                                            ),
                                                            _ => tr_fmt!(
                                                                "선택 영역 ({selected_len}자)",
                                                                "Selection ({selected_len} chars)"
                                                            ),
                                                        };
                                                        row.child(
                                                            div()
                                                                .px(px(6.))
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(palette.accent_blue_bg)
                                                                .text_color(palette.accent_blue)
                                                                .child(sel_badge),
                                                        )
                                                    })
                                                    .when(is_mock, |row| {
                                                        row.child(tr_fmt!(
                                                            "{char_count}자 · {byte_count}B UTF-8",
                                                            "{char_count} chars · {byte_count}B UTF-8"
                                                        ))
                                                        .child(
                                                            div()
                                                                .px(px(6.))
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(if is_composing {
                                                                    palette.dirty_bg
                                                                } else {
                                                                    palette.control
                                                                })
                                                                .text_color(if is_composing {
                                                                    palette.dirty_fg
                                                                } else {
                                                                    palette.text_secondary
                                                                })
                                                                .child(if let Some(r) = marked_range
                                                                {
                                                                    tr_fmt!(
                                                                        "IME 조합 중 ({}..{})",
                                                                        "IME composing ({}..{})",
                                                                        r.start,
                                                                        r.end
                                                                    )
                                                                } else {
                                                                    tr!(
                                                                        "IME 대기 (NSTextInputClient)",
                                                                        "IME ready (NSTextInputClient)"
                                                                    )
                                                                    .to_string()
                                                                }),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap_2()
                                                    .when(diag_count > 0, |row| {
                                                        let has_errors =
                                                            self.diagnostic_error_count > 0;
                                                        let label = if has_errors {
                                                            tr_fmt!(
                                                                "▲ 문법 오류 {diag_count}",
                                                                "▲ {diag_count} syntax"
                                                            )
                                                        } else {
                                                            tr_fmt!(
                                                                "▲ 버전 호환성 {diag_count}",
                                                                "▲ {diag_count} version"
                                                            )
                                                        };
                                                        row.child(
                                                            Button::new("sql-diag-pill")
                                                                .label(label)
                                                                .xsmall()
                                                                .ghost()
                                                                .text_color(if has_errors {
                                                                    palette.prod_fg
                                                                } else {
                                                                    palette.dirty_fg
                                                                })
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.jump_to_first_diagnostic(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .when_some(
                                                        catalog_version_badge.clone(),
                                                        |row, ver| {
                                                            row.child(
                                                                div()
                                                                    .px_1p5()
                                                                    .py_0p5()
                                                                    .rounded_sm()
                                                                    .bg(palette.field)
                                                                    .border_1()
                                                                    .border_color(
                                                                        palette.line_subtle,
                                                                    )
                                                                    .text_color(
                                                                        palette.text_secondary,
                                                                    )
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .child(tr_fmt!(
                                                                        "{ver} 문법",
                                                                        "{ver} grammar"
                                                                    )),
                                                            )
                                                        },
                                                    )
                                                    .child(
                                                        Button::new("sql-complete-btn")
                                                            .label(tr!(
                                                                "⌃Space 자동완성",
                                                                "⌃Space Complete"
                                                            ))
                                                            .xsmall()
                                                            .ghost()
                                                            .text_color(palette.text_secondary)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.trigger_completions(
                                                                        window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .when(is_mock, |row| {
                                                        row.when_some(
                                                            self.ime_probe_note.clone(),
                                                            |row, (note, ok)| {
                                                                row.child(
                                                                    div()
                                                                        .text_size(px(10.5))
                                                                        .text_color(if ok {
                                                                            palette.success_fg
                                                                        } else {
                                                                            palette.prod_fg
                                                                        })
                                                                        .child(note),
                                                                )
                                                            },
                                                        )
                                                        .child(
                                                            Button::new("ime-probe-btn")
                                                                .label(tr!(
                                                                    "한글 IME 진단",
                                                                    "Korean IME diagnostic"
                                                                ))
                                                                .xsmall()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.run_korean_ime_probe(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .when(!is_mock, |row| {
                                                        row.when(catalog_rel_count > 0, |row| {
                                                            let meta_label = if catalog_fn_count > 0
                                                            {
                                                                tr_fmt!(
                                                                    "테이블 {catalog_rel_count} · 함수 {catalog_fn_count}",
                                                                    "{catalog_rel_count} tables · {catalog_fn_count} fns"
                                                                )
                                                            } else {
                                                                tr_fmt!(
                                                                    "테이블 {catalog_rel_count}",
                                                                    "{catalog_rel_count} tables"
                                                                )
                                                            };
                                                            row.child(
                                                                div()
                                                                    .text_color(palette.text_muted)
                                                                    .child(meta_label),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .text_color(palette.text_muted)
                                                                .child(if is_multi_buffer {
                                                                    tr!(
                                                                        "⌘⏎ 현재 · ⌘⇧⏎ 전체 · ⌘⇧F 정렬",
                                                                        "⌘⏎ Run · ⌘⇧⏎ All · ⌘⇧F Format"
                                                                    )
                                                                } else {
                                                                    tr!(
                                                                        "⌘⏎ 실행 · ⌘⇧F 정렬",
                                                                        "⌘⏎ Run · ⌘⇧F Format"
                                                                    )
                                                                }),
                                                        )
                                                    }),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        resizable_panel().child(
                            v_flex()
                                .size_full()
                                .bg(palette.canvas)
                                .child(
                                    h_flex()
                                        .px_3()
                                        .py_1p5()
                                        .items_center()
                                        .justify_between()
                                        .bg(palette.panel)
                                        .border_b_1()
                                        .border_color(palette.line)
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text)
                                                        .child(if self.last_explain.is_some() {
                                                            tr!("실행 계획", "Execution plan")
                                                        } else {
                                                            tr!("쿼리 결과", "Query results")
                                                        }),
                                                )
                                                .when_some(
                                                    self.status_notice
                                                        .as_ref()
                                                        .map(|n| n.text().to_owned()),
                                                    |row, msg| {
                                                        row.child(
                                                            div()
                                                                .truncate()
                                                                .text_xs()
                                                                .text_color(palette.success_fg)
                                                                .child(msg),
                                                        )
                                                    },
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_muted)
                                                        .child(header_summary),
                                                )
                                                .when(
                                                    has_tabular
                                                        && self
                                                            .result_table
                                                            .read(cx)
                                                            .delegate()
                                                            .has_custom_column_order(),
                                                    |row| {
                                                        row.child(
                                                            Button::new("sql-reset-col-order")
                                                                .label(tr!(
                                                                    "열 초기화",
                                                                    "Reset columns"
                                                                ))
                                                                .small()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.reset_result_column_order(
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    },
                                                )
                                                .child(super::transfer::menus(
                                                    cx,
                                                    !has_tabular || self.exporting,
                                                    has_tabular
                                                        && self
                                                            .result_table
                                                            .read(cx)
                                                            .selected_cell()
                                                            .is_some(),
                                                    true,
                                                    Self::transfer,
                                                )),
                                        ),
                                )
                                .when_some(self.error_message.clone(), |this, err| {
                                    let has_err_loc = self.last_error_location.is_some();
                                    this.child(
                                        h_flex()
                                            .px_3()
                                            .py_2()
                                            .gap_2()
                                            .items_center()
                                            .justify_between()
                                            .bg(palette.prod_bg)
                                            .border_b_1()
                                            .border_color(palette.prod_fg.opacity(0.35))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_color(palette.prod_fg)
                                                    .text_xs()
                                                    .child(err),
                                            )
                                            .when(has_err_loc, |row| {
                                                row.child(
                                                    Button::new("sql-jump-error-btn")
                                                        .label(tr!("위치로 이동", "Go to error"))
                                                        .xsmall()
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.jump_to_error(window, cx);
                                                            },
                                                        )),
                                                )
                                            }),
                                    )
                                })
                                .when_some(
                                    self.last_script
                                        .as_ref()
                                        .filter(|_| multi_script_len > 1)
                                        .cloned(),
                                    |this, exec| {
                                        this.child(self.render_multi_result_tabs(&exec, palette, cx))
                                    },
                                )
                                .child(div().flex_1().min_h_0().w_full().child(
                                    if let Some(ref plan) = self.last_explain {
                                        render_explain_panel(
                                            plan,
                                            self.explain_view_mode,
                                            palette,
                                            cx,
                                            Self::set_explain_view_mode,
                                            Self::copy_explain_plan,
                                        )
                                    } else if let Some(ref exec) = self.last_script {
                                        match self.active_result_tab {
                                            ResultTabSelection::Summary => {
                                                self.render_summary_view(exec, palette, cx)
                                            }
                                            ResultTabSelection::Statement(ix) => {
                                                self.render_statement_result_body(
                                                    exec, ix, palette, cx,
                                                )
                                            }
                                        }
                                    } else {
                                        h_flex()
                                            .size_full()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .text_color(palette.text_muted)
                                            .child(if is_multi_buffer {
                                                tr!(
                                                    "⌘+Enter로 현재 쿼리를, ⌘+Shift+Enter로 전체 쿼리를 실행할 수 있습니다.",
                                                    "Press ⌘Enter to run the current query, or ⌘⇧Enter to run all."
                                                )
                                            } else {
                                                tr!(
                                                    "⌘+Enter로 쿼리를 실행하면 결과가 여기에 표시됩니다.",
                                                    "Press ⌘Enter to see query results here."
                                                )
                                            })
                                            .into_any_element()
                                    },
                                )),
                        ),
                    ),
            )
    }
}
