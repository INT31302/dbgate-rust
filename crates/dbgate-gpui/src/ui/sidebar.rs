use crate::backend::{
    ConnectSession, EngineKind, PgRelation, SavedFolder, SavedProfile, format_ttl_short,
};
use crate::theme::DbGatePalette;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme, Sizable, h_flex, v_flex};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug)]
pub enum SidebarEvent {
    ConnectProfile(String),
    DisconnectSession(String),
    OpenPgTable {
        connection_id: String,
        schema: String,
        table: String,
        kind: String,
    },
    NewPgSql {
        connection_id: String,
    },
    OpenRedisBrowser {
        connection_id: String,
        key: Option<String>,
    },
    NewRedisConsole {
        connection_id: String,
    },
    SwitchDatabase {
        connection_id: String,
        database: String,
    },
}

pub struct ConnectionSidebar {
    folders: Vec<SavedFolder>,
    profiles: Vec<SavedProfile>,
    sessions: Vec<ConnectSession>,
    collapsed_folders: HashSet<String>,
    collapsed_schemas: HashSet<String>,
    pg_kind_filter: &'static str,
    search_input: Entity<InputState>,
    active_target: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for ConnectionSidebar {}

impl ConnectionSidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("테이블, 뷰, 키 검색...")
        });
        let sub = cx.subscribe_in(
            &search_input,
            window,
            |_this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        );
        Self {
            folders: Vec::new(),
            profiles: Vec::new(),
            sessions: Vec::new(),
            collapsed_folders: HashSet::new(),
            collapsed_schemas: HashSet::new(),
            pg_kind_filter: "all",
            search_input,
            active_target: None,
            _subscriptions: vec![sub],
        }
    }

    pub fn set_layout(
        &mut self,
        folders: Vec<SavedFolder>,
        profiles: Vec<SavedProfile>,
        cx: &mut Context<Self>,
    ) {
        self.folders = folders;
        self.profiles = profiles;
        cx.notify();
    }

    pub fn set_sessions(&mut self, sessions: Vec<ConnectSession>, cx: &mut Context<Self>) {
        self.sessions = sessions;
        cx.notify();
    }

    pub fn set_active_target(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        self.active_target = target;
        cx.notify();
    }

    fn session_for_profile(&self, profile_id: &str) -> Option<&ConnectSession> {
        self.sessions
            .iter()
            .find(|s| s.profile_id() == profile_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pg_tree(
        &self,
        connection_id: &str,
        database: &str,
        databases: &[String],
        relations: &[PgRelation],
        query: &str,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut by_schema: BTreeMap<String, Vec<&PgRelation>> = BTreeMap::new();
        let mut table_count = 0usize;
        let mut view_count = 0usize;
        for rel in relations {
            let is_view = rel.kind == "view" || rel.kind == "materialized_view";
            if is_view {
                view_count += 1;
            } else {
                table_count += 1;
            }
            if self.pg_kind_filter == "tables" && is_view {
                continue;
            }
            if self.pg_kind_filter == "views" && !is_view {
                continue;
            }
            if !query.is_empty()
                && !format!("{}.{}", rel.schema, rel.name)
                    .to_lowercase()
                    .contains(query)
            {
                continue;
            }
            by_schema.entry(rel.schema.clone()).or_default().push(rel);
        }

        let conn_db = connection_id.to_string();
        let conn_rel = connection_id.to_string();

        v_flex()
            .gap_1p5()
            .pt_1()
            // Database switcher chips
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_muted)
                            .child("DB"),
                    )
                    .children(databases.iter().take(2).map(|db| {
                        let is_curr = db == database;
                        let db_target = db.clone();
                        let cid = conn_db.clone();
                        div()
                            .id(SharedString::from(format!("pg-db-{cid}-{db}")))
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .bg(if is_curr {
                                palette.control_hover
                            } else {
                                palette.canvas
                            })
                            .border_1()
                            .border_color(if is_curr {
                                palette.pg_color
                            } else {
                                palette.line
                            })
                            .text_color(if is_curr {
                                palette.text
                            } else {
                                palette.text_muted
                            })
                            .child(db.clone())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, _, cx| {
                                    cx.emit(SidebarEvent::SwitchDatabase {
                                        connection_id: cid.clone(),
                                        database: db_target.clone(),
                                    });
                                }),
                            )
                    })),
            )
            // Kind filter strip (전체 / 테이블 / 뷰)
            .child(
                h_flex()
                    .gap_1()
                    .children(
                        [
                            ("all", format!("전체 ({})", table_count + view_count)),
                            ("tables", format!("테이블 ({table_count})")),
                            ("views", format!("뷰 ({view_count})")),
                        ]
                        .into_iter()
                        .map(|(key, label)| {
                            let active = self.pg_kind_filter == key;
                            div()
                                .id(SharedString::from(format!("pg-kf-{connection_id}-{key}")))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .text_size(px(10.5))
                                .bg(if active {
                                    palette.control_hover
                                } else {
                                    palette.canvas
                                })
                                .text_color(if active {
                                    palette.text
                                } else {
                                    palette.text_muted
                                })
                                .child(label)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pg_kind_filter = key;
                                        cx.notify();
                                    }),
                                )
                        }),
                    ),
            )
            // Schema groups + tables/views
            .children(by_schema.into_iter().map(|(schema, rels)| {
                let schema_key = format!("{conn_rel}::{schema}");
                let collapsed = self.collapsed_schemas.contains(&schema_key) && query.is_empty();
                let schema_key_toggle = schema_key.clone();

                v_flex()
                    .gap(px(1.))
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("schema-hdr-{schema_key}")))
                            .px_1()
                            .py(px(2.))
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_muted)
                            .hover(|s| s.text_color(palette.text))
                            .child(if collapsed { "▸" } else { "▾" })
                            .child(format!("{} ({})", schema.to_uppercase(), rels.len()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if this.collapsed_schemas.contains(&schema_key_toggle) {
                                        this.collapsed_schemas.remove(&schema_key_toggle);
                                    } else {
                                        this.collapsed_schemas.insert(schema_key_toggle.clone());
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                    .when(!collapsed, |group| {
                        group.children(rels.into_iter().map(|rel| {
                            let is_view = rel.kind == "view" || rel.kind == "materialized_view";
                            let target_key = format!("pg:{conn_rel}:{}.{}", rel.schema, rel.name);
                            let is_active = self.active_target.as_deref() == Some(&target_key);
                            let cid = conn_rel.clone();
                            let schema_name = rel.schema.clone();
                            let table_name = rel.name.clone();
                            let kind = rel.kind.clone();
                            let row_hint = if rel.estimated_rows >= 1000 {
                                format!("{}k", rel.estimated_rows / 1000)
                            } else {
                                rel.estimated_rows.to_string()
                            };

                            h_flex()
                                .id(SharedString::from(format!("pg-rel-{target_key}")))
                                .px_1p5()
                                .py(px(4.))
                                .gap_1p5()
                                .rounded(px(5.))
                                .items_center()
                                .cursor_pointer()
                                .bg(if is_active {
                                    palette.selected_cell_bg
                                } else {
                                    Hsla::transparent_black()
                                })
                                .hover(|s| {
                                    if is_active {
                                        s
                                    } else {
                                        s.bg(palette.control)
                                    }
                                })
                                .child(
                                    div()
                                        .w(px(17.))
                                        .h(px(16.))
                                        .rounded(px(3.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(if is_view {
                                            palette.pg_view_bg
                                        } else {
                                            palette.pg_badge_bg
                                        })
                                        .text_color(if is_view {
                                            palette.pg_view_color
                                        } else {
                                            palette.pg_color
                                        })
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .child(if is_view { "V" } else { "T" }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(if is_active {
                                            palette.text
                                        } else {
                                            palette.text_secondary
                                        })
                                        .child(rel.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(palette.text_muted)
                                        .child(row_hint),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::OpenPgTable {
                                            connection_id: cid.clone(),
                                            schema: schema_name.clone(),
                                            table: table_name.clone(),
                                            kind: kind.clone(),
                                        });
                                    }),
                                )
                        }))
                    })
            }))
    }

    fn render_redis_tree(
        &self,
        connection_id: &str,
        db_idx: i64,
        keys: &[crate::backend::RedisKeyEntry],
        query: &str,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let filtered: Vec<_> = keys
            .iter()
            .filter(|k| {
                query.is_empty()
                    || k.key.to_lowercase().contains(query)
                    || k.key_type.as_str().contains(query)
            })
            .take(8)
            .collect();
        let conn_browse = connection_id.to_string();
        let conn_items = connection_id.to_string();

        v_flex()
            .gap_1()
            .pt_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(palette.text_muted)
                            .child(format!("db{db_idx} · {} keys", keys.len())),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("open-redis-all-{connection_id}")))
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .bg(palette.redis_badge_bg)
                            .text_color(palette.redis_color)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .child("전체 키 브라우저 →")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, _, cx| {
                                    cx.emit(SidebarEvent::OpenRedisBrowser {
                                        connection_id: conn_browse.clone(),
                                        key: None,
                                    });
                                }),
                            ),
                    ),
            )
            .children(filtered.into_iter().map(|entry| {
                let (fg, bg) = palette.redis_type_colors(entry.key_type.as_str());
                let key_name = entry.key.clone();
                let cid = conn_items.clone();
                let target_key = format!("redis:{cid}:{key_name}");
                let is_active = self.active_target.as_deref() == Some(&target_key);

                h_flex()
                    .id(SharedString::from(format!("sb-redis-key-{target_key}")))
                    .px_1p5()
                    .py(px(3.5))
                    .gap_1p5()
                    .rounded(px(5.))
                    .items_center()
                    .cursor_pointer()
                    .bg(if is_active {
                        palette.selected_cell_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(|s| {
                        if is_active {
                            s
                        } else {
                            s.bg(palette.control)
                        }
                    })
                    .child(
                        div()
                            .w(px(34.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(bg)
                            .text_color(fg)
                            .text_size(px(9.))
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
                            .text_size(px(11.5))
                            .text_color(if is_active {
                                palette.text
                            } else {
                                palette.text_secondary
                            })
                            .child(entry.key.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(palette.text_muted)
                            .flex_shrink_0()
                            .child(format_ttl_short(entry.ttl_seconds)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_, _, _, cx| {
                            cx.emit(SidebarEvent::OpenRedisBrowser {
                                connection_id: cid.clone(),
                                key: Some(key_name.clone()),
                            });
                        }),
                    )
            }))
    }
}

impl Render for ConnectionSidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let query = self.search_input.read(cx).value().trim().to_lowercase();

        v_flex()
            .size_full()
            .bg(palette.panel)
            // Sidebar header
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child("데이터베이스 탐색기"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(99.))
                                    .bg(palette.control)
                                    .text_size(px(10.5))
                                    .text_color(palette.text_secondary)
                                    .child(self.sessions.len().to_string()),
                            ),
                    ),
            )
            // Search input
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search_input)
                                .w_full()
                                .small()
                                .cleanable(true),
                        ),
                    ),
            )
            // Scrollable folders + connections tree
            .child(
                div()
                    .id("sidebar-tree-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .child(
                        v_flex().gap_2().children(self.folders.iter().map(|folder| {
                            let fid = folder.id.clone();
                            let collapsed =
                                self.collapsed_folders.contains(&fid) && query.is_empty();
                            let folder_profiles: Vec<&SavedProfile> = self
                                .profiles
                                .iter()
                                .filter(|p| p.folder_id.as_deref() == Some(fid.as_str()))
                                .collect();
                            let connected_count = folder_profiles
                                .iter()
                                .filter(|p| self.session_for_profile(&p.id).is_some())
                                .count();
                            let fid_toggle = fid.clone();

                            v_flex()
                                .rounded(px(7.))
                                .bg(palette.canvas)
                                .border_1()
                                .border_color(palette.line)
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!("folder-hdr-{fid}")))
                                        .px_2p5()
                                        .py_1p5()
                                        .justify_between()
                                        .items_center()
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if this.collapsed_folders.contains(&fid_toggle) {
                                                    this.collapsed_folders.remove(&fid_toggle);
                                                } else {
                                                    this.collapsed_folders
                                                        .insert(fid_toggle.clone());
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(palette.text_muted)
                                                        .child(if collapsed { "▸" } else { "▾" }),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text)
                                                        .child(folder.name.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{connected_count}/{}",
                                                    folder_profiles.len()
                                                )),
                                        ),
                                )
                                .when(!collapsed, |card| {
                                    card.child(v_flex().px_2().pb_2().gap_2().children(
                                        folder_profiles.into_iter().map(|profile| {
                                            let session = self.session_for_profile(&profile.id);
                                            let is_pg = profile.engine == EngineKind::Postgres;
                                            let engine_color = if is_pg {
                                                palette.pg_color
                                            } else {
                                                palette.redis_color
                                            };
                                            let engine_bg = if is_pg {
                                                palette.pg_badge_bg
                                            } else {
                                                palette.redis_badge_bg
                                            };
                                            let pid_connect = profile.id.clone();

                                            v_flex()
                                                .p_2()
                                                .gap_1()
                                                .rounded(px(6.))
                                                .bg(palette.panel)
                                                .border_1()
                                                .border_color(if session.is_some() {
                                                    palette.line
                                                } else {
                                                    palette.line_subtle
                                                })
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_1()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .min_w_0()
                                                                .child(
                                                                    div()
                                                                        .px(px(4.))
                                                                        .py(px(1.))
                                                                        .rounded(px(3.))
                                                                        .bg(engine_bg)
                                                                        .text_color(engine_color)
                                                                        .text_size(px(9.5))
                                                                        .font_weight(
                                                                            FontWeight::BOLD,
                                                                        )
                                                                        .child(if is_pg {
                                                                            "PG"
                                                                        } else {
                                                                            "RD"
                                                                        }),
                                                                )
                                                                .when(profile.ssh_tunnel, |r| {
                                                                    r.child(
                                                                        div()
                                                                            .px(px(4.))
                                                                            .py(px(1.))
                                                                            .rounded(px(3.))
                                                                            .bg(palette.ssh_bg)
                                                                            .text_color(
                                                                                palette.ssh_fg,
                                                                            )
                                                                            .text_size(px(9.))
                                                                            .font_weight(
                                                                                FontWeight::BOLD,
                                                                            )
                                                                            .child("SSH"),
                                                                    )
                                                                })
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_weight(
                                                                            FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(engine_color)
                                                                        .truncate()
                                                                        .child(
                                                                            profile.name.clone(),
                                                                        ),
                                                                )
                                                                .when(profile.is_production, |r| {
                                                                    r.child(
                                                                        div()
                                                                            .text_size(px(10.))
                                                                            .text_color(
                                                                                palette.prod_fg,
                                                                            )
                                                                            .child("▲ 운영"),
                                                                    )
                                                                }),
                                                        )
                                                        .child(match session {
                                                            Some(sess) => {
                                                                let cid = sess
                                                                    .connection_id()
                                                                    .to_string();
                                                                let cid_disc = cid.clone();
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap_1()
                                                                    .child(
                                                                        div()
                                                                            .w(px(6.))
                                                                            .h(px(6.))
                                                                            .rounded(px(99.))
                                                                            .bg(palette.success_fg),
                                                                    )
                                                                    .child(
                                                                        Button::new(SharedString::from(
                                                                            format!("quick-new-{cid}"),
                                                                        ))
                                                                        .label(if is_pg {
                                                                            "+ SQL"
                                                                        } else {
                                                                            "+ 콘솔"
                                                                        })
                                                                        .xsmall()
                                                                        .ghost()
                                                                        .on_click(cx.listener(
                                                                            move |_, _, _, cx| {
                                                                                if is_pg {
                                                                                    cx.emit(SidebarEvent::NewPgSql {
                                                                                        connection_id: cid.clone(),
                                                                                    });
                                                                                } else {
                                                                                    cx.emit(SidebarEvent::NewRedisConsole {
                                                                                        connection_id: cid.clone(),
                                                                                    });
                                                                                }
                                                                            },
                                                                        )),
                                                                    )
                                                                    .child(
                                                                        Button::new(SharedString::from(
                                                                            format!("disc-btn-{cid_disc}"),
                                                                        ))
                                                                        .label("×")
                                                                        .xsmall()
                                                                        .ghost()
                                                                        .on_click(cx.listener(
                                                                            move |_, _, _, cx| {
                                                                                cx.emit(SidebarEvent::DisconnectSession(
                                                                                    cid_disc.clone(),
                                                                                ));
                                                                            },
                                                                        )),
                                                                    )
                                                                    .into_any_element()
                                                            }
                                                            None => Button::new(SharedString::from(
                                                                format!("conn-btn-{pid_connect}"),
                                                            ))
                                                            .label("연결")
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                move |_, _, _, cx| {
                                                                    cx.emit(
                                                                        SidebarEvent::ConnectProfile(
                                                                            pid_connect.clone(),
                                                                        ),
                                                                    );
                                                                },
                                                            ))
                                                            .into_any_element(),
                                                        }),
                                                )
                                                .when_some(session, |card, sess| match sess {
                                                    ConnectSession::Postgres {
                                                        connection_id,
                                                        info,
                                                        relations,
                                                        databases,
                                                        ..
                                                    } => card.child(self.render_pg_tree(
                                                        connection_id,
                                                        &info.database,
                                                        databases,
                                                        relations,
                                                        &query,
                                                        palette,
                                                        cx,
                                                    )),
                                                    ConnectSession::Redis {
                                                        connection_id,
                                                        info,
                                                        keys,
                                                        ..
                                                    } => card.child(self.render_redis_tree(
                                                        connection_id,
                                                        info.db,
                                                        keys,
                                                        &query,
                                                        palette,
                                                        cx,
                                                    )),
                                                })
                                        }),
                                    ))
                                })
                        })),
                    ),
            )
    }
}
