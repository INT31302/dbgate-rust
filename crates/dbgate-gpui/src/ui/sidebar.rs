use crate::backend::{
    ConnectSession, EngineKind, PgRelation, SavedFolder, SavedProfile, format_ttl_short,
    normalized_redis_databases,
};
use crate::theme::DbGatePalette;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug)]
pub enum SidebarEvent {
    OpenNewConnection,
    EditProfile(Box<SavedProfile>),
    DeleteProfile(Box<SavedProfile>),
    CreateFolder(String),
    DeleteFolder(String),
    ConnectProfile(String),
    DisconnectSession(String),
    RefreshSession(String),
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
    connecting_profiles: HashSet<String>,
    switching_connections: HashSet<String>,
    profile_errors: HashMap<String, String>,
    pg_kind_filter: &'static str,
    search_input: Entity<InputState>,
    creating_folder: bool,
    new_folder_input: Entity<InputState>,
    active_target: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for ConnectionSidebar {}

impl ConnectionSidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("테이블, 뷰, 키 검색...")
        });
        let new_folder_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("새 폴더 이름 (Enter)")
        });
        let sub_search = cx.subscribe_in(
            &search_input,
            window,
            |_this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        );
        let sub_folder = cx.subscribe_in(
            &new_folder_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_new_folder(window, cx);
                }
            },
        );
        Self {
            folders: Vec::new(),
            profiles: Vec::new(),
            sessions: Vec::new(),
            collapsed_folders: HashSet::new(),
            collapsed_schemas: HashSet::new(),
            connecting_profiles: HashSet::new(),
            switching_connections: HashSet::new(),
            profile_errors: HashMap::new(),
            pg_kind_filter: "all",
            search_input,
            creating_folder: false,
            new_folder_input,
            active_target: None,
            _subscriptions: vec![sub_search, sub_folder],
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

    pub fn sessions(&self) -> &[ConnectSession] {
        &self.sessions
    }

    pub fn redis_summary_label(&self, connection_id: &str) -> Option<String> {
        self.sessions.iter().find_map(|s| match s {
            ConnectSession::Redis {
                connection_id: cid,
                info,
                keys_stale,
                ..
            } if cid == connection_id => Some(format_redis_sidebar_summary(
                info.db,
                info.db_size,
                info.db_size_known,
                *keys_stale,
            )),
            _ => None,
        })
    }

    pub fn set_switching_connections(
        &mut self,
        switching: HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        self.switching_connections = switching;
        cx.notify();
    }

    pub fn set_active_target(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        self.active_target = target;
        cx.notify();
    }

    pub fn active_target(&self) -> Option<&str> {
        self.active_target.as_deref()
    }

    pub fn set_profile_connecting(
        &mut self,
        profile_id: &str,
        connecting: bool,
        cx: &mut Context<Self>,
    ) {
        if connecting {
            self.connecting_profiles.insert(profile_id.to_owned());
            self.profile_errors.remove(profile_id);
        } else {
            self.connecting_profiles.remove(profile_id);
        }
        cx.notify();
    }

    pub fn set_profile_error(
        &mut self,
        profile_id: &str,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.connecting_profiles.remove(profile_id);
        if let Some(msg) = error {
            self.profile_errors.insert(profile_id.to_owned(), msg);
        } else {
            self.profile_errors.remove(profile_id);
        }
        cx.notify();
    }

    fn submit_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_folder_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.creating_folder = false;
        self.new_folder_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        cx.emit(SidebarEvent::CreateFolder(name));
        cx.notify();
    }

    fn primary_session_for_profile(&self, profile_id: &str) -> Option<&ConnectSession> {
        self.sessions
            .iter()
            .rev()
            .find(|s| s.profile_id() == Some(profile_id) && !s.reconnect_required())
            .or_else(|| {
                self.sessions
                    .iter()
                    .rev()
                    .find(|s| s.profile_id() == Some(profile_id))
            })
    }

    pub fn primary_session_id_for_profile(&self, profile_id: &str) -> Option<String> {
        self.primary_session_for_profile(profile_id)
            .map(|s| s.connection_id().to_owned())
    }

    pub fn visible_session_ids(&self) -> Vec<String> {
        let primary_ids: HashSet<&str> = self
            .profiles
            .iter()
            .filter_map(|p| self.primary_session_for_profile(p.id()))
            .map(ConnectSession::connection_id)
            .collect();
        let mut ids = Vec::new();
        for sess in &self.sessions {
            if !primary_ids.contains(sess.connection_id()) {
                ids.push(sess.connection_id().to_owned());
            }
        }
        let (root_profiles, folder_groups) =
            partition_profiles_by_folder(&self.folders, &self.profiles);
        for profile in root_profiles {
            if let Some(sess) = self.primary_session_for_profile(profile.id()) {
                ids.push(sess.connection_id().to_owned());
            }
        }
        for (_, folder_profiles) in folder_groups {
            for profile in folder_profiles {
                if let Some(sess) = self.primary_session_for_profile(profile.id()) {
                    ids.push(sess.connection_id().to_owned());
                }
            }
        }
        ids
    }

    fn render_standalone_session_card(
        &self,
        session: &ConnectSession,
        query: &str,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_pg = session.engine() == EngineKind::Postgres;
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
        let cid = session.connection_id().to_string();
        let cid_new = cid.clone();
        let cid_refresh = cid.clone();
        let cid_disc = cid.clone();
        let reconnect_required = session.reconnect_required();

        v_flex()
            .p_2()
            .gap_1()
            .rounded(px(6.))
            .bg(palette.panel)
            .border_1()
            .border_color(if reconnect_required {
                palette.dirty_border
            } else {
                palette.line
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
                                    .font_weight(FontWeight::BOLD)
                                    .child(if is_pg { "PG" } else { "RD" }),
                            )
                            .when(session.ssh_tunnel(), |r| {
                                r.child(
                                    div()
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(3.))
                                        .bg(palette.ssh_bg)
                                        .text_color(palette.ssh_fg)
                                        .text_size(px(9.))
                                        .font_weight(FontWeight::BOLD)
                                        .child("SSH"),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(engine_color)
                                    .truncate()
                                    .child(session.profile_name().to_string()),
                            )
                            .when(session.is_production(), |r| {
                                r.child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(palette.prod_fg)
                                        .child("▲ 운영"),
                                )
                            })
                            .when(reconnect_required, |r| {
                                r.child(
                                    div()
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(3.))
                                        .bg(palette.dirty_bg)
                                        .text_color(palette.dirty_fg)
                                        .text_size(px(9.))
                                        .font_weight(FontWeight::BOLD)
                                        .child("재연결 필요"),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                div()
                                    .w(px(6.))
                                    .h(px(6.))
                                    .rounded(px(99.))
                                    .bg(palette.success_fg),
                            )
                            .child(
                                Button::new(SharedString::from(format!("adhoc-new-{cid}")))
                                    .label(if is_pg { "+ SQL" } else { "+ 콘솔" })
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if is_pg {
                                            cx.emit(SidebarEvent::NewPgSql {
                                                connection_id: cid_new.clone(),
                                            });
                                        } else {
                                            cx.emit(SidebarEvent::NewRedisConsole {
                                                connection_id: cid_new.clone(),
                                            });
                                        }
                                    })),
                            )
                            .when(is_pg, |r| {
                                r.child(
                                    Button::new(SharedString::from(format!(
                                        "adhoc-ref-{cid_refresh}"
                                    )))
                                    .label("↻")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::RefreshSession(cid_refresh.clone()));
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("adhoc-disc-{cid_disc}")))
                                    .label("×")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::DisconnectSession(cid_disc.clone()));
                                    })),
                            ),
                    ),
            )
            .when(reconnect_required, |card| {
                card.child(
                    div()
                        .px_1p5()
                        .py_1()
                        .rounded(px(4.))
                        .bg(palette.dirty_bg)
                        .border_1()
                        .border_color(palette.dirty_border)
                        .text_color(palette.dirty_fg)
                        .text_size(px(10.5))
                        .child("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요."),
                )
            })
            .child(match session {
                ConnectSession::Postgres {
                    connection_id,
                    info,
                    relations,
                    databases,
                    ..
                } => self
                    .render_pg_tree(
                        connection_id,
                        &info.database,
                        databases,
                        relations,
                        query,
                        palette,
                        cx,
                    )
                    .into_any_element(),
                ConnectSession::Redis {
                    connection_id,
                    keys_stale,
                    info,
                    keys,
                    databases,
                    ..
                } => self
                    .render_redis_tree(
                        connection_id,
                        info.db,
                        info.db_size,
                        info.db_size_known,
                        *keys_stale,
                        databases,
                        keys,
                        query,
                        palette,
                        cx,
                    )
                    .into_any_element(),
            })
    }

    fn render_profile_card(
        &self,
        profile: &SavedProfile,
        query: &str,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let pid = profile.id();
        let session = self.primary_session_for_profile(pid);
        let is_connecting = self.connecting_profiles.contains(pid);
        let profile_error = self.profile_errors.get(pid).cloned();
        let is_pg = profile.engine() == EngineKind::Postgres;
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
        let pid_connect = pid.to_string();
        let profile_delete = profile.clone();
        let profile_edit = profile.clone();
        let profile_edit_conn = profile.clone();
        let display_name = session
            .map(|s| s.profile_name())
            .unwrap_or_else(|| profile.name())
            .to_string();
        let display_is_production = session
            .map(|s| s.is_production())
            .unwrap_or(profile.is_production);
        let display_ssh_tunnel = session
            .map(|s| s.ssh_tunnel())
            .unwrap_or_else(|| profile.has_ssh_tunnel());
        let reconnect_required = session.is_some_and(|s| s.reconnect_required());

        v_flex()
            .p_2()
            .gap_1()
            .rounded(px(6.))
            .bg(palette.panel)
            .border_1()
            .border_color(if reconnect_required {
                palette.dirty_border
            } else if session.is_some() {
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
                                    .font_weight(FontWeight::BOLD)
                                    .child(if is_pg { "PG" } else { "RD" }),
                            )
                            .when(display_ssh_tunnel, |r| {
                                r.child(
                                    div()
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(3.))
                                        .bg(palette.ssh_bg)
                                        .text_color(palette.ssh_fg)
                                        .text_size(px(9.))
                                        .font_weight(FontWeight::BOLD)
                                        .child("SSH"),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(engine_color)
                                    .truncate()
                                    .child(display_name),
                            )
                            .when(display_is_production, |r| {
                                r.child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(palette.prod_fg)
                                        .child("▲ 운영"),
                                )
                            })
                            .when(reconnect_required, |r| {
                                r.child(
                                    div()
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(3.))
                                        .bg(palette.dirty_bg)
                                        .text_color(palette.dirty_fg)
                                        .text_size(px(9.))
                                        .font_weight(FontWeight::BOLD)
                                        .child("재연결 필요"),
                                )
                            }),
                    )
                    .child(match session {
                        Some(sess) => {
                            let cid = sess.connection_id().to_string();
                            let cid_new = cid.clone();
                            let cid_ref = cid.clone();
                            let cid_disc = cid.clone();
                            h_flex()
                                .items_center()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .w(px(6.))
                                        .h(px(6.))
                                        .rounded(px(99.))
                                        .bg(palette.success_fg),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("quick-new-{cid}")))
                                        .label(if is_pg { "+ SQL" } else { "+ 콘솔" })
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            if is_pg {
                                                cx.emit(SidebarEvent::NewPgSql {
                                                    connection_id: cid_new.clone(),
                                                });
                                            } else {
                                                cx.emit(SidebarEvent::NewRedisConsole {
                                                    connection_id: cid_new.clone(),
                                                });
                                            }
                                        })),
                                )
                                .when(is_pg, |r| {
                                    r.child(
                                        Button::new(SharedString::from(format!("ref-btn-{cid}")))
                                            .label("↻")
                                            .xsmall()
                                            .ghost()
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(SidebarEvent::RefreshSession(
                                                    cid_ref.clone(),
                                                ));
                                            })),
                                    )
                                })
                                .child(
                                    Button::new(SharedString::from(format!("edit-conn-{pid}")))
                                        .label("편집")
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::EditProfile(Box::new(
                                            profile_edit_conn.clone(),
                                        )));
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("disc-btn-{cid_disc}")))
                                        .label("×")
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.emit(SidebarEvent::DisconnectSession(
                                                cid_disc.clone(),
                                            ));
                                        })),
                                )
                                .into_any_element()
                        }
                        None => h_flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                Button::new(SharedString::from(format!("edit-btn-{pid}")))
                                    .label("편집")
                                    .xsmall()
                                    .ghost()
                                    .disabled(is_connecting)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::EditProfile(Box::new(
                                            profile_edit.clone(),
                                        )));
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("del-btn-{pid}")))
                                    .label("삭제")
                                    .xsmall()
                                    .ghost()
                                    .disabled(is_connecting)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::DeleteProfile(Box::new(
                                            profile_delete.clone(),
                                        )));
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("conn-btn-{pid_connect}")))
                                    .label(if is_connecting { "..." } else { "연결" })
                                    .xsmall()
                                    .disabled(is_connecting)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SidebarEvent::ConnectProfile(pid_connect.clone()));
                                    })),
                            )
                            .into_any_element(),
                    }),
            )
            // Subtle endpoint hint when disconnected
            .when(session.is_none(), |card| {
                card.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(profile.endpoint_summary()),
                )
            })
            .when_some(profile_error, |card, err| {
                card.child(
                    div()
                        .px_1p5()
                        .py_1()
                        .rounded(px(4.))
                        .bg(palette.prod_bg)
                        .text_color(palette.prod_fg)
                        .text_size(px(10.5))
                        .child(err),
                )
            })
            .when(reconnect_required, |card| {
                card.child(
                    div()
                        .px_1p5()
                        .py_1()
                        .rounded(px(4.))
                        .bg(palette.dirty_bg)
                        .border_1()
                        .border_color(palette.dirty_border)
                        .text_color(palette.dirty_fg)
                        .text_size(px(10.5))
                        .child("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요."),
                )
            })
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
                    query,
                    palette,
                    cx,
                )),
                ConnectSession::Redis {
                    connection_id,
                    keys_stale,
                    info,
                    keys,
                    databases,
                    ..
                } => card.child(self.render_redis_tree(
                    connection_id,
                    info.db,
                    info.db_size,
                    info.db_size_known,
                    *keys_stale,
                    databases,
                    keys,
                    query,
                    palette,
                    cx,
                )),
            })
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
        let is_switching = self.switching_connections.contains(connection_id);

        v_flex()
            .gap_1p5()
            .pt_1()
            // Database switcher chips (shows all databases cleanly wrapped)
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_muted)
                            .child(if is_switching { "DB (전환 중...)" } else { "DB" }),
                    )
                    .children(databases.iter().map(|db| {
                        let is_curr = db == database;
                        let db_target = db.clone();
                        let cid = conn_db.clone();
                        div()
                            .id(SharedString::from(format!("pg-db-{cid}-{db}")))
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .when(!is_switching, |d| d.cursor_pointer())
                            .when(is_switching, |d| d.opacity(0.6))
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
                                    if !is_curr && !is_switching {
                                        cx.emit(SidebarEvent::SwitchDatabase {
                                            connection_id: cid.clone(),
                                            database: db_target.clone(),
                                        });
                                    }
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
                            let row_hint = rel.estimated_rows.map(|rows| {
                                if rows >= 1000 {
                                    format!("{}k", rows / 1000)
                                } else {
                                    rows.to_string()
                                }
                            });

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
                                .when_some(row_hint, |row, hint| {
                                    row.child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(palette.text_muted)
                                            .child(hint),
                                    )
                                })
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

    #[allow(clippy::too_many_arguments)]
    fn render_redis_tree(
        &self,
        connection_id: &str,
        db_idx: i64,
        db_size: u64,
        db_size_known: bool,
        keys_stale: bool,
        databases: &[i64],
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
        let conn_db = connection_id.to_string();
        let is_switching = self.switching_connections.contains(connection_id);
        let all_dbs = normalized_redis_databases(databases, db_idx);

        v_flex()
            .gap_1()
            .pt_1()
            // Redis DB switcher chips (renders every database including db8+ and current_db)
            .child(
                div()
                    .id(SharedString::from(format!("rd-db-strip-{connection_id}")))
                    .max_h(px(88.))
                    .overflow_y_scroll()
                    .child(
                        h_flex()
                            .gap(px(3.))
                            .flex_wrap()
                            .items_center()
                            .children(all_dbs.into_iter().map(|db| {
                                let is_curr = db == db_idx;
                                let cid = conn_db.clone();
                                div()
                                    .id(SharedString::from(format!("rd-db-{cid}-{db}")))
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .when(!is_switching, |d| d.cursor_pointer())
                                    .when(is_switching, |d| d.opacity(0.6))
                                    .text_size(px(10.))
                                    .bg(if is_curr {
                                        palette.redis_badge_bg
                                    } else {
                                        palette.canvas
                                    })
                                    .border_1()
                                    .border_color(if is_curr {
                                        palette.redis_color
                                    } else {
                                        palette.line
                                    })
                                    .text_color(if is_curr {
                                        palette.redis_color
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(format!("db{db}"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_, _, _, cx| {
                                            if !is_curr && !is_switching {
                                                cx.emit(SidebarEvent::SwitchDatabase {
                                                    connection_id: cid.clone(),
                                                    database: db.to_string(),
                                                });
                                            }
                                        }),
                                    )
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(if keys_stale {
                                palette.prod_fg
                            } else {
                                palette.text_muted
                            })
                            .child(format_redis_sidebar_summary(
                                db_idx,
                                db_size,
                                db_size_known,
                                keys_stale,
                            )),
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
        let (root_profiles, folder_groups) =
            partition_profiles_by_folder(&self.folders, &self.profiles);
        let primary_session_ids: HashSet<&str> = self
            .profiles
            .iter()
            .filter_map(|p| self.primary_session_for_profile(p.id()))
            .map(ConnectSession::connection_id)
            .collect();
        let extra_sessions: Vec<&ConnectSession> = self
            .sessions
            .iter()
            .filter(|s| !primary_session_ids.contains(s.connection_id()))
            .collect();

        v_flex()
            .size_full()
            .bg(palette.panel)
            // Sidebar header + New Connection / New Folder buttons
            .child(
                h_flex()
                    .px_2p5()
                    .py_2()
                    .items_center()
                    .justify_between()
                    .gap_1()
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
                                    .child("탐색기"),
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
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("sb-new-folder")
                                    .label("+ 폴더")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.creating_folder = !this.creating_folder;
                                        if this.creating_folder {
                                            this.new_folder_input.update(cx, |i, cx| {
                                                i.set_value("", window, cx);
                                                i.focus(window, cx);
                                            });
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("sb-new-conn")
                                    .label("+ 새 연결")
                                    .xsmall()
                                    .primary()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(SidebarEvent::OpenNewConnection);
                                    })),
                            ),
                    ),
            )
            // Inline folder creation bar
            .when(self.creating_folder, |sb| {
                sb.child(
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_1()
                        .bg(palette.canvas)
                        .border_b_1()
                        .border_color(palette.line)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.new_folder_input).xsmall()),
                        )
                        .child(
                            Button::new("sb-folder-create-ok")
                                .label("생성")
                                .xsmall()
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_new_folder(window, cx);
                                })),
                        ),
                )
            })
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
            // Scrollable root profiles + folder-grouped connections tree
            .child(
                div()
                    .id("sidebar-tree-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .child(
                        v_flex()
                            .gap_2()
                            .when(
                                self.profiles.is_empty()
                                    && self.folders.is_empty()
                                    && extra_sessions.is_empty(),
                                |tree| {
                                    tree.child(
                                        v_flex()
                                            .p_3()
                                            .gap_2()
                                            .items_center()
                                            .rounded(px(7.))
                                            .bg(palette.canvas)
                                            .border_1()
                                            .border_color(palette.line)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(palette.text_muted)
                                                    .text_center()
                                                    .child("저장된 연결이 아직 없습니다."),
                                            )
                                            .child(
                                                Button::new("sb-empty-new-conn")
                                                    .label("+ 새 연결 만들기")
                                                    .xsmall()
                                                    .primary()
                                                    .on_click(cx.listener(|_, _, _, cx| {
                                                        cx.emit(SidebarEvent::OpenNewConnection);
                                                    })),
                                            ),
                                    )
                                },
                            )
                            .when(!extra_sessions.is_empty(), |tree| {
                                tree.children(extra_sessions.into_iter().map(|sess| {
                                    self.render_standalone_session_card(sess, &query, palette, cx)
                                }))
                            })
                            .when(!root_profiles.is_empty(), |tree| {
                                tree.children(root_profiles.into_iter().map(|profile| {
                                    self.render_profile_card(profile, &query, palette, cx)
                                }))
                            })
                            .children(folder_groups.into_iter().map(|(folder, folder_profiles)| {
                                let fid = folder.id.clone();
                                let collapsed =
                                    self.collapsed_folders.contains(&fid) && query.is_empty();
                                let connected_count = folder_profiles
                                    .iter()
                                    .filter(|p| self.primary_session_for_profile(p.id()).is_some())
                                    .count();
                                let fid_toggle = fid.clone();
                                let fid_delete = fid.clone();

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
                                                    if this.collapsed_folders.contains(&fid_toggle)
                                                    {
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
                                                            .child(if collapsed {
                                                                "▸"
                                                            } else {
                                                                "▾"
                                                            }),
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
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(palette.text_muted)
                                                            .child(format!(
                                                                "{connected_count}/{}",
                                                                folder_profiles.len()
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "folder-del-{fid}"
                                                            )))
                                                            .px(px(4.))
                                                            .rounded(px(3.))
                                                            .text_size(px(11.))
                                                            .text_color(palette.text_muted)
                                                            .hover(|s| {
                                                                s.bg(palette.control_hover)
                                                                    .text_color(palette.prod_fg)
                                                            })
                                                            .child("×")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |_, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        cx.emit(
                                                                            SidebarEvent::DeleteFolder(
                                                                                fid_delete.clone(),
                                                                            ),
                                                                        );
                                                                    },
                                                                ),
                                                            ),
                                                    ),
                                            ),
                                    )
                                    .when(!collapsed, |card| {
                                        card.child(v_flex().px_2().pb_2().gap_2().children(
                                            folder_profiles.into_iter().map(|profile| {
                                                self.render_profile_card(
                                                    profile, &query, palette, cx,
                                                )
                                            }),
                                        ))
                                    })
                            })),
                    ),
            )
    }
}

