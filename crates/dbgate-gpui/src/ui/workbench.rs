use crate::backend::{ConnectSession, DbGateBackend, EngineKind};
use crate::theme::{DbGatePalette, apply_dbgate_theme};
use crate::tokio_bridge::TokioBridge;
use crate::ui::pg_data_grid::PgDataGridView;
use crate::ui::pg_sql_editor::PgSqlEditorView;
use crate::ui::redis_browser::{RedisBrowserView, RedisViewMode};
use crate::ui::sidebar::{ConnectionSidebar, SidebarEvent};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::{ActiveTheme, Disableable, IconName, Sizable, ThemeMode, TitleBar, h_flex, v_flex};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DemoScene {
    DefaultData,
    DataInlineEdit,
    SqlEditor,
    RedisBrowser,
    LightData,
}

impl DemoScene {
    pub fn from_args() -> Self {
        for arg in std::env::args().skip(1) {
            if let Some(val) = arg.strip_prefix("--demo-scene=") {
                return match val {
                    "data-edit" => Self::DataInlineEdit,
                    "sql" => Self::SqlEditor,
                    "redis" => Self::RedisBrowser,
                    "light" => Self::LightData,
                    _ => Self::DefaultData,
                };
            }
        }
        Self::DefaultData
    }
}

enum WorkTabContent {
    PgData(Entity<PgDataGridView>),
    PgSql(Entity<PgSqlEditorView>),
    Redis(Entity<RedisBrowserView>),
}

struct WorkTab {
    id: String,
    connection_id: String,
    engine: EngineKind,
    badge: &'static str,
    title: String,
    sidebar_target: Option<String>,
    content: WorkTabContent,
}

struct FinderItem {
    connection_id: String,
    engine: EngineKind,
    badge: &'static str,
    label: String,
    subtitle: String,
    schema: Option<String>,
    name: String,
    kind: String,
}

pub struct WorkbenchApp {
    backend: Arc<dyn DbGateBackend>,
    sidebar: Entity<ConnectionSidebar>,
    sidebar_open: bool,
    sessions: Vec<ConnectSession>,
    tabs: Vec<WorkTab>,
    active_tab_id: Option<String>,
    next_tab_seq: usize,
    finder_open: bool,
    finder_input: Entity<InputState>,
    demo_scene: DemoScene,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn pick_connection_for_engine(
    sessions: &[ConnectSession],
    active_connection_id: Option<&str>,
    engine: EngineKind,
) -> Option<String> {
    if let Some(active_id) = active_connection_id
        && sessions
            .iter()
            .any(|s| s.connection_id() == active_id && s.engine() == engine)
    {
        return Some(active_id.to_string());
    }
    sessions
        .iter()
        .find(|s| s.engine() == engine)
        .map(|s| s.connection_id().to_string())
}

impl WorkbenchApp {
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        demo_scene: DemoScene,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if demo_scene == DemoScene::LightData {
            apply_dbgate_theme(ThemeMode::Light, Some(window), cx);
        } else {
            apply_dbgate_theme(ThemeMode::Dark, Some(window), cx);
        }

        let sidebar = cx.new(|cx| ConnectionSidebar::new(window, cx));
        let finder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("테이블, 뷰, Redis 키 이름으로 빠르게 이동...")
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &sidebar,
            window,
            |this, _, event: &SidebarEvent, window, cx| {
                this.handle_sidebar_event(event.clone(), window, cx);
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &finder_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.open_first_finder_match(window, cx);
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        ));

