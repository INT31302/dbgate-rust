use crate::assets::engine_icon;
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
    ScanRedis {
        connection_id: String,
        pattern: String,
    },
    LoadMoreRedisKeys {
        connection_id: String,
    },
    SwitchDatabase {
        connection_id: String,
        database: String,
    },
}

#[derive(Clone, Debug)]
pub struct SidebarRedisFilterState {
    pub pattern: String,
    pub db: i64,
    pub keys: Vec<crate::backend::RedisKeyEntry>,
    pub cursor: u64,
    pub has_more: bool,
}

pub struct ConnectionSidebar {
    folders: Vec<SavedFolder>,
    profiles: Vec<SavedProfile>,
    sessions: Vec<ConnectSession>,
    redis_filtered_results: HashMap<String, SidebarRedisFilterState>,
    collapsed_folders: HashSet<String>,
    collapsed_nodes: HashSet<String>,
    collapsed_schemas: HashSet<String>,
    expanded_actions: Option<String>,
    open_db_picker: Option<String>,
    connecting_profiles: HashSet<String>,
    switching_connections: HashSet<String>,
    profile_errors: HashMap<String, String>,
    pg_kind_filter: &'static str,
    redis_type_filters: HashMap<String, &'static str>,
    redis_pattern_inputs: HashMap<String, Entity<InputState>>,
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
            InputState::new(window, cx)
                .placeholder(tr!("테이블, 뷰, 키 검색", "Search tables, views and keys"))
        });
        let new_folder_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("폴더 이름 입력…", "Folder name…"))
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
            redis_filtered_results: HashMap::new(),
            collapsed_folders: HashSet::new(),
            collapsed_nodes: HashSet::new(),
            collapsed_schemas: HashSet::new(),
            expanded_actions: None,
            open_db_picker: None,
            connecting_profiles: HashSet::new(),
            switching_connections: HashSet::new(),
            profile_errors: HashMap::new(),
            pg_kind_filter: "all",
            redis_type_filters: HashMap::new(),
            redis_pattern_inputs: HashMap::new(),
            search_input,
            creating_folder: false,
            new_folder_input,
            active_target: None,
            _subscriptions: vec![sub_search, sub_folder],
        }
    }

    pub(super) fn localize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr!("테이블, 뷰, 키 검색", "Search tables, views and keys"),
                window,
                cx,
            )
        });
        self.new_folder_input.update(cx, |i, cx| {
            i.set_placeholder(tr!("폴더 이름 입력…", "Folder name…"), window, cx)
        });
        cx.notify();
    }

    pub(super) fn editing_input(&self, window: &Window, cx: &App) -> bool {
        [&self.search_input, &self.new_folder_input]
            .into_iter()
            .chain(self.redis_pattern_inputs.values())
            .any(|v| v.read(cx).focus_handle(cx).is_focused(window))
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
        let active_cids: HashSet<&str> =
            sessions.iter().map(ConnectSession::connection_id).collect();
        self.redis_pattern_inputs
            .retain(|cid, _| active_cids.contains(cid.as_str()));
        self.redis_type_filters
            .retain(|cid, _| active_cids.contains(cid.as_str()));
        if let Some(ref open_cid) = self.open_db_picker
            && !active_cids.contains(open_cid.as_str())
        {
            self.open_db_picker = None;
        }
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

    pub fn is_profile_connecting(&self, profile_id: &str) -> bool {
        self.connecting_profiles.contains(profile_id)
    }

    pub fn set_redis_filtered_results(
        &mut self,
        results: HashMap<String, SidebarRedisFilterState>,
        cx: &mut Context<Self>,
    ) {
        self.redis_filtered_results = results;
        cx.notify();
    }

    pub fn redis_filtered_results(&self, connection_id: &str) -> Option<&SidebarRedisFilterState> {
        self.redis_filtered_results.get(connection_id)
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

    fn toggle_actions(&mut self, key: String, cx: &mut Context<Self>) {
        if self.expanded_actions.as_deref() == Some(key.as_str()) {
            self.expanded_actions = None;
        } else {
            self.expanded_actions = Some(key);
        }
        cx.notify();
    }

    fn ensure_redis_pattern_input(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(existing) = self.redis_pattern_inputs.get(connection_id) {
            return existing.clone();
        }
        let cid_enter = connection_id.to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("*")
                .placeholder("*")
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            move |_this, entity, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let pattern = entity.read(cx).value().trim().to_string();
                    let pat = if pattern.is_empty() {
                        "*".to_string()
                    } else {
                        pattern
                    };
                    cx.emit(SidebarEvent::ScanRedis {
                        connection_id: cid_enter.clone(),
                        pattern: pat,
                    });
                    cx.notify();
                } else if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        );
        self._subscriptions.push(sub);
        self.redis_pattern_inputs
            .insert(connection_id.to_owned(), input.clone());
        input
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
        let accent: Hsla = rgb(session.accent_hex()).into();
        let cid = session.connection_id().to_string();
        let node_key = format!("sess:{cid}");
        let collapsed = self.collapsed_nodes.contains(&node_key) && query.is_empty();
        let show_actions = self.expanded_actions.as_deref() == Some(node_key.as_str());
        let reconnect_required = session.reconnect_required();
        let cid_new = cid.clone();
        let cid_refresh = cid.clone();
        let cid_disc = cid.clone();
        let node_key_toggle = node_key.clone();
        let node_key_more = node_key.clone();
        let endpoint_sub = match session {
            ConnectSession::Postgres { info, .. } => {
                format!("{}:{}/{}", info.host, info.port, info.database)
            }
            ConnectSession::Redis { info, .. } => {
                format!("{}:{}/db{}", info.host, info.port, info.db)
            }
        };

        v_flex()
            .w_full()
            .border_b_1()
            .border_l_2()
            .border_color(if reconnect_required {
                palette.dirty_border
            } else {
                palette.line
            })
            .child(
                v_flex()
                    .w_full()
                    .px(px(5.))
                    .py(px(4.))
                    .gap(px(4.))
                    .bg(if show_actions {
                        rgb(0x202935).into()
                    } else {
                        Hsla::transparent_black()
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(5.))
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("adhoc-toggle-{cid}")))
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if this.collapsed_nodes.contains(&node_key_toggle) {
                                                this.collapsed_nodes.remove(&node_key_toggle);
                                            } else {
                                                this.collapsed_nodes
                                                    .insert(node_key_toggle.clone());
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(11.))
                                            .text_center()
                                            .text_size(px(10.5))
                                            .text_color(rgb(0x8f9ca9))
                                            .child(if collapsed { "▸" } else { "▾" }),
                                    )
                                    .child(engine_icon(session.engine(), 16.))
                                    .when(session.ssh_tunnel(), |r| {
                                        r.child(
                                            div()
                                                .px(px(4.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.ssh_bg)
                                                .text_color(palette.ssh_fg)
                                                .text_size(px(9.))
                                                .font_weight(FontWeight::BOLD)
                                                .child("SSH"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(accent)
                                            .child(session.profile_name().to_string()),
                                    )
                                    .when(session.is_production(), |r| {
                                        r.child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(0xffa6a6))
                                                .child(tr!("⚠ 운영", "⚠ Production")),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("adhoc-more-{cid}")))
                                            .px(px(4.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(11.))
                                            .text_color(rgb(0xaebdcc))
                                            .hover(|s| s.bg(palette.control))
                                            .child("•••")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_actions(node_key_more.clone(), cx);
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w(px(7.))
                                            .h(px(7.))
                                            .rounded(px(999.))
                                            .bg(palette.success_fg),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("adhoc-new-{cid}")))
                                            .px(px(4.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(accent)
                                            .hover(|s| s.bg(palette.control))
                                            .child(if is_pg { "+ SQL" } else { tr!("+ 콘솔", "+ Console") })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |_, _, _, cx| {
                                                    if is_pg {
                                                        cx.emit(SidebarEvent::NewPgSql {
                                                            connection_id: cid_new.clone(),
                                                        });
                                                    } else {
                                                        cx.emit(SidebarEvent::NewRedisConsole {
                                                            connection_id: cid_new.clone(),
                                                        });
                                                    }
                                                }),
                                            ),
                                    ),
                            ),
                    )
                    .when(show_actions, |hdr| {
                        let session_version = session.server_version_display();
                        hdr.child(
                            v_flex()
                                .pl(px(16.))
                                .gap(px(4.))
                                .pt(px(2.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(rgb(0x8a97a4))
                                                .child(endpoint_sub),
                                        )
                                        .child(
                                            h_flex()
                                                .gap(px(4.))
                                                .when(is_pg, |row| {
                                                    row.child(
                                                        Button::new(SharedString::from(format!(
                                                            "adhoc-ref-{cid_refresh}"
                                                        )))
                                                        .label("↻")
                                                        .xsmall()
                                                        .on_click(cx.listener(move |_, _, _, cx| {
                                                            cx.emit(SidebarEvent::RefreshSession(
                                                                cid_refresh.clone(),
                                                            ));
                                                        })),
                                                    )
                                                })
                                                .child(
                                                    Button::new(SharedString::from(format!(
                                                        "adhoc-disc-{cid_disc}"
                                                    )))
                                                    .label(tr!("연결 해제", "Disconnect"))
                                                    .xsmall()
                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                        cx.emit(SidebarEvent::DisconnectSession(
                                                            cid_disc.clone(),
                                                        ));
                                                    })),
                                                ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.control)
                                                .border_1()
                                                .border_color(palette.line)
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_muted)
                                                .flex_shrink_0()
                                                .child(tr!("버전", "Version")),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_size(px(11.))
                                                .text_color(palette.text_secondary)
                                                .child(session_version),
                                        ),
                                ),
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
                                .child(tr!("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요.", "Connection settings changed. Reconnect to use the new server.")),
                        )
                    }),
            )
            .when(!collapsed, |card| {
                card.child(
                    div()
                        .pl(px(14.))
                        .pr(px(5.))
                        .pb(px(6.))
                        .pt(px(2.))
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
                                has_more,
                                databases,
                                ..
                            } => self
                                .render_redis_tree(
                                    connection_id,
                                    info.db,
                                    info.db_size,
                                    info.db_size_known,
                                    *keys_stale,
                                    *has_more,
                                    databases,
                                    keys,
                                    query,
                                    palette,
                                    cx,
                                )
                                .into_any_element(),
                        }),
                )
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
        let accent_hex = session
            .map(ConnectSession::accent_hex)
            .unwrap_or(profile.accent_hex);
        let accent: Hsla = rgb(accent_hex).into();
        let node_key = format!("prof:{pid}");
        let collapsed = self.collapsed_nodes.contains(&node_key) && query.is_empty();
        let show_actions = self.expanded_actions.as_deref() == Some(node_key.as_str());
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
        let has_keychain = profile.profile.has_saved_password
            || profile.profile.has_saved_ssh_password
            || profile.profile.has_saved_ssh_passphrase
            || profile.profile.has_saved_client_key_password;
        let node_key_toggle = node_key.clone();
        let node_key_more = node_key.clone();

        v_flex()
            .w_full()
            .border_b_1()
            .border_color(palette.line)
            .border_l_2()
            .when(session.is_some(), |n| n.border_color(palette.line))
            .child(
                v_flex()
                    .w_full()
                    .px(px(5.))
                    .py(px(5.))
                    .gap(px(4.))
                    .border_l_2()
                    .border_color(if session.is_some() {
                        accent
                    } else {
                        Hsla::transparent_black()
                    })
                    .bg(if session.is_some() && show_actions {
                        rgb(0x202935).into()
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(|s| s.bg(palette.panel))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(5.))
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("prof-hdr-{pid}")))
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(5.))
                                    .when(session.is_some(), |row| {
                                        row.cursor_pointer().on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if this.collapsed_nodes.contains(&node_key_toggle) {
                                                    this.collapsed_nodes.remove(&node_key_toggle);
                                                } else {
                                                    this.collapsed_nodes
                                                        .insert(node_key_toggle.clone());
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .when(session.is_some(), |row| {
                                        row.child(
                                            div()
                                                .w(px(11.))
                                                .text_center()
                                                .text_size(px(10.5))
                                                .text_color(rgb(0x8f9ca9))
                                                .child(if collapsed { "▸" } else { "▾" }),
                                        )
                                    })
                                    .child(engine_icon(profile.engine(), 16.))
                                    .when(display_ssh_tunnel, |r| {
                                        r.child(
                                            div()
                                                .px(px(4.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.ssh_bg)
                                                .text_color(palette.ssh_fg)
                                                .text_size(px(9.))
                                                .font_weight(FontWeight::BOLD)
                                                .child("SSH"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if session.is_some() {
                                                accent
                                            } else {
                                                rgb(0xdce4ec).into()
                                            })
                                            .child(display_name),
                                    )
                                    .when(display_is_production, |r| {
                                        r.child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(0xffa6a6))
                                                .child(tr!("⚠ 운영", "⚠ Production")),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("prof-more-{pid}")))
                                            .px(px(4.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(11.))
                                            .text_color(rgb(0xaebdcc))
                                            .hover(|s| s.bg(palette.control))
                                            .child("•••")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_actions(node_key_more.clone(), cx);
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w(px(7.))
                                            .h(px(7.))
                                            .rounded(px(999.))
                                            .bg(if session.is_some() {
                                                palette.success_fg
                                            } else if is_connecting {
                                                palette.accent_blue
                                            } else {
                                                rgb(0x5c6875).into()
                                            }),
                                    )
                                    .child(match session {
                                        Some(sess) => {
                                            let cid_new = sess.connection_id().to_string();
                                            div()
                                                .id(SharedString::from(format!(
                                                    "quick-new-{cid_new}"
                                                )))
                                                .px(px(4.))
                                                .py(px(2.))
                                                .rounded(px(4.))
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(accent)
                                                .hover(|s| s.bg(palette.control))
                                                .child(if is_pg { "+ SQL" } else { tr!("+ 콘솔", "+ Console") })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |_, _, _, cx| {
                                                        if is_pg {
                                                            cx.emit(SidebarEvent::NewPgSql {
                                                                connection_id: cid_new.clone(),
                                                            });
                                                        } else {
                                                            cx.emit(
                                                                SidebarEvent::NewRedisConsole {
                                                                    connection_id: cid_new.clone(),
                                                                },
                                                            );
                                                        }
                                                    }),
                                                )
                                                .into_any_element()
                                        }
                                        None => div()
                                            .id(SharedString::from(format!(
                                                "conn-btn-{pid_connect}"
                                            )))
                                            .px(px(4.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .when(!is_connecting, |d| {
                                                d.cursor_pointer()
                                                    .hover(|s| s.bg(palette.control))
                                            })
                                            .when(is_connecting, |d| d.opacity(0.5))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(accent)
                                            .child(if is_connecting { tr!("연결 중…", "Connecting…") } else { tr!("연결", "Connect") })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |_, _, _, cx| {
                                                    if !is_connecting {
                                                        cx.emit(SidebarEvent::ConnectProfile(
                                                            pid_connect.clone(),
                                                        ));
                                                    }
                                                }),
                                            )
                                            .into_any_element(),
                                    }),
                            ),
                    )
                    .when(show_actions, |hdr| {
                        let pid_ref = pid.to_string();
                        let session_ref = session.map(|s| s.connection_id().to_string());
                        let session_version = session.map(ConnectSession::server_version_display);
                        hdr.child(
                            v_flex()
                                .gap(px(4.))
                                .pt(px(2.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(rgb(0x8f9ca9))
                                                .child(profile.endpoint_summary()),
                                        )
                                        .when(has_keychain, |row| {
                                            row.child(
                                                div()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(rgb(0x23203b))
                                                    .border_1()
                                                    .border_color(rgb(0x4b4280))
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xc7beff))
                                                    .child(tr!("키체인", "Keychain")),
                                            )
                                        }),
                                )
                                .when_some(session_version, |col, version| {
                                    col.child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(palette.control)
                                                    .border_1()
                                                    .border_color(palette.line)
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_muted)
                                                    .flex_shrink_0()
                                                    .child(tr!("버전", "Version")),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_secondary)
                                                    .child(version),
                                            ),
                                    )
                                })
                                .child(match session_ref {
                                    Some(cid) => {
                                        let cid_r = cid.clone();
                                        let cid_d = cid.clone();
                                        h_flex()
                                            .gap(px(4.))
                                            .when(is_pg, |r| {
                                                r.child(
                                                    Button::new(SharedString::from(format!(
                                                        "ref-btn-{cid_r}"
                                                    )))
                                                    .label(tr!("새로고침", "Refresh"))
                                                    .xsmall()
                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                        cx.emit(SidebarEvent::RefreshSession(
                                                            cid_r.clone(),
                                                        ));
                                                    })),
                                                )
                                            })
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "edit-conn-{pid_ref}"
                                                )))
                                                .label(tr!("편집", "Edit"))
                                                .xsmall()
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(SidebarEvent::EditProfile(Box::new(
                                                        profile_edit_conn.clone(),
                                                    )));
                                                })),
                                            )
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "disc-btn-{cid_d}"
                                                )))
                                                .label(tr!("연결 해제", "Disconnect"))
                                                .xsmall()
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(SidebarEvent::DisconnectSession(
                                                        cid_d.clone(),
                                                    ));
                                                })),
                                            )
                                            .into_any_element()
                                    }
                                    None => h_flex()
                                        .gap(px(4.))
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "edit-btn-{pid_ref}"
                                            )))
                                            .label(tr!("편집", "Edit"))
                                            .xsmall()
                                            .disabled(is_connecting)
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(SidebarEvent::EditProfile(Box::new(
                                                    profile_edit.clone(),
                                                )));
                                            })),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "del-btn-{pid_ref}"
                                            )))
                                            .label(tr!("삭제", "Delete"))
                                            .xsmall()
                                            .disabled(is_connecting)
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(SidebarEvent::DeleteProfile(Box::new(
                                                    profile_delete.clone(),
                                                )));
                                            })),
                                        )
                                        .into_any_element(),
                                }),
                        )
                    })
                    .when_some(profile_error, |card, err| {
                        card.child(
                            div()
                                .px_2()
                                .py_1p5()
                                .rounded(px(5.))
                                .bg(rgb(0x2b1619))
                                .border_1()
                                .border_color(rgb(0x6e2d35))
                                .text_color(rgb(0xffd5d9))
                                .text_size(px(11.))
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
                                .child(tr!("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요.", "Connection settings changed. Reconnect to use the new server.")),
                        )
                    }),
            )
            .when_some(
                if !collapsed { session } else { None },
                |card, sess| {
                    card.child(
                        div()
                            .pl(px(14.))
                            .pr(px(5.))
                            .pb(px(6.))
                            .pt(px(2.))
                            .child(match sess {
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
                                    has_more,
                                    databases,
                                    ..
                                } => self
                                    .render_redis_tree(
                                        connection_id,
                                        info.db,
                                        info.db_size,
                                        info.db_size_known,
                                        *keys_stale,
                                        *has_more,
                                        databases,
                                        keys,
                                        query,
                                        palette,
                                        cx,
                                    )
                                    .into_any_element(),
                            }),
                    )
                },
            )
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
        let conn_picker = connection_id.to_string();
        let conn_rel = connection_id.to_string();
        let is_switching = self.switching_connections.contains(connection_id);
        let picker_open = self.open_db_picker.as_deref() == Some(connection_id);

        v_flex()
            .gap(px(5.))
            .child(
                v_flex()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0x8f9ba8))
                                    .child("DB"),
                            )
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("pg-db-select-{connection_id}")))
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(25.))
                                    .px(px(7.))
                                    .items_center()
                                    .justify_between()
                                    .rounded(px(5.))
                                    .bg(palette.field)
                                    .border_1()
                                    .border_color(if picker_open {
                                        palette.accent_blue
                                    } else {
                                        palette.control_line
                                    })
                                    .when(!is_switching, |d| d.cursor_pointer())
                                    .when(is_switching, |d| d.opacity(0.55))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(rgb(0xdfe7ef))
                                            .child(if is_switching {
                                                tr_fmt!(
                                                    "{database} (전환 중…)",
                                                    "{database} (switching…)"
                                                )
                                            } else {
                                                database.to_string()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(palette.text_muted)
                                            .child("▾"),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if !is_switching {
                                                if this.open_db_picker.as_deref()
                                                    == Some(conn_picker.as_str())
                                                {
                                                    this.open_db_picker = None;
                                                } else {
                                                    this.open_db_picker = Some(conn_picker.clone());
                                                }
                                                cx.notify();
                                            }
                                        }),
                                    ),
                            ),
                    )
                    .when(picker_open && !databases.is_empty(), |wrap| {
                        wrap.child(
                            div()
                                .id(SharedString::from(format!("pg-db-menu-{connection_id}")))
                                .ml(px(22.))
                                .max_h(px(150.))
                                .overflow_y_scroll()
                                .rounded(px(5.))
                                .bg(palette.panel)
                                .border_1()
                                .border_color(palette.control_line)
                                .p(px(2.))
                                .child(v_flex().gap(px(1.)).children(databases.iter().map(|db| {
                                    let is_curr = db == database;
                                    let db_target = db.clone();
                                    let cid = conn_db.clone();
                                    div()
                                        .id(SharedString::from(format!("pg-db-{cid}-{db}")))
                                        .px(px(7.))
                                        .py(px(3.))
                                        .rounded(px(4.))
                                        .cursor_pointer()
                                        .text_size(px(12.))
                                        .bg(if is_curr {
                                            palette.selected_cell_bg
                                        } else {
                                            Hsla::transparent_black()
                                        })
                                        .text_color(if is_curr {
                                            rgb(0xffffff).into()
                                        } else {
                                            palette.text_secondary
                                        })
                                        .hover(|s| s.bg(palette.control))
                                        .child(db.clone())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.open_db_picker = None;
                                                if !is_curr && !is_switching {
                                                    cx.emit(SidebarEvent::SwitchDatabase {
                                                        connection_id: cid.clone(),
                                                        database: db_target.clone(),
                                                    });
                                                }
                                                cx.notify();
                                            }),
                                        )
                                }))),
                        )
                    }),
            )
            .child(
                h_flex().w_full().gap(px(3.)).children(
                    [
                        (
                            "all",
                            tr_fmt!("전체 ({})", "All ({})", table_count + view_count),
                        ),
                        (
                            "tables",
                            tr_fmt!("테이블 ({table_count})", "Tables ({table_count})"),
                        ),
                        (
                            "views",
                            tr_fmt!("뷰 ({view_count})", "Views ({view_count})"),
                        ),
                    ]
                    .into_iter()
                    .map(|(key, label)| {
                        let active = self.pg_kind_filter == key;
                        div()
                            .id(SharedString::from(format!("pg-kf-{connection_id}-{key}")))
                            .flex_1()
                            .py(px(4.))
                            .px(px(3.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .text_center()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .bg(if active {
                                palette.control
                            } else {
                                Hsla::transparent_black()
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
            .children(by_schema.into_iter().map(|(schema, rels)| {
                let schema_key = format!("{conn_rel}::{schema}");
                let collapsed = self.collapsed_schemas.contains(&schema_key) && query.is_empty();
                let schema_key_toggle = schema_key.clone();

                v_flex()
                    .gap(px(1.))
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("schema-hdr-{schema_key}")))
                            .px(px(4.))
                            .py(px(3.))
                            .gap(px(4.))
                            .rounded(px(4.))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0x8f9dab))
                            .hover(|s| s.bg(rgb(0x1f262f)).text_color(rgb(0xcdd8e4)))
                            .child(if collapsed { "▸" } else { "▾" })
                            .child(schema.to_uppercase())
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x72808e))
                                    .child(format!("({})", rels.len())),
                            )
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

                            h_flex()
                                .id(SharedString::from(format!("pg-rel-{target_key}")))
                                .px(px(6.))
                                .py(px(5.))
                                .gap(px(6.))
                                .rounded(px(5.))
                                .items_center()
                                .cursor_pointer()
                                .bg(if is_active {
                                    palette.selected_cell_bg
                                } else {
                                    Hsla::transparent_black()
                                })
                                .hover(|s| if is_active { s } else { s.bg(palette.control) })
                                .child(
                                    div()
                                        .min_w(px(22.))
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .text_center()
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
                                            rgb(0xffffff)
                                        } else {
                                            rgb(0xdce4ec)
                                        })
                                        .child(rel.name.clone()),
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

    #[allow(clippy::too_many_arguments)]
    fn render_redis_tree(
        &self,
        connection_id: &str,
        db_idx: i64,
        db_size: u64,
        db_size_known: bool,
        keys_stale: bool,
        has_more: bool,
        databases: &[i64],
        keys: &[crate::backend::RedisKeyEntry],
        query: &str,
        palette: DbGatePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let type_filter = self
            .redis_type_filters
            .get(connection_id)
            .copied()
            .unwrap_or("all");
        let pattern_input = self.redis_pattern_inputs.get(connection_id).cloned();
        let active_filter = if keys_stale {
            None
        } else {
            self.redis_filtered_results
                .get(connection_id)
                .filter(|state| state.db == db_idx)
        };
        let (display_keys, display_has_more, active_pattern) = match active_filter {
            Some(state) => (
                state.keys.as_slice(),
                state.has_more,
                Some(state.pattern.as_str()),
            ),
            None => (keys, has_more, None),
        };
        let filtered: Vec<_> = display_keys
            .iter()
            .filter(|k| {
                (type_filter == "all" || k.key_type.as_str() == type_filter)
                    && (query.is_empty()
                        || k.key.to_lowercase().contains(query)
                        || k.key_type.as_str().contains(query))
            })
            .collect();
        let visible_count = filtered.len();
        let conn_items = connection_id.to_string();
        let conn_db = connection_id.to_string();
        let conn_picker = connection_id.to_string();
        let conn_scan = connection_id.to_string();
        let conn_more = connection_id.to_string();
        let is_switching = self.switching_connections.contains(connection_id);
        let picker_open = self.open_db_picker.as_deref() == Some(connection_id);
        let all_dbs = normalized_redis_databases(databases, db_idx);

        v_flex()
            .gap(px(5.))
            .child(
                v_flex()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0x8f9ba8))
                                    .child("DB"),
                            )
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("rd-db-select-{connection_id}")))
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(25.))
                                    .px(px(7.))
                                    .items_center()
                                    .justify_between()
                                    .rounded(px(5.))
                                    .bg(palette.field)
                                    .border_1()
                                    .border_color(if picker_open {
                                        palette.accent_blue
                                    } else {
                                        palette.control_line
                                    })
                                    .when(!is_switching, |d| d.cursor_pointer())
                                    .when(is_switching, |d| d.opacity(0.55))
                                    .child(
                                        div().text_size(px(12.)).text_color(rgb(0xdfe7ef)).child(
                                            if is_switching {
                                                tr_fmt!(
                                                    "db{db_idx} (전환 중…)",
                                                    "db{db_idx} (switching…)"
                                                )
                                            } else {
                                                format!("db{db_idx}")
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(palette.text_muted)
                                            .child("▾"),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if !is_switching {
                                                if this.open_db_picker.as_deref()
                                                    == Some(conn_picker.as_str())
                                                {
                                                    this.open_db_picker = None;
                                                } else {
                                                    this.open_db_picker = Some(conn_picker.clone());
                                                }
                                                cx.notify();
                                            }
                                        }),
                                    ),
                            ),
                    )
                    .when(picker_open, |wrap| {
                        wrap.child(
                            div()
                                .id(SharedString::from(format!("rd-db-menu-{connection_id}")))
                                .ml(px(22.))
                                .max_h(px(150.))
                                .overflow_y_scroll()
                                .rounded(px(5.))
                                .bg(palette.panel)
                                .border_1()
                                .border_color(palette.control_line)
                                .p(px(2.))
                                .child(v_flex().gap(px(1.)).children(all_dbs.into_iter().map(
                                    |db| {
                                        let is_curr = db == db_idx;
                                        let cid = conn_db.clone();
                                        div()
                                            .id(SharedString::from(format!("rd-db-{cid}-{db}")))
                                            .px(px(7.))
                                            .py(px(3.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .bg(if is_curr {
                                                palette.selected_cell_bg
                                            } else {
                                                Hsla::transparent_black()
                                            })
                                            .text_color(if is_curr {
                                                rgb(0xffffff).into()
                                            } else {
                                                palette.text_secondary
                                            })
                                            .hover(|s| s.bg(palette.control))
                                            .child(format!("db{db}"))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.open_db_picker = None;
                                                    if !is_curr && !is_switching {
                                                        cx.emit(SidebarEvent::SwitchDatabase {
                                                            connection_id: cid.clone(),
                                                            database: db.to_string(),
                                                        });
                                                    }
                                                    cx.notify();
                                                }),
                                            )
                                    },
                                ))),
                        )
                    }),
            )
            .when_some(pattern_input, |col, pat_input| {
                let pat_for_click = pat_input.clone();
                col.child(
                    h_flex()
                        .w_full()
                        .gap(px(5.))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&pat_input).xsmall()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("rd-scan-{connection_id}")))
                                .px(px(9.))
                                .py(px(4.))
                                .rounded(px(5.))
                                .bg(palette.control)
                                .border_1()
                                .border_color(rgb(0x3d4754))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.control_hover))
                                .child(tr!("스캔", "Scan"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_, _, _, cx| {
                                        let raw = pat_for_click.read(cx).value().trim().to_string();
                                        let pattern = if raw.is_empty() { "*".into() } else { raw };
                                        cx.emit(SidebarEvent::ScanRedis {
                                            connection_id: conn_scan.clone(),
                                            pattern,
                                        });
                                    }),
                                ),
                        ),
                )
            })
            .child(
                h_flex().w_full().gap(px(2.)).children(
                    [
                        ("all", tr!("전체", "All")),
                        ("string", "STR"),
                        ("hash", "HASH"),
                        ("list", "LIST"),
                        ("set", "SET"),
                        ("zset", "ZSET"),
                    ]
                    .into_iter()
                    .map(|(tk, label)| {
                        let active = type_filter == tk;
                        let cid_t = connection_id.to_string();
                        div()
                            .id(SharedString::from(format!("rd-tf-{cid_t}-{tk}")))
                            .flex_1()
                            .py(px(3.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .text_center()
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .bg(if active {
                                palette.control
                            } else {
                                Hsla::transparent_black()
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
                                    this.redis_type_filters.insert(cid_t.clone(), tk);
                                    cx.notify();
                                }),
                            )
                    }),
                ),
            )
            .child(
                div()
                    .px(px(2.))
                    .text_size(px(11.))
                    .text_color(if keys_stale {
                        palette.prod_fg
                    } else {
                        rgb(0x8b98a6).into()
                    })
                    .child(if keys_stale {
                        format_redis_sidebar_summary(db_idx, db_size, db_size_known, keys_stale)
                    } else if let Some(pat) = active_pattern {
                        tr_fmt!(
                            "패턴 '{pat}' · {}개 중 {}개 표시",
                            "Pattern '{pat}' · {} scanned · {} shown",
                            display_keys.len(),
                            visible_count
                        )
                    } else {
                        tr_fmt!(
                            "스캔된 {}개 중 {}개 표시",
                            "Scanned {} · showing {}",
                            display_keys.len(),
                            visible_count
                        )
                    }),
            )
            .children(filtered.into_iter().map(|entry| {
                let (fg, bg) = palette.redis_type_colors(entry.key_type.as_str());
                let key_name = entry.key.clone();
                let cid = conn_items.clone();
                let target_key = format!("redis:{cid}:{key_name}");
                let is_active = self.active_target.as_deref() == Some(&target_key);

                h_flex()
                    .id(SharedString::from(format!("sb-redis-key-{target_key}")))
                    .px(px(6.))
                    .py(px(5.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .items_center()
                    .cursor_pointer()
                    .bg(if is_active {
                        palette.selected_cell_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(|s| if is_active { s } else { s.bg(palette.control) })
                    .child(
                        div()
                            .min_w(px(32.))
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(bg)
                            .text_color(fg)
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
                            .text_size(px(12.5))
                            .text_color(if is_active {
                                rgb(0xffffff)
                            } else {
                                rgb(0xdce4ec)
                            })
                            .child(entry.key.clone()),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .text_color(rgb(0x8b98a6))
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
            .when(display_has_more && !keys_stale, |col| {
                col.child(
                    div()
                        .id(SharedString::from(format!("rd-load-more-{connection_id}")))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(5.))
                        .bg(palette.control)
                        .border_1()
                        .border_color(palette.control_line)
                        .text_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary)
                        .when(!is_switching, |d| {
                            d.cursor_pointer().hover(|s| s.bg(palette.control_hover))
                        })
                        .when(is_switching, |d| d.opacity(0.55))
                        .child(tr!("더 불러오기", "Load more"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, _, cx| {
                                if !is_switching {
                                    cx.emit(SidebarEvent::LoadMoreRedisKeys {
                                        connection_id: conn_more.clone(),
                                    });
                                }
                            }),
                        ),
                )
            })
    }
}

impl Render for ConnectionSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let redis_cids: Vec<String> = self
            .sessions
            .iter()
            .filter_map(|s| match s {
                ConnectSession::Redis { connection_id, .. } => Some(connection_id.clone()),
                _ => None,
            })
            .collect();
        for cid in redis_cids {
            self.ensure_redis_pattern_input(&cid, window, cx);
        }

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
        let header_count = if !self.sessions.is_empty() {
            self.sessions.len()
        } else {
            self.profiles.len()
        };

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .border_r_1()
            .border_color(palette.line)
            .child(
                h_flex()
                    .h(px(33.))
                    .pl(px(12.))
                    .pr(px(10.))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(rgb(0x272d35))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_muted)
                                    .child(tr!("데이터베이스 탐색기", "Database explorer")),
                            )
                            .child(
                                div()
                                    .px(px(7.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(rgb(0x232b34))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xb7c4d1))
                                    .child(header_count.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .id("sb-new-folder")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(rgb(0x212832))
                            .border_1()
                            .border_color(rgb(0x35414f))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xc8d7e6))
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.control_hover))
                            .child(tr!("+ 폴더", "+ Folder"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.creating_folder = !this.creating_folder;
                                    if this.creating_folder {
                                        this.new_folder_input.update(cx, |i, cx| {
                                            i.set_value("", window, cx);
                                            i.focus(window, cx);
                                        });
                                    }
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .when(self.creating_folder, |sb| {
                sb.child(
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap(px(5.))
                        .bg(rgb(0x181e26))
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
                                .label(tr!("추가", "Add"))
                                .xsmall()
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_new_folder(window, cx);
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(9.))
                    .pt(px(6.))
                    .pb(px(3.))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search_input)
                                .w_full()
                                .small()
                                .cleanable(true),
                        ),
                    ),
            )
            .child(
                div()
                    .id("sidebar-tree-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(5.))
                    .pt(px(3.))
                    .pb(px(12.))
                    .child(
                        v_flex()
                            .gap(px(4.))
                            .when(
                                self.profiles.is_empty()
                                    && self.folders.is_empty()
                                    && extra_sessions.is_empty(),
                                |tree| {
                                    tree.child(
                                        v_flex()
                                            .mx_1()
                                            .my_3()
                                            .p_4()
                                            .gap_2()
                                            .items_center()
                                            .rounded(px(10.))
                                            .bg(rgb(0x1a1f26))
                                            .border_1()
                                            .border_color(rgb(0x343d48))
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xe4ebf2))
                                                    .child(tr!("연결된 DB가 없습니다", "No connected databases")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(0x99a6b3))
                                                    .text_center()
                                                    .child(tr!("PostgreSQL 또는 Redis에 연결하면 여러 DB를 한 화면의 트리에서 동시에 탐색할 수 있습니다.", "Connect to PostgreSQL or Redis to explore databases together.")),
                                            )
                                            .child(
                                                Button::new("sb-empty-new-conn")
                                                    .label(tr!("+ 새 연결", "+ New connection"))
                                                    .small()
                                                    .primary()
                                                    .w_full()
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
                                let count_label = if connected_count > 0 {
                                    format!("{connected_count}/{}", folder_profiles.len())
                                } else {
                                    folder_profiles.len().to_string()
                                };
                                let fid_toggle = fid.clone();
                                let fid_delete = fid.clone();

                                v_flex()
                                    .w_full()
                                    .rounded(px(3.))
                                    .overflow_hidden()
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!("folder-hdr-{fid}")))
                                            .px(px(7.))
                                            .py(px(6.))
                                            .justify_between()
                                            .items_center()
                                            .gap_1()
                                            .bg(rgb(0x1d242e))
                                            .when(!collapsed, |row| {
                                                row.border_b_1().border_color(rgb(0x29323e))
                                            })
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
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap(px(5.))
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(rgb(0x8f9ca9))
                                                            .child(if collapsed {
                                                                "▸"
                                                            } else {
                                                                "▾"
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(px(12.))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(rgb(0xe7eef6))
                                                            .child(folder.name.clone()),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .child(
                                                        div()
                                                            .px(px(6.))
                                                            .rounded(px(999.))
                                                            .bg(rgb(0x26313e))
                                                            .text_size(px(10.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(0xb4c4d4))
                                                            .child(count_label),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "folder-del-{fid}"
                                                            )))
                                                            .px(px(5.))
                                                            .py(px(1.))
                                                            .rounded(px(4.))
                                                            .bg(palette.control)
                                                            .border_1()
                                                            .border_color(palette.control_line)
                                                            .text_size(px(11.))
                                                            .text_color(palette.text)
                                                            .hover(|s| {
                                                                s.bg(rgb(0x4d2228))
                                                                    .border_color(rgb(0x843b45))
                                                                    .text_color(rgb(0xffd7dc))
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
                                        card.child(
                                            v_flex()
                                                .pl(px(6.))
                                                .pr(px(2.))
                                                .py(px(2.))
                                                .gap(px(1.))
                                                .children(folder_profiles.into_iter().map(
                                                    |profile| {
                                                        self.render_profile_card(
                                                            profile, &query, palette, cx,
                                                        )
                                                    },
                                                )),
                                        )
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
        tr_fmt!(
            "db{db_idx} · 조회 실패 (재시도)",
            "db{db_idx} · Load failed (retry)"
        )
    } else if db_size_known {
        format!("db{db_idx} · {db_size} keys")
    } else {
        format!("db{db_idx} · ? keys")
    }
}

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
