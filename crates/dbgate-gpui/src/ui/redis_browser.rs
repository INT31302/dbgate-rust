use crate::backend::{
    DbGateBackend, RedisCommandOutput, RedisKeyDetail, RedisKeyEntry, RedisKeyType, RedisMutation,
    RedisValuePayload, format_ttl_full, format_ttl_short,
};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::{ActiveTheme, IconName, Sizable, h_flex, v_flex};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RedisViewMode {
    KeyBrowser,
    Console,
}

pub struct RedisBrowserView {
    backend: Arc<dyn DbGateBackend>,
    connection_id: String,
    mode: RedisViewMode,
    type_filter: Option<RedisKeyType>,
    keys: Vec<RedisKeyEntry>,
    total_db_keys: usize,
    scan_elapsed_ms: u64,
    selected_key: Option<String>,
    key_detail: Option<RedisKeyDetail>,
    status_notice: Option<String>,
    error_message: Option<String>,
    loading_keys: bool,
    loading_detail: bool,
    key_list_scroll: UniformListScrollHandle,

    // Inputs for key browser & editors
    pattern_input: Entity<InputState>,
    ttl_input: Entity<InputState>,
    string_editor: Entity<EditorState>,
    add_field_input: Entity<InputState>,
    add_value_input: Entity<InputState>,
    editing_hash_field: Option<String>,
    editing_list_index: Option<usize>,

    // Inputs & state for Redis console mode
    console_input: Entity<TextareaState>,
    console_history: Vec<RedisCommandOutput>,

    _subscriptions: Vec<Subscription>,
}