        let mut app = Self {
            backend,
            sidebar,
            sidebar_open: true,
            sessions: Vec::new(),
            tabs: Vec::new(),
            active_tab_id: None,
            next_tab_seq: 1,
            finder_open: false,
            finder_input,
            demo_scene,
            _subscriptions: subscriptions,
        };
        app.bootstrap_workspace(window, cx);
        app
    }

    fn bootstrap_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let task = TokioBridge::spawn(cx, async move {
            let layout = backend.list_workspace_layout().await?;
            let pg_session = backend.connect_profile("prof-shop-pg").await?;
            let redis_session = backend.connect_profile("prof-cache-redis").await?;
            Ok((layout, vec![pg_session, redis_session]))
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok((layout, sessions)) = task.await {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.sessions = sessions.clone();
                    app.sidebar.update(cx, |sb, cx| {
                        sb.set_layout(layout.folders, layout.profiles, cx);
                        sb.set_sessions(sessions, cx);
                    });

                    // Open initial tabs matching DbGate.rs workflow: SQL 1 + orders (50k) + Redis Key Browser
                    let sql_tab_id = app.open_pg_sql_tab("conn-prof-shop-pg", window, cx);
                    let demo_dirty = app.demo_scene == DemoScene::DataInlineEdit;
                    let orders_tab_id = app.open_pg_table_tab_with_demo(
                        "conn-prof-shop-pg",
                        "public",
                        "orders",
                        "table",
                        demo_dirty,
                        window,
                        cx,
                    );
                    let redis_tab_id = app.open_redis_browser_tab(
                        "conn-prof-cache-redis",
                        Some("session:user:1042".into()),
                        RedisViewMode::KeyBrowser,
                        window,
                        cx,
                    );

                    match app.demo_scene {
                        DemoScene::SqlEditor => {
                            app.select_tab(&sql_tab_id, cx);
                            if let Some(tab) = app.tabs.iter().find(|t| t.id == sql_tab_id)
                                && let WorkTabContent::PgSql(ref editor) = tab.content {
                                    editor.update(cx, |ed, cx| {
                                        ed.focus_editor(window, cx);
                                        ed.run_korean_ime_probe(window, cx);
                                    });
                                }
                        }
                        DemoScene::RedisBrowser => app.select_tab(&redis_tab_id, cx),
                        DemoScene::DataInlineEdit
                        | DemoScene::DefaultData
                        | DemoScene::LightData => {
                            app.select_tab(&orders_tab_id, cx);
                        }
                    }

                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn handle_sidebar_event(
        &mut self,
        event: SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::ConnectProfile(profile_id) => {
                let backend = self.backend.clone();
                let task = TokioBridge::spawn(cx, async move {
                    backend.connect_profile(&profile_id).await
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(session) = task.await {
                        let _ = this.update_in(cx, |app, _, cx| {
                            app.upsert_session(session, cx);
                        });
                    }
                })
                .detach();
            }
            SidebarEvent::DisconnectSession(connection_id) => {
                let backend = self.backend.clone();
                let cid_bg = connection_id.clone();
                TokioBridge::spawn(cx, async move { backend.disconnect(&cid_bg).await }).detach();
                self.sessions.retain(|s| s.connection_id() != connection_id);
                self.tabs.retain(|t| t.connection_id != connection_id);
                if self
                    .active_tab_id
                    .as_deref()
                    .is_some_and(|id| !self.tabs.iter().any(|t| t.id == id))
                {
                    self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
                }
                self.sync_sidebar_sessions(cx);
                cx.notify();
            }
            SidebarEvent::SwitchDatabase {
                connection_id,
                database,
            } => {
                let backend = self.backend.clone();
                let task = TokioBridge::spawn(cx, async move {
                    backend.switch_database(&connection_id, &database).await
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(session) = task.await {
                        let _ = this.update_in(cx, |app, _, cx| {
                            app.upsert_session(session, cx);
                        });
                    }
                })
                .detach();
            }
            SidebarEvent::OpenPgTable {
                connection_id,
                schema,
                table,
                kind,
            } => {
                let id = self.open_pg_table_tab(&connection_id, &schema, &table, &kind, window, cx);
                self.select_tab(&id, cx);
            }
            SidebarEvent::NewPgSql { connection_id } => {
                let id = self.open_pg_sql_tab(&connection_id, window, cx);
                self.select_tab(&id, cx);
            }
            SidebarEvent::OpenRedisBrowser { connection_id, key } => {
                let id = self.open_redis_browser_tab(
                    &connection_id,
                    key,
                    RedisViewMode::KeyBrowser,
                    window,
                    cx,
                );
                self.select_tab(&id, cx);
            }
            SidebarEvent::NewRedisConsole { connection_id } => {
                let id = self.open_redis_browser_tab(
                    &connection_id,
                    None,
                    RedisViewMode::Console,
                    window,
                    cx,
                );
                self.select_tab(&id, cx);
            }
        }
    }

    fn upsert_session(&mut self, session: ConnectSession, cx: &mut Context<Self>) {
        if let Some(slot) = self
            .sessions
            .iter_mut()
            .find(|s| s.connection_id() == session.connection_id())
        {
            *slot = session;
        } else {
            self.sessions.push(session);
        }
        self.sync_sidebar_sessions(cx);
        cx.notify();
    }

    fn sync_sidebar_sessions(&mut self, cx: &mut Context<Self>) {
        let sessions = self.sessions.clone();
        self.sidebar.update(cx, |sb, cx| {
            sb.set_sessions(sessions, cx);
        });
    }

    fn next_id(&mut self, prefix: &str) -> String {
        let seq = self.next_tab_seq;
        self.next_tab_seq += 1;
        format!("{prefix}-{seq}")
    }

    fn open_pg_table_tab(
        &mut self,
        connection_id: &str,
        schema: &str,
        table: &str,
        kind: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        self.open_pg_table_tab_with_demo(connection_id, schema, table, kind, false, window, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn open_pg_table_tab_with_demo(
        &mut self,
        connection_id: &str,
        schema: &str,
        table: &str,
        kind: &str,
        demo_dirty_on_load: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let target = format!("pg:{connection_id}:{schema}.{table}");
        if let Some(existing) = self
            .tabs
            .iter()
            .find(|t| t.sidebar_target.as_deref() == Some(&target))
        {
            return existing.id.clone();
        }
        let id = self.next_id("pg-data");
        let backend = self.backend.clone();
        let view = cx.new(|cx| {
            PgDataGridView::new(
                backend,
                connection_id.to_string(),
                schema.to_string(),
                table.to_string(),
                kind.to_string(),
                demo_dirty_on_load,
                window,
                cx,
            )
        });
        let badge = if kind == "view" { "V" } else { "T" };
        self.tabs.push(WorkTab {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            engine: EngineKind::Postgres,
            badge,
            title: table.to_string(),
            sidebar_target: Some(target),
            content: WorkTabContent::PgData(view),
        });
        id
    }

    fn open_pg_sql_tab(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let sql_num = self
            .tabs
            .iter()
            .filter(|t| matches!(t.content, WorkTabContent::PgSql(_)))
            .count()
            + 1;
        let id = self.next_id("pg-sql");
        let (target_label, is_prod) = self
            .sessions
            .iter()
            .find(|s| s.connection_id() == connection_id)
            .map(|s| {
                (
                    format!("{} / {}", s.profile_name(), s.db_label()),
                    s.is_production(),
                )
            })
            .unwrap_or_else(|| ("Postgres".into(), false));

        let backend = self.backend.clone();
        let view = cx.new(|cx| {
            PgSqlEditorView::new(
                backend,
                connection_id.to_string(),
                target_label,
                is_prod,
                window,
                cx,
            )
        });
        self.tabs.push(WorkTab {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            engine: EngineKind::Postgres,
            badge: "SQL",
            title: format!("SQL {sql_num}"),
            sidebar_target: None,
            content: WorkTabContent::PgSql(view),
        });
        id
    }

    fn open_redis_browser_tab(
        &mut self,
        connection_id: &str,
        key: Option<String>,
        mode: RedisViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        if mode == RedisViewMode::KeyBrowser
            && let Some(existing) = self.tabs.iter_mut().find(|t| {
                t.connection_id == connection_id && matches!(t.content, WorkTabContent::Redis(_))
            }) {
                if let Some(k) = key.clone() {
                    if let WorkTabContent::Redis(ref view) = existing.content {
                        view.update(cx, |v, cx| v.select_key(k.clone(), window, cx));
                    }
                    existing.title = format!("키 {k}");
                    existing.sidebar_target = Some(format!("redis:{connection_id}:{k}"));
                }
                return existing.id.clone();
            }

        let console_num = self
            .tabs
            .iter()
            .filter(|t| t.badge == "CLI")
            .count()
            + 1;
        let id = self.next_id("redis");
        let backend = self.backend.clone();
        let title = match (&mode, &key) {
            (RedisViewMode::Console, _) => format!("콘솔 {console_num}"),
            (RedisViewMode::KeyBrowser, Some(k)) => format!("키 {k}"),
            (RedisViewMode::KeyBrowser, None) => "Redis 키 브라우저".to_string(),
        };
        let sidebar_target = key
            .as_ref()
            .map(|k| format!("redis:{connection_id}:{k}"));
        let view = cx.new(|cx| {
            RedisBrowserView::new(
                backend,
                connection_id.to_string(),
                mode,
                key,
                window,
                cx,
            )
        });
        self.tabs.push(WorkTab {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            engine: EngineKind::Redis,
            badge: if mode == RedisViewMode::Console {
                "CLI"
            } else {
                "KEY"
            },
            title,
            sidebar_target,
            content: WorkTabContent::Redis(view),
        });
        id
    }

    fn select_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.active_tab_id = Some(tab_id.to_string());
        let target = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.sidebar_target.clone());
        self.sidebar.update(cx, |sb, cx| {
            sb.set_active_target(target, cx);
        });
        cx.notify();
    }

    fn close_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        self.tabs.remove(pos);
        if self.active_tab_id.as_deref() == Some(tab_id) {
            let next_id = self
                .tabs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|i| self.tabs.get(i)))
                .map(|t| t.id.clone());
            self.active_tab_id = next_id;
        }
        cx.notify();
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_mode = if cx.theme().is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        apply_dbgate_theme(next_mode, Some(window), cx);
        cx.notify();
    }

    fn toggle_finder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finder_open = !self.finder_open;
        if self.finder_open {
            self.finder_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn collect_finder_items(&self, query: &str) -> Vec<FinderItem> {
        let needle = query.trim().to_lowercase();
        let mut items = Vec::new();
        for session in &self.sessions {
            match session {
                ConnectSession::Postgres {
                    connection_id,
                    profile_name,
                    info,
                    relations,
                    ..
                } => {
                    for rel in relations {
                        let label = format!("{}.{}", rel.schema, rel.name);
                        if !needle.is_empty() && !label.to_lowercase().contains(&needle) {
                            continue;
                        }
                        items.push(FinderItem {
                            connection_id: connection_id.clone(),
                            engine: EngineKind::Postgres,
                            badge: if rel.kind == "view" { "V" } else { "T" },
                            label,
                            subtitle: format!("{profile_name} / {}", info.database),
                            schema: Some(rel.schema.clone()),
                            name: rel.name.clone(),
                            kind: rel.kind.clone(),
                        });
                    }
                }
                ConnectSession::Redis {
                    connection_id,
                    profile_name,
                    info,
                    keys,
                    ..
                } => {
                    for key in keys.iter().take(200) {
                        if !needle.is_empty() && !key.key.to_lowercase().contains(&needle) {
                            continue;
                        }
                        items.push(FinderItem {
                            connection_id: connection_id.clone(),
                            engine: EngineKind::Redis,
                            badge: key.key_type.badge(),
                            label: key.key.clone(),
                            subtitle: format!("{profile_name} / db{}", info.db),
                            schema: None,
                            name: key.key.clone(),
                            kind: "key".into(),
                        });
                    }
                }
            }
        }
        items.truncate(24);
        items
    }

    fn open_finder_item(&mut self, item: FinderItem, window: &mut Window, cx: &mut Context<Self>) {
        self.finder_open = false;
        let id = match item.engine {
            EngineKind::Postgres => self.open_pg_table_tab(
                &item.connection_id,
                item.schema.as_deref().unwrap_or("public"),
                &item.name,
                &item.kind,
                window,
                cx,
            ),
            EngineKind::Redis => self.open_redis_browser_tab(
                &item.connection_id,
                Some(item.name),
                RedisViewMode::KeyBrowser,
                window,
                cx,
            ),
        };
        self.select_tab(&id, cx);
    }

    fn open_first_finder_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.finder_input.read(cx).value().to_string();
        let items = self.collect_finder_items(&query);
        if let Some(first) = items.into_iter().next() {
            self.open_finder_item(first, window, cx);
        }
    }

    fn render_title_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let is_dark = cx.theme().is_dark();

        TitleBar::new().child(
            h_flex()
                .w_full()
                .pr_3()
                .items_center()
                .justify_between()
                .gap_3()
                // Left: sidebar toggle + DbGate.rs brand
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("toggle-sidebar")
                                .icon(if self.sidebar_open {
                                    IconName::PanelLeftClose
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar_open = !this.sidebar_open;
                                    cx.notify();
                                })),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(px(18.))
                                        .h(px(18.))
                                        .rounded(px(5.))
                                        .bg(rgb(0xe87b35))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0x13171d))
                                        .child("DG"),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text)
                                        .child("DbGate.rs"),
                                )
                                .child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(99.))
                                        .bg(palette.control)
                                        .border_1()
                                        .border_color(palette.line)
                                        .text_size(px(10.))
                                        .text_color(palette.text_secondary)
                                        .child("GPUI Native PoC"),
                                ),
                        ),
                )
                // Center: Quick object finder bar (Cmd+P)
                .child(
                    h_flex()
                        .id("quick-finder-trigger")
                        .w(px(340.))
                        .h(px(24.))
                        .px_2p5()
                        .items_center()
                        .justify_between()
                        .rounded(px(6.))
                        .bg(palette.canvas)
                        .border_1()
                        .border_color(palette.line)
                        .cursor_pointer()
                        .hover(|s| s.border_color(palette.accent_blue))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.toggle_finder(window, cx);
                            }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("테이블 · 뷰 · Redis 키 찾기..."),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child("⌘ P"),
                        ),
                )
                // Right: theme switch + runtime badge
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(palette.success_bg)
                                .text_color(palette.success_fg)
                                .text_size(px(10.))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Metal GPU · Zero WebView"),
                        )
                        .child(
                            Button::new("theme-toggle")
                                .icon(if is_dark { IconName::Sun } else { IconName::Moon })
                                .label(if is_dark { "Light" } else { "Dark" })
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_theme(window, cx);
                                })),
                        ),
                ),
        )
    }

    fn render_connection_group_and_tabs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let active_conn_id = self
            .active_tab_id
            .as_deref()
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
            .map(|t| t.connection_id.clone());

        v_flex()
            .w_full()
            .bg(palette.canvas)
            .border_b_1()
            .border_color(palette.line)
            // Connection group strip matching screenshot-postgres-data.png
            .child(
                h_flex()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.line_subtle)
                    .children(self.sessions.iter().map(|sess| {
                        let cid = sess.connection_id().to_string();
                        let is_active = active_conn_id.as_deref() == Some(&cid);
                        let is_pg = sess.engine() == EngineKind::Postgres;
                        let accent: Hsla = rgb(sess.accent_hex()).into();
                        let tab_count = self.tabs.iter().filter(|t| t.connection_id == cid).count();
                        let cid_click = cid.clone();
                        let engine = sess.engine();

                        h_flex()
                            .id(SharedString::from(format!("conn-grp-{cid}")))
                            .px_2p5()
                            .py_1p5()
                            .gap_1p5()
                            .items_center()
                            .cursor_pointer()
                            .bg(if is_active {
                                palette.panel
                            } else {
                                palette.canvas
                            })
                            .when(is_active, |row| row.border_t_2().border_color(accent))
                            .hover(|s| s.bg(palette.panel))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    if let Some(tab) =
                                        this.tabs.iter().find(|t| t.connection_id == cid_click)
                                    {
                                        let tid = tab.id.clone();
                                        this.select_tab(&tid, cx);
                                    } else if engine == EngineKind::Postgres {
                                        let tid = this.open_pg_sql_tab(&cid_click, window, cx);
                                        this.select_tab(&tid, cx);
                                    } else {
                                        let tid = this.open_redis_browser_tab(
                                            &cid_click,
                                            None,
                                            RedisViewMode::KeyBrowser,
                                            window,
                                            cx,
                                        );
                                        this.select_tab(&tid, cx);
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if is_pg {
                                        palette.pg_color
                                    } else {
                                        palette.redis_color
                                    })
                                    .child(if is_pg { "PG" } else { "RD" }),
                            )
                            .when(sess.is_production(), |row| {
                                row.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(palette.prod_fg)
                                        .child("▲ 운영"),
                                )
                            })
                            .when(sess.ssh_tunnel(), |row| {
                                row.child(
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
                                    .text_color(accent)
                                    .child(sess.profile_name().to_string()),
                            )
                            .child(div().text_xs().text_color(palette.text_muted).child("/"))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child(sess.db_label()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child(tab_count.to_string()),
                            )
                    })),
            )
            // Workbench tabs strip
            .child(
                h_flex()
                    .px_2()
                    .h(px(34.))
                    .gap(px(2.))
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(2.))
                            .children(self.tabs.iter().map(|tab| {
                                let is_active =
                                    self.active_tab_id.as_deref() == Some(tab.id.as_str());
                                let dirty_count = match &tab.content {
                                    WorkTabContent::PgData(grid) => grid.read(cx).dirty_count(cx),
                                    _ => 0,
                                };
                                let accent = match tab.engine {
                                    EngineKind::Postgres => palette.pg_color,
                                    EngineKind::Redis => palette.redis_color,
                                };
                                let badge_bg = match tab.badge {
                                    "V" => palette.pg_view_bg,
                                    "KEY" | "CLI" => palette.redis_badge_bg,
                                    _ => palette.pg_badge_bg,
                                };
                                let badge_fg = match tab.badge {
                                    "V" => palette.pg_view_color,
                                    "KEY" | "CLI" => palette.redis_color,
                                    _ => palette.pg_color,
                                };
                                let tid_sel = tab.id.clone();
                                let tid_close = tab.id.clone();

                                h_flex()
                                    .id(SharedString::from(format!("work-tab-{}", tab.id)))
                                    .h(px(32.))
                                    .px_2p5()
                                    .gap_1p5()
                                    .items_center()
                                    .cursor_pointer()
                                    .bg(if is_active {
                                        palette.control
                                    } else {
                                        Hsla::transparent_black()
                                    })
                                    .when(is_active, |row| row.border_b_2().border_color(accent))
                                    .hover(|s| {
                                        if is_active {
                                            s
                                        } else {
                                            s.bg(palette.panel)
                                        }
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.select_tab(&tid_sel, cx);
                                        }),
                                    )
                                    .child(
                                        div()
                                            .px(px(4.))
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(badge_bg)
                                            .text_color(badge_fg)
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::BOLD)
                                            .child(tab.badge),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(if is_active {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_active {
                                                palette.text
                                            } else {
                                                palette.text_secondary
                                            })
                                            .child(tab.title.clone()),
                                    )
                                    .when(dirty_count > 0, |row| {
                                        row.child(
                                            div()
                                                .w(px(6.))
                                                .h(px(6.))
                                                .rounded(px(99.))
                                                .bg(palette.dirty_border),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("close-tab-{}", tab.id)))
                                            .px(px(3.))
                                            .rounded(px(3.))
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .hover(|s| {
                                                s.bg(palette.control_hover)
                                                    .text_color(palette.text)
                                            })
                                            .child("×")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.close_tab(&tid_close, cx);
                                                }),
                                            ),
                                    )
                            })),
                    )
                    .child({
                        let target_pg = pick_connection_for_engine(
                            &self.sessions,
                            active_conn_id.as_deref(),
                            EngineKind::Postgres,
                        );
                        let target_redis = pick_connection_for_engine(
                            &self.sessions,
                            active_conn_id.as_deref(),
                            EngineKind::Redis,
                        );
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("new-sql-tab-top")
                                    .label("+ SQL")
                                    .xsmall()
                                    .ghost()
                                    .disabled(target_pg.is_none())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(cid) = target_pg.clone() {
                                            let id = this.open_pg_sql_tab(&cid, window, cx);
                                            this.select_tab(&id, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("new-redis-tab-top")
                                    .label("+ Redis")
                                    .xsmall()
                                    .ghost()
                                    .disabled(target_redis.is_none())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(cid) = target_redis.clone() {
                                            let id = this.open_redis_browser_tab(
                                                &cid,
                                                None,
                                                RedisViewMode::KeyBrowser,
                                                window,
                                                cx,
                                            );
                                            this.select_tab(&id, cx);
                                        }
                                    })),
                            )
                    }),
            )
    }

    fn render_finder_overlay(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let query = self.finder_input.read(cx).value().to_string();
        let items = self.collect_finder_items(&query);

        div()
            .id("finder-backdrop")
            .absolute()
            .inset_0()
            .bg(Hsla::black().opacity(0.55))
            .flex()
            .justify_center()
            .pt(px(72.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finder_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .w(px(560.))
                    .max_h(px(420.))
                    .rounded(px(10.))
                    .bg(palette.panel)
                    .border_1()
                    .border_color(palette.accent_blue.opacity(0.6))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .p_2()
                            .border_b_1()
                            .border_color(palette.line)
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.finder_input)
                                        .w_full()
                                        .small()
                                        .cleanable(true),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .id("finder-results")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_1p5()
                            .children(items.into_iter().enumerate().map(|(ix, item)| {
                                let is_pg = item.engine == EngineKind::Postgres;
                                let label = item.label.clone();
                                let subtitle = item.subtitle.clone();
                                let badge = item.badge;
                                h_flex()
                                    .id(("finder-item", ix))
                                    .px_2p5()
                                    .py_1p5()
                                    .gap_2()
                                    .rounded(px(6.))
                                    .items_center()
                                    .justify_between()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.control))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            this.open_finder_item(
                                                FinderItem {
                                                    connection_id: item.connection_id.clone(),
                                                    engine: item.engine,
                                                    badge: item.badge,
                                                    label: item.label.clone(),
                                                    subtitle: item.subtitle.clone(),
                                                    schema: item.schema.clone(),
                                                    name: item.name.clone(),
                                                    kind: item.kind.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(3.))
                                                    .bg(if is_pg {
                                                        palette.pg_badge_bg
                                                    } else {
                                                        palette.redis_badge_bg
                                                    })
                                                    .text_color(if is_pg {
                                                        palette.pg_color
                                                    } else {
                                                        palette.redis_color
                                                    })
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .child(badge),
                                            )
                                            .child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .text_color(palette.text)
                                                    .child(label),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(palette.text_muted)
                                            .child(subtitle),
                                    )
                            })),
                    ),
            )
    }
}

