//! Visual PostgreSQL execution plan (`EXPLAIN` / `EXPLAIN ANALYZE`) tree, text, and JSON viewer.

use crate::backend::{ExplainMode, PgExplainPlan, PgPlanNode, flatten_plan_nodes};
use crate::theme::DbGatePalette;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::Button;
use gpui_component::{ActiveTheme, Sizable, h_flex, v_flex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplainViewMode {
    Tree,
    Text,
    Json,
}

fn format_rows_compact(rows: f64) -> String {
    let n = rows.round() as i64;
    if n.abs() >= 1_000_000 {
        format!("{:.1}M", rows / 1_000_000.0)
    } else if n.abs() >= 10_000 {
        format!("{:.1}k", rows / 1_000.0)
    } else {
        n.to_string()
    }
}

fn node_badge_colors(node: &PgPlanNode, palette: DbGatePalette) -> (Hsla, Hsla) {
    let lower = node.node_type.to_ascii_lowercase();
    if node.is_seq_scan {
        (palette.dirty_fg, palette.dirty_bg)
    } else if lower.contains("index") {
        (palette.success_fg, palette.success_bg)
    } else if lower.contains("join") || lower.contains("nested loop") {
        (palette.accent_blue, palette.accent_blue_bg)
    } else {
        (palette.text, palette.control)
    }
}

fn hotspot_color(ratio: f64, palette: DbGatePalette) -> Hsla {
    if ratio >= 0.45 {
        palette.prod_fg
    } else if ratio >= 0.20 {
        palette.dirty_fg
    } else {
        palette.accent_blue
    }
}

fn render_plan_node_row(
    node: &PgPlanNode,
    is_analyze: bool,
    palette: DbGatePalette,
    mono_font: SharedString,
) -> AnyElement {
    let ratio = if is_analyze {
        node.exclusive_time_ratio.unwrap_or(0.0)
    } else {
        node.cost_ratio
    };
    let pct = (ratio * 100.0).clamp(0.0, 100.0);
    let accent = hotspot_color(ratio, palette);
    let (badge_fg, badge_bg) = node_badge_colors(node, palette);

    let target_desc = {
        let mut parts = Vec::new();
        if let Some(ref rel) = node.relation_name {
            let full_rel = match &node.schema {
                Some(s) => format!("{s}.{rel}"),
                None => rel.clone(),
            };
            if let Some(ref alias) = node.alias
                && alias != rel
            {
                parts.push(format!("on {full_rel} {alias}"));
            } else {
                parts.push(format!("on {full_rel}"));
            }
        }
        if let Some(ref idx) = node.index_name {
            parts.push(format!("using {idx}"));
        }
        if let Some(ref sub) = node.subplan_name {
            parts.push(sub.clone());
        }
        parts.join(" · ")
    };

    let mismatch_badge = node.row_estimate_factor.filter(|&f| f >= 10.0).map(|f| {
        if f >= 100.0 {
            tr_fmt!("▲ ×{:.0} 추정오차", "▲ ×{:.0} est.", f)
        } else {
            tr_fmt!("▲ ×{:.1} 추정오차", "▲ ×{:.1} est.", f)
        }
    });

    let buffers_line = node.buffers.as_ref().map(|buf| {
        let mut parts = Vec::new();
        if buf.shared_hit > 0 {
            parts.push(format!("Hit {}", buf.shared_hit));
        }
        if buf.shared_read > 0 {
            parts.push(format!("Read {}", buf.shared_read));
        }
        if buf.shared_dirtied > 0 {
            parts.push(format!("Dirtied {}", buf.shared_dirtied));
        }
        if buf.shared_written > 0 {
            parts.push(format!("Written {}", buf.shared_written));
        }
        if buf.temp_read > 0 || buf.temp_written > 0 {
            parts.push(format!("Temp R{}/W{}", buf.temp_read, buf.temp_written));
        }
        if let Some(hit_ratio) = buf.shared_hit_ratio() {
            parts.push(format!("{:.1}% cache", hit_ratio * 100.0));
        }
        format!("Buffers: {}", parts.join(" · "))
    });

    let indent_px = (node.depth.min(10) as f32) * 20.0;
    let bar_fill_px = ((pct / 100.0) * 84.0).clamp(2.0, 84.0) as f32;

    h_flex()
        .id(("explain-node", node.id))
        .w_full()
        .px_3()
        .py_2()
        .gap_3()
        .items_start()
        .justify_between()
        .border_b_1()
        .border_color(palette.line_subtle)
        .hover(|s| s.bg(palette.panel))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_start()
                .pl(px(indent_px))
                .when(node.depth > 0, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .pt(px(2.))
                            .font_family(mono_font.clone())
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("└─"),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(3.))
                        .h(px(20.))
                        .rounded(px(2.))
                        .bg(accent),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .items_center()
                                .child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(badge_bg)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(badge_fg)
                                        .child(node.node_type.clone()),
                                )
                                .when_some(node.join_type.clone(), |row, jt| {
                                    row.child(
                                        div()
                                            .px_1()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(palette.control)
                                            .text_size(px(10.5))
                                            .text_color(palette.text_secondary)
                                            .child(jt),
                                    )
                                })
                                .when_some(node.parent_relationship.clone(), |row, pr| {
                                    row.child(
                                        div()
                                            .px_1()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(palette.control)
                                            .text_size(px(10.5))
                                            .text_color(palette.text_muted)
                                            .child(pr),
                                    )
                                })
                                .when(!target_desc.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .font_family(mono_font.clone())
                                            .text_xs()
                                            .text_color(palette.text)
                                            .child(target_desc),
                                    )
                                })
                                .when_some(mismatch_badge, |row, badge| {
                                    row.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(palette.dirty_bg)
                                            .border_1()
                                            .border_color(palette.dirty_border.opacity(0.6))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.dirty_fg)
                                            .child(badge),
                                    )
                                }),
                        )
                        .when(!node.details.is_empty(), |col| {
                            col.children(node.details.iter().take(4).map(|(k, v)| {
                                div()
                                    .truncate()
                                    .font_family(mono_font.clone())
                                    .text_size(px(11.))
                                    .text_color(palette.text_secondary)
                                    .child(format!("{k}: {v}"))
                            }))
                        })
                        .when_some(buffers_line, |col, b| {
                            col.child(
                                div()
                                    .font_family(mono_font.clone())
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child(b),
                            )
                        }),
                ),
        )
        .child(
            v_flex()
                .flex_shrink_0()
                .w(px(230.))
                .items_end()
                .gap_1()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .w(px(84.))
                                .h(px(5.))
                                .rounded_full()
                                .bg(palette.control)
                                .overflow_hidden()
                                .child(div().h_full().w(px(bar_fill_px)).bg(accent)),
                        )
                        .child(
                            div()
                                .w(px(44.))
                                .text_right()
                                .font_family(mono_font.clone())
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(format!("{pct:.1}%")),
                        ),
                )
                .child(if is_analyze {
                    let self_ms = node.exclusive_time_ms.unwrap_or(0.0);
                    let inc_ms = node.inclusive_time_ms.unwrap_or(0.0);
                    h_flex()
                        .gap_2()
                        .font_family(mono_font.clone())
                        .text_size(px(11.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text)
                                .child(tr_fmt!("자체 {self_ms:.2}ms", "self {self_ms:.2}ms")),
                        )
                        .child(
                            div()
                                .text_color(palette.text_muted)
                                .child(tr_fmt!("누적 {inc_ms:.2}ms", "tot {inc_ms:.2}ms")),
                        )
                        .into_any_element()
                } else {
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child(format!(
                            "Cost {:.2}..{:.2}",
                            node.startup_cost, node.total_cost
                        ))
                        .into_any_element()
                })
                .child(if is_analyze {
                    let actual_str = format_rows_compact(node.actual_rows.unwrap_or(0.0));
                    let plan_str = format_rows_compact(node.plan_rows);
                    let loops_suffix = match node.actual_loops {
                        Some(l) if l > 1 => format!(" ×{l}"),
                        _ => String::new(),
                    };
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .child(tr_fmt!(
                            "행 {actual_str} / 예상 {plan_str}{loops_suffix}",
                            "rows {actual_str} / est {plan_str}{loops_suffix}"
                        ))
                } else {
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .child(tr_fmt!(
                            "예상 {}행 · width {}",
                            "est {} rows · width {}",
                            format_rows_compact(node.plan_rows),
                            node.plan_width
                        ))
                }),
        )
        .into_any_element()
}

