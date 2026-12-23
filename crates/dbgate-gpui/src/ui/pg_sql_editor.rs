use crate::backend::{CommandError, DbGateBackend, ExportFormat, PgQueryResult};
use crate::export_flow::{prepare_pg_query_export, save_export_with_dialog};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use dbgate_core::format_cell_display;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState};
use gpui_component::resizable::{resizable_panel, v_resizable};
use gpui_component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_component::{ActiveTheme, Disableable, Sizable, Size, h_flex, v_flex};
use std::ops::Range;
use std::sync::Arc;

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

const LIVE_DEFAULT_SQL: &str = r#"-- SQL 쿼리를 입력하고 ⌘+Enter 또는 [실행] 버튼을 누르세요.
SELECT current_database() AS database, current_user AS user_name, version();"#;

const LIVE_DEFAULT_SQL_EN: &str = r#"-- Enter SQL and press ⌘Enter or click Run.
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
    result_table: Entity<TableState<QueryResultDelegate>>,
    last_result: Option<Arc<PgQueryResult>>,
    last_summary: Option<String>,
    last_elapsed_ms: Option<u64>,
    has_result: bool,
    running: bool,
    exporting: bool,
    db_switching: bool,
    disconnected: bool,
    available_pg_targets: Vec<PgRebindTarget>,
    request_seq: u64,
    settled_responses: u64,
    session_generation: u64,
    status_notice: Option<crate::locale::Notice>,
    error_message: Option<String>,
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
        } else {
            if crate::locale::english() {
                LIVE_DEFAULT_SQL_EN
            } else {
                LIVE_DEFAULT_SQL
            }
        };
        let sql_input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .default_value(initial_sql)
        });
        let result_table = cx.new(|cx| {
            TableState::new(QueryResultDelegate::empty(), window, cx)
                .col_resizable(true)
                .col_movable(true)
                .row_selectable(true)
                .cell_selectable(true)
                .row_header(false)
        });
        let observe_sql = cx.observe(&sql_input, |_, _, cx| cx.notify());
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

        let mut view = Self {
            backend,
            connection_id,
            expected_database,
            target_label,
            is_production,
            reconnect_required: false,
            sql_input,
            result_table,
            last_result: None,
            last_summary: None,
            last_elapsed_ms: None,
            has_result: false,
            running: false,
            exporting: false,
            db_switching: initial_db_switching,
            disconnected: false,
            available_pg_targets: Vec::new(),
            request_seq: 0,
            settled_responses: 0,
            session_generation: initial_session_generation,
            status_notice: None,
            error_message: None,
            ime_probe_note: None,
            _subscriptions: vec![observe_sql, observe_table],
        };
        // Only auto-execute the demo SQL in mock mode when the connection is not switching DBs.
        if is_mock && !initial_db_switching {
            view.execute_sql(window, cx);
        }
        view
    }

    pub fn sql_editor_state(&self) -> Entity<EditorState> {
        self.sql_input.clone()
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

    pub fn active_sql_to_execute(&self, cx: &App) -> String {
        let state = self.sql_input.read(cx);
        let full = state.value();
        let selected = state.selected_value();
        resolve_execution_text(&full, &selected)
    }

    pub fn has_result(&self) -> bool {
        self.has_result && self.last_result.is_some()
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
        self.last_summary = None;
        self.last_elapsed_ms = None;
        self.has_result = false;
        self.status_notice = None;
        self.result_table.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
            cx.notify();
        });
    }

    pub fn set_db_switching(&mut self, switching: bool, generation: u64, cx: &mut Context<Self>) {
        self.db_switching = switching;
        self.session_generation = generation;
        if switching {
            self.request_seq = self.request_seq.wrapping_add(1);
            self.running = false;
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
        self.error_message = None;
        self.clear_result(cx);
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
        self.session_generation = generation;
        self.request_seq = self.request_seq.wrapping_add(1);
        self.error_message = None;
        self.clear_result(cx);
        self.status_notice = Some(crate::locale::Notice::new(
            "다시 연결되었습니다. 준비되면 ⌘Enter 또는 실행 버튼으로 수동 실행하세요.",
            "Reconnected. Press ⌘Enter or Run when ready.",
        ));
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
        cx.notify();
    }

    pub fn set_sql_text(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = sql.to_string();
        self.sql_input.update(cx, |input, cx| {
            input.set_value(owned, window, cx);
        });
        cx.notify();
    }

    pub fn set_sql_and_run(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = sql.to_string();
        self.sql_input.update(cx, |input, cx| {
            input.set_value(owned, window, cx);
        });
        self.execute_sql(window, cx);
    }

    pub fn execute_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.db_switching || self.disconnected {
            return;
        }
        let sql = self.active_sql_to_execute(cx);
        self.request_seq = self.request_seq.wrapping_add(1);
        let req_seq = self.request_seq;
        let expected_gen = self.session_generation;
        self.running = true;
        self.error_message = None;
        self.clear_result(cx);

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let expected_db = self.expected_database.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .execute_in_database(&conn_id, expected_db.as_deref(), &sql)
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
                match res {
                    Ok(qr) => {
                        let qr = Arc::new(qr);
                        let stmt_suffix = if qr.result.statement_count > 1 {
                            tr_fmt!(" · {}문", " · {} statements", qr.result.statement_count)
                        } else {
                            String::new()
                        };
                        view.last_summary = Some(format!("{}{stmt_suffix}", qr.summary));
                        view.last_elapsed_ms = Some(qr.elapsed_ms);
                        view.has_result = true;
                        view.error_message = None;
                        view.result_table.update(cx, |table, cx| {
                            table.delegate_mut().set_result(&qr);
                            table.refresh(cx);
                            cx.notify();
                        });
                        view.last_result = Some(qr);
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

    fn transfer(
        &mut self,
        action: super::transfer::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::transfer::Action;
        let Some(qr) = self.last_result.as_ref() else {
            return;
        };
        let text = match action {
            Action::Save(format) => return self.export_result(format, window, cx),
            Action::Copy(format) => prepare_pg_query_export(qr, "query_result", format).content,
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
        let Some(ref qr) = self.last_result else {
            return;
        };
        let payload = prepare_pg_query_export(qr, "query_result", format);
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
}

impl Render for PgSqlEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let is_mock = self.backend.is_mock();
        let (cursor_pos, char_count, byte_count, marked_range, has_selection) =
            self.sql_input.update(cx, |input, cx| {
                let val = input.value();
                let sel = input.selected_value();
                (
                    input.cursor_position(),
                    val.chars().count(),
                    val.len(),
                    input.marked_text_range(window, cx),
                    !sel.trim().is_empty(),
                )
            });
        let is_composing = marked_range.is_some();
        let run_disabled = self.running || self.db_switching || self.disconnected;

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let is_run_shortcut = event.keystroke.key == "enter"
                    && event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt;
                if is_run_shortcut {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.execute_sql(window, cx);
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
                                                    .child(
                                                        div()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.text)
                                                            .child(tr!("SQL 편집기", "SQL editor")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(palette.text_muted)
                                                            .child(tr!("선택 영역 또는 전체 실행 · ⌘ + Enter", "Run selection or all · ⌘ + Enter")),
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
                                                                        .child(tr!("연결 끊김 ·", "Disconnected ·")),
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
                                                                            .child(tr!("DB 전환 중 ·", "Switching database ·")),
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
                                                                        .child(tr!("▲ 운영", "▲ Production")),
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
                                                                            .child(tr!("재연결 필요 ·", "Reconnect required ·")),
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
                                                        Button::new("run-sql-btn")
                                                            .label(if self.running {
                                                                tr!("실행 중...", "Running...")
                                                            } else if self.db_switching {
                                                                tr!("전환 중...", "Switching...")
                                                            } else if self.disconnected {
                                                                tr!("연결 끊김", "Disconnected")
                                                            } else if has_selection {
                                                                tr!("▶ 선택 실행", "▶ Run selection")
                                                            } else {
                                                                tr!("▶ 실행", "▶ Run")
                                                            })
                                                            .small()
                                                            .primary()
                                                            .disabled(run_disabled)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.execute_sql(window, cx);
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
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
                                                .child(tr!("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요.", "Connection settings changed. Reconnect to use the new server.")),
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
                                                        .child(tr!("서버 연결이 끊어졌습니다. 작성한 SQL 내용은 안전하게 보존되며 이전 결과는 초기화되었습니다. 다시 연결한 뒤 수동으로 실행하세요.", "Disconnected. Your SQL has been preserved and previous results cleared. Reconnect and run it manually.")),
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
                                                                    .child(tr!("연결 대상 선택:", "Connection")),
                                                            )
                                                            .children(targets.into_iter().enumerate().map(
                                                                |(ix, target)| {
                                                                    let target_cid = target.connection_id;
                                                                    let mut btn_label = if target.is_production {
                                                                        format!("▲ {}", target.label)
                                                                    } else {
                                                                        target.label
                                                                    };
                                                                    if target.reconnect_required {
                                                                        btn_label.push_str(tr!(" (재연결 필요)", " (reconnect required)"));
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
                                                            )),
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
                                                    .bordered(false),
                                            ),
                                    )
                                    .when(is_mock, |pane| {
                                        pane.child(
                                            h_flex()
                                                .px_3()
                                                .py_1()
                                                .gap_3()
                                                .items_center()
                                                .justify_between()
                                                .bg(palette.panel)
                                                .border_t_1()
                                                .border_color(palette.line_subtle)
                                                .text_size(px(11.))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_3()
                                                        .text_color(palette.text_muted)
                                                        .child(format!(
                                                            "Ln {}, Col {}",
                                                            cursor_pos.line + 1,
                                                            cursor_pos.character + 1
                                                        ))
                                                        .child("tree-sitter-sql")
                                                        .child(tr_fmt!("{char_count}자 · {byte_count}B UTF-8", "{char_count} characters · {byte_count}B UTF-8"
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
                                                                .child(if let Some(r) = marked_range {
                                                                    tr_fmt!("IME 조합 중 ({}..{})", "IME composing ({}..{})",
                                                                        r.start, r.end
                                                                    )
                                                                } else {
                                                                    tr!("IME 대기 (NSTextInputClient)", "IME ready (NSTextInputClient)")
                                                                        .to_string()
                                                                }),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .when_some(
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
                                                                .label(tr!("한글 IME 진단", "Korean IME diagnostic"))
                                                                .xsmall()
                                                                .ghost()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.run_korean_ime_probe(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        )
                                    }),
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
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text)
                                                        .child(tr!("쿼리 결과", "Query results")),
                                                )
                                                .when_some(self.status_notice.as_ref().map(|n| n.text().to_owned()), |row, msg| {
                                                    row.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(palette.success_fg)
                                                            .child(msg),
                                                    )
                                                }),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_muted)
                                                        .child(match (
                                                            &self.last_summary,
                                                            self.last_elapsed_ms,
                                                        ) {
                                                            (Some(s), Some(ms)) => {
                                                                format!("{s} · {ms} ms")
                                                            }
                                                            _ => tr!("실행 대기", "Ready").to_string(),
                                                        }),
                                                )
                                                .when(
                                                    self.result_table
                                                        .read(cx)
                                                        .delegate()
                                                        .has_custom_column_order(),
                                                    |row| {
                                                        row.child(
                                                            Button::new("sql-reset-col-order")
                                                                .label(tr!("열 초기화", "Reset columns"))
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
                                                .child(super::transfer::menus(cx,!self.has_result || self.exporting,self.result_table.read(cx).selected_cell().is_some(),true,Self::transfer)),
                ),
                                )
                .when_some(self.error_message.clone(), |this, err| {
                                    this.child(
                                        div()
                                            .px_3()
                                            .py_2()
                                            .bg(palette.prod_bg)
                                            .text_color(palette.prod_fg)
                                            .text_xs()
                                            .child(err),
                                    )
                                })
                                .child(div().flex_1().min_h_0().w_full().child(
                                    if self.has_result {
                                        let data_px =
                                            f32::from(cx.theme().mono_font_size).clamp(10., 22.);
                                        let header_h = (data_px + 20.0).round().max(34.0);
                                        let row_h = (data_px * 1.45 + 15.0).round().max(30.0);
                                        DataTable::new(&self.result_table)
                                            .header_row_height(px(header_h))
                                            .stripe(true)
                                            .bordered(false)
                                            .with_size(Size::Size(px(row_h)))
                                            .into_any_element()
                                    } else {
                                        h_flex()
                                            .size_full()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .text_color(palette.text_muted)
                                            .child(tr!("⌘+Enter로 쿼리를 실행하면 결과가 여기에 표시됩니다.", "Press ⌘Enter to see query results here."))
                                            .into_any_element()
                                    },
                                )),
                        ),
                    ),
            )
    }
}