impl Render for WorkbenchApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);

        let active_body: AnyElement = self
            .active_tab_id
            .as_deref()
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
            .map(|tab| match &tab.content {
                WorkTabContent::PgData(v) => v.clone().into_any_element(),
                WorkTabContent::PgSql(v) => v.clone().into_any_element(),
                WorkTabContent::Redis(v) => v.clone().into_any_element(),
            })
            .unwrap_or_else(|| {
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(palette.text_muted)
                    .child("좌측 탐색기에서 테이블, SQL 편집기, 또는 Redis 키를 열어주세요.")
                    .into_any_element()
            });

        v_flex()
            .size_full()
            .relative()
            .bg(palette.canvas)
            .text_color(palette.text)
            // Global workbench shortcuts: Cmd+P finder, Cmd+B sidebar, Cmd+W close tab, Escape dismiss finder
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let cmd = event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt;
                if event.keystroke.key == "escape" && this.finder_open {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.finder_open = false;
                    cx.notify();
                } else if cmd && event.keystroke.key == "p" {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.toggle_finder(window, cx);
                } else if cmd && event.keystroke.key == "b" {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.sidebar_open = !this.sidebar_open;
                    cx.notify();
                } else if cmd && event.keystroke.key == "q" {
                    cx.stop_propagation();
                    window.prevent_default();
                    cx.quit();
                } else if cmd && event.keystroke.key == "w"
                    && let Some(id) = this.active_tab_id.clone() {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.close_tab(&id, cx);
                    }
            }))
            .child(self.render_title_bar(cx))
            .child(
                div().flex_1().min_h_0().w_full().child(
                    h_resizable("dbgate-main-shell")
                        .child(
                            resizable_panel()
                                .size(px(278.))
                                .size_range(px(210.)..px(480.))
                                .visible(self.sidebar_open)
                                .child(self.sidebar.clone()),
                        )
                        .child(
                            resizable_panel().child(
                                v_flex()
                                    .size_full()
                                    .bg(palette.canvas)
                                    .child(self.render_connection_group_and_tabs(cx))
                                    .child(div().flex_1().min_h_0().w_full().child(active_body)),
                            ),
                        ),
                ),
            )
            // Bottom shortcut / status bar
            .child(
                h_flex()
                    .w_full()
                    .h(px(24.))
                    .px_3()
                    .items_center()
                    .justify_between()
                    .bg(palette.panel)
                    .border_t_1()
                    .border_color(palette.line)
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child("더블클릭/Enter 셀 편집 · ⌘Enter SQL 실행 · ⌘P 빠른 찾기 · ⌘B 사이드바 · ⌘W 탭 닫기")
                    .child("GPUI 0.2.2 + gpui-component 0.5.1 · Tokio Async Bridge"),
            )
            .when(self.finder_open, |root| {
                root.child(self.render_finder_overlay(cx))
            })
    }
}
