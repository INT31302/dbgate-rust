use crate::backend::{DbGateBackend, PgQueryResult};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState};
use gpui_component::resizable::{resizable_panel, v_resizable};
use gpui_component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use std::ops::Range;
use std::sync::Arc;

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

pub struct QueryResultDelegate {
    columns: Vec<Column>,
    rows: Vec<Vec<Option<String>>>,
}

impl QueryResultDelegate {
    fn empty() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
        }
    }

    fn set_result(&mut self, result: &PgQueryResult) {
        self.columns = result
            .columns
            .iter()
            .map(|name| {
                let width = match name.as_str() {
                    "id" | "order_count" | "total_orders" => px(110.),
                    "created_at" | "latest_order_at" => px(200.),
                    "metadata" | "memo" | "sql_preview" => px(240.),
                    _ => px(160.),
                };
                Column::new(name.clone(), name.clone())
                    .width(width)
                    .resizable(true)
                    .movable(false)
                    .p_0()
            })
            .collect();
        self.rows = result.rows.clone();
    }
}

impl TableDelegate for QueryResultDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let name = self
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        h_flex()
            .size_full()
            .px_2()
            .items_center()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text)
            .child(name)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let val = self
            .rows
            .get(row_ix)
            .and_then(|r| r.get(col_ix))
            .cloned()
            .flatten();

        h_flex()
            .size_full()
            .px_2()
            .items_center()
            .border_r_1()
            .border_color(palette.line_subtle)
            .child(match val {
                Some(text) => div()
                    .w_full()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(12.5))
                    .text_color(palette.text)
                    .child(text)
                    .into_any_element(),
                None => div()
                    .italic()
                    .text_size(px(11.5))
                    .text_color(palette.null_fg)
                    .child("NULL")
                    .into_any_element(),
            })
    }
}

pub(crate) struct KoreanImeProbeResult {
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
pub(crate) fn run_korean_ime_sequence(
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
    let sel_1 = input.selected_text_range(false, window, cx).map(|s| s.range);
    input.replace_and_mark_text_in_range(None, "하", Some(0..1), window, cx);
    let marked_2 = input.marked_text_range(window, cx);
    let sel_2 = input.selected_text_range(false, window, cx).map(|s| s.range);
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
        if inserted_ok { "텍스트 OK" } else { "MISMATCH" },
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
    target_label: String,
    is_production: bool,
    sql_input: Entity<EditorState>,
    result_table: Entity<TableState<QueryResultDelegate>>,
    last_summary: Option<String>,
    last_elapsed_ms: Option<u64>,
    has_result: bool,
    running: bool,
    error_message: Option<String>,
    ime_probe_note: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl PgSqlEditorView {
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        target_label: String,
        is_production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sql_input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .default_value(DEFAULT_SQL_QUERY)
        });
        let result_table = cx.new(|cx| {
            TableState::new(QueryResultDelegate::empty(), window, cx)
                .col_resizable(true)
                .col_movable(false)
                .row_selectable(true)
                .cell_selectable(true)
                .row_header(false)
        });
        // Observe InputState so Ln/Col, UTF-8 byte count, and live IME composition status
        // refresh immediately on every keystroke, cursor move, and NSTextInputClient preedit.
        let observe_sql = cx.observe(&sql_input, |_, _, cx| cx.notify());