impl RedisBrowserView {
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        initial_mode: RedisViewMode,
        initial_key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pattern_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("키 패턴 (*, session:*, cache:*)")
                .default_value("*")
        });
        let ttl_input = cx.new(|cx| InputState::new(window, cx).placeholder("TTL (초)"));
        let string_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(true)
        });
        let add_field_input = cx.new(|cx| InputState::new(window, cx).placeholder("필드 / 점수"));
        let add_value_input = cx.new(|cx| InputState::new(window, cx).placeholder("값 / 멤버"));
        let console_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Redis 명령 입력 (예: HGETALL session:user:1042, PING, DBSIZE) · ⌘Enter 실행")
                .default_value("HGETALL session:user:1042")
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &pattern_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.scan_keys(window, cx);
                }
            },
        ));

        let mut view = Self {
            backend,
            connection_id,
            mode: initial_mode,
            type_filter: None,
            keys: Vec::new(),
            total_db_keys: 0,
            scan_elapsed_ms: 0,
            selected_key: initial_key.clone(),
            key_detail: None,
            status_notice: None,
            error_message: None,
            loading_keys: true,
            loading_detail: false,
            key_list_scroll: UniformListScrollHandle::new(),
            pattern_input,
            ttl_input,
            string_editor,
            add_field_input,
            add_value_input,
            editing_hash_field: None,
            editing_list_index: None,
            console_input,
            console_history: Vec::new(),
            _subscriptions: subscriptions,
        };

        view.scan_keys(window, cx);
        if initial_mode == RedisViewMode::KeyBrowser {
            let key = initial_key.unwrap_or_else(|| "session:user:1042".into());
            view.select_key(key, window, cx);
        }
        view
    }

    pub fn select_key(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = RedisViewMode::KeyBrowser;
        self.selected_key = Some(key.clone());
        self.editing_hash_field = None;
        self.editing_list_index = None;
        self.loading_detail = true;
        self.error_message = None;

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move { backend.redis_get_key(&conn_id, &key).await });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.loading_detail = false;
                match res {
                    Ok(detail) => {
                        view.apply_loaded_detail(detail, window, cx);
                    }
                    Err(err) => {
                        view.error_message = Some(format!("키 조회 실패: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_loaded_detail(
        &mut self,
        detail: RedisKeyDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ttl_str = detail
            .ttl_seconds
            .filter(|t| *t > 0)
            .map(|t| t.to_string())
            .unwrap_or_default();
        self.ttl_input.update(cx, |input, cx| {
            input.set_value(ttl_str, window, cx);
        });
        if let RedisValuePayload::String(ref text) = detail.payload {
            let text_clone = text.clone();
            self.string_editor.update(cx, |editor, cx| {
                editor.set_value(text_clone, window, cx);
            });
        }
        let (field_ph, val_ph) = match detail.key_type {
            RedisKeyType::Hash => ("새 필드 이름", "값"),
            RedisKeyType::ZSet => ("점수 (Score)", "멤버"),
            RedisKeyType::List => ("필드", "새 List 항목 값"),
            RedisKeyType::Set => ("필드", "새 Set 멤버"),
            RedisKeyType::String => ("필드", "값"),
        };
        self.add_field_input
            .update(cx, |input, cx| input.set_placeholder(field_ph, window, cx));
        self.add_value_input
            .update(cx, |input, cx| input.set_placeholder(val_ph, window, cx));
        self.key_detail = Some(detail);
    }

    pub fn scan_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading_keys = true;
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let pattern = self.pattern_input.read(cx).value().to_string();
        let type_filter = self.type_filter;

        let task = TokioBridge::spawn(cx, async move {
            backend.redis_scan(&conn_id, &pattern, type_filter).await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.loading_keys = false;
                match res {
                    Ok(page) => {
                        view.keys = page.keys;
                        view.total_db_keys = page.total_db_keys;
                        view.scan_elapsed_ms = page.elapsed_ms;
                    }
                    Err(err) => {
                        view.error_message = Some(format!("SCAN 실패: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run_mutation(
        &mut self,
        mutation: RedisMutation,
        notice: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend.redis_mutate_key(&conn_id, mutation).await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(detail) => {
                        view.status_notice = Some(notice.to_string());
                        view.error_message = None;
                        view.editing_hash_field = None;
                        view.editing_list_index = None;
                        view.apply_loaded_detail(detail, window, cx);
                        view.scan_keys(window, cx);
                    }
                    Err(err) => {
                        view.error_message = Some(format!("Redis 변경 실패: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_console(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cmd = self.console_input.read(cx).value().trim().to_string();
        if cmd.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend.redis_execute_command(&conn_id, &cmd).await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                match res {
                    Ok(out) => {
                        view.console_history.insert(0, out);
                        view.error_message = None;
                    }
                    Err(err) => {
                        view.error_message = Some(format!("명령 실행 실패: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_key_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let key_count = self.keys.len();

        let type_buttons: &[(Option<RedisKeyType>, &'static str)] = &[
            (None, "전체"),
            (Some(RedisKeyType::String), "STR"),
            (Some(RedisKeyType::Hash), "HASH"),
            (Some(RedisKeyType::List), "LIST"),
            (Some(RedisKeyType::Set), "SET"),
            (Some(RedisKeyType::ZSet), "ZSET"),
        ];

        v_flex()
            .size_full()
            .bg(palette.panel)
            .child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.pattern_input).small().cleanable(true)),
                            )
                            .child(
                                Button::new("redis-scan")
                                    .label("스캔")
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.scan_keys(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .children(type_buttons.iter().map(|(filter_val, label)| {
                                let active = self.type_filter == *filter_val;
                                let next_filter = *filter_val;
                                div()
                                    .id(SharedString::from(format!("redis-tf-{label}")))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .bg(if active {
                                        palette.accent_blue_bg
                                    } else {
                                        palette.control
                                    })
                                    .text_color(if active {
                                        palette.accent_blue
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(*label)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            this.type_filter = next_filter;
                                            this.scan_keys(window, cx);
                                        }),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "스캔된 {}개 중 {}개 표시 · {} ms",
                                self.total_db_keys, key_count, self.scan_elapsed_ms
                            )),
                    ),
            )
            // Virtualized key list over 1,200+ Redis keys
            .child(
                div().flex_1().min_h_0().w_full().child(
                    uniform_list(
                        "redis-key-virtual-list",
                        key_count,
                        cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                            let palette = DbGatePalette::for_cx(cx);
                            range
                                .map(|ix| {
                                    let entry = &this.keys[ix];
                                    let is_selected = this
                                        .selected_key
                                        .as_deref()
                                        .is_some_and(|k| k == entry.key);
                                    let (badge_fg, badge_bg) =
                                        palette.redis_type_colors(entry.key_type.as_str());
                                    let key_click = entry.key.clone();
                                    h_flex()
                                        .id(("redis-key-row", ix))
                                        .w_full()
                                        .h(px(30.))
                                        .px_2()
                                        .gap_2()
                                        .items_center()
                                        .cursor_pointer()
                                        .bg(if is_selected {
                                            palette.selected_cell_bg
                                        } else {
                                            palette.panel
                                        })
                                        .border_b_1()
                                        .border_color(palette.line_subtle)
                                        .hover(|s| {
                                            if is_selected {
                                                s
                                            } else {
                                                s.bg(palette.control)
                                            }
                                        })
                                        .child(
                                            div()
                                                .w(px(38.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(badge_bg)
                                                .text_color(badge_fg)
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_center()
                                                .flex_shrink_0()
                                                .child(entry.key_type.badge()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_size(px(12.))
                                                .text_color(if is_selected {
                                                    palette.text
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .child(entry.key.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(palette.text_muted)
                                                .flex_shrink_0()
                                                .child(format_ttl_short(entry.ttl_seconds)),
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                this.select_key(key_click.clone(), window, cx);
                                            }),
                                        )
                                })
                                .collect()
                        }),
                    )
                    .size_full()
                    .track_scroll(&self.key_list_scroll),
                ),
            )
    }

    fn render_key_detail(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let Some(detail) = self.key_detail.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(palette.text_muted)
                .child("좌측 목록에서 Redis 키를 선택하세요.")
                .into_any_element();
        };
        if !detail.exists {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(palette.prod_fg)
                .child(format!("키 `{}` 가 존재하지 않거나 만료되었습니다.", detail.key))
                .into_any_element();
        }

        let (badge_fg, badge_bg) = palette.redis_type_colors(detail.key_type.as_str());
        let item_summary = match &detail.payload {
            RedisValuePayload::String(s) => format!("{} bytes · {} ms", s.len(), detail.elapsed_ms),
            RedisValuePayload::Hash(h) => format!("{}개 항목 · {} ms", h.len(), detail.elapsed_ms),
            RedisValuePayload::List(l) => format!("{}개 항목 · {} ms", l.len(), detail.elapsed_ms),
            RedisValuePayload::Set(s) => format!("{}개 멤버 · {} ms", s.len(), detail.elapsed_ms),
            RedisValuePayload::ZSet(z) => format!("{}개 멤버 · {} ms", z.len(), detail.elapsed_ms),
        };
        let key_for_ttl = detail.key.clone();
        let key_for_persist = detail.key.clone();
        let key_for_refresh = detail.key.clone();

        v_flex()
            .size_full()
            .bg(palette.canvas)
            // Detail header matching screenshot-redis.png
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
                            .min_w_0()
                            .child(
                                div()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .bg(badge_bg)
                                    .text_color(badge_fg)
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .child(detail.key_type.badge()),
                            )
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .truncate()
                                    .child(detail.key.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_secondary)
                                    .child(format_ttl_full(detail.ttl_seconds)),
                            )
                            .child(div().w(px(76.)).child(Input::new(&self.ttl_input).xsmall()))
                            .child(
                                Button::new("apply-ttl")
                                    .label("TTL")
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let raw = this.ttl_input.read(cx).value().trim().to_string();
                                        if let Ok(sec) = raw.parse::<i64>()
                                            && sec > 0 {
                                                this.run_mutation(
                                                    RedisMutation::SetTtl {
                                                        key: key_for_ttl.clone(),
                                                        ttl_seconds: Some(sec),
                                                    },
                                                    "TTL을 업데이트했습니다.",
                                                    window,
                                                    cx,
                                                );
                                            }
                                    })),
                            )
                            .child(
                                Button::new("persist-ttl")
                                    .label("영구")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.run_mutation(
                                            RedisMutation::SetTtl {
                                                key: key_for_persist.clone(),
                                                ttl_seconds: None,
                                            },
                                            "키 만료(TTL)를 해제했습니다.",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_muted)
                                    .child(item_summary),
                            )
                            .child(
                                Button::new("refresh-redis-key")
                                    .label("새로고침")
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.select_key(key_for_refresh.clone(), window, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(self.status_notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(palette.success_bg)
                        .text_color(palette.success_fg)
                        .text_xs()
                        .child(notice),
                )
            })
            // Type-specific value editor
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_payload_editor(detail, cx)),
            )
            .into_any_element()
    }

    fn render_payload_editor(
        &mut self,
        detail: RedisKeyDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = DbGatePalette::for_cx(cx);
        let key = detail.key.clone();

        match detail.payload {
            RedisValuePayload::String(_) => v_flex()
                .size_full()
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("String 값 편집 (JSON 하이라이팅 지원)"),
                        )
                        .child(
                            Button::new("save-string")
                                .label("저장 (SET)")
                                .xsmall()
                                .primary()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let val = this.string_editor.read(cx).value().to_string();
                                    this.run_mutation(
                                        RedisMutation::SetString {
                                            key: key.clone(),
                                            value: val,
                                        },
                                        "String 값을 저장했습니다 (SET).",
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(Editor::new(&self.string_editor).h_full()),
                )
                .into_any_element(),

            RedisValuePayload::Hash(pairs) => {
                let key_add = key.clone();
                let editing_field = self.editing_hash_field.clone();
                v_flex()
                    .size_full()
                    .child(
                        // Add / Edit field bar matching screenshot-redis.png
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.line)
                            .child(
                                div()
                                    .w(px(220.))
                                    .child(Input::new(&self.add_field_input).small()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.add_value_input).small()),
                            )
                            .child(
                                Button::new("hash-save")
                                    .label(if editing_field.is_some() {
                                        "수정 저장 (HSET)"
                                    } else {
                                        "+ 추가 (HSET)"
                                    })
                                    .xsmall()
                                    .primary()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let field =
                                            this.add_field_input.read(cx).value().trim().to_string();
                                        let value =
                                            this.add_value_input.read(cx).value().to_string();
                                        if field.is_empty() {
                                            return;
                                        }
                                        let orig = this.editing_hash_field.clone();
                                        this.add_field_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.add_value_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.run_mutation(
                                            RedisMutation::HashSet {
                                                key: key_add.clone(),
                                                field,
                                                value,
                                                original_field: orig,
                                            },
                                            "Hash 필드를 저장했습니다 (HSET).",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    // Header row
                    .child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .bg(palette.panel)
                            .border_b_1()
                            .border_color(palette.line)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(div().w(px(220.)).child("field"))
                            .child(div().flex_1().child("value"))
                            .child(div().w(px(110.)).text_right().child("작업")),
                    )
                    // Scrollable hash rows
                    .child(
                        div()
                            .id("redis-hash-rows")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(pairs.into_iter().enumerate().map(|(ix, (f, v))| {
                                let f_edit = f.clone();
                                let v_edit = v.clone();
                                let f_del = f.clone();
                                let key_del = key.clone();
                                h_flex()
                                    .px_3()
                                    .py_1p5()
                                    .items_center()
                                    .border_b_1()
                                    .border_color(palette.line_subtle)
                                    .bg(if ix % 2 == 1 {
                                        cx.theme().table_even
                                    } else {
                                        palette.canvas
                                    })
                                    .hover(|s| s.bg(cx.theme().table_hover))
                                    .child(
                                        div()
                                            .w(px(220.))
                                            .pr_2()
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.text)
                                            .child(f),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .pr_2()
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.text_secondary)
                                            .child(v),
                                    )
                                    .child(
                                        h_flex()
                                            .w(px(110.))
                                            .justify_end()
                                            .gap_1()
                                            .child(
                                                Button::new(("hash-edit", ix))
                                                    .label("편집")
                                                    .xsmall()
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.editing_hash_field =
                                                                Some(f_edit.clone());
                                                            this.add_field_input.update(
                                                                cx,
                                                                |i, cx| {
                                                                    i.set_value(
                                                                        f_edit.clone(),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                },
                                                            );
                                                            this.add_value_input.update(
                                                                cx,
                                                                |i, cx| {
                                                                    i.set_value(
                                                                        v_edit.clone(),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                },
                                                            );
                                                            this.add_value_input.update(
                                                                cx,
                                                                |i, cx| i.focus(window, cx),
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("hash-del", ix))
                                                    .label("삭제")
                                                    .xsmall()
                                                    .ghost()
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.run_mutation(
                                                                RedisMutation::HashDelete {
                                                                    key: key_del.clone(),
                                                                    field: f_del.clone(),
                                                                },
                                                                "Hash 필드를 삭제했습니다 (HDEL).",
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                            })),
                    )
                    .into_any_element()
            }

            RedisValuePayload::List(items) => {
                let key_lpush = key.clone();
                let key_rpush = key.clone();
                let key_lset = key.clone();
                let editing_ix = self.editing_list_index;
                v_flex()
                    .size_full()
                    .child(
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.line)
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.add_value_input).small()),
                            )
                            .when_some(editing_ix, |row, ix| {
                                row.child(
                                    Button::new("list-save-edit")
                                        .label(format!("[{ix}] LSET 저장"))
                                        .xsmall()
                                        .primary()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let val = this
                                                .add_value_input
                                                .read(cx)
                                                .value()
                                                .to_string();
                                            this.add_value_input
                                                .update(cx, |i, cx| i.set_value("", window, cx));
                                            this.run_mutation(
                                                RedisMutation::ListSet {
                                                    key: key_lset.clone(),
                                                    index: ix,
                                                    value: val,
                                                },
                                                "List 항목을 수정했습니다 (LSET).",
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("list-lpush")
                                    .label("LPUSH")
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let val =
                                            this.add_value_input.read(cx).value().to_string();
                                        if val.is_empty() {
                                            return;
                                        }
                                        this.add_value_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.run_mutation(
                                            RedisMutation::ListPush {
                                                key: key_lpush.clone(),
                                                value: val,
                                                head: true,
                                            },
                                            "List 앞에 추가했습니다 (LPUSH).",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("list-rpush")
                                    .label("RPUSH")
                                    .xsmall()
                                    .primary()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let val =
                                            this.add_value_input.read(cx).value().to_string();
                                        if val.is_empty() {
                                            return;
                                        }
                                        this.add_value_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.run_mutation(
                                            RedisMutation::ListPush {
                                                key: key_rpush.clone(),
                                                value: val,
                                                head: false,
                                            },
                                            "List 뒤에 추가했습니다 (RPUSH).",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("redis-list-rows")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(items.into_iter().enumerate().map(|(ix, val)| {
                                let v_edit = val.clone();
                                let key_del = key.clone();
                                h_flex()
                                    .px_3()
                                    .py_1p5()
                                    .items_center()
                                    .border_b_1()
                                    .border_color(palette.line_subtle)
                                    .child(
                                        div()
                                            .w(px(54.))
                                            .text_xs()
                                            .text_color(palette.text_muted)
                                            .child(format!("[{ix}]")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.text)
                                            .child(val),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                Button::new(("list-edit", ix))
                                                    .label("편집")
                                                    .xsmall()
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.editing_list_index = Some(ix);
                                                            this.add_value_input.update(
                                                                cx,
                                                                |i, cx| {
                                                                    i.set_value(
                                                                        v_edit.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                    i.focus(window, cx);
                                                                },
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("list-del", ix))
                                                    .label("삭제")
                                                    .xsmall()
                                                    .ghost()
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.run_mutation(
                                                                RedisMutation::ListDelete {
                                                                    key: key_del.clone(),
                                                                    index: ix,
                                                                },
                                                                "List 항목을 삭제했습니다.",
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                            })),
                    )
                    .into_any_element()
            }

            RedisValuePayload::Set(members) => {
                let key_add = key.clone();
                v_flex()
                    .size_full()
                    .child(
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.line)
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.add_value_input).small()),
                            )
                            .child(
                                Button::new("set-add")
                                    .label("+ SADD")
                                    .xsmall()
                                    .primary()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let member = this
                                            .add_value_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        if member.is_empty() {
                                            return;
                                        }
                                        this.add_value_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.run_mutation(
                                            RedisMutation::SetAdd {
                                                key: key_add.clone(),
                                                member,
                                            },
                                            "Set 멤버를 추가했습니다 (SADD).",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("redis-set-rows")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(members.into_iter().enumerate().map(|(ix, member)| {
                                let m_del = member.clone();
                                let key_del = key.clone();
                                h_flex()
                                    .px_3()
                                    .py_1p5()
                                    .items_center()
                                    .justify_between()
                                    .border_b_1()
                                    .border_color(palette.line_subtle)
                                    .child(
                                        div()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.text)
                                            .child(member),
                                    )
                                    .child(
                                        Button::new(("set-del", ix))
                                            .label("삭제 (SREM)")
                                            .xsmall()
                                            .ghost()
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.run_mutation(
                                                    RedisMutation::SetRemove {
                                                        key: key_del.clone(),
                                                        member: m_del.clone(),
                                                    },
                                                    "Set 멤버를 제거했습니다 (SREM).",
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                            })),
                    )
                    .into_any_element()
            }

            RedisValuePayload::ZSet(members) => {
                let key_add = key.clone();
                v_flex()
                    .size_full()
                    .child(
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.line)
                            .child(
                                div()
                                    .w(px(130.))
                                    .child(Input::new(&self.add_field_input).small()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.add_value_input).small()),
                            )
                            .child(
                                Button::new("zset-add")
                                    .label("+ ZADD")
                                    .xsmall()
                                    .primary()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let score = this
                                            .add_field_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .parse::<f64>()
                                            .unwrap_or(0.0);
                                        let member = this
                                            .add_value_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        if member.is_empty() {
                                            return;
                                        }
                                        this.add_field_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.add_value_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.run_mutation(
                                            RedisMutation::ZSetAdd {
                                                key: key_add.clone(),
                                                member,
                                                score,
                                            },
                                            "ZSet 멤버를 추가/갱신했습니다 (ZADD).",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .bg(palette.panel)
                            .border_b_1()
                            .border_color(palette.line)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(div().w(px(46.)).child("#"))
                            .child(div().w(px(120.)).child("score"))
                            .child(div().flex_1().child("member"))
                            .child(div().w(px(80.)).text_right().child("작업")),
                    )
                    .child(
                        div()
                            .id("redis-zset-rows")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(members.into_iter().enumerate().map(|(ix, (member, score))| {
                                let m_del = member.clone();
                                let key_del = key.clone();
                                h_flex()
                                    .px_3()
                                    .py_1p5()
                                    .items_center()
                                    .border_b_1()
                                    .border_color(palette.line_subtle)
                                    .child(
                                        div()
                                            .w(px(46.))
                                            .text_xs()
                                            .text_color(palette.text_muted)
                                            .child(format!("{}", ix + 1)),
                                    )
                                    .child(
                                        div()
                                            .w(px(120.))
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.zset_fg)
                                            .child(format!("{score:.1}")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.text)
                                            .child(member),
                                    )
                                    .child(
                                        div().w(px(80.)).flex().justify_end().child(
                                            Button::new(("zset-del", ix))
                                                .label("삭제")
                                                .xsmall()
                                                .ghost()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.run_mutation(
                                                            RedisMutation::ZSetRemove {
                                                                key: key_del.clone(),
                                                                member: m_del.clone(),
                                                            },
                                                            "ZSet 멤버를 제거했습니다 (ZREM).",
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                    )
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_console(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let presets = [
            "PING",
            "DBSIZE",
            "HGETALL session:user:1042",
            "GET rate:api:checkout",
            "KEYS session:*",
        ];

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers.platform {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.execute_console(window, cx);
                }
            }))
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
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child("Redis 콘솔"),
                            )
                            .children(presets.iter().map(|cmd| {
                                let cmd_str = (*cmd).to_string();
                                Button::new(SharedString::from(format!("redis-preset-{cmd}")))
                                    .label(*cmd)
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.console_input.update(cx, |i, cx| {
                                            i.set_value(cmd_str.clone(), window, cx)
                                        });
                                        this.execute_console(window, cx);
                                    }))
                            })),
                    )
                    .child(
                        Button::new("redis-run-cmd")
                            .label("▶ 실행 (⌘Enter)")
                            .xsmall()
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_console(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .h(px(110.))
                    .p_2()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(Textarea::new(&self.console_input).h_full()),
            )
            .child(
                div()
                    .id("redis-console-output")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .child(if self.console_history.is_empty() {
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("명령어를 입력하고 ⌘Enter 또는 실행 버튼을 누르세요.")
                            .into_any_element()
                    } else {
                        v_flex()
                            .gap_2()
                            .children(self.console_history.iter().map(|item| {
                                v_flex()
                                    .p_2()
                                    .gap_1()
                                    .rounded(px(6.))
                                    .bg(palette.panel)
                                    .border_1()
                                    .border_color(palette.line)
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.redis_color)
                                                    .child(format!("> {}", item.command)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "{} · {} ms",
                                                        item.kind, item.elapsed_ms
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(12.5))
                                            .text_color(palette.text)
                                            .child(item.text.clone()),
                                    )
                                    .when(!item.columns.is_empty() && !item.rows.is_empty(), |card| {
                                        card.child(
                                            v_flex()
                                                .mt_1()
                                                .rounded(px(4.))
                                                .border_1()
                                                .border_color(palette.line_subtle)
                                                .child(
                                                    h_flex()
                                                        .px_2()
                                                        .py_1()
                                                        .bg(palette.canvas)
                                                        .border_b_1()
                                                        .border_color(palette.line_subtle)
                                                        .children(item.columns.iter().map(|col| {
                                                            div()
                                                                .flex_1()
                                                                .text_size(px(11.))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(palette.text_secondary)
                                                                .child(col.clone())
                                                        })),
                                                )
                                                .children(item.rows.iter().take(20).map(|row| {
                                                    h_flex()
                                                        .px_2()
                                                        .py(px(3.))
                                                        .border_b_1()
                                                        .border_color(palette.line_subtle)
                                                        .children(row.iter().map(|cell| {
                                                            div()
                                                                .flex_1()
                                                                .truncate()
                                                                .font_family(
                                                                    cx.theme().mono_font_family.clone(),
                                                                )
                                                                .text_size(px(12.))
                                                                .text_color(palette.text)
                                                                .child(cell.clone())
                                                        }))
                                                })),
                                        )
                                    })
                            }))
                            .into_any_element()
                    }),
            )
    }
}

impl Render for RedisBrowserView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);

        v_flex()
            .size_full()
            .bg(palette.canvas)
            // Mode strip: Key Browser vs Console
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        Button::new("redis-mode-browser")
                            .icon(IconName::Search)
                            .label(format!("키 브라우저 ({})", self.total_db_keys))
                            .xsmall()
                            .when(self.mode == RedisViewMode::KeyBrowser, |b| b.primary())
                            .when(self.mode != RedisViewMode::KeyBrowser, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = RedisViewMode::KeyBrowser;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("redis-mode-console")
                            .icon(IconName::SquareTerminal)
                            .label("콘솔")
                            .xsmall()
                            .when(self.mode == RedisViewMode::Console, |b| b.primary())
                            .when(self.mode != RedisViewMode::Console, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = RedisViewMode::Console;
                                cx.notify();
                            })),
                    )
                    .when(self.loading_keys || self.loading_detail, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("동기화 중..."),
                        )
                    }),
            )
            .when_some(self.error_message.clone(), |this, err| {
                this.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(palette.prod_bg)
                        .text_color(palette.prod_fg)
                        .text_xs()
                        .child(err),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(match self.mode {
                RedisViewMode::KeyBrowser => h_resizable("redis-browser-split")
                    .child(
                        resizable_panel()
                            .size(px(310.))
                            .size_range(px(220.)..px(520.))
                            .child(self.render_key_list(cx)),
                    )
                    .child(resizable_panel().child(self.render_key_detail(cx)))
                    .into_any_element(),
                RedisViewMode::Console => self.render_console(cx).into_any_element(),
            }))
    }
}