pub fn render_explain_panel<V: 'static>(
    plan: &PgExplainPlan,
    view_mode: ExplainViewMode,
    palette: DbGatePalette,
    cx: &mut Context<V>,
    on_set_mode: fn(&mut V, ExplainViewMode, &mut Context<V>),
    on_copy: fn(&mut V, &mut Context<V>),
) -> AnyElement {
    let mono_font = cx.theme().mono_font_family.clone();
    let is_analyze = plan.mode == ExplainMode::Analyze;
    let nodes = flatten_plan_nodes(&plan.root);

    let mode_badge = if is_analyze {
        (
            tr!("EXPLAIN ANALYZE · 실측 + 버퍼", "EXPLAIN ANALYZE · Actual + Buffers"),
            palette.success_fg,
            palette.success_bg,
        )
    } else {
        (
            tr!("EXPLAIN · 예상 비용 (미실행)", "EXPLAIN · Estimated (not executed)"),
            palette.accent_blue,
            palette.accent_blue_bg,
        )
    };

    v_flex()
        .size_full()
        .bg(palette.canvas)
        .child(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(palette.toolbar)
                .border_b_1()
                .border_color(palette.line)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            div()
                                .px_2()
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(mode_badge.2)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(mode_badge.1)
                                .child(mode_badge.0),
                        )
                        .when_some(plan.planning_time_ms, |row, pt| {
                            row.child(
                                div()
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .text_color(palette.text_secondary)
                                    .child(format!("Planning: {pt:.2} ms")),
                            )
                        })
                        .when_some(plan.execution_time_ms, |row, et| {
                            row.child(
                                div()
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child(format!("Execution: {et:.2} ms")),
                            )
                        })
                        .child(
                            div()
                                .font_family(mono_font.clone())
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(format!("Cost: {:.2}", plan.total_cost)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(tr_fmt!("노드 {}개", "{} nodes", plan.node_count)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .children([
                            (ExplainViewMode::Tree, tr!("트리", "Tree")),
                            (ExplainViewMode::Text, tr!("텍스트", "Text")),
                            (ExplainViewMode::Json, "JSON"),
                        ].into_iter().enumerate().map(|(ix, (m, label))| {
                            let active = view_mode == m;
                            div()
                                .id(("explain-view-tab", ix))
                                .px_2()
                                .py(px(2.))
                                .rounded(px(4.))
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
                                    on_set_mode(this, m, cx);
                                }))
                                .child(label)
                        }))
                        .child(
                            Button::new("explain-copy-btn")
                                .label(tr!("복사", "Copy"))
                                .xsmall()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    on_copy(this, cx);
                                })),
                        ),
                ),
        )
        .child(div().flex_1().min_h_0().w_full().child(match view_mode {
            ExplainViewMode::Tree => v_flex()
                .id("explain-plan-tree-scroll")
                .size_full()
                .overflow_y_scroll()
                .children(nodes.into_iter().map(|node| {
                    render_plan_node_row(node, is_analyze, palette, mono_font.clone())
                }))
                .into_any_element(),
            ExplainViewMode::Text => div()
                .id("explain-plan-text-scroll")
                .size_full()
                .overflow_y_scroll()
                .overflow_x_scroll()
                .p_3()
                .font_family(mono_font)
                .text_xs()
                .text_color(palette.text)
                .child(plan.summary_text.clone())
                .into_any_element(),
            ExplainViewMode::Json => div()
                .id("explain-plan-json-scroll")
                .size_full()
                .overflow_y_scroll()
                .overflow_x_scroll()
                .p_3()
                .font_family(mono_font)
                .text_xs()
                .text_color(palette.text)
                .child(plan.raw_json.clone())
                .into_any_element(),
        }))
        .into_any_element()
}