        let mut view = Self {
            backend,
            connection_id,
            target_label,
            is_production,
            sql_input,
            result_table,
            last_summary: None,
            last_elapsed_ms: None,
            has_result: false,
            running: false,
            error_message: None,
            ime_probe_note: None,
            _subscriptions: vec![observe_sql],
        };
        // Execute the default query once so the initial SQL view immediately demonstrates results.
        view.execute_sql(window, cx);
        view
    }

    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sql_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
    }

    pub fn set_sql_and_run(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = sql.to_string();
        self.sql_input.update(cx, |input, cx| {
            input.set_value(owned, window, cx);
        });
        self.execute_sql(window, cx);
    }

    pub fn execute_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let sql = self.sql_input.read(cx).value().to_string();
        self.running = true;
        self.error_message = None;

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task =
            TokioBridge::spawn(cx, async move { backend.pg_execute_sql(&conn_id, &sql).await });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.running = false;
                match res {
                    Ok(result) => {
                        view.last_summary = Some(format!(
                            "{} ({} affected)",
                            result.summary, result.affected_rows
                        ));
                        view.last_elapsed_ms = Some(result.elapsed_ms);
                        view.has_result = true;
                        view.error_message = None;
                        view.result_table.update(cx, |table, cx| {
                            table.delegate_mut().set_result(&result);
                            table.refresh(cx);
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        view.error_message = Some(format!("SQL 실행 오류: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Runs an in-process Korean IME preedit/commit probe against `InputState`'s `EntityInputHandler`
    /// implementation so Korean composition behavior (including UTF-16 selected_range offsets) can
    /// be observed and verified directly inside the editor.
    pub fn run_korean_ime_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let probe = self
            .sql_input
            .update(cx, |input, cx| run_korean_ime_sequence(input, window, cx));
        let probe_ok = probe.inserted_ok && !probe.sel_overshoot_bug;
        eprintln!(
            "[IME_PROBE] {} (ok={probe_ok}, marked1={:?}, sel1={:?}, marked2={:?}, sel2={:?}, final={:?})",
            probe.summary,
            probe.marked_1,
            probe.sel_1,
            probe.marked_2,
            probe.sel_2,
            probe.final_marked
        );
        self.ime_probe_note = Some((probe.summary, probe_ok));
        cx.notify();
    }
}

impl Render for PgSqlEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let (cursor_pos, char_count, byte_count, marked_range) =
            self.sql_input.update(cx, |input, cx| {
                let val = input.value();
                (
                    input.cursor_position(),
                    val.chars().count(),
                    val.len(),
                    input.marked_text_range(window, cx),
                )
            });
        let is_composing = marked_range.is_some();

        v_flex()
            .size_full()
            .bg(palette.canvas)
            // Intercept Cmd+Enter before gpui-component 0.5.1's InputState::enter inserts '\n'!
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
                                    // SQL Editor Header matching screenshot-postgres-sql.png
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
                                                            .child("SQL 편집기"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(palette.text_muted)
                                                            .child("실행 · ⌘ + Enter"),
                                                    )
                                                    .child(
                                                        Button::new("preset-sales")
                                                            .label("매출 집계")
                                                            .xsmall()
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
                                                            .label("한글 쿼리")
                                                            .xsmall()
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
                                                            .label("5만건 COUNT")
                                                            .xsmall()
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
                                                    ),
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
                                                            .when(self.is_production, |row| {
                                                                row.child(
                                                                    div()
                                                                        .text_color(palette.prod_fg)
                                                                        .font_weight(
                                                                            FontWeight::SEMIBOLD,
                                                                        )
                                                                        .child("▲ 운영"),
                                                                )
                                                            })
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
                                                                "실행 중..."
                                                            } else {
                                                                "▶ 실행"
                                                            })
                                                            .xsmall()
                                                            .primary()
                                                            .disabled(self.running)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.execute_sql(window, cx);
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                    // Code editor area (tree-sitter SQL)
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
                                    // Korean IME + Editor status bar
                                    .child(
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
                                                    .child(format!(
                                                        "{char_count}자 · {byte_count}B UTF-8"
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
                                                                format!(
                                                                    "IME 조합 중 ({}..{})",
                                                                    r.start, r.end
                                                                )
                                                            } else {
                                                                "IME 대기 (NSTextInputClient)"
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
                                                            .label("한글 IME 진단")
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
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text)
                                                .child("쿼리 결과"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(palette.text_muted)
                                                .child(match (&self.last_summary, self.last_elapsed_ms) {
                                                    (Some(s), Some(ms)) => format!("{s} · {ms} ms"),
                                                    _ => "실행 대기".to_string(),
                                                }),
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
                                        DataTable::new(&self.result_table)
                                            .stripe(true)
                                            .bordered(false)
                                            .small()
                                            .into_any_element()
                                    } else {
                                        h_flex()
                                            .size_full()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .text_color(palette.text_muted)
                                            .child("⌘+Enter로 쿼리를 실행하면 결과가 여기에 표시됩니다.")
                                            .into_any_element()
                                    },
                                )),
                        ),
                    ),
            )
    }
}