pub fn format_redis_sidebar_summary(
    db_idx: i64,
    db_size: u64,
    db_size_known: bool,
    keys_stale: bool,
) -> String {
    if keys_stale {
        format!("db{db_idx} · 조회 실패 (재시도)")
    } else if db_size_known {
        format!("db{db_idx} · {db_size} keys")
    } else {
        format!("db{db_idx} · ? keys")
    }
}

/// Splits saved profiles into root-level profiles (`folder_id: None` or referencing a
/// non-existent folder) and folder-grouped profiles preserving `folders` order.
pub fn partition_profiles_by_folder<'a>(
    folders: &'a [SavedFolder],
    profiles: &'a [SavedProfile],
) -> (
    Vec<&'a SavedProfile>,
    Vec<(&'a SavedFolder, Vec<&'a SavedProfile>)>,
) {
    let known_folder_ids: HashSet<&str> = folders.iter().map(|f| f.id.as_str()).collect();
    let root_profiles: Vec<&SavedProfile> = profiles
        .iter()
        .filter(|p| {
            p.folder_id()
                .is_none_or(|fid| !known_folder_ids.contains(fid))
        })
        .collect();
    let folder_groups: Vec<(&SavedFolder, Vec<&SavedProfile>)> = folders
        .iter()
        .map(|folder| {
            let members = profiles
                .iter()
                .filter(|p| p.folder_id() == Some(folder.id.as_str()))
                .collect();
            (folder, members)
        })
        .collect();
    (root_profiles, folder_groups)
}
