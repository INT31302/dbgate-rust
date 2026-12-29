mod workspace;
use crate::assets::{brand_logo, engine_icon};
use crate::backend::{
    CommandError, ConnectSession, ConnectionEndpoint, DbGateBackend, EngineKind, PgRelation,
    RedisKeyEntry, SaveFolderInput, SavedFolder, SavedProfile, default_accent_for_engine,
    detect_redis_db_change_in_script, normalized_redis_databases,
    sanitize_redis_command_for_history, script_may_change_redis_db,
};
use crate::theme::{DbGatePalette, apply_dbgate_theme, apply_dbgate_theme_with_font_size};
use crate::tokio_bridge::TokioBridge;
use crate::ui::connect_modal::{ConnectModal, ConnectModalEvent, ConnectedSessionBannerInfo};
use crate::ui::pg_data_grid::{PgDataGridEvent, PgDataGridView};
use crate::ui::pg_sql_editor::{PgRebindTarget, PgSqlEditorEvent, PgSqlEditorView};
use crate::ui::redis_browser::{RedisBrowserEvent, RedisBrowserView, RedisViewMode};
use crate::ui::sidebar::{ConnectionSidebar, SidebarEvent, SidebarRedisFilterState};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::{ActiveTheme, Icon, IconName, Sizable, ThemeMode, TitleBar, h_flex, v_flex};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use workspace::Workspace;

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
        Self::from_args_iter(std::env::args().skip(1))
    }

    pub fn from_args_iter<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for arg in args {
            if let Some(val) = arg.as_ref().strip_prefix("--demo-scene=") {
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

fn apply_in_flight_message() -> &'static str {
    tr!(
        "변경 사항 적용이 완료된 뒤 다시 시도해 주세요.",
        "Wait for pending changes to finish."
    )
}
fn db_switch_in_flight_message() -> &'static str {
    tr!(
        "데이터베이스 전환이 완료된 뒤 다시 시도해 주세요.",
        "Wait for the database switch to finish."
    )
}
fn redis_console_switch_in_flight_message() -> &'static str {
    tr!(
        "Redis DB 변경 명령 실행이 완료된 뒤 다시 시도해 주세요.",
        "Wait for the Redis database command to finish."
    )
}
fn redis_ops_in_flight_message() -> &'static str {
    tr!(
        "진행 중인 Redis 명령 또는 변경 작업이 완료된 뒤 다시 시도해 주세요.",
        "Wait for the Redis operation to finish."
    )
}
fn profile_endpoint_changed_warning() -> &'static str {
    tr!(
        "프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요.",
        "Connection settings changed. Reconnect to use the new server."
    )
}

#[derive(Clone, Debug)]
enum WorkbenchBanner {
    Error { title: String, detail: String },
    Warning(String),
    Info(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingGuardAction {
    CloseTab {
        tab_id: String,
    },
    Disconnect {
        connection_id: String,
    },
    SwitchDatabase {
        connection_id: String,
        database: String,
    },
    ExecuteRedisConsole {
        tab_id: String,
        connection_id: String,
        script: String,
    },
    Quit,
}

#[derive(Clone, Debug)]
struct PendingGuardPrompt {
    action: PendingGuardAction,
    dirty_count: usize,
    summary_items: Vec<String>,
}

enum WorkTabContent {
    PgData(Entity<PgDataGridView>),
    PgSql(Entity<PgSqlEditorView>),
    Redis(Entity<RedisBrowserView>),
}

struct WorkTab {
    id: String,
    connection_id: String,
    profile_id: Option<String>,
    engine: EngineKind,
    badge: &'static str,
    title: String,
    sidebar_target: Option<String>,
    content: WorkTabContent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinderItem {
    pub connection_id: String,
    pub engine: EngineKind,
    pub badge: String,
    pub label: String,
    pub subtitle: String,
    pub schema: Option<String>,
    pub name: String,
    pub kind: String,
    pub is_production: bool,
    pub accent_hex: Option<u32>,
}

pub struct WorkbenchApp {
    focus_handle: FocusHandle,
    backend: Arc<dyn DbGateBackend>,
    sidebar: Entity<ConnectionSidebar>,
    sidebar_open: bool,
    folders: Vec<SavedFolder>,
    profiles: Vec<SavedProfile>,
    sessions: Vec<ConnectSession>,
    switching_connections: HashSet<String>,
    in_flight_redis_console_tabs: HashSet<String>,
    session_generations: HashMap<String, u64>,
    redis_shared_keys_issued_seq: HashMap<String, Arc<AtomicU64>>,
    redis_shared_keys_applied_seq: HashMap<String, u64>,
    redis_shared_db_size_issued_seq: HashMap<String, Arc<AtomicU64>>,
    redis_shared_db_size_applied_seq: HashMap<String, u64>,
    redis_shared_keys_needs_sync: HashSet<String>,
    redis_shared_keys_in_flight_seq: HashMap<String, u64>,
    sidebar_redis_filters: HashMap<String, SidebarRedisFilterState>,
    sidebar_redis_filter_seq: HashMap<String, u64>,
    tabs: Vec<WorkTab>,
    active_tab_id: Option<String>,
    next_tab_seq: usize,
    finder_open: bool,
    finder_input: Entity<InputState>,
    connect_modal: Option<Entity<ConnectModal>>,
    connect_modal_sub: Option<Subscription>,
    pending_guard: Option<PendingGuardPrompt>,
    pending_delete_profile: Option<SavedProfile>,
    connecting_profiles: HashSet<String>,
    profile_errors: HashMap<String, String>,
    font_delta: i32,
    lang_en: bool,
    workspace: Workspace,
    workspace_path: Option<std::path::PathBuf>,
    workspace_ready: bool,
    restoring: HashMap<String, String>,
    temporary_sessions: HashSet<String>,
    recent: Vec<String>,
    quitting: bool,
    quit_armed: Option<std::time::Instant>,
    q_down: bool,
    mru: Vec<String>,
    cycle: Option<(Vec<String>, usize)>,
    banner: Option<WorkbenchBanner>,
    demo_scene: DemoScene,
    _subscriptions: Vec<Subscription>,
}

pub fn pick_connection_for_engine(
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

pub fn total_pending_dirty_changes(tab_dirty_counts: &[usize]) -> usize {
    tab_dirty_counts.iter().copied().sum()
}

pub fn should_confirm_quit(dirty_count: usize) -> bool {
    dirty_count > 0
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

        let workspace_path = backend.workspace_path();
        let workspace = Workspace::read(workspace_path.as_deref());
        crate::locale::set_english(workspace.english);
        let font_delta = workspace.font_delta.clamp(-3, 9);
        if font_delta != 0 {
            apply_dbgate_theme_with_font_size(
                cx.theme().mode,
                (13 + font_delta) as f32,
                Some(window),
                cx,
            );
        }
        let focus_handle = cx.focus_handle();
        let sidebar = cx.new(|cx| ConnectionSidebar::new(window, cx));
        let finder_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!(
                "테이블, 뷰, Redis 키 이름으로 빠르게 이동...",
                "Find a table, view or Redis key..."
            ))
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
            focus_handle: focus_handle.clone(),
            backend,
            sidebar,
            sidebar_open: true,
            folders: Vec::new(),
            profiles: Vec::new(),
            sessions: Vec::new(),
            switching_connections: HashSet::new(),
            in_flight_redis_console_tabs: HashSet::new(),
            session_generations: HashMap::new(),
            redis_shared_keys_issued_seq: HashMap::new(),
            redis_shared_keys_applied_seq: HashMap::new(),
            redis_shared_db_size_issued_seq: HashMap::new(),
            redis_shared_db_size_applied_seq: HashMap::new(),
            redis_shared_keys_needs_sync: HashSet::new(),
            redis_shared_keys_in_flight_seq: HashMap::new(),
            sidebar_redis_filters: HashMap::new(),
            sidebar_redis_filter_seq: HashMap::new(),
            tabs: Vec::new(),
            active_tab_id: None,
            next_tab_seq: 1,
            finder_open: false,
            finder_input,
            connect_modal: None,
            connect_modal_sub: None,
            pending_guard: None,
            pending_delete_profile: None,
            connecting_profiles: HashSet::new(),
            profile_errors: HashMap::new(),
            font_delta,
            lang_en: workspace.english,
            workspace,
            workspace_path,
            workspace_ready: false,
            recent: Vec::new(),
            restoring: HashMap::new(),
            temporary_sessions: HashSet::new(),
            quitting: false,
            quit_armed: None,
            q_down: false,
            mru: Vec::new(),
            cycle: None,
            banner: None,
            demo_scene,
            _subscriptions: subscriptions,
        };
        window.focus(&focus_handle, cx);
        app._subscriptions
            .push(cx.observe_window_activation(window, |app, window, cx| {
                if !window.is_window_active() {
                    app.disarm_quit(cx);
                    app.cancel_cycle(cx);
                }
            }));
        app._subscriptions
            .push(cx.observe_self(|app, cx| app.remember(cx)));
        app.bootstrap_workspace(window, cx);
        app
    }

    fn tab_dirty_summary(tab: &WorkTab, cx: &App) -> Option<(usize, String)> {
        match &tab.content {
            WorkTabContent::PgData(grid) => {
                let count = grid.read(cx).dirty_count(cx);
                if count > 0 {
                    Some((
                        count,
                        tr_fmt!(
                            "테이블 `{}` ({count}건 미저장 편집)",
                            "Table {} ({count} unsaved edits)",
                            tab.title
                        ),
                    ))
                } else {
                    None
                }
            }
            WorkTabContent::Redis(view) => {
                let count = view.read(cx).dirty_count(cx);
                if count > 0 {
                    let key_label = view
                        .read(cx)
                        .selected_key()
                        .unwrap_or(tab.title.as_str())
                        .to_owned();
                    Some((
                        count,
                        tr_fmt!(
                            "Redis `{key_label}` (미저장 초안)",
                            "Redis {key_label} (unsaved draft)"
                        ),
                    ))
                } else {
                    None
                }
            }
            WorkTabContent::PgSql(_) => None,
        }
    }

    fn collect_dirty_for_tabs<'a>(
        tabs: impl IntoIterator<Item = &'a WorkTab>,
        cx: &App,
    ) -> (usize, Vec<String>) {
        let mut counts = Vec::new();
        let mut summaries = Vec::new();
        for tab in tabs {
            if let Some((count, label)) = Self::tab_dirty_summary(tab, cx) {
                counts.push(count);
                summaries.push(label);
            }
        }
        (total_pending_dirty_changes(&counts), summaries)
    }

    pub fn total_dirty_count(&self, cx: &App) -> usize {
        Self::collect_dirty_for_tabs(self.tabs.iter(), cx).0
    }

    pub fn pending_guard_action(&self) -> Option<&PendingGuardAction> {
        self.pending_guard.as_ref().map(|g| &g.action)
    }

    pub fn is_quit_confirm_open(&self) -> bool {
        matches!(self.pending_guard_action(), Some(PendingGuardAction::Quit))
    }

    pub fn cancel_pending_guard(&mut self, cx: &mut Context<Self>) {
        self.pending_guard = None;
        cx.notify();
    }

    pub fn cancel_quit_confirm(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_guard(cx);
    }

    fn has_applying_tabs_for_connection(&self, connection_id: &str, cx: &App) -> bool {
        self.tabs.iter().any(|t| {
            t.connection_id == connection_id
                && matches!(
                    &t.content,
                    WorkTabContent::PgData(grid) if {
                        let g = grid.read(cx);
                        g.is_applying() || (g.is_pending_post_apply_reload() && g.is_loading())
                    }
                )
        })
    }

    fn has_any_applying_tabs(&self, cx: &App) -> bool {
        self.tabs.iter().any(|t| {
            matches!(
                &t.content,
                WorkTabContent::PgData(grid) if {
                    let g = grid.read(cx);
                    g.is_applying() || (g.is_pending_post_apply_reload() && g.is_loading())
                }
            )
        })
    }

    pub fn has_in_flight_redis_ops_for_connection(&self, connection_id: &str, cx: &App) -> bool {
        self.tabs.iter().any(|t| {
            t.connection_id == connection_id
                && (self.in_flight_redis_console_tabs.contains(&t.id)
                    || matches!(
                        &t.content,
                        WorkTabContent::Redis(view) if {
                            let v = view.read(cx);
                            v.is_console_running() || v.is_mutating()
                        }
                    ))
        })
    }

    pub fn has_any_in_flight_redis_ops(&self, cx: &App) -> bool {
        !self.in_flight_redis_console_tabs.is_empty()
            || self.tabs.iter().any(|t| {
                matches!(
                    &t.content,
                    WorkTabContent::Redis(view) if {
                        let v = view.read(cx);
                        v.is_console_running() || v.is_mutating()
                    }
                )
            })
    }

    fn has_running_pg_sql_for_connection(&self, connection_id: &str, cx: &App) -> bool {
        self.tabs.iter().any(|t| {
            t.connection_id == connection_id
                && matches!(&t.content, WorkTabContent::PgSql(ed) if ed.read(cx).is_running())
        })
    }

    fn has_running_pg_sql_tab(&self, tab_id: &str, cx: &App) -> bool {
        self.tabs.iter().any(|t| {
            t.id == tab_id
                && matches!(&t.content, WorkTabContent::PgSql(ed) if ed.read(cx).is_running())
        })
    }

    fn has_any_running_pg_sql(&self, cx: &App) -> bool {
        self.tabs
            .iter()
            .any(|t| matches!(&t.content, WorkTabContent::PgSql(ed) if ed.read(cx).is_running()))
    }

    fn reject_due_to_pg_sql_running(&mut self, cx: &mut Context<Self>) {
        self.banner = Some(WorkbenchBanner::Warning(
            tr!(
                "SQL 쿼리가 실행 중입니다. 실행을 취소하거나 완료된 뒤 다시 시도하세요.",
                "A SQL query is still running. Cancel it or wait for it to finish first."
            )
            .into(),
        ));
        cx.notify();
    }

    fn reject_due_to_applying(&mut self, cx: &mut Context<Self>) {
        self.banner = Some(WorkbenchBanner::Warning(apply_in_flight_message().into()));
        cx.notify();
    }

    fn reject_due_to_db_switching(&mut self, cx: &mut Context<Self>) {
        self.banner = Some(WorkbenchBanner::Warning(
            db_switch_in_flight_message().into(),
        ));
        cx.notify();
    }

    fn reject_due_to_redis_console_switch(&mut self, cx: &mut Context<Self>) {
        self.banner = Some(WorkbenchBanner::Warning(
            redis_console_switch_in_flight_message().into(),
        ));
        cx.notify();
    }

    fn reject_due_to_redis_ops(&mut self, cx: &mut Context<Self>) {
        self.banner = Some(WorkbenchBanner::Warning(
            redis_ops_in_flight_message().into(),
        ));
        cx.notify();
    }

    pub fn confirm_pending_guard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.pending_guard.take() else {
            return;
        };
        match prompt.action {
            PendingGuardAction::CloseTab { tab_id } => {
                if self.in_flight_redis_console_tabs.contains(&tab_id) {
                    self.reject_due_to_redis_console_switch(cx);
                    return;
                }
                if self.has_running_pg_sql_tab(&tab_id, cx) {
                    self.reject_due_to_pg_sql_running(cx);
                    return;
                }
                if let Some(conn_id) = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .map(|t| t.connection_id.clone())
                {
                    if self.has_applying_tabs_for_connection(&conn_id, cx) {
                        self.reject_due_to_applying(cx);
                        return;
                    }
                    if self.has_in_flight_redis_ops_for_connection(&conn_id, cx) {
                        self.reject_due_to_redis_ops(cx);
                        return;
                    }
                }
                self.close_tab_immediately(&tab_id, cx);
            }
            PendingGuardAction::Disconnect { connection_id } => {
                if self.switching_connections.contains(&connection_id) {
                    self.reject_due_to_db_switching(cx);
                    return;
                }
                if self.has_applying_tabs_for_connection(&connection_id, cx) {
                    self.reject_due_to_applying(cx);
                    return;
                }
                if self.has_running_pg_sql_for_connection(&connection_id, cx) {
                    self.reject_due_to_pg_sql_running(cx);
                    return;
                }
                if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
                    self.reject_due_to_redis_ops(cx);
                    return;
                }
                self.disconnect_session_immediately(&connection_id, cx);
            }
            PendingGuardAction::SwitchDatabase {
                connection_id,
                database,
            } => {
                if self.switching_connections.contains(&connection_id) {
                    self.reject_due_to_db_switching(cx);
                    return;
                }
                if self.has_applying_tabs_for_connection(&connection_id, cx) {
                    self.reject_due_to_applying(cx);
                    return;
                }
                if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
                    self.reject_due_to_redis_ops(cx);
                    return;
                }
                self.execute_switch_database(connection_id, database, window, cx);
            }
            PendingGuardAction::ExecuteRedisConsole {
                tab_id,
                connection_id,
                script,
            } => {
                if self.switching_connections.contains(&connection_id) {
                    self.reject_due_to_db_switching(cx);
                    return;
                }
                if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
                    self.reject_due_to_redis_ops(cx);
                    return;
                }
                self.execute_redis_console_on_tab(&tab_id, script, window, cx);
            }
            PendingGuardAction::Quit => {
                if self.has_any_applying_tabs(cx) {
                    self.reject_due_to_applying(cx);
                    return;
                }
                if self.has_any_running_pg_sql(cx) {
                    self.reject_due_to_pg_sql_running(cx);
                    return;
                }
                if self.has_any_in_flight_redis_ops(cx) {
                    self.reject_due_to_redis_ops(cx);
                    return;
                }
                self.perform_clean_quit(cx);
            }
        }
        cx.notify();
    }

    pub fn request_close_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        if self.in_flight_redis_console_tabs.contains(tab_id) {
            self.reject_due_to_redis_console_switch(cx);
            return false;
        }
        if self.has_running_pg_sql_tab(tab_id, cx) {
            self.reject_due_to_pg_sql_running(cx);
            return false;
        }
        if let Some(conn_id) = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.connection_id.clone())
        {
            if self.has_applying_tabs_for_connection(&conn_id, cx) {
                self.reject_due_to_applying(cx);
                return false;
            }
            if self.has_in_flight_redis_ops_for_connection(&conn_id, cx) {
                self.reject_due_to_redis_ops(cx);
                return false;
            }
        }
        let affected = self.tabs.iter().filter(|t| t.id == tab_id);
        let (dirty, summaries) = Self::collect_dirty_for_tabs(affected, cx);
        if should_confirm_quit(dirty) {
            self.pending_guard = Some(PendingGuardPrompt {
                action: PendingGuardAction::CloseTab {
                    tab_id: tab_id.to_owned(),
                },
                dirty_count: dirty,
                summary_items: summaries,
            });
            cx.notify();
            return true;
        }
        self.close_tab_immediately(tab_id, cx);
        false
    }

    pub fn request_disconnect_session(
        &mut self,
        connection_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.switching_connections.contains(connection_id) {
            self.reject_due_to_db_switching(cx);
            return false;
        }
        if self.has_applying_tabs_for_connection(connection_id, cx) {
            self.reject_due_to_applying(cx);
            return false;
        }
        if self.has_running_pg_sql_for_connection(connection_id, cx) {
            self.reject_due_to_pg_sql_running(cx);
            return false;
        }
        if self.has_in_flight_redis_ops_for_connection(connection_id, cx) {
            self.reject_due_to_redis_ops(cx);
            return false;
        }
        let affected = self
            .tabs
            .iter()
            .filter(|t| t.connection_id == connection_id);
        let (dirty, summaries) = Self::collect_dirty_for_tabs(affected, cx);
        if should_confirm_quit(dirty) {
            self.pending_guard = Some(PendingGuardPrompt {
                action: PendingGuardAction::Disconnect {
                    connection_id: connection_id.to_owned(),
                },
                dirty_count: dirty,
                summary_items: summaries,
            });
            cx.notify();
            return true;
        }
        self.disconnect_session_immediately(connection_id, cx);
        false
    }

    pub fn request_switch_database(
        &mut self,
        connection_id: String,
        database: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.switching_connections.contains(&connection_id) {
            return false;
        }
        if self.has_applying_tabs_for_connection(&connection_id, cx) {
            self.reject_due_to_applying(cx);
            return false;
        }
        if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
            self.reject_due_to_redis_ops(cx);
            return false;
        }
        let engine = self
            .sessions
            .iter()
            .find(|s| s.connection_id() == connection_id)
            .map(|s| s.engine());
        let affected = self.tabs.iter().filter(|t| {
            t.connection_id == connection_id
                && match engine {
                    Some(EngineKind::Postgres) => matches!(t.content, WorkTabContent::PgData(_)),
                    Some(EngineKind::Redis) => matches!(t.content, WorkTabContent::Redis(_)),
                    None => true,
                }
        });
        let (dirty, summaries) = Self::collect_dirty_for_tabs(affected, cx);
        if should_confirm_quit(dirty) {
            self.pending_guard = Some(PendingGuardPrompt {
                action: PendingGuardAction::SwitchDatabase {
                    connection_id,
                    database,
                },
                dirty_count: dirty,
                summary_items: summaries,
            });
            cx.notify();
            return true;
        }
        self.execute_switch_database(connection_id, database, window, cx);
        false
    }

    fn request_redis_console_execution(
        &mut self,
        tab_id: String,
        connection_id: String,
        script: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.switching_connections.contains(&connection_id) {
            return false;
        }
        if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
            self.reject_due_to_redis_ops(cx);
            return false;
        }
        let affected = self.tabs.iter().filter(|t| {
            t.connection_id == connection_id && matches!(t.content, WorkTabContent::Redis(_))
        });
        let (dirty, summaries) = Self::collect_dirty_for_tabs(affected, cx);
        if should_confirm_quit(dirty) {
            self.pending_guard = Some(PendingGuardPrompt {
                action: PendingGuardAction::ExecuteRedisConsole {
                    tab_id,
                    connection_id,
                    script,
                },
                dirty_count: dirty,
                summary_items: summaries,
            });
            cx.notify();
            return true;
        }
        self.execute_redis_console_on_tab(&tab_id, script, window, cx);
        false
    }

    fn execute_redis_console_on_tab(
        &mut self,
        tab_id: &str,
        script: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((connection_id, view)) = self.tabs.iter().find_map(|t| {
            if t.id == tab_id
                && let WorkTabContent::Redis(ref view) = t.content
            {
                Some((t.connection_id.clone(), view.clone()))
            } else {
                None
            }
        }) else {
            return;
        };

        let trimmed = script.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }

        if !script_may_change_redis_db(&trimmed) {
            view.update(cx, |v, cx| v.execute_console_confirmed(trimmed, window, cx));
            return;
        }

        if self.switching_connections.contains(&connection_id)
            || view.read(cx).is_disconnected()
            || view.read(cx).is_console_running()
        {
            return;
        }
        if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
            self.reject_due_to_redis_ops(cx);
            return;
        }

        let previous_db = self
            .sessions
            .iter()
            .find_map(|s| match s {
                ConnectSession::Redis {
                    connection_id: cid,
                    info,
                    ..
                } if cid == &connection_id => Some(info.db),
                _ => None,
            })
            .unwrap_or_else(|| view.read(cx).current_db());

        let switch_gen = self.bump_session_generation(&connection_id);
        self.sidebar_redis_filters.remove(&connection_id);
        self.set_connection_switching(&connection_id, true, switch_gen, window, cx);
        self.in_flight_redis_console_tabs.insert(tab_id.to_owned());
        view.update(cx, |v, cx| v.set_console_running(true, cx));

        let prev_redis_keys = self.sessions.iter_mut().find_map(|s| match s {
            ConnectSession::Redis {
                connection_id: cid,
                keys,
                cursor,
                has_more,
                keys_stale,
                ..
            } if cid == &connection_id => {
                let saved = (std::mem::take(keys), *cursor, *has_more, *keys_stale);
                *cursor = 0;
                *has_more = false;
                Some(saved)
            }
            _ => None,
        });
        if prev_redis_keys.is_some() {
            self.bump_redis_shared_keys_seq(&connection_id);
            self.sync_sidebar_sessions(cx);
        }

        let console_view_weak = view.downgrade();
        let tab_id_owned = tab_id.to_owned();
        let backend = self.backend.clone();
        let cid_bg = connection_id.clone();
        let script_bg = trimmed.clone();
        let task = TokioBridge::spawn(cx, async move {
            let exec_res = backend
                .redis_execute_in_db(&cid_bg, Some(previous_db), &script_bg)
                .await;
            let disconnected_err = exec_res.as_ref().is_err_and(|e| e.disconnected);
            let observed_db = if !disconnected_err {
                backend.redis_current_db(&cid_bg).await.ok()
            } else {
                None
            };
            Ok((exec_res, observed_db))
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.in_flight_redis_console_tabs.remove(&tab_id_owned);
                if app.current_session_generation(&connection_id) != switch_gen {
                    if let Some(view) = console_view_weak.upgrade() {
                        view.update(cx, |v, cx| v.set_console_running(false, cx));
                    }
                    return;
                }
                let settled_gen = app.bump_session_generation(&connection_id);
                let (exec_res, observed_db) = match res {
                    Ok(pair) => pair,
                    Err(err) => (Err(err), None),
                };
                match exec_res {
                    Ok(mut out) => {
                        let detected_db = observed_db
                            .or(out.current_db)
                            .or_else(|| detect_redis_db_change_in_script(&trimmed));
                        out.command = sanitize_redis_command_for_history(&out.command);
                        if let Some(view) = console_view_weak.upgrade() {
                            view.update(cx, |v, cx| v.apply_workbench_console_output(out, cx));
                        }
                        if let Some(next_db) = detected_db
                            && next_db != previous_db
                        {
                            app.reconcile_redis_db_after_console(
                                &connection_id,
                                next_db,
                                settled_gen,
                                window,
                                cx,
                            );
                        } else {
                            let mut resume_shared_sync = false;
                            if let Some((
                                saved_keys,
                                saved_cursor,
                                saved_has_more,
                                saved_keys_stale,
                            )) = prev_redis_keys
                                && let Some(ConnectSession::Redis {
                                    keys,
                                    cursor,
                                    has_more,
                                    keys_stale,
                                    ..
                                }) = app
                                    .sessions
                                    .iter_mut()
                                    .find(|s| s.connection_id() == connection_id)
                            {
                                *keys = saved_keys;
                                *cursor = saved_cursor;
                                *has_more = saved_has_more;
                                *keys_stale = saved_keys_stale;
                                app.bump_redis_shared_keys_seq(&connection_id);
                                app.sync_sidebar_sessions(cx);
                                resume_shared_sync = !saved_keys_stale
                                    && app.redis_shared_keys_needs_sync.contains(&connection_id);
                            }
                            app.set_connection_switching(
                                &connection_id,
                                false,
                                settled_gen,
                                window,
                                cx,
                            );
                            if resume_shared_sync {
                                app.spawn_sidebar_redis_key_refresh(
                                    connection_id.clone(),
                                    previous_db,
                                    settled_gen,
                                    cx,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        if let Some(view) = console_view_weak.upgrade() {
                            view.update(cx, |v, cx| {
                                v.apply_workbench_console_error(&err.message, cx);
                            });
                        }
                        if !err.disconnected {
                            if let Some(next_db) = observed_db
                                && next_db != previous_db
                            {
                                app.reconcile_redis_db_after_console(
                                    &connection_id,
                                    next_db,
                                    settled_gen,
                                    window,
                                    cx,
                                );
                            } else {
                                let mut resume_shared_sync = false;
                                if let Some((
                                    saved_keys,
                                    saved_cursor,
                                    saved_has_more,
                                    saved_keys_stale,
                                )) = prev_redis_keys
                                    && let Some(ConnectSession::Redis {
                                        keys,
                                        cursor,
                                        has_more,
                                        keys_stale,
                                        ..
                                    }) = app
                                        .sessions
                                        .iter_mut()
                                        .find(|s| s.connection_id() == connection_id)
                                {
                                    *keys = saved_keys;
                                    *cursor = saved_cursor;
                                    *has_more = saved_has_more;
                                    *keys_stale = saved_keys_stale;
                                    app.bump_redis_shared_keys_seq(&connection_id);
                                    app.sync_sidebar_sessions(cx);
                                    resume_shared_sync = !saved_keys_stale
                                        && app
                                            .redis_shared_keys_needs_sync
                                            .contains(&connection_id);
                                }
                                app.set_connection_switching(
                                    &connection_id,
                                    false,
                                    settled_gen,
                                    window,
                                    cx,
                                );
                                if resume_shared_sync {
                                    app.spawn_sidebar_redis_key_refresh(
                                        connection_id.clone(),
                                        previous_db,
                                        settled_gen,
                                        cx,
                                    );
                                }
                            }
                        }
                        app.handle_backend_error(Some(&connection_id), err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reset_redis_key_tab_titles_for_connection(
        &mut self,
        connection_id: &str,
        cx: &mut Context<Self>,
    ) {
        let mut clear_sidebar_active = false;
        for tab in &mut self.tabs {
            if tab.connection_id == connection_id && matches!(tab.content, WorkTabContent::Redis(_))
            {
                if tab.badge == "KEY" {
                    tab.title = tr!("Redis 키 브라우저", "Redis key browser").to_string();
                }
                tab.sidebar_target = None;
                if self.active_tab_id.as_deref() == Some(tab.id.as_str()) {
                    clear_sidebar_active = true;
                }
            }
        }
        if clear_sidebar_active {
            self.sidebar.update(cx, |sb, cx| {
                sb.set_active_target(None, cx);
            });
        }
    }

    fn redis_shared_keys_counter(&mut self, connection_id: &str) -> Arc<AtomicU64> {
        self.redis_shared_keys_issued_seq
            .entry(connection_id.to_owned())
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .clone()
    }

    fn redis_shared_db_size_counter(&mut self, connection_id: &str) -> Arc<AtomicU64> {
        self.redis_shared_db_size_issued_seq
            .entry(connection_id.to_owned())
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .clone()
    }

    fn bump_redis_shared_db_size_seq(&mut self, connection_id: &str) -> u64 {
        let counter = self.redis_shared_db_size_counter(connection_id);
        let next = counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.redis_shared_db_size_applied_seq
            .insert(connection_id.to_owned(), next);
        next
    }

    fn bump_redis_shared_keys_seq(&mut self, connection_id: &str) -> u64 {
        let counter = self.redis_shared_keys_counter(connection_id);
        let next = counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.redis_shared_keys_applied_seq
            .insert(connection_id.to_owned(), next);
        self.redis_shared_keys_in_flight_seq.remove(connection_id);
        self.bump_redis_shared_db_size_seq(connection_id);
        next
    }

    fn record_redis_shared_keys_in_flight(
        &mut self,
        connection_id: &str,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
    ) {
        if self.current_session_generation(connection_id) != generation
            || self.switching_connections.contains(connection_id)
        {
            return;
        }
        let applied_seq = self
            .redis_shared_keys_applied_seq
            .get(connection_id)
            .copied()
            .unwrap_or(0);
        if shared_scan_seq <= applied_seq {
            return;
        }
        let on_expected_db = self.sessions.iter().any(|s| match s {
            ConnectSession::Redis {
                connection_id: cid,
                info,
                ..
            } => cid == connection_id && info.db == db,
            _ => false,
        });
        if !on_expected_db {
            return;
        }
        let entry = self
            .redis_shared_keys_in_flight_seq
            .entry(connection_id.to_owned())
            .or_insert(0);
        if shared_scan_seq > *entry {
            *entry = shared_scan_seq;
        }
    }

    fn clear_redis_shared_keys_in_flight_if_settled(
        &mut self,
        connection_id: &str,
        shared_scan_seq: u64,
    ) {
        if self
            .redis_shared_keys_in_flight_seq
            .get(connection_id)
            .is_some_and(|in_flight| *in_flight <= shared_scan_seq)
        {
            self.redis_shared_keys_in_flight_seq.remove(connection_id);
        }
    }

    fn handle_redis_unfiltered_scan_cancelled(
        &mut self,
        connection_id: &str,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
        cx: &mut Context<Self>,
    ) {
        if self.current_session_generation(connection_id) != generation {
            return;
        }
        let matches_in_flight = self
            .redis_shared_keys_in_flight_seq
            .get(connection_id)
            .is_some_and(|in_flight| *in_flight == shared_scan_seq);
        if matches_in_flight {
            self.redis_shared_keys_in_flight_seq.remove(connection_id);
        }
        let no_other_in_flight = !self
            .redis_shared_keys_in_flight_seq
            .contains_key(connection_id);
        let applied_seq = self
            .redis_shared_keys_applied_seq
            .get(connection_id)
            .copied()
            .unwrap_or(0);
        if (matches_in_flight || (no_other_in_flight && shared_scan_seq > applied_seq))
            && self.redis_shared_keys_needs_sync.contains(connection_id)
        {
            self.spawn_sidebar_redis_key_refresh(connection_id.to_owned(), db, generation, cx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_shared_redis_keys_success(
        &mut self,
        connection_id: &str,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
        db_size_seq: u64,
        keys: Vec<RedisKeyEntry>,
        cursor: u64,
        has_more: bool,
        total_db_keys: u64,
        total_db_keys_known: bool,
        cx: &mut Context<Self>,
    ) {
        if self.current_session_generation(connection_id) != generation {
            return;
        }
        self.clear_redis_shared_keys_in_flight_if_settled(connection_id, shared_scan_seq);
        let applied_seq = self
            .redis_shared_keys_applied_seq
            .get(connection_id)
            .copied()
            .unwrap_or(0);
        if shared_scan_seq <= applied_seq {
            return;
        }
        let applied_db_size_seq = self
            .redis_shared_db_size_applied_seq
            .get(connection_id)
            .copied()
            .unwrap_or(0);
        let mut updated = false;
        let mut advance_db_size_seq = false;
        if let Some(ConnectSession::Redis {
            info,
            keys: sess_keys,
            cursor: sess_cursor,
            has_more: sess_has_more,
            keys_stale,
            ..
        }) = self
            .sessions
            .iter_mut()
            .find(|s| s.connection_id() == connection_id)
            && info.db == db
        {
            *sess_keys = keys;
            *sess_cursor = cursor;
            *sess_has_more = has_more;
            if (total_db_keys_known || !has_more) && db_size_seq > applied_db_size_seq {
                let next_size = if total_db_keys_known {
                    total_db_keys
                } else {
                    sess_keys.len() as u64
                };
                info.db_size = next_size;
                info.db_size_known = true;
                advance_db_size_seq = true;
            }
            *keys_stale = false;
            updated = true;
        }
        if updated {
            self.redis_shared_keys_applied_seq
                .insert(connection_id.to_owned(), shared_scan_seq);
            if advance_db_size_seq {
                self.redis_shared_db_size_applied_seq
                    .insert(connection_id.to_owned(), db_size_seq);
            }
            self.redis_shared_keys_needs_sync.remove(connection_id);
            self.sync_sidebar_sessions(cx);
            cx.notify();
        }
    }

    fn apply_shared_redis_keys_failure(
        &mut self,
        connection_id: &str,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
        cx: &mut Context<Self>,
    ) {
        if self.current_session_generation(connection_id) != generation {
            return;
        }
        self.clear_redis_shared_keys_in_flight_if_settled(connection_id, shared_scan_seq);
        let issued_seq = self
            .redis_shared_keys_issued_seq
            .get(connection_id)
            .map(|c| c.load(Ordering::SeqCst))
            .unwrap_or(0);
        let applied_seq = self
            .redis_shared_keys_applied_seq
            .get(connection_id)
            .copied()
            .unwrap_or(0);
        if shared_scan_seq != issued_seq || shared_scan_seq <= applied_seq {
            return;
        }
        let mut updated = false;
        if let Some(ConnectSession::Redis {
            info, keys_stale, ..
        }) = self
            .sessions
            .iter_mut()
            .find(|s| s.connection_id() == connection_id)
            && info.db == db
        {
            *keys_stale = true;
            updated = true;
        }
        if updated {
            self.redis_shared_keys_applied_seq
                .insert(connection_id.to_owned(), shared_scan_seq);
            self.redis_shared_keys_needs_sync
                .insert(connection_id.to_owned());
            self.sync_sidebar_sessions(cx);
            cx.notify();
        }
    }

    fn reconcile_redis_db_after_console(
        &mut self,
        connection_id: &str,
        next_db: i64,
        settled_gen: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dbs = (0..16).collect::<Vec<_>>();
        if let Some(ConnectSession::Redis {
            info,
            databases,
            keys,
            cursor,
            has_more,
            keys_stale,
            ..
        }) = self
            .sessions
            .iter_mut()
            .find(|s| s.connection_id() == connection_id)
        {
            info.db = next_db;
            info.db_size = 0;
            info.db_size_known = false;
            *databases = normalized_redis_databases(databases, next_db);
            keys.clear();
            *cursor = 0;
            *has_more = false;
            *keys_stale = false;
            dbs = databases.clone();
        }
        self.bump_redis_shared_keys_seq(connection_id);
        self.redis_shared_keys_needs_sync
            .insert(connection_id.to_owned());
        self.switching_connections.remove(connection_id);
        let switching_snapshot = self.switching_connections.clone();
        self.sidebar.update(cx, |sb, cx| {
            sb.set_switching_connections(switching_snapshot, cx);
        });
        self.reset_redis_key_tab_titles_for_connection(connection_id, cx);
        let normalized_dbs = normalized_redis_databases(&dbs, next_db);
        let mut latest_unfiltered_seq: Option<u64> = None;
        for tab in &self.tabs {
            if tab.connection_id == connection_id
                && let WorkTabContent::Redis(ref view) = tab.content
            {
                let started_seq = view.update(cx, |v, cx| {
                    v.sync_db_state(
                        next_db,
                        normalized_dbs.clone(),
                        0,
                        false,
                        settled_gen,
                        window,
                        cx,
                    )
                });
                if let Some(seq) = started_seq {
                    latest_unfiltered_seq =
                        Some(latest_unfiltered_seq.map_or(seq, |prev| prev.max(seq)));
                }
            }
        }
        if let Some(seq) = latest_unfiltered_seq {
            self.record_redis_shared_keys_in_flight(connection_id, next_db, settled_gen, seq);
        }
        self.sync_sidebar_sessions(cx);
        if latest_unfiltered_seq.is_none() {
            self.spawn_sidebar_redis_key_refresh(
                connection_id.to_owned(),
                next_db,
                settled_gen,
                cx,
            );
        }
    }

    fn spawn_sidebar_redis_key_refresh(
        &mut self,
        connection_id: String,
        db: i64,
        expected_gen: u64,
        cx: &mut Context<Self>,
    ) {
        if self.current_session_generation(&connection_id) != expected_gen
            || self.switching_connections.contains(&connection_id)
            || self
                .redis_shared_keys_in_flight_seq
                .contains_key(&connection_id)
        {
            return;
        }
        let on_expected_db = self.sessions.iter().any(|s| match s {
            ConnectSession::Redis {
                connection_id: cid,
                info,
                ..
            } => cid == &connection_id && info.db == db,
            _ => false,
        });
        if !on_expected_db {
            return;
        }
        let shared_scan_seq = self
            .redis_shared_keys_counter(&connection_id)
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let db_size_seq = self
            .redis_shared_db_size_counter(&connection_id)
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        self.redis_shared_keys_in_flight_seq
            .insert(connection_id.clone(), shared_scan_seq);
        let backend = self.backend.clone();
        let cid_bg = connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .redis_scan_in_db(&cid_bg, Some(db), None, Some(0), Some(200))
                .await
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(page) => {
                    app.apply_shared_redis_keys_success(
                        &connection_id,
                        db,
                        expected_gen,
                        shared_scan_seq,
                        db_size_seq,
                        page.keys,
                        page.cursor,
                        page.has_more,
                        page.total_db_keys,
                        page.total_db_keys_known,
                        cx,
                    );
                }
                Err(err) => {
                    if app.current_session_generation(&connection_id) != expected_gen {
                        return;
                    }
                    app.apply_shared_redis_keys_failure(
                        &connection_id,
                        db,
                        expected_gen,
                        shared_scan_seq,
                        cx,
                    );
                    if err.disconnected {
                        app.handle_backend_error(Some(&connection_id), err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.has_any_applying_tabs(cx) {
            self.reject_due_to_applying(cx);
            return false;
        }
        if self.has_any_in_flight_redis_ops(cx) {
            self.reject_due_to_redis_ops(cx);
            return false;
        }
        let (dirty, summaries) = Self::collect_dirty_for_tabs(self.tabs.iter(), cx);
        if should_confirm_quit(dirty) {
            self.pending_guard = Some(PendingGuardPrompt {
                action: PendingGuardAction::Quit,
                dirty_count: dirty,
                summary_items: summaries,
            });
            cx.notify();
            return true;
        }
        self.perform_clean_quit(cx);
        false
    }

    pub fn perform_clean_quit(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.pending_guard = None;
        let backend = self.backend.clone();
        let task = TokioBridge::spawn(cx, async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), backend.disconnect_all()).await;
            Ok(())
        });
        cx.spawn(async move |_, cx| {
            let _ = task.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
        cx.notify();
    }

    pub fn request_delete_profile(&mut self, profile: SavedProfile, cx: &mut Context<Self>) {
        self.pending_delete_profile = Some(profile);
        cx.notify();
    }

    pub fn pending_delete_profile(&self) -> Option<&SavedProfile> {
        self.pending_delete_profile.as_ref()
    }

    pub fn cancel_delete_profile(&mut self, cx: &mut Context<Self>) {
        self.pending_delete_profile = None;
        cx.notify();
    }

    pub fn confirm_delete_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.pending_delete_profile.take() else {
            return;
        };
        let backend = self.backend.clone();
        let pid_bg = profile.profile.id.clone();
        let profile_name = profile.profile.name.clone();
        let task = TokioBridge::spawn(
            cx,
            async move { backend.delete_saved_connection(&pid_bg).await },
        );
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, window, cx| match res {
                Ok(()) => {
                    app.banner = Some(WorkbenchBanner::Info(tr_fmt!(
                        "연결 프로필 '{profile_name}'과 저장된 자격 증명을 삭제했습니다.",
                        "Deleted profile '{profile_name}' and its stored credentials."
                    )));
                    app.reload_workspace_layout(window, cx);
                }
                Err(err) => {
                    app.handle_backend_error(None, err, cx);
                    app.reload_workspace_layout(window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn first_pg_grid(&self) -> Option<Entity<PgDataGridView>> {
        self.tabs.iter().find_map(|t| match &t.content {
            WorkTabContent::PgData(grid) => Some(grid.clone()),
            _ => None,
        })
    }

    pub fn pg_grids(&self) -> Vec<Entity<PgDataGridView>> {
        self.tabs
            .iter()
            .filter_map(|t| match &t.content {
                WorkTabContent::PgData(grid) => Some(grid.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn first_pg_sql_editor(&self) -> Option<Entity<PgSqlEditorView>> {
        self.tabs.iter().find_map(|t| match &t.content {
            WorkTabContent::PgSql(editor) => Some(editor.clone()),
            _ => None,
        })
    }

    pub fn pg_sql_editors(&self) -> Vec<Entity<PgSqlEditorView>> {
        self.tabs
            .iter()
            .filter_map(|t| match &t.content {
                WorkTabContent::PgSql(editor) => Some(editor.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn redis_views(&self) -> Vec<Entity<RedisBrowserView>> {
        self.tabs
            .iter()
            .filter_map(|t| match &t.content {
                WorkTabContent::Redis(view) => Some(view.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn open_pg_table_tab_for_connection(
        &mut self,
        connection_id: &str,
        schema: &str,
        table: &str,
        kind: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let id = self.open_pg_table_tab(connection_id, schema, table, kind, window, cx);
        self.select_tab(&id, cx);
        id
    }

    pub fn open_redis_browser_tab_for_connection(
        &mut self,
        connection_id: &str,
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let id =
            self.open_redis_browser_tab(connection_id, key, RedisViewMode::KeyBrowser, window, cx);
        self.select_tab(&id, cx);
        id
    }

    pub fn open_redis_console_tab_for_connection(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let id =
            self.open_redis_browser_tab(connection_id, None, RedisViewMode::Console, window, cx);
        self.select_tab(&id, cx);
        id
    }

    pub fn open_tab_ids(&self) -> Vec<String> {
        self.tabs.iter().map(|t| t.id.clone()).collect()
    }

    pub fn active_tab_id(&self) -> Option<&str> {
        self.active_tab_id.as_deref()
    }

    pub fn tab_title(&self, tab_id: &str) -> Option<&str> {
        self.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.title.as_str())
    }

    pub fn tab_sidebar_target(&self, tab_id: &str) -> Option<&str> {
        self.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.sidebar_target.as_deref())
    }

    pub fn sidebar_active_target(&self, cx: &App) -> Option<String> {
        self.sidebar.read(cx).active_target().map(str::to_owned)
    }

    pub fn sidebar_sessions(&self, cx: &App) -> Vec<ConnectSession> {
        self.sidebar.read(cx).sessions().to_vec()
    }

    pub fn sidebar_redis_summary_label(&self, connection_id: &str, cx: &App) -> Option<String> {
        self.sidebar.read(cx).redis_summary_label(connection_id)
    }

    pub fn sidebar_redis_filtered_results(
        &self,
        connection_id: &str,
        cx: &App,
    ) -> Option<SidebarRedisFilterState> {
        self.sidebar
            .read(cx)
            .redis_filtered_results(connection_id)
            .cloned()
    }

    pub fn sidebar_primary_session_id_for_profile(
        &self,
        profile_id: &str,
        cx: &App,
    ) -> Option<String> {
        self.sidebar
            .read(cx)
            .primary_session_id_for_profile(profile_id)
    }

    pub fn sidebar_visible_session_ids(&self, cx: &App) -> Vec<String> {
        self.sidebar.read(cx).visible_session_ids()
    }

    pub fn resolved_tab_accent_hex(&self, tab_id: &str, cx: &App) -> Option<u32> {
        let tab = self.tabs.iter().find(|t| t.id == tab_id)?;
        if let Some(sess) = self
            .sessions
            .iter()
            .find(|s| s.connection_id() == tab.connection_id)
        {
            return Some(sess.accent_hex());
        }
        match &tab.content {
            WorkTabContent::PgData(grid) => Some(grid.read(cx).accent_hex()),
            WorkTabContent::Redis(view) => Some(view.read(cx).accent_hex()),
            WorkTabContent::PgSql(_) => None,
        }
    }

    pub fn open_edit_profile_modal(
        &mut self,
        profile: SavedProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConnectModal> {
        self.open_connect_modal(Some(profile), window, cx);
        self.connect_modal
            .clone()
            .expect("open_connect_modal must initialize connect_modal")
    }

    pub fn connect_modal(&self) -> Option<Entity<ConnectModal>> {
        self.connect_modal.clone()
    }

    pub fn profiles(&self) -> &[SavedProfile] {
        &self.profiles
    }

    pub fn is_connection_switching(&self, connection_id: &str) -> bool {
        self.switching_connections.contains(connection_id)
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn sessions(&self) -> &[ConnectSession] {
        &self.sessions
    }

    pub fn has_error_banner(&self) -> bool {
        matches!(self.banner, Some(WorkbenchBanner::Error { .. }))
    }

    pub fn banner_message(&self) -> Option<&str> {
        match self.banner.as_ref()? {
            WorkbenchBanner::Error { detail, .. } => Some(detail.as_str()),
            WorkbenchBanner::Warning(msg) | WorkbenchBanner::Info(msg) => Some(msg.as_str()),
        }
    }

    pub fn open_pg_sql_tab_for_connection(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let id = self.open_pg_sql_tab(connection_id, window, cx);
        self.select_tab(&id, cx);
        self.focus_active_tab(window, cx);
        id
    }

    pub fn refresh_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connect_modal.is_some()
            || self.pending_guard.is_some()
            || self.pending_delete_profile.is_some()
            || self.finder_open
        {
            return;
        }
        let Some(active_id) = self.active_tab_id.clone() else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == active_id) else {
            return;
        };
        let connection_id = tab.connection_id.clone();
        match &tab.content {
            WorkTabContent::PgData(grid) => {
                let grid = grid.clone();
                grid.update(cx, |g, cx| g.refresh_current_view(window, cx));
            }
            WorkTabContent::Redis(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.request_refresh(window, cx));
            }
            WorkTabContent::PgSql(editor) => {
                let disconnected = editor.read(cx).is_disconnected();
                if !disconnected
                    && self
                        .sessions
                        .iter()
                        .any(|s| s.connection_id() == connection_id)
                {
                    self.refresh_pg_session(connection_id, window, cx);
                }
            }
        }
    }

    fn bump_session_generation(&mut self, connection_id: &str) -> u64 {
        let entry = self
            .session_generations
            .entry(connection_id.to_owned())
            .or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }

    fn current_session_generation(&self, connection_id: &str) -> u64 {
        self.session_generations
            .get(connection_id)
            .copied()
            .unwrap_or(0)
    }

    fn set_connection_switching(
        &mut self,
        connection_id: &str,
        switching: bool,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if switching {
            self.switching_connections.insert(connection_id.to_owned());
        } else {
            self.switching_connections.remove(connection_id);
        }
        let switching_snapshot = self.switching_connections.clone();
        self.sidebar.update(cx, |sb, cx| {
            sb.set_switching_connections(switching_snapshot, cx);
        });
        for tab in &self.tabs {
            if tab.connection_id != connection_id {
                continue;
            }
            match &tab.content {
                WorkTabContent::PgData(grid) => {
                    grid.update(cx, |g, cx| {
                        g.set_db_switching(switching, generation, window, cx)
                    });
                }
                WorkTabContent::PgSql(editor) => {
                    editor.update(cx, |ed, cx| ed.set_db_switching(switching, generation, cx));
                }
                WorkTabContent::Redis(view) => {
                    view.update(cx, |v, cx| v.set_db_switching(switching, generation, cx));
                }
            }
        }
        cx.notify();
    }

    pub fn handle_backend_error(
        &mut self,
        connection_id: Option<&str>,
        error: CommandError,
        cx: &mut Context<Self>,
    ) {
        let mut detail = error.message.clone();
        if error.disconnected
            && let Some(cid) = connection_id
            && self.sessions.iter().any(|s| s.connection_id() == cid)
        {
            self.handle_disconnected_session(cid, cx);
            detail = tr_fmt!(
                "{detail} (연결이 종료되어 세션을 정리했습니다. 열린 SQL 편집기와 미저장 편집 탭은 보존됩니다.)",
                "{detail} Disconnected. SQL editors and unsaved changes have been preserved."
            );
        }
        let code_part = error
            .code
            .as_deref()
            .map(|c| format!(" [{c}]"))
            .unwrap_or_default();
        self.banner = Some(WorkbenchBanner::Error {
            title: format!("{:?}{code_part}", error.kind),
            detail,
        });
        cx.notify();
    }

    fn handle_disconnected_session(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        self.sessions.retain(|s| s.connection_id() != connection_id);
        self.switching_connections.remove(connection_id);
        self.in_flight_redis_console_tabs.retain(|tid| {
            !self
                .tabs
                .iter()
                .any(|t| t.id == *tid && t.connection_id == connection_id)
        });
        self.redis_shared_keys_issued_seq.remove(connection_id);
        self.redis_shared_keys_applied_seq.remove(connection_id);
        self.redis_shared_db_size_issued_seq.remove(connection_id);
        self.redis_shared_db_size_applied_seq.remove(connection_id);
        self.redis_shared_keys_needs_sync.remove(connection_id);
        self.redis_shared_keys_in_flight_seq.remove(connection_id);
        self.sidebar_redis_filters.remove(connection_id);
        self.sidebar_redis_filter_seq.remove(connection_id);
        self.bump_session_generation(connection_id);
        if let Some(ref prompt) = self.pending_guard {
            let stale_for_conn = match &prompt.action {
                PendingGuardAction::Disconnect { connection_id: cid }
                | PendingGuardAction::SwitchDatabase {
                    connection_id: cid, ..
                }
                | PendingGuardAction::ExecuteRedisConsole {
                    connection_id: cid, ..
                } => cid == connection_id,
                _ => false,
            };
            if stale_for_conn {
                self.pending_guard = None;
            }
        }

        let mut retained_ids = HashSet::new();
        for tab in &self.tabs {
            if tab.connection_id != connection_id {
                retained_ids.insert(tab.id.clone());
                continue;
            }
            match &tab.content {
                WorkTabContent::PgSql(editor) => {
                    editor.update(cx, |ed, cx| ed.mark_disconnected(cx));
                    retained_ids.insert(tab.id.clone());
                }
                WorkTabContent::PgData(grid) => {
                    if grid.read(cx).has_dirty_changes(cx) {
                        grid.update(cx, |g, cx| g.mark_disconnected(cx));
                        retained_ids.insert(tab.id.clone());
                    }
                }
                WorkTabContent::Redis(view) => {
                    if view.read(cx).has_unsaved_draft(cx) {
                        view.update(cx, |v, cx| v.mark_disconnected(cx));
                        retained_ids.insert(tab.id.clone());
                    }
                }
            }
        }
        self.tabs.retain(|t| retained_ids.contains(&t.id));

        if self
            .active_tab_id
            .as_deref()
            .is_some_and(|id| !self.tabs.iter().any(|t| t.id == id))
        {
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
        }
        let switching_snapshot = self.switching_connections.clone();
        self.sidebar.update(cx, |sb, cx| {
            sb.set_switching_connections(switching_snapshot, cx);
        });
        self.sync_sidebar_sessions(cx);
    }

    fn disconnect_session_immediately(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if tab.connection_id == connection_id
                && let WorkTabContent::PgSql(ref editor) = tab.content
                && editor.read(cx).is_running()
            {
                editor.update(cx, |ed, cx| ed.cancel_execution(cx));
            }
        }
        let backend = self.backend.clone();
        let cid_bg = connection_id.to_owned();
        TokioBridge::spawn(cx, async move { backend.disconnect(&cid_bg).await }).detach();
        self.remove_local_session(connection_id, cx);
        cx.notify();
    }

    fn remove_local_session(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        self.sessions.retain(|s| s.connection_id() != connection_id);
        self.switching_connections.remove(connection_id);
        self.in_flight_redis_console_tabs.retain(|tid| {
            !self
                .tabs
                .iter()
                .any(|t| t.id == *tid && t.connection_id == connection_id)
        });
        self.redis_shared_keys_issued_seq.remove(connection_id);
        self.redis_shared_keys_applied_seq.remove(connection_id);
        self.redis_shared_db_size_issued_seq.remove(connection_id);
        self.redis_shared_db_size_applied_seq.remove(connection_id);
        self.redis_shared_keys_needs_sync.remove(connection_id);
        self.redis_shared_keys_in_flight_seq.remove(connection_id);
        self.sidebar_redis_filters.remove(connection_id);
        self.sidebar_redis_filter_seq.remove(connection_id);
        self.bump_session_generation(connection_id);
        self.tabs.retain(|t| t.connection_id != connection_id);
        if self
            .active_tab_id
            .as_deref()
            .is_some_and(|id| !self.tabs.iter().any(|t| t.id == id))
        {
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
        }
        let switching_snapshot = self.switching_connections.clone();
        self.sidebar.update(cx, |sb, cx| {
            sb.set_switching_connections(switching_snapshot, cx);
        });
        self.sync_sidebar_sessions(cx);
    }

    fn sync_sessions_with_profiles(
        &mut self,
        updated_profiles: &[SavedProfile],
        cx: &mut Context<Self>,
    ) {
        let mut updated_meta: HashMap<String, (String, bool, u32)> = HashMap::new();
        let mut drifted_connections: HashSet<String> = HashSet::new();
        let mut newly_drifted = false;
        let mut any_changed = false;

        for session in &mut self.sessions {
            let Some(pid) = session.profile_id() else {
                continue;
            };
            let Some(profile) = updated_profiles.iter().find(|p| p.id() == pid) else {
                continue;
            };
            let saved_endpoint = ConnectionEndpoint::from_saved_profile(&profile.profile);
            match session {
                ConnectSession::Postgres {
                    connection_id,
                    profile_name,
                    is_production,
                    accent_hex,
                    endpoint,
                    reconnect_required,
                    info,
                    ..
                } => {
                    if *endpoint == saved_endpoint {
                        *profile_name = profile.name().to_owned();
                        *is_production = profile.is_production;
                        *accent_hex = profile.accent_hex;
                        *reconnect_required = false;
                        updated_meta.insert(
                            connection_id.clone(),
                            (
                                format!("{} / {}", profile_name, info.database),
                                *is_production,
                                *accent_hex,
                            ),
                        );
                        any_changed = true;
                    } else {
                        if !*reconnect_required {
                            newly_drifted = true;
                        }
                        *reconnect_required = true;
                        drifted_connections.insert(connection_id.clone());
                        any_changed = true;
                    }
                }
                ConnectSession::Redis {
                    connection_id,
                    profile_name,
                    is_production,
                    accent_hex,
                    endpoint,
                    reconnect_required,
                    info,
                    ..
                } => {
                    if *endpoint == saved_endpoint {
                        *profile_name = profile.name().to_owned();
                        *is_production = profile.is_production;
                        *accent_hex = profile.accent_hex;
                        *reconnect_required = false;
                        updated_meta.insert(
                            connection_id.clone(),
                            (
                                format!("{} / db{}", profile_name, info.db),
                                *is_production,
                                *accent_hex,
                            ),
                        );
                        any_changed = true;
                    } else {
                        if !*reconnect_required {
                            newly_drifted = true;
                        }
                        *reconnect_required = true;
                        drifted_connections.insert(connection_id.clone());
                        any_changed = true;
                    }
                }
            }
        }

        if any_changed {
            for tab in &self.tabs {
                if let Some((target_label, is_production, accent_hex)) =
                    updated_meta.get(&tab.connection_id)
                {
                    match &tab.content {
                        WorkTabContent::PgSql(editor) => {
                            if !editor.read(cx).is_disconnected() {
                                let label = target_label.clone();
                                let is_prod = *is_production;
                                editor.update(cx, |ed, cx| {
                                    ed.update_session_metadata(label, is_prod, cx);
                                });
                            }
                        }
                        WorkTabContent::PgData(grid) => {
                            if !grid.read(cx).is_disconnected() {
                                let is_prod = *is_production;
                                let accent = *accent_hex;
                                grid.update(cx, |g, cx| {
                                    g.update_session_metadata(is_prod, accent, cx);
                                });
                            }
                        }
                        WorkTabContent::Redis(view) => {
                            if !view.read(cx).is_disconnected() {
                                let is_prod = *is_production;
                                let accent = *accent_hex;
                                view.update(cx, |v, cx| {
                                    v.update_session_metadata(is_prod, accent, cx);
                                });
                            }
                        }
                    }
                } else if drifted_connections.contains(&tab.connection_id) {
                    match &tab.content {
                        WorkTabContent::PgSql(editor) => {
                            if !editor.read(cx).is_disconnected() {
                                editor.update(cx, |ed, cx| {
                                    ed.set_reconnect_required(true, cx);
                                });
                            }
                        }
                        WorkTabContent::PgData(grid) => {
                            if !grid.read(cx).is_disconnected() {
                                grid.update(cx, |g, cx| {
                                    g.set_reconnect_required(true, cx);
                                });
                            }
                        }
                        WorkTabContent::Redis(view) => {
                            if !view.read(cx).is_disconnected() {
                                view.update(cx, |v, cx| {
                                    v.set_reconnect_required(true, cx);
                                });
                            }
                        }
                    }
                }
            }
            if newly_drifted
                || (!drifted_connections.is_empty()
                    && matches!(self.banner, None | Some(WorkbenchBanner::Info(_))))
            {
                self.banner = Some(WorkbenchBanner::Warning(
                    profile_endpoint_changed_warning().into(),
                ));
            }
            self.sync_sidebar_sessions(cx);
        }
        cx.notify();
    }

    fn reload_workspace_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let task = TokioBridge::spawn(cx, async move { backend.list_workspace_layout().await });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, _, cx| match res {
                Ok(layout) => {
                    app.folders = layout.folders.clone();
                    app.profiles = layout.profiles.clone();
                    app.sidebar.update(cx, |sb, cx| {
                        sb.set_layout(layout.folders, layout.profiles, cx);
                    });
                    let profiles_snapshot = app.profiles.clone();
                    app.sync_sessions_with_profiles(&profiles_snapshot, cx);
                    cx.notify();
                }
                Err(err) => {
                    app.handle_backend_error(None, err, cx);
                }
            });
        })
        .detach();
    }

    fn bootstrap_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let is_mock = backend.is_mock();
        let task = TokioBridge::spawn(cx, async move {
            let layout = backend.list_workspace_layout().await?;
            let sessions = if is_mock {
                let pg_session = backend
                    .connect_saved_connection("prof-shop-pg", None, None)
                    .await?;
                let redis_session = backend
                    .connect_saved_connection("prof-cache-redis", None, None)
                    .await?;
                vec![pg_session, redis_session]
            } else {
                Vec::new()
            };
            Ok((layout, sessions))
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, window, cx| match res {
                Ok((layout, sessions)) => {
                    app.folders = layout.folders.clone();
                    app.profiles = layout.profiles.clone();
                    for session in sessions {
                        if !app
                            .sessions
                            .iter()
                            .any(|existing| existing.connection_id() == session.connection_id())
                        {
                            app.sessions.push(session);
                        }
                    }
                    app.sidebar.update(cx, |sb, cx| {
                        sb.set_layout(layout.folders, layout.profiles, cx);
                    });
                    app.sync_sidebar_sessions(cx);
                    if app.banner.is_none()
                        && let Some(warning) = app.backend.appearance_load_warning()
                    {
                        app.banner = Some(WorkbenchBanner::Warning(warning));
                    }

                    if app.workspace_path.is_some() {
                        app.restore(window, cx);
                    }
                    if is_mock {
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
                                    && let WorkTabContent::PgSql(ref editor) = tab.content
                                {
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
                    }

                    cx.notify();
                }
                Err(err) => {
                    app.handle_backend_error(None, err, cx);
                }
            });
        })
        .detach();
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

    fn open_connect_modal(
        &mut self,
        editing: Option<SavedProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.backend.clone();
        let folders = self.folders.clone();
        let connected_session = editing
            .as_ref()
            .and_then(|profile| self.primary_session_for_profile(profile.id()))
            .map(ConnectedSessionBannerInfo::from_session);
        let modal = cx.new(|cx| {
            ConnectModal::new(backend, folders, editing, window, cx)
                .with_connected_session(connected_session)
        });
        let sub = cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &ConnectModalEvent, window, cx| match event.clone() {
                ConnectModalEvent::Close => {
                    this.connect_modal = None;
                    this.connect_modal_sub = None;
                    cx.notify();
                }
                ConnectModalEvent::Saved { profile } => {
                    let profile = *profile;
                    this.connect_modal = None;
                    this.connect_modal_sub = None;
                    this.banner = Some(WorkbenchBanner::Info(tr_fmt!(
                        "연결 프로필 '{}'을(를) 저장했습니다.",
                        "Saved profile '{}'.",
                        profile.name()
                    )));
                    if let Some(slot) = this.profiles.iter_mut().find(|p| p.id() == profile.id()) {
                        *slot = profile.clone();
                    } else {
                        this.profiles.push(profile.clone());
                    }
                    this.sync_sessions_with_profiles(&[profile], cx);
                    this.reload_workspace_layout(window, cx);
                    cx.notify();
                }
                ConnectModalEvent::ProfilePersisted { .. } => {
                    this.reload_workspace_layout(window, cx);
                    cx.notify();
                }
                ConnectModalEvent::Connected {
                    session,
                    reload_layout,
                    temporary,
                } => {
                    if temporary {
                        this.temporary_sessions
                            .insert(session.connection_id().to_owned());
                    }
                    this.connect_modal = None;
                    this.connect_modal_sub = None;
                    let label = format!("{} / {}", session.profile_name(), session.db_label());
                    this.on_session_connected(*session, window, cx);
                    this.banner = Some(WorkbenchBanner::Info(tr_fmt!(
                        "{label} 에 연결되었습니다.",
                        "Connected to {label}."
                    )));
                    if reload_layout {
                        this.reload_workspace_layout(window, cx);
                    }
                    cx.notify();
                }
            },
        );
        self.connect_modal = Some(modal);
        self.connect_modal_sub = Some(sub);
        cx.notify();
    }

    pub fn on_session_connected(
        &mut self,
        session: ConnectSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cid = session.connection_id().to_string();
        let engine = session.engine();
        let profile_id = session.profile_id().map(str::to_owned);
        if let Some(id) = &profile_id
            && !self.restoring.contains_key(id)
        {
            self.recent.retain(|r| r != id);
            self.recent.insert(0, id.clone());
            self.recent.truncate(5);
        }
        let pg_database = match &session {
            ConnectSession::Postgres { info, .. } => Some(info.database.clone()),
            ConnectSession::Redis { .. } => None,
        };
        let target_label = format!("{} / {}", session.profile_name(), session.db_label());
        let is_prod = session.is_production();
        let reconnect_required = session.reconnect_required();
        let session_gen = self.bump_session_generation(&cid);
        if engine == EngineKind::Redis {
            self.bump_redis_shared_keys_seq(&cid);
        }
        self.upsert_session(session, cx);

        if engine == EngineKind::Postgres {
            for tab in &mut self.tabs {
                let matches_profile = profile_id.is_some() && tab.profile_id == profile_id;
                let matches_conn = tab.connection_id == cid;
                if (matches_profile || matches_conn)
                    && let WorkTabContent::PgSql(ref editor) = tab.content
                    && editor.read(cx).is_disconnected()
                {
                    tab.connection_id = cid.clone();
                    let next_cid = cid.clone();
                    let next_db = pg_database.clone();
                    let next_label = target_label.clone();
                    editor.update(cx, |ed, cx| {
                        ed.reconnect_to_session(
                            next_cid,
                            next_db,
                            next_label,
                            is_prod,
                            reconnect_required,
                            session_gen,
                            cx,
                        );
                    });
                }
            }
        }

        if !self.tabs.iter().any(|t| t.connection_id == cid) {
            let tid = match engine {
                EngineKind::Postgres => self.open_pg_sql_tab(&cid, window, cx),
                EngineKind::Redis => {
                    self.open_redis_browser_tab(&cid, None, RedisViewMode::KeyBrowser, window, cx)
                }
            };
            self.select_tab(&tid, cx);
            if engine == EngineKind::Postgres
                && self.connect_modal.is_none()
                && !self.finder_open
                && self.pending_guard.is_none()
                && self.pending_delete_profile.is_none()
            {
                self.focus_active_tab(window, cx);
            }
        }
    }

    fn execute_switch_database(
        &mut self,
        connection_id: String,
        database: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching_connections.contains(&connection_id) {
            return;
        }
        if self.has_applying_tabs_for_connection(&connection_id, cx) {
            self.reject_due_to_applying(cx);
            return;
        }
        if self.has_in_flight_redis_ops_for_connection(&connection_id, cx) {
            self.reject_due_to_redis_ops(cx);
            return;
        }
        let switch_gen = self.bump_session_generation(&connection_id);
        self.sidebar_redis_filters.remove(&connection_id);
        self.set_connection_switching(&connection_id, true, switch_gen, window, cx);

        let prev_redis_state = self.sessions.iter_mut().find_map(|s| match s {
            ConnectSession::Redis {
                connection_id: cid,
                info,
                keys,
                cursor,
                has_more,
                keys_stale,
                ..
            } if cid == &connection_id => {
                let saved = (
                    info.db,
                    std::mem::take(keys),
                    *cursor,
                    *has_more,
                    *keys_stale,
                );
                *cursor = 0;
                *has_more = false;
                Some(saved)
            }
            _ => None,
        });
        if prev_redis_state.is_some() {
            self.bump_redis_shared_keys_seq(&connection_id);
            self.sync_sidebar_sessions(cx);
        }

        let is_redis_session = prev_redis_state.is_some();
        let backend = self.backend.clone();
        let cid_bg = connection_id.clone();
        let db_bg = database.clone();
        let task = TokioBridge::spawn(cx, async move {
            let res = backend.switch_database(&cid_bg, &db_bg).await;
            let observed_redis_db = match &res {
                Err(err) if is_redis_session && !err.disconnected => {
                    backend.redis_current_db(&cid_bg).await.ok()
                }
                _ => None,
            };
            Ok((res, observed_redis_db))
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.current_session_generation(&connection_id) != switch_gen {
                    return;
                }
                let settled_gen = app.bump_session_generation(&connection_id);
                let (switch_res, observed_redis_db) = match res {
                    Ok(pair) => pair,
                    Err(err) => (Err(err), None),
                };
                match switch_res {
                    Ok(session) => {
                        let label =
                            format!("{} / {}", session.profile_name(), session.db_label());
                        let is_prod = session.is_production();
                        let reconnect_required = session.reconnect_required();
                        match &session {
                            ConnectSession::Postgres { info, .. } => {
                                let next_database = Some(info.database.clone());
                                for tab in &app.tabs {
                                    if tab.connection_id == connection_id
                                        && let WorkTabContent::PgSql(ref editor) = tab.content
                                    {
                                        let next_label = label.clone();
                                        let next_db = next_database.clone();
                                        editor.update(cx, |ed, cx| {
                                            ed.on_database_switched(
                                                next_db,
                                                next_label,
                                                is_prod,
                                                settled_gen,
                                                cx,
                                            );
                                            ed.set_reconnect_required(reconnect_required, cx);
                                        });
                                    }
                                }
                                app.tabs.retain(|t| {
                                    !(t.connection_id == connection_id
                                        && matches!(t.content, WorkTabContent::PgData(_)))
                                });
                                if app
                                    .active_tab_id
                                    .as_deref()
                                    .is_some_and(|id| !app.tabs.iter().any(|t| t.id == id))
                                {
                                    app.active_tab_id = app.tabs.first().map(|t| t.id.clone());
                                }
                            }
                            ConnectSession::Redis {
                                info, databases, ..
                            } => {
                                let db = info.db;
                                let total_db_keys = info.db_size;
                                let total_db_keys_known = info.db_size_known;
                                let dbs = normalized_redis_databases(databases, db);
                                app.bump_redis_shared_keys_seq(&connection_id);
                                app.redis_shared_keys_needs_sync.remove(&connection_id);
                                app.reset_redis_key_tab_titles_for_connection(&connection_id, cx);
                                for tab in &app.tabs {
                                    if tab.connection_id == connection_id
                                        && let WorkTabContent::Redis(ref view) = tab.content
                                    {
                                        view.update(cx, |v, cx| {
                                            v.sync_db_state(
                                                db,
                                                dbs.clone(),
                                                total_db_keys,
                                                total_db_keys_known,
                                                settled_gen,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }
                            }
                        }
                        app.set_connection_switching(
                            &connection_id,
                            false,
                            settled_gen,
                            window,
                            cx,
                        );
                        app.upsert_session(session, cx);
                        app.banner = Some(WorkbenchBanner::Info(tr_fmt!("데이터베이스를 {label} 로 전환했습니다.", "Switched to {label}."
                        )));
                    }
                    Err(err) => {
                        if !err.disconnected
                            && let Some((
                                previous_db,
                                saved_keys,
                                saved_cursor,
                                saved_has_more,
                                saved_keys_stale,
                            )) = prev_redis_state
                        {
                            if let Some(actual_db) = observed_redis_db
                                && actual_db != previous_db
                            {
                                let mut dbs = (0..16).collect::<Vec<_>>();
                                if let Some(ConnectSession::Redis {
                                    info,
                                    databases,
                                    keys,
                                    cursor,
                                    has_more,
                                    keys_stale,
                                    ..
                                }) = app
                                    .sessions
                                    .iter_mut()
                                    .find(|s| s.connection_id() == connection_id)
                                {
                                    info.db = actual_db;
                                    info.db_size = 0;
                                    info.db_size_known = false;
                                    *databases = normalized_redis_databases(databases, actual_db);
                                    keys.clear();
                                    *cursor = 0;
                                    *has_more = false;
                                    *keys_stale = true;
                                    dbs = databases.clone();
                                }
                                app.bump_redis_shared_keys_seq(&connection_id);
                                app.redis_shared_keys_needs_sync
                                    .insert(connection_id.clone());
                                app.switching_connections.remove(&connection_id);
                                let switching_snapshot = app.switching_connections.clone();
                                app.sidebar.update(cx, |sb, cx| {
                                    sb.set_switching_connections(switching_snapshot, cx);
                                });
                                app.reset_redis_key_tab_titles_for_connection(&connection_id, cx);
                                let normalized_dbs = normalized_redis_databases(&dbs, actual_db);
                                let tab_err = tr_fmt!("db{actual_db} 로 전환되었으나 키 목록 조회(SCAN)에 실패했습니다: {}", "Switched to db{actual_db}, but SCAN failed. {}",
                                    err.message
                                );
                                for tab in &app.tabs {
                                    if tab.connection_id == connection_id
                                        && let WorkTabContent::Redis(ref view) = tab.content
                                    {
                                        view.update(cx, |v, cx| {
                                            v.sync_db_state_without_scan(
                                                actual_db,
                                                normalized_dbs.clone(),
                                                settled_gen,
                                                Some(tab_err.clone()),
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }
                                app.sync_sidebar_sessions(cx);
                                app.handle_backend_error(Some(&connection_id), err, cx);
                                return;
                            }
                            let mut resume_shared_sync = false;
                            if let Some(ConnectSession::Redis {
                                keys,
                                cursor,
                                has_more,
                                keys_stale,
                                ..
                            }) = app
                                .sessions
                                .iter_mut()
                                .find(|s| s.connection_id() == connection_id)
                            {
                                *keys = saved_keys;
                                *cursor = saved_cursor;
                                *has_more = saved_has_more;
                                *keys_stale = saved_keys_stale;
                                app.bump_redis_shared_keys_seq(&connection_id);
                                app.sync_sidebar_sessions(cx);
                                resume_shared_sync = !saved_keys_stale
                                    && app.redis_shared_keys_needs_sync.contains(&connection_id);
                            }
                            app.set_connection_switching(
                                &connection_id,
                                false,
                                settled_gen,
                                window,
                                cx,
                            );
                            if resume_shared_sync {
                                app.spawn_sidebar_redis_key_refresh(
                                    connection_id.clone(),
                                    previous_db,
                                    settled_gen,
                                    cx,
                                );
                            }
                            app.handle_backend_error(Some(&connection_id), err, cx);
                            return;
                        }
                        app.set_connection_switching(
                            &connection_id,
                            false,
                            settled_gen,
                            window,
                            cx,
                        );
                        app.handle_backend_error(Some(&connection_id), err, cx);
                    }
                }
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn propagate_redis_db_change_to_siblings(
        &mut self,
        connection_id: &str,
        source_entity: Option<EntityId>,
        db: i64,
        databases: Vec<i64>,
        total_db_keys: u64,
        total_db_keys_known: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settled_gen = self.bump_session_generation(connection_id);
        let normalized_dbs = normalized_redis_databases(&databases, db);
        for tab in &self.tabs {
            if tab.connection_id == connection_id
                && let WorkTabContent::Redis(ref view) = tab.content
                && source_entity.is_none_or(|src| view.entity_id() != src)
            {
                view.update(cx, |v, cx| {
                    v.sync_db_state(
                        db,
                        normalized_dbs.clone(),
                        total_db_keys,
                        total_db_keys_known,
                        settled_gen,
                        window,
                        cx,
                    );
                });
            }
        }
    }

    fn refresh_pg_session(
        &mut self,
        connection_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching_connections.contains(&connection_id) {
            return;
        }
        let expected_gen = self.current_session_generation(&connection_id);
        let backend = self.backend.clone();
        let cid_bg = connection_id.clone();
        let task = TokioBridge::spawn(cx, async move { backend.refresh(&cid_bg).await });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.current_session_generation(&connection_id) != expected_gen {
                    return;
                }
                match res {
                    Ok(refreshed) => {
                        if let Some(ConnectSession::Postgres {
                            relations,
                            databases,
                            ..
                        }) = app
                            .sessions
                            .iter_mut()
                            .find(|s| s.connection_id() == connection_id)
                        {
                            *relations = refreshed
                                .relations
                                .into_iter()
                                .map(PgRelation::from)
                                .collect();
                            *databases = refreshed.databases;
                        }
                        app.sync_sidebar_sessions(cx);
                        for tab in &app.tabs {
                            if tab.connection_id == connection_id
                                && let WorkTabContent::PgSql(ref editor) = tab.content
                            {
                                editor.update(cx, |ed, cx| ed.refresh_schema_catalog(cx));
                            }
                        }
                        app.banner = Some(WorkbenchBanner::Info(
                            tr!(
                                "데이터베이스 스키마 목록을 새로고침했습니다.",
                                "Refreshed database schemas."
                            )
                            .into(),
                        ));
                        cx.notify();
                    }
                    Err(err) => {
                        app.handle_backend_error(Some(&connection_id), err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn scan_redis_sidebar(
        &mut self,
        connection_id: String,
        pattern: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching_connections.contains(&connection_id) {
            return;
        }
        let Some(db) = self.sessions.iter().find_map(|s| match s {
            ConnectSession::Redis {
                connection_id: cid,
                info,
                ..
            } if cid == &connection_id => Some(info.db),
            _ => None,
        }) else {
            return;
        };
        let expected_gen = self.current_session_generation(&connection_id);
        let trimmed = pattern.trim();
        let effective_pattern = if trimmed.is_empty() {
            "*".to_string()
        } else {
            trimmed.to_string()
        };
        let is_unfiltered = effective_pattern == "*";
        if is_unfiltered {
            self.sidebar_redis_filters.remove(&connection_id);
            let next_filter_seq = self
                .sidebar_redis_filter_seq
                .get(&connection_id)
                .copied()
                .unwrap_or(0)
                .wrapping_add(1);
            self.sidebar_redis_filter_seq
                .insert(connection_id.clone(), next_filter_seq);
        }
        let filter_req_seq = if is_unfiltered {
            0
        } else {
            let next = self
                .sidebar_redis_filter_seq
                .get(&connection_id)
                .copied()
                .unwrap_or(0)
                .wrapping_add(1);
            self.sidebar_redis_filter_seq
                .insert(connection_id.clone(), next);
            next
        };
        let shared_scan_seq = self
            .redis_shared_keys_counter(&connection_id)
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let db_size_seq = self
            .redis_shared_db_size_counter(&connection_id)
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        if is_unfiltered {
            self.record_redis_shared_keys_in_flight(
                &connection_id,
                db,
                expected_gen,
                shared_scan_seq,
            );
        }
        let backend = self.backend.clone();
        let cid_bg = connection_id.clone();
        let pat_bg = effective_pattern.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .redis_scan(&cid_bg, Some(&pat_bg), Some(0), Some(200))
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.current_session_generation(&connection_id) != expected_gen {
                    return;
                }
                match res {
                    Ok(page) => {
                        if is_unfiltered {
                            app.apply_shared_redis_keys_success(
                                &connection_id,
                                db,
                                expected_gen,
                                shared_scan_seq,
                                db_size_seq,
                                page.keys,
                                page.cursor,
                                page.has_more,
                                page.total_db_keys,
                                page.total_db_keys_known,
                                cx,
                            );
                        } else {
                            let latest_filter_seq = app
                                .sidebar_redis_filter_seq
                                .get(&connection_id)
                                .copied()
                                .unwrap_or(0);
                            if filter_req_seq != latest_filter_seq {
                                return;
                            }
                            let applied_db_size_seq = app
                                .redis_shared_db_size_applied_seq
                                .get(&connection_id)
                                .copied()
                                .unwrap_or(0);
                            let mut advance_db_size = false;
                            if let Some(ConnectSession::Redis { info, .. }) = app
                                .sessions
                                .iter_mut()
                                .find(|s| s.connection_id() == connection_id)
                                && info.db == db
                            {
                                if page.total_db_keys_known && db_size_seq > applied_db_size_seq {
                                    info.db_size = page.total_db_keys;
                                    info.db_size_known = true;
                                    advance_db_size = true;
                                }
                                app.sidebar_redis_filters.insert(
                                    connection_id.clone(),
                                    SidebarRedisFilterState {
                                        pattern: effective_pattern.clone(),
                                        db,
                                        keys: page.keys,
                                        cursor: page.cursor,
                                        has_more: page.has_more,
                                    },
                                );
                            }
                            if advance_db_size {
                                app.redis_shared_db_size_applied_seq
                                    .insert(connection_id.clone(), db_size_seq);
                            }
                            app.sync_sidebar_sessions(cx);
                            cx.notify();
                        }
                    }
                    Err(err) => {
                        if is_unfiltered {
                            app.apply_shared_redis_keys_failure(
                                &connection_id,
                                db,
                                expected_gen,
                                shared_scan_seq,
                                cx,
                            );
                        }
                        app.handle_backend_error(Some(&connection_id), err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn scan_redis_sidebar_more(
        &mut self,
        connection_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching_connections.contains(&connection_id) {
            return;
        }
        let Some((db, session_cursor, session_has_more)) = self.sessions.iter().find_map(|s| {
            match s {
                ConnectSession::Redis {
                    connection_id: cid,
                    info,
                    cursor,
                    has_more,
                    keys_stale,
                    ..
                } if cid == &connection_id && !*keys_stale => Some((info.db, *cursor, *has_more)),
                _ => None,
            }
        }) else {
            return;
        };
        let expected_gen = self.current_session_generation(&connection_id);
        let active_filter = self
            .sidebar_redis_filters
            .get(&connection_id)
            .filter(|f| f.db == db)
            .cloned();
        let (pattern, cursor, has_more, is_filtered) = match active_filter {
            Some(ref state) => (state.pattern.clone(), state.cursor, state.has_more, true),
            None => ("*".to_string(), session_cursor, session_has_more, false),
        };
        if !has_more || cursor == 0 {
            return;
        }
        let filter_req_seq = if is_filtered {
            let next = self
                .sidebar_redis_filter_seq
                .get(&connection_id)
                .copied()
                .unwrap_or(0)
                .wrapping_add(1);
            self.sidebar_redis_filter_seq
                .insert(connection_id.clone(), next);
            next
        } else {
            0
        };
        let db_size_seq = self
            .redis_shared_db_size_counter(&connection_id)
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let backend = self.backend.clone();
        let cid_bg = connection_id.clone();
        let pat_bg = pattern.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .redis_scan_in_db(&cid_bg, Some(db), Some(&pat_bg), Some(cursor), Some(200))
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.current_session_generation(&connection_id) != expected_gen {
                    return;
                }
                match res {
                    Ok(page) => {
                        let applied_db_size_seq = app
                            .redis_shared_db_size_applied_seq
                            .get(&connection_id)
                            .copied()
                            .unwrap_or(0);
                        let mut advance_db_size = false;
                        if is_filtered {
                            let latest_filter_seq = app
                                .sidebar_redis_filter_seq
                                .get(&connection_id)
                                .copied()
                                .unwrap_or(0);
                            if filter_req_seq != latest_filter_seq {
                                return;
                            }
                            if let Some(state) = app.sidebar_redis_filters.get_mut(&connection_id)
                                && state.db == db
                            {
                                let mut seen: HashSet<String> =
                                    state.keys.iter().map(|k| k.key.clone()).collect();
                                for entry in page.keys {
                                    if seen.insert(entry.key.clone()) {
                                        state.keys.push(entry);
                                    }
                                }
                                state.cursor = page.cursor;
                                state.has_more = page.has_more;
                            }
                            if page.total_db_keys_known
                                && db_size_seq > applied_db_size_seq
                                && let Some(ConnectSession::Redis { info, .. }) = app
                                    .sessions
                                    .iter_mut()
                                    .find(|s| s.connection_id() == connection_id)
                                && info.db == db
                            {
                                info.db_size = page.total_db_keys;
                                info.db_size_known = true;
                                advance_db_size = true;
                            }
                        } else if let Some(ConnectSession::Redis {
                            info,
                            keys,
                            cursor: sess_cursor,
                            has_more: sess_has_more,
                            ..
                        }) = app
                            .sessions
                            .iter_mut()
                            .find(|s| s.connection_id() == connection_id)
                            && info.db == db
                        {
                            let mut seen: HashSet<String> =
                                keys.iter().map(|k| k.key.clone()).collect();
                            for entry in page.keys {
                                if seen.insert(entry.key.clone()) {
                                    keys.push(entry);
                                }
                            }
                            *sess_cursor = page.cursor;
                            *sess_has_more = page.has_more;
                            if page.total_db_keys_known && db_size_seq > applied_db_size_seq {
                                info.db_size = page.total_db_keys;
                                info.db_size_known = true;
                                advance_db_size = true;
                            }
                        }
                        if advance_db_size {
                            app.redis_shared_db_size_applied_seq
                                .insert(connection_id.clone(), db_size_seq);
                        }
                        app.sync_sidebar_sessions(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        app.handle_backend_error(Some(&connection_id), err, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn rebind_pg_sql_tab(
        &mut self,
        editor_entity_id: EntityId,
        target_connection_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some((
            target_profile_id,
            target_database,
            target_label,
            is_production,
            reconnect_required,
        )) = self.sessions.iter().find_map(|s| match s {
            ConnectSession::Postgres {
                connection_id,
                profile_id,
                profile_name,
                is_production,
                reconnect_required,
                info,
                ..
            } if connection_id == target_connection_id => Some((
                profile_id.clone(),
                Some(info.database.clone()),
                format!("{profile_name} / {}", info.database),
                *is_production,
                *reconnect_required,
            )),
            _ => None,
        })
        else {
            self.banner = Some(WorkbenchBanner::Warning(
                tr!(
                    "선택한 PostgreSQL 연결이 더 이상 활성 상태가 아닙니다.",
                    "The selected PostgreSQL connection is no longer active."
                )
                .into(),
            ));
            cx.notify();
            return;
        };

        let session_gen = self.current_session_generation(target_connection_id);
        let switching = self.switching_connections.contains(target_connection_id);
        for tab in &mut self.tabs {
            if let WorkTabContent::PgSql(ref editor) = tab.content
                && editor.entity_id() == editor_entity_id
            {
                tab.connection_id = target_connection_id.to_owned();
                tab.profile_id = target_profile_id.clone();
                let next_cid = target_connection_id.to_owned();
                let next_db = target_database.clone();
                let next_label = target_label.clone();
                editor.update(cx, |ed, cx| {
                    ed.reconnect_to_session(
                        next_cid,
                        next_db,
                        next_label,
                        is_production,
                        reconnect_required,
                        session_gen,
                        cx,
                    );
                    if switching {
                        ed.set_db_switching(true, session_gen, cx);
                    }
                });
                self.banner = Some(WorkbenchBanner::Info(tr_fmt!(
                    "SQL 탭을 '{target_label}' 연결에 다시 연결했습니다. 준비되면 ⌘Enter로 실행하세요.",
                    "Reconnected SQL tab to '{target_label}'. Press ⌘Enter when ready."
                )));
                cx.notify();
                return;
            }
        }
    }

    fn handle_sidebar_event(
        &mut self,
        event: SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::OpenNewConnection => {
                self.open_connect_modal(None, window, cx);
            }
            SidebarEvent::EditProfile(profile) => {
                self.open_connect_modal(Some(*profile), window, cx);
            }
            SidebarEvent::DeleteProfile(profile) => {
                self.request_delete_profile(*profile, cx);
            }
            SidebarEvent::CreateFolder(name) => {
                let backend = self.backend.clone();
                let task = TokioBridge::spawn(cx, async move {
                    backend
                        .save_connection_folder(SaveFolderInput {
                            id: None,
                            name,
                            collapsed: Some(false),
                        })
                        .await
                });
                cx.spawn_in(window, async move |this, cx| {
                    let res = task.await;
                    let _ = this.update_in(cx, |app, window, cx| match res {
                        Ok(folder) => {
                            app.banner = Some(WorkbenchBanner::Info(tr_fmt!(
                                "폴더 '{}'을(를) 생성했습니다.",
                                "Created folder '{}'.",
                                folder.name
                            )));
                            app.reload_workspace_layout(window, cx);
                        }
                        Err(err) => {
                            app.handle_backend_error(None, err, cx);
                        }
                    });
                })
                .detach();
            }
            SidebarEvent::DeleteFolder(folder_id) => {
                let backend = self.backend.clone();
                let task = TokioBridge::spawn(cx, async move {
                    backend.delete_connection_folder(&folder_id).await
                });
                cx.spawn_in(window, async move |this, cx| {
                    let res = task.await;
                    let _ = this.update_in(cx, |app, _, cx| match res {
                        Ok(layout) => {
                            app.folders = layout.folders.clone();
                            app.profiles = layout.profiles.clone();
                            app.sidebar.update(cx, |sb, cx| {
                                sb.set_layout(layout.folders, layout.profiles, cx);
                            });
                            app.banner = Some(WorkbenchBanner::Info(
                                tr!(
                                    "폴더를 삭제했습니다 (하위 연결은 루트로 이동됨).",
                                    "Removed folder and moved its connections to the root."
                                )
                                .into(),
                            ));
                            cx.notify();
                        }
                        Err(err) => {
                            app.handle_backend_error(None, err, cx);
                        }
                    });
                })
                .detach();
            }
            SidebarEvent::ConnectProfile(profile_id) => {
                self.connect_saved_profile(profile_id, window, cx);
            }
            SidebarEvent::DisconnectSession(connection_id) => {
                self.request_disconnect_session(&connection_id, cx);
            }
            SidebarEvent::RefreshSession(connection_id) => {
                self.refresh_pg_session(connection_id, window, cx);
            }
            SidebarEvent::SwitchDatabase {
                connection_id,
                database,
            } => {
                self.request_switch_database(connection_id, database, window, cx);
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
                self.focus_active_tab(window, cx);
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
            SidebarEvent::ScanRedis {
                connection_id,
                pattern,
            } => {
                self.scan_redis_sidebar(connection_id, pattern, window, cx);
            }
            SidebarEvent::LoadMoreRedisKeys { connection_id } => {
                self.scan_redis_sidebar_more(connection_id, window, cx);
            }
        }
    }

    fn upsert_session(&mut self, session: ConnectSession, cx: &mut Context<Self>) {
        if let ConnectSession::Redis {
            ref connection_id,
            keys_stale,
            ..
        } = session
            && !keys_stale
        {
            self.redis_shared_keys_needs_sync.remove(connection_id);
        }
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

    fn pg_rebind_targets(&self) -> Vec<PgRebindTarget> {
        self.sessions
            .iter()
            .filter_map(|s| match s {
                ConnectSession::Postgres {
                    connection_id,
                    profile_name,
                    is_production,
                    reconnect_required,
                    info,
                    ..
                } => Some(PgRebindTarget {
                    connection_id: connection_id.clone(),
                    label: format!("{profile_name} / {}", info.database),
                    is_production: *is_production,
                    reconnect_required: *reconnect_required,
                }),
                ConnectSession::Redis { .. } => None,
            })
            .collect()
    }

    fn sync_pg_sql_rebind_targets(&self, cx: &mut Context<Self>) {
        let targets = self.pg_rebind_targets();
        for tab in &self.tabs {
            if let WorkTabContent::PgSql(ref editor) = tab.content {
                editor.update(cx, |ed, cx| {
                    ed.set_available_pg_targets(targets.clone(), cx);
                });
            }
        }
    }

    fn sync_sidebar_sessions(&mut self, cx: &mut Context<Self>) {
        let sessions = self.sessions.clone();
        let filtered_results = self.sidebar_redis_filters.clone();
        self.sidebar.update(cx, |sb, cx| {
            sb.set_sessions(sessions, cx);
            sb.set_redis_filtered_results(filtered_results, cx);
        });
        if let Some(modal) = self.connect_modal.clone() {
            let updated = modal
                .read(cx)
                .editing_profile_id()
                .and_then(|pid| self.primary_session_for_profile(pid))
                .map(ConnectedSessionBannerInfo::from_session);
            modal.update(cx, |m, cx| m.set_connected_session(updated, cx));
        }
        self.sync_pg_sql_rebind_targets(cx);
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
        self.open_pg_target(
            connection_id,
            schema,
            table,
            kind,
            demo_dirty_on_load,
            vec![],
            None,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_pg_target(
        &mut self,
        connection_id: &str,
        schema: &str,
        table: &str,
        kind: &str,
        demo_dirty_on_load: bool,
        filters: Vec<crate::backend::PgTableFilterInput>,
        initial_where: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let resolved_where = initial_where
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!filters.is_empty()).then(|| {
                    crate::ui::pg_data_grid::format_filters_to_where(&filters)
                })
            });
        let (target, title) = Self::pg_table_tab_target_and_title(
            connection_id,
            schema,
            table,
            resolved_where.as_deref(),
        );
        if let Some(existing) = self
            .tabs
            .iter()
            .find(|t| t.sidebar_target.as_deref() == Some(&target))
        {
            return existing.id.clone();
        }
        let id = self.next_id("pg-data");
        let (profile_id, expected_database, is_production, accent_hex, reconnect_required, resolved_kind) =
            self.sessions
                .iter()
                .find(|s| s.connection_id() == connection_id)
                .map(|s| {
                    let (db, rel_kind) = match s {
                        ConnectSession::Postgres {
                            info, relations, ..
                        } => {
                            let found_kind = relations
                                .iter()
                                .find(|r| r.schema == schema && r.name == table)
                                .map(|r| r.kind.clone());
                            (Some(info.database.clone()), found_kind)
                        }
                        ConnectSession::Redis { .. } => (None, None),
                    };
                    (
                        s.profile_id().map(str::to_owned),
                        db,
                        s.is_production(),
                        s.accent_hex(),
                        s.reconnect_required(),
                        rel_kind.unwrap_or_else(|| kind.to_string()),
                    )
                })
                .unwrap_or_else(|| {
                    (
                        None,
                        None,
                        false,
                        default_accent_for_engine(EngineKind::Postgres, false),
                        false,
                        kind.to_string(),
                    )
                });
        let backend = self.backend.clone();
        let switching = self.switching_connections.contains(connection_id);
        let session_gen = self.current_session_generation(connection_id);
        let where_for_grid = resolved_where.clone();
        let kind_for_grid = resolved_kind.clone();
        let view = cx.new(|cx| {
            let mut grid = PgDataGridView::new_with_session_state(
                backend,
                connection_id.to_string(),
                expected_database,
                is_production,
                accent_hex,
                schema.to_string(),
                table.to_string(),
                kind_for_grid,
                demo_dirty_on_load,
                switching,
                session_gen,
                filters,
                where_for_grid,
                window,
                cx,
            );
            if reconnect_required {
                grid.set_reconnect_required(true, cx);
            }
            grid
        });
        let tab_id_for_sub = id.clone();
        let conn_id_for_sub = connection_id.to_string();
        let schema_for_sub = schema.to_string();
        let table_for_sub = table.to_string();
        self._subscriptions.push(cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &PgDataGridEvent, window, cx| match event.clone() {
                PgDataGridEvent::BackendError {
                    connection_id,
                    error,
                } => {
                    this.handle_backend_error(Some(&connection_id), error, cx);
                }
                PgDataGridEvent::Related {
                    connection_id,
                    schema,
                    table,
                    filters,
                    where_clause,
                } => {
                    let id = this.open_pg_target(
                        &connection_id,
                        &schema,
                        &table,
                        "table",
                        false,
                        filters,
                        where_clause,
                        window,
                        cx,
                    );
                    this.select_tab(&id, cx);
                    this.focus_active_tab(window, cx);
                }
                PgDataGridEvent::OpenInSqlTab { connection_id, sql } => {
                    let tab_id = this.open_pg_sql_tab(&connection_id, window, cx);
                    if let Some(WorkTabContent::PgSql(editor)) = this
                        .tabs
                        .iter()
                        .find(|t| t.id == tab_id)
                        .map(|t| &t.content)
                    {
                        editor.update(cx, |ed, cx| ed.set_sql_text(&sql, window, cx));
                    }
                    this.select_tab(&tab_id, cx);
                    this.focus_active_tab(window, cx);
                }
                PgDataGridEvent::FilterChanged { where_clause } => {
                    let (new_target, new_title) = Self::pg_table_tab_target_and_title(
                        &conn_id_for_sub,
                        &schema_for_sub,
                        &table_for_sub,
                        where_clause.as_deref(),
                    );
                    if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id_for_sub) {
                        tab.sidebar_target = Some(new_target.clone());
                        tab.title = new_title;
                    }
                    if this.active_tab_id.as_deref() == Some(tab_id_for_sub.as_str()) {
                        this.sidebar.update(cx, |sb, cx| {
                            sb.set_active_target(Some(new_target), cx);
                        });
                    }
                    cx.notify();
                }
            },
        ));
        let badge = if resolved_kind == "view" { "V" } else { "T" };
        self.tabs.push(WorkTab {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            profile_id,
            engine: EngineKind::Postgres,
            badge,
            title,
            sidebar_target: Some(target),
            content: WorkTabContent::PgData(view),
        });
        id
    }

    fn pg_table_tab_target_and_title(
        connection_id: &str,
        schema: &str,
        table: &str,
        where_clause: Option<&str>,
    ) -> (String, String) {
        let normalized_where = where_clause
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut target = format!("pg:{connection_id}:{schema}.{table}");
        if let Some(where_sql) = normalized_where {
            target.push_str(&format!(":where:{where_sql}"));
        }
        let title = match normalized_where {
            Some(w) => {
                let compact = if w.chars().count() > 24 {
                    format!("{}…", w.chars().take(23).collect::<String>())
                } else {
                    w.to_owned()
                };
                format!("{table} ({compact})")
            }
            None => table.to_string(),
        };
        (target, title)
    }

    fn pg_seed_catalog_for_connection(
        &self,
        connection_id: &str,
    ) -> Option<crate::backend::PgSchemaCatalog> {
        self.sessions.iter().find_map(|s| match s {
            ConnectSession::Postgres {
                connection_id: cid,
                info,
                relations,
                ..
            } if cid == connection_id => {
                let server_version = (!info.server_version.trim().is_empty())
                    .then(|| info.server_version.clone());
                let server_version_num = server_version
                    .as_deref()
                    .and_then(dbgate_core::parse_pg_version_num);
                let mut schemas: Vec<String> = Vec::new();
                let mut seen_schemas: HashSet<&str> = HashSet::new();
                let mut catalog_rels = Vec::with_capacity(relations.len());
                for rel in relations {
                    if seen_schemas.insert(rel.schema.as_str()) {
                        schemas.push(rel.schema.clone());
                    }
                    catalog_rels.push(crate::backend::PgCatalogRelation {
                        schema: rel.schema.clone(),
                        name: rel.name.clone(),
                        kind: rel.kind.clone(),
                        columns: Vec::new(),
                    });
                }
                Some(crate::backend::PgSchemaCatalog {
                    server_version,
                    server_version_num,
                    schemas,
                    relations: catalog_rels,
                    keywords: Vec::new(),
                    functions: Vec::new(),
                })
            }
            _ => None,
        })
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
        let (profile_id, expected_database, target_label, is_prod, reconnect_required) = self
            .sessions
            .iter()
            .find(|s| s.connection_id() == connection_id)
            .map(|s| {
                let db = match s {
                    ConnectSession::Postgres { info, .. } => Some(info.database.clone()),
                    ConnectSession::Redis { .. } => None,
                };
                (
                    s.profile_id().map(str::to_owned),
                    db,
                    format!("{} / {}", s.profile_name(), s.db_label()),
                    s.is_production(),
                    s.reconnect_required(),
                )
            })
            .unwrap_or_else(|| (None, None, "Postgres".into(), false, false));

        let backend = self.backend.clone();
        let switching = self.switching_connections.contains(connection_id);
        let session_gen = self.current_session_generation(connection_id);
        let rebind_targets = self.pg_rebind_targets();
        let seed_catalog = self.pg_seed_catalog_for_connection(connection_id);
        let view = cx.new(|cx| {
            let mut ed = PgSqlEditorView::new_with_session_state(
                backend,
                connection_id.to_string(),
                expected_database,
                target_label,
                is_prod,
                switching,
                session_gen,
                window,
                cx,
            );
            if let Some(seed) = seed_catalog {
                ed.seed_schema_catalog(seed, cx);
            }
            ed.set_available_pg_targets(rebind_targets, cx);
            if reconnect_required {
                ed.set_reconnect_required(true, cx);
            }
            ed
        });
        self._subscriptions.push(cx.subscribe(
            &view,
            |this, emitter, event: &PgSqlEditorEvent, cx| match event.clone() {
                PgSqlEditorEvent::BackendError {
                    connection_id,
                    error,
                } => {
                    this.handle_backend_error(Some(&connection_id), error, cx);
                }
                PgSqlEditorEvent::RequestRebindSession {
                    target_connection_id,
                } => {
                    this.rebind_pg_sql_tab(emitter.entity_id(), &target_connection_id, cx);
                }
            },
        ));
        self.tabs.push(WorkTab {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            profile_id,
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
                t.connection_id == connection_id
                    && t.badge == "KEY"
                    && matches!(t.content, WorkTabContent::Redis(_))
            })
        {
            if let Some(k) = key.clone() {
                let mut switched_immediately = false;
                if let WorkTabContent::Redis(ref view) = existing.content {
                    let v = view.read(cx);
                    switched_immediately = !v.has_unsaved_draft(cx)
                        && !v.is_db_switching()
                        && !v.is_disconnected()
                        && !v.is_mutating();
                    view.update(cx, |v, cx| v.select_key(k.clone(), window, cx));
                }
                if switched_immediately {
                    existing.title = tr_fmt!("키 {k}", "Key {k}");
                    existing.sidebar_target = Some(format!("redis:{connection_id}:{k}"));
                }
            }
            return existing.id.clone();
        }

        let (
            profile_id,
            is_production,
            accent_hex,
            reconnect_required,
            current_db,
            databases,
            initial_total_db_keys,
            initial_total_db_keys_known,
        ) = self
            .sessions
            .iter()
            .find_map(|s| match s {
                ConnectSession::Redis {
                    connection_id: cid,
                    profile_id,
                    is_production,
                    accent_hex,
                    reconnect_required,
                    info,
                    databases,
                    ..
                } if cid == connection_id => Some((
                    profile_id.clone(),
                    *is_production,
                    *accent_hex,
                    *reconnect_required,
                    info.db,
                    databases.clone(),
                    info.db_size,
                    info.db_size_known,
                )),
                _ => None,
            })
            .unwrap_or_else(|| {
                (
                    None,
                    false,
                    default_accent_for_engine(EngineKind::Redis, false),
                    false,
                    0,
                    (0..16).collect(),
                    0,
                    false,
                )
            });

        let console_num = self.tabs.iter().filter(|t| t.badge == "CLI").count() + 1;
        let id = self.next_id("redis");
        let backend = self.backend.clone();
        let title = match (&mode, &key) {
            (RedisViewMode::Console, _) => tr_fmt!("콘솔 {console_num}", "Console {console_num}"),
            (RedisViewMode::KeyBrowser, Some(k)) => tr_fmt!("키 {k}", "Key {k}"),
            (RedisViewMode::KeyBrowser, None) => {
                tr!("Redis 키 브라우저", "Redis key browser").to_string()
            }
        };
        let sidebar_target = key.as_ref().map(|k| format!("redis:{connection_id}:{k}"));
        let switching = self.switching_connections.contains(connection_id);
        let session_gen = self.current_session_generation(connection_id);
        let shared_keys_issued_seq = self.redis_shared_keys_counter(connection_id);
        let shared_keys_db_size_issued_seq = self.redis_shared_db_size_counter(connection_id);
        let view = cx.new(|cx| {
            let mut browser = RedisBrowserView::new_with_session_state(
                backend,
                connection_id.to_string(),
                is_production,
                accent_hex,
                current_db,
                databases,
                initial_total_db_keys,
                initial_total_db_keys_known,
                mode,
                key,
                switching,
                session_gen,
                shared_keys_issued_seq,
                shared_keys_db_size_issued_seq,
                window,
                cx,
            );
            if reconnect_required {
                browser.set_reconnect_required(true, cx);
            }
            browser
        });
        if let Some(seq) = view.read(cx).in_flight_unfiltered_scan_seq() {
            self.record_redis_shared_keys_in_flight(connection_id, current_db, session_gen, seq);
        }
        self._subscriptions.push(cx.subscribe_in(
            &view,
            window,
            |this, emitter, event: &RedisBrowserEvent, window, cx| match event.clone() {
                RedisBrowserEvent::BackendError {
                    connection_id,
                    error,
                } => {
                    this.handle_backend_error(Some(&connection_id), error, cx);
                }
                RedisBrowserEvent::SessionUpdated(session) => {
                    let source_id = emitter.entity_id();
                    if let ConnectSession::Redis {
                        ref connection_id,
                        ref info,
                        ref databases,
                        ..
                    } = *session
                    {
                        this.bump_redis_shared_keys_seq(connection_id);
                        this.propagate_redis_db_change_to_siblings(
                            connection_id,
                            Some(source_id),
                            info.db,
                            databases.clone(),
                            info.db_size,
                            info.db_size_known,
                            window,
                            cx,
                        );
                    }
                    this.upsert_session(*session, cx);
                }
                RedisBrowserEvent::ConsoleDbChanged { connection_id, db } => {
                    let settled_gen = this.bump_session_generation(&connection_id);
                    this.reconcile_redis_db_after_console(
                        &connection_id,
                        db,
                        settled_gen,
                        window,
                        cx,
                    );
                }
                RedisBrowserEvent::SelectedKeyChanged { key } => {
                    let source_id = emitter.entity_id();
                    let mut active_target_to_sync: Option<Option<String>> = None;
                    if let Some(tab) = this.tabs.iter_mut().find(|t| {
                        matches!(&t.content, WorkTabContent::Redis(v) if v.entity_id() == source_id)
                    }) {
                        let next_target = Some(format!("redis:{}:{key}", tab.connection_id));
                        if tab.badge == "KEY" {
                            tab.title = tr_fmt!("키 {key}", "Key {key}");
                        }
                        tab.sidebar_target = next_target.clone();
                        if this.active_tab_id.as_deref() == Some(tab.id.as_str()) {
                            active_target_to_sync = Some(next_target);
                        }
                    }
                    if let Some(target) = active_target_to_sync {
                        this.sidebar.update(cx, |sb, cx| {
                            sb.set_active_target(target, cx);
                        });
                    }
                    cx.notify();
                }
                RedisBrowserEvent::RequestSwitchDatabase { connection_id, db } => {
                    this.request_switch_database(connection_id, db.to_string(), window, cx);
                }
                RedisBrowserEvent::RequestConsoleExecution {
                    connection_id,
                    script,
                } => {
                    let source_id = emitter.entity_id();
                    if let Some(tab_id) = this.tabs.iter().find_map(|t| match &t.content {
                        WorkTabContent::Redis(v) if v.entity_id() == source_id => {
                            Some(t.id.clone())
                        }
                        _ => None,
                    }) {
                        this.request_redis_console_execution(
                            tab_id,
                            connection_id,
                            script,
                            window,
                            cx,
                        );
                    }
                }
                RedisBrowserEvent::KeysRefreshed {
                    connection_id,
                    db,
                    keys,
                    cursor,
                    has_more,
                    total_db_keys,
                    total_db_keys_known,
                    generation,
                    shared_scan_seq,
                    db_size_seq,
                } => {
                    this.apply_shared_redis_keys_success(
                        &connection_id,
                        db,
                        generation,
                        shared_scan_seq,
                        db_size_seq,
                        keys,
                        cursor,
                        has_more,
                        total_db_keys,
                        total_db_keys_known,
                        cx,
                    );
                }
                RedisBrowserEvent::KeysRefreshFailed {
                    connection_id,
                    db,
                    generation,
                    shared_scan_seq,
                } => {
                    this.apply_shared_redis_keys_failure(
                        &connection_id,
                        db,
                        generation,
                        shared_scan_seq,
                        cx,
                    );
                }
                RedisBrowserEvent::UnfilteredScanStarted {
                    connection_id,
                    db,
                    generation,
                    shared_scan_seq,
                } => {
                    let source_id = emitter.entity_id();
                    let tab_alive = this.tabs.iter().any(|t| {
                        matches!(&t.content, WorkTabContent::Redis(v) if v.entity_id() == source_id)
                    });
                    if tab_alive {
                        this.record_redis_shared_keys_in_flight(
                            &connection_id,
                            db,
                            generation,
                            shared_scan_seq,
                        );
                    }
                }
                RedisBrowserEvent::UnfilteredScanCancelled {
                    connection_id,
                    db,
                    generation,
                    shared_scan_seq,
                } => {
                    this.handle_redis_unfiltered_scan_cancelled(
                        &connection_id,
                        db,
                        generation,
                        shared_scan_seq,
                        cx,
                    );
                }
                RedisBrowserEvent::FilteredScanSucceeded {
                    connection_id,
                    db,
                    total_db_keys,
                    total_db_keys_known,
                    generation,
                    db_size_seq,
                } => {
                    if this.current_session_generation(&connection_id) == generation {
                        let applied_db_size_seq = this
                            .redis_shared_db_size_applied_seq
                            .get(&connection_id)
                            .copied()
                            .unwrap_or(0);
                        if total_db_keys_known
                            && db_size_seq > applied_db_size_seq
                            && let Some(ConnectSession::Redis { info, .. }) = this
                                .sessions
                                .iter_mut()
                                .find(|s| s.connection_id() == connection_id)
                            && info.db == db
                        {
                            let changed = info.db_size != total_db_keys || !info.db_size_known;
                            info.db_size = total_db_keys;
                            info.db_size_known = true;
                            this.redis_shared_db_size_applied_seq
                                .insert(connection_id.clone(), db_size_seq);
                            if changed {
                                this.sync_sidebar_sessions(cx);
                                cx.notify();
                            }
                        }
                        if !this
                            .redis_shared_keys_in_flight_seq
                            .contains_key(&connection_id)
                        {
                            let needs_sync =
                                this.redis_shared_keys_needs_sync.contains(&connection_id);
                            let needs_recovery = this.sessions.iter().any(|s| match s {
                                ConnectSession::Redis {
                                    connection_id: cid,
                                    info,
                                    keys_stale,
                                    ..
                                } => {
                                    cid == &connection_id
                                        && info.db == db
                                        && (*keys_stale || needs_sync)
                                }
                                _ => false,
                            });
                            if needs_recovery {
                                this.spawn_sidebar_redis_key_refresh(
                                    connection_id,
                                    db,
                                    generation,
                                    cx,
                                );
                            }
                        }
                    }
                }
                RedisBrowserEvent::DbSizeObserved {
                    connection_id,
                    db,
                    total_db_keys,
                    generation,
                    db_size_seq,
                } => {
                    if this.current_session_generation(&connection_id) == generation {
                        let applied_db_size_seq = this
                            .redis_shared_db_size_applied_seq
                            .get(&connection_id)
                            .copied()
                            .unwrap_or(0);
                        if db_size_seq > applied_db_size_seq
                            && let Some(ConnectSession::Redis { info, .. }) = this
                                .sessions
                                .iter_mut()
                                .find(|s| s.connection_id() == connection_id)
                            && info.db == db
                        {
                            let changed = info.db_size != total_db_keys || !info.db_size_known;
                            info.db_size = total_db_keys;
                            info.db_size_known = true;
                            this.redis_shared_db_size_applied_seq
                                .insert(connection_id.clone(), db_size_seq);
                            if changed {
                                this.sync_sidebar_sessions(cx);
                                cx.notify();
                            }
                        }
                    }
                }
                RedisBrowserEvent::KeyMutated {
                    connection_id,
                    db,
                    key,
                    detail,
                    generation,
                    shared_scan_seq,
                    db_size_seq,
                } => {
                    if this.current_session_generation(&connection_id) == generation {
                        this.clear_redis_shared_keys_in_flight_if_settled(
                            &connection_id,
                            shared_scan_seq,
                        );
                        let applied_seq = this
                            .redis_shared_keys_applied_seq
                            .get(&connection_id)
                            .copied()
                            .unwrap_or(0);
                        let applied_db_size_seq = this
                            .redis_shared_db_size_applied_seq
                            .get(&connection_id)
                            .copied()
                            .unwrap_or(0);
                        let should_apply_keys = shared_scan_seq > applied_seq;
                        let should_advance_db_size = db_size_seq > applied_db_size_seq;
                        let detail_missing = detail.is_none();
                        if should_apply_keys || should_advance_db_size {
                            let mut matched_session = false;
                            let mut updated = false;
                            if let Some(ConnectSession::Redis {
                                info,
                                keys: sess_keys,
                                keys_stale,
                                ..
                            }) = this
                                .sessions
                                .iter_mut()
                                .find(|s| s.connection_id() == connection_id)
                                && info.db == db
                            {
                                matched_session = true;
                                if should_apply_keys {
                                    match detail {
                                        Some(state) => {
                                            if !state.exists {
                                                let prev_len = sess_keys.len();
                                                sess_keys.retain(|entry| entry.key != key);
                                                let removed =
                                                    prev_len.saturating_sub(sess_keys.len()) as u64;
                                                if removed > 0 {
                                                    if should_advance_db_size && info.db_size_known
                                                    {
                                                        info.db_size =
                                                            info.db_size.saturating_sub(removed);
                                                    }
                                                    updated = true;
                                                }
                                            } else if let Some(entry) =
                                                sess_keys.iter_mut().find(|entry| entry.key == key)
                                                && (entry.key_type != state.key_type
                                                    || entry.ttl_seconds != state.ttl_seconds)
                                            {
                                                entry.key_type = state.key_type;
                                                entry.ttl_seconds = state.ttl_seconds;
                                                updated = true;
                                            }
                                        }
                                        None => {
                                            *keys_stale = true;
                                            updated = true;
                                        }
                                    }
                                }
                            }
                            if matched_session {
                                if should_apply_keys {
                                    this.redis_shared_keys_applied_seq
                                        .insert(connection_id.clone(), shared_scan_seq);
                                    if detail_missing {
                                        this.redis_shared_keys_needs_sync
                                            .insert(connection_id.clone());
                                    }
                                }
                                if should_advance_db_size {
                                    this.redis_shared_db_size_applied_seq
                                        .insert(connection_id.clone(), db_size_seq);
                                }
                                if updated {
                                    this.sync_sidebar_sessions(cx);
                                    cx.notify();
                                }
                            }
                        }
                    }
                }
            },
        ));
        self.tabs.push(WorkTab {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            profile_id,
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

    fn focus_active_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .tabs
            .iter()
            .find(|tab| Some(&tab.id) == self.active_tab_id.as_ref())
            .map(|tab| &tab.content)
        {
            Some(WorkTabContent::PgData(grid)) => {
                window.focus(&grid.read(cx).table_state().read(cx).focus_handle(cx), cx)
            }
            Some(WorkTabContent::PgSql(editor)) => {
                editor.update(cx, |ed, cx| ed.focus_editor(window, cx))
            }
            _ => window.focus(&self.focus_handle, cx),
        }
    }

    fn cycle_tab(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        let (ids, index) = self.cycle.get_or_insert_with(|| {
            let mut ids: Vec<_> = self
                .mru
                .iter()
                .filter(|id| self.tabs.iter().any(|t| &t.id == *id))
                .cloned()
                .collect();
            for t in &self.tabs {
                if !ids.contains(&t.id) {
                    ids.push(t.id.clone());
                }
            }
            if let Some(index) = ids
                .iter()
                .position(|id| Some(id) == self.active_tab_id.as_ref())
            {
                let active = ids.remove(index);
                ids.insert(0, active);
            }
            (ids, 0)
        });
        *index = if reverse {
            (*index + ids.len() - 1) % ids.len()
        } else {
            (*index + 1) % ids.len()
        };
        let id = ids[*index].clone();
        window.focus(&self.focus_handle, cx);
        self.show_tab(&id, cx);
        if !window.modifiers().control {
            self.finish_cycle(window, cx);
        }
    }

    fn render_cycle(&self, cx: &App) -> Option<AnyElement> {
        let (ids, index) = self.cycle.as_ref()?;
        let palette = DbGatePalette::for_cx(cx);
        let start = index.saturating_sub(4).min(ids.len().saturating_sub(9));
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .w(px(410.))
                        .bg(palette.panel)
                        .rounded_lg()
                        .border_1()
                        .border_color(palette.line)
                        .p_2()
                        .shadow_lg()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(tr!(
                                    "최근 탭 · Ctrl을 놓아 선택 · Esc 취소",
                                    "Recent tabs · Release Ctrl to select · Esc to cancel"
                                )),
                        )
                        .children(ids.iter().enumerate().skip(start).take(9).filter_map(
                            |(i, id)| {
                                let tab = self.tabs.iter().find(|t| &t.id == id)?;
                                let label = self
                                    .sessions
                                    .iter()
                                    .find(|s| s.connection_id() == tab.connection_id)
                                    .map(|s| format!("{} / {}", s.profile_name(), s.db_label()))
                                    .unwrap_or_default();
                                Some(
                                    h_flex()
                                        .gap_2()
                                        .px_2()
                                        .py_1p5()
                                        .rounded_md()
                                        .when(i == *index, |row| {
                                            row.bg(palette.control).text_color(palette.accent_blue)
                                        })
                                        .child(div().truncate().flex_1().child(tab.title.clone()))
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(palette.text_muted)
                                                .child(label),
                                        ),
                                )
                            },
                        )),
                )
                .into_any_element(),
        )
    }

    fn cancel_cycle(&mut self, cx: &mut Context<Self>) {
        if let Some((ids, _)) = self.cycle.take()
            && let Some(original) = ids.first()
            && self.tabs.iter().any(|t| &t.id == original)
        {
            self.select_tab(original, cx);
        }
    }

    fn finish_cycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cycle.take().is_none() {
            return;
        }
        if let Some(id) = self.active_tab_id.clone() {
            self.select_tab(&id, cx);
            self.focus_active_tab(window, cx);
        } else {
            cx.notify();
        }
    }

    fn disarm_quit(&mut self, cx: &mut Context<Self>) {
        self.q_down = false;
        if self.quit_armed.take().is_some() {
            cx.notify();
        }
    }

    fn arm_quit(&mut self, held: bool, cx: &mut Context<Self>) {
        if held {
            return;
        }
        let now = std::time::Instant::now();
        if self
            .quit_armed
            .is_some_and(|armed| armed.elapsed() < Duration::from_millis(1500))
        {
            self.disarm_quit(cx);
            self.request_quit(cx);
            return;
        }
        self.quit_armed = Some(now);
        self.q_down = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |app, cx| {
                if app.quit_armed == Some(now) && app.q_down {
                    app.disarm_quit(cx);
                    app.request_quit(cx);
                }
            });
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.quit_armed == Some(now) {
                    app.disarm_quit(cx);
                }
            });
        })
        .detach();
    }

    pub fn select_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.cycle = None;
        self.mru
            .retain(|id| id != tab_id && self.tabs.iter().any(|t| &t.id == id));
        self.mru.insert(0, tab_id.to_owned());
        self.show_tab(tab_id, cx);
    }

    fn show_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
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

    fn close_tab_immediately(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        self.cycle = None;
        self.mru.retain(|id| id != tab_id);
        let removed = self.tabs.remove(pos);
        if self.active_tab_id.as_deref() == Some(tab_id) {
            let next_id = self
                .tabs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|i| self.tabs.get(i)))
                .map(|t| t.id.clone());
            if let Some(ref next_id) = next_id {
                self.show_tab(next_id, cx);
            } else {
                self.active_tab_id = None;
                self.sidebar.update(cx, |sb, cx| {
                    sb.set_active_target(None, cx);
                });
            }
        }
        if let WorkTabContent::PgSql(ref editor) = removed.content
            && editor.read(cx).is_running()
        {
            editor.update(cx, |ed, cx| ed.cancel_execution(cx));
        }
        if let WorkTabContent::Redis(ref view) = removed.content {
            let cancelled = {
                let v = view.read(cx);
                v.in_flight_unfiltered_scan_seq()
                    .map(|seq| (v.current_db(), v.session_generation(), seq))
            };
            if let Some((db, generation, shared_scan_seq)) = cancelled {
                self.handle_redis_unfiltered_scan_cancelled(
                    &removed.connection_id,
                    db,
                    generation,
                    shared_scan_seq,
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn connect_saved_profile(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connecting_profiles.contains(&profile_id) {
            return;
        }
        self.connecting_profiles.insert(profile_id.clone());
        self.profile_errors.remove(&profile_id);
        self.sidebar.update(cx, |sb, cx| {
            sb.set_profile_connecting(&profile_id, true, cx);
        });
        cx.notify();
        let backend = self.backend.clone();
        let pid_bg = profile_id.clone();
        let database = self.restoring.get(&profile_id).cloned();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .connect_saved_connection(&pid_bg, None, database.as_deref())
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.connecting_profiles.remove(&profile_id);
                app.sidebar.update(cx, |sb, cx| {
                    sb.set_profile_connecting(&profile_id, false, cx);
                });
                match res {
                    Ok(session) => {
                        app.profile_errors.remove(&profile_id);
                        app.sidebar.update(cx, |sb, cx| {
                            sb.set_profile_error(&profile_id, None, cx);
                        });
                        let label = format!("{} / {}", session.profile_name(), session.db_label());
                        let previous = app.active_tab_id.clone();
                        app.on_session_connected(session, window, cx);
                        if app.restoring.remove(&profile_id).is_some() {
                            if app.workspace.active.as_ref() != Some(&profile_id)
                                && let Some(id) = previous
                            {
                                app.select_tab(&id, cx);
                            }
                            cx.notify();
                            return;
                        }
                        app.banner = Some(WorkbenchBanner::Info(tr_fmt!(
                            "{label} 에 연결되었습니다.",
                            "Connected to {label}."
                        )));
                    }
                    Err(err) => {
                        use dbgate_core::ErrorKind::*;
                        let prompt = matches!(err.kind, Auth | SshAuth)
                            || (matches!(err.kind, Validation | TlsCertificate)
                                && ["비밀번호", "암호", "password", "passphrase"]
                                    .iter()
                                    .any(|word| err.message.to_lowercase().contains(word)));
                        let restoring = app.restoring.remove(&profile_id).is_some();
                        if !restoring
                            && prompt
                            && app.connect_modal.is_none()
                            && app.pending_guard.is_none()
                            && let Some(profile) =
                                app.profiles.iter().find(|p| p.id() == profile_id).cloned()
                        {
                            app.banner = None;
                            let modal = app.open_edit_profile_modal(profile, window, cx);
                            modal.update(cx, |m, cx| m.prompt_credentials(err, window, cx));
                            return;
                        }
                        app.profile_errors
                            .insert(profile_id.clone(), err.message.clone());
                        app.sidebar.update(cx, |sb, cx| {
                            sb.set_profile_error(&profile_id, Some(err.message.clone()), cx);
                        });
                        app.handle_backend_error(None, err, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn data_font_size(&self) -> f32 {
        (13 + self.font_delta) as f32
    }

    fn adjust_font_delta(&mut self, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        let next = (self.font_delta + step).clamp(-3, 9);
        if next != self.font_delta {
            self.font_delta = next;
            let mode = cx.theme().mode;
            apply_dbgate_theme_with_font_size(mode, self.data_font_size(), Some(window), cx);
            cx.notify();
        }
    }

    fn reset_font_delta(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.font_delta != 0 {
            self.font_delta = 0;
            let mode = cx.theme().mode;
            apply_dbgate_theme_with_font_size(mode, self.data_font_size(), Some(window), cx);
            cx.notify();
        }
    }

    fn toggle_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lang_en = !self.lang_en;
        crate::locale::set_english(self.lang_en);
        if matches!(self.banner, Some(WorkbenchBanner::Info(_))) {
            self.banner = None;
        }
        self.finder_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr!(
                    "테이블, 뷰, Redis 키 이름으로 빠르게 이동...",
                    "Find a table, view or Redis key..."
                ),
                window,
                cx,
            )
        });
        self.sidebar.update(cx, |s, cx| s.localize(window, cx));
        for tab in &mut self.tabs {
            match &tab.content {
                WorkTabContent::PgData(v) => v.update(cx, |s, cx| s.localize(window, cx)),
                WorkTabContent::Redis(v) => {
                    v.update(cx, |s, cx| s.localize(window, cx));
                    if tab.badge == "KEY" {
                        tab.title = v
                            .read(cx)
                            .selected_key()
                            .map(|k| tr_fmt!("키 {k}", "Key {k}"))
                            .unwrap_or_else(|| {
                                tr!("Redis 키 브라우저", "Redis key browser").into()
                            });
                    } else if let Some((_, n)) = tab.title.rsplit_once(' ') {
                        tab.title = tr_fmt!("콘솔 {n}", "Console {n}");
                    }
                }
                WorkTabContent::PgSql(v) => v.update(cx, |s, cx| s.localize(window, cx)),
            }
        }
        cx.refresh_windows();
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

    pub fn collect_finder_items(&self, query: &str) -> Vec<FinderItem> {
        let needle = query.trim().to_lowercase();
        let mut items = Vec::new();
        for session in &self.sessions {
            match session {
                ConnectSession::Postgres {
                    connection_id,
                    profile_name,
                    is_production,
                    accent_hex,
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
                            badge: if rel.kind == "view" { "V" } else { "T" }.to_string(),
                            label,
                            subtitle: format!("{profile_name} / {}", info.database),
                            schema: Some(rel.schema.clone()),
                            name: rel.name.clone(),
                            kind: rel.kind.clone(),
                            is_production: *is_production,
                            accent_hex: Some(*accent_hex),
                        });
                    }
                }
                ConnectSession::Redis {
                    connection_id,
                    profile_name,
                    is_production,
                    accent_hex,
                    keys_stale,
                    info,
                    keys,
                    ..
                } => {
                    if *keys_stale {
                        continue;
                    }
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
                            is_production: *is_production,
                            accent_hex: Some(*accent_hex),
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
        let is_mock = self.backend.is_mock();
        let has_sessions = !self.sessions.is_empty();
        let data_font_px = 13 + self.font_delta;
        let font_modified = self.font_delta != 0;
        let lang_en = self.lang_en;

        TitleBar::new().child(
            h_flex()
                .w_full()
                .h(px(40.))
                .pr_2p5()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("toggle-sidebar")
                                .icon(IconName::PanelLeft)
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
                                .gap(px(7.))
                                .child(brand_logo(22.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(div().text_color(palette.text).child("DbGate"))
                                        .child(div().text_color(palette.brand_suffix).child(".rs")),
                                )
                                .child(
                                    div()
                                        .h(px(22.))
                                        .px(px(7.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(999.))
                                        .bg(palette.panel)
                                        .border_1()
                                        .border_color(palette.line)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .id("native-releases")
                                        .cursor_pointer()
                                        .on_click(|_, _, cx| {
                                            cx.open_url(
                                                "https://github.com/INT31302/dbgate-rust/releases",
                                            )
                                        })
                                        .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                )
                                .when(is_mock, |row| {
                                    row.child(
                                        div()
                                            .h(px(20.))
                                            .px(px(6.))
                                            .flex()
                                            .items_center()
                                            .rounded(px(999.))
                                            .bg(palette.dirty_bg)
                                            .border_1()
                                            .border_color(palette.dirty_border)
                                            .text_size(px(10.))
                                            .text_color(palette.dirty_fg)
                                            .child("Mock"),
                                    )
                                }),
                        ),
                )
                .child(if has_sessions {
                    h_flex()
                        .id("quick-finder-trigger")
                        .w(px(360.))
                        .h(px(27.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(5.))
                        .bg(palette.panel)
                        .border_1()
                        .border_color(palette.line)
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(0x6197c9)).text_color(palette.text))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.toggle_finder(window, cx);
                            }),
                        )
                        .child(
                            Icon::new(IconName::Search)
                                .size(px(14.))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(if lang_en {
                                    "Find table or key"
                                } else {
                                    tr!("테이블·키 찾기", "Find table or key")
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(0x98a9bb))
                                .child("⌘ P"),
                        )
                        .into_any_element()
                } else {
                    div().into_any_element()
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("titlebar-new-conn")
                                .h(px(27.))
                                .px_2()
                                .flex()
                                .items_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xa8d3ff))
                                .hover(|s| s.bg(palette.control).text_color(palette.text))
                                .child(if lang_en {
                                    "+ New"
                                } else {
                                    tr!("+ 새 연결", "+ New connection")
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.open_connect_modal(None, window, cx);
                                    }),
                                ),
                        )
                        .child(
                            h_flex()
                                .h(px(27.))
                                .items_center()
                                .rounded(px(5.))
                                .bg(palette.canvas)
                                .border_1()
                                .border_color(palette.line)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("font-decrease")
                                        .h_full()
                                        .px(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .when(self.font_delta > -3, |d| {
                                            d.cursor_pointer().hover(|s| {
                                                s.bg(palette.control).text_color(palette.text)
                                            })
                                        })
                                        .when(self.font_delta <= -3, |d| d.opacity(0.38))
                                        .child("A-")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                this.adjust_font_delta(-1, window, cx);
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("font-reset")
                                        .h_full()
                                        .min_w(px(38.))
                                        .px(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .border_l_1()
                                        .border_r_1()
                                        .border_color(palette.line)
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(font_modified, |d| {
                                            d.bg(palette.accent_blue.opacity(0.08))
                                                .text_color(palette.accent_blue)
                                        })
                                        .when(!font_modified, |d| d.text_color(palette.text))
                                        .hover(|s| s.bg(palette.control))
                                        .child(format!("{data_font_px}px"))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                this.reset_font_delta(window, cx);
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("font-increase")
                                        .h_full()
                                        .px(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .when(self.font_delta < 9, |d| {
                                            d.cursor_pointer().hover(|s| {
                                                s.bg(palette.control).text_color(palette.text)
                                            })
                                        })
                                        .when(self.font_delta >= 9, |d| d.opacity(0.38))
                                        .child("A+")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                this.adjust_font_delta(1, window, cx);
                                            }),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .id("lang-toggle")
                                .h(px(27.))
                                .px(px(7.))
                                .gap(px(5.))
                                .items_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .hover(|s| s.bg(palette.control).text_color(palette.text))
                                .child(Icon::new(IconName::Globe).size(px(13.)))
                                .child(if lang_en { "한국어" } else { "EN" })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_locale(window, cx);
                                    }),
                                ),
                        ),
                ),
        )
    }

    fn render_banner(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let banner = self.banner.clone()?;
        let palette = DbGatePalette::for_cx(cx);
        let (bg, fg, border, prefix, msg) = match banner {
            WorkbenchBanner::Error { title, detail } => (
                palette.prod_bg,
                palette.prod_fg,
                palette.prod_fg.opacity(0.45),
                Some(title),
                detail,
            ),
            WorkbenchBanner::Warning(text) => (
                palette.dirty_bg,
                palette.dirty_fg,
                palette.dirty_border,
                Some(tr!("주의", "Warning").to_string()),
                text,
            ),
            WorkbenchBanner::Info(text) => (
                palette.success_bg,
                palette.success_fg,
                palette.success_fg.opacity(0.35),
                None,
                text,
            ),
        };

        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(bg)
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .when_some(prefix, |row, tag| {
                            row.child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(palette.panel.opacity(0.5))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(fg)
                                    .child(tag),
                            )
                        })
                        .child(div().text_xs().text_color(fg).truncate().child(msg)),
                )
                .child(
                    Button::new("dismiss-banner")
                        .label("×")
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.banner = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_connection_group_and_tabs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.sessions.is_empty() && self.tabs.is_empty() {
            return div().into_any_element();
        }
        let palette = DbGatePalette::for_cx(cx);
        let active_conn_id = self
            .active_tab_id
            .as_deref()
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
            .map(|t| t.connection_id.clone())
            .or_else(|| self.sessions.first().map(|s| s.connection_id().to_string()))
            .or_else(|| self.tabs.first().map(|t| t.connection_id.clone()));

        let multiple = self.sessions.len() > 1;
        let groups_el = h_flex()
            .when(multiple, |row| {
                row.w_full()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.line)
            })
            .when(!multiple, |row| {
                row.items_center()
                    .gap_1()
                    .pr_2()
                    .border_r_1()
                    .border_color(rgb(0x323b46))
            })
            .children(self.sessions.iter().map(|sess| {
                let cid = sess.connection_id().to_string();
                let is_active = active_conn_id.as_deref() == Some(&cid);
                let accent: Hsla = rgb(sess.accent_hex()).into();
                let tab_count = self.tabs.iter().filter(|t| t.connection_id == cid).count();
                let group_dirty = self
                    .tabs
                    .iter()
                    .any(|t| t.connection_id == cid && Self::tab_dirty_summary(t, cx).is_some());
                let cid_click = cid.clone();
                let engine = sess.engine();

                h_flex()
                    .id(SharedString::from(format!("conn-grp-{cid}")))
                    .px(if multiple { px(10.) } else { px(4.) })
                    .py(if multiple { px(6.) } else { px(3.) })
                    .gap(px(6.))
                    .items_center()
                    .when(multiple, |row| {
                        row.cursor_pointer()
                            .bg(if is_active {
                                rgb(0x212a35).into()
                            } else {
                                Hsla::transparent_black()
                            })
                            .when(is_active, |r| r.border_t_2().border_color(accent))
                            .hover(|s| if is_active { s } else { s.bg(rgb(0x1c242d)) })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    if let Some(tab) =
                                        this.tabs.iter().find(|t| t.connection_id == cid_click)
                                    {
                                        let tid = tab.id.clone();
                                        this.select_tab(&tid, cx);
                                        this.focus_active_tab(window, cx);
                                    } else if engine == EngineKind::Postgres {
                                        let tid = this.open_pg_sql_tab(&cid_click, window, cx);
                                        this.select_tab(&tid, cx);
                                        this.focus_active_tab(window, cx);
                                    } else {
                                        let tid = this.open_redis_browser_tab(
                                            &cid_click,
                                            None,
                                            RedisViewMode::Console,
                                            window,
                                            cx,
                                        );
                                        this.select_tab(&tid, cx);
                                    }
                                }),
                            )
                    })
                    .child(engine_icon(engine, 16.))
                    .when(sess.is_production(), |row| {
                        row.child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.prod_fg)
                                .child(tr!("⚠ 운영", "⚠ Production")),
                        )
                    })
                    .when(sess.reconnect_required(), |row| {
                        row.child(
                            div()
                                .px(px(4.))
                                .py(px(1.))
                                .rounded(px(3.))
                                .bg(palette.dirty_bg)
                                .text_color(palette.dirty_fg)
                                .text_size(px(9.5))
                                .font_weight(FontWeight::BOLD)
                                .child(tr!("재연결 필요", "Reconnect required")),
                        )
                    })
                    .when(sess.ssh_tunnel(), |row| {
                        row.child(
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
                            .max_w(px(120.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(accent)
                            .child(sess.profile_name().to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(0x798797))
                            .child("/"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xe0e8ef))
                            .child(sess.db_label()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(tab_count.to_string()),
                    )
                    .when(!is_active && group_dirty, |row| {
                        row.child(
                            div()
                                .text_size(px(10.))
                                .text_color(palette.dirty_fg)
                                .child("●"),
                        )
                    })
            }));

        let visible_tabs: Vec<&WorkTab> = if let Some(ref active_cid) = active_conn_id {
            let group_tabs: Vec<&WorkTab> = self
                .tabs
                .iter()
                .filter(|t| &t.connection_id == active_cid)
                .collect();
            if group_tabs.is_empty() {
                self.tabs.iter().collect()
            } else {
                group_tabs
            }
        } else {
            self.tabs.iter().collect()
        };

        let tabs_el = h_flex()
            .flex_1()
            .min_w_0()
            .h(px(33.))
            .gap(px(1.))
            .items_stretch()
            .children(visible_tabs.into_iter().map(|tab| {
                let is_active = self.active_tab_id.as_deref() == Some(tab.id.as_str());
                let dirty_count = match &tab.content {
                    WorkTabContent::PgData(grid) => grid.read(cx).dirty_count(cx),
                    WorkTabContent::Redis(view) => view.read(cx).dirty_count(cx),
                    WorkTabContent::PgSql(_) => 0,
                };
                let is_tab_disconnected = match &tab.content {
                    WorkTabContent::PgSql(ed) => ed.read(cx).is_disconnected(),
                    WorkTabContent::PgData(grid) => grid.read(cx).is_disconnected(),
                    WorkTabContent::Redis(view) => view.read(cx).is_disconnected(),
                };
                let (session_accent_hex, is_tab_production) = self
                    .sessions
                    .iter()
                    .find(|s| s.connection_id() == tab.connection_id)
                    .map(|s| (Some(s.accent_hex()), s.is_production()))
                    .unwrap_or_else(|| match &tab.content {
                        WorkTabContent::PgData(grid) => {
                            let g = grid.read(cx);
                            (Some(g.accent_hex()), g.is_production())
                        }
                        WorkTabContent::Redis(view) => {
                            let v = view.read(cx);
                            (Some(v.accent_hex()), v.is_production())
                        }
                        WorkTabContent::PgSql(ed) => (None, ed.read(cx).is_production()),
                    });
                let accent: Hsla = if let Some(hex) = session_accent_hex {
                    rgb(hex).into()
                } else if is_tab_production {
                    palette.prod_fg
                } else {
                    match tab.engine {
                        EngineKind::Postgres => palette.pg_color,
                        EngineKind::Redis => palette.redis_color,
                    }
                };
                let badge_style: Option<(&'static str, Hsla, Hsla)> = match tab.badge {
                    "T" => Some(("T", rgb(0x21344a).into(), rgb(0x8cc7ff).into())),
                    "V" => Some(("V", rgb(0x36294a).into(), rgb(0xc8a2ff).into())),
                    "KEY" => Some((tr!("키", "Key"), rgb(0x20392c).into(), rgb(0x8ae5c1).into())),
                    _ => None,
                };
                let tid_sel = tab.id.clone();
                let tid_close = tab.id.clone();

                h_flex()
                    .id(SharedString::from(format!("work-tab-{}", tab.id)))
                    .h(px(33.))
                    .max_w(px(300.))
                    .pl(px(10.))
                    .pr(px(5.))
                    .gap(px(5.))
                    .items_center()
                    .cursor_pointer()
                    .bg(if is_active {
                        palette.control
                    } else {
                        Hsla::transparent_black()
                    })
                    .when(is_active, |row| {
                        row.border_b_2().border_color(if is_tab_disconnected {
                            palette.dirty_border
                        } else {
                            accent
                        })
                    })
                    .when(!is_active && is_tab_disconnected, |row| {
                        row.border_b_2().border_color(palette.dirty_border)
                    })
                    .hover(|s| if is_active { s } else { s.bg(palette.panel) })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.select_tab(&tid_sel, cx);
                            this.focus_active_tab(window, cx);
                        }),
                    )
                    .when_some(badge_style, |row, (label, bg, fg)| {
                        row.child(
                            div()
                                .px(px(4.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(bg)
                                .text_color(fg)
                                .text_size(px(9.5))
                                .font_weight(FontWeight::BOLD)
                                .child(label),
                        )
                    })
                    .child(
                        div()
                            .min_w(px(30.))
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_active {
                                rgb(0xffffff)
                            } else {
                                rgb(0xc5d0dc)
                            })
                            .child(tab.title.clone()),
                    )
                    .when(dirty_count > 0, |row| {
                        row.child(
                            div()
                                .text_size(px(10.))
                                .text_color(palette.dirty_fg)
                                .child("●"),
                        )
                    })
                    .when(is_tab_disconnected, |row| {
                        row.child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded(px(999.))
                                .bg(rgb(0xf5b95b)),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("close-tab-{}", tab.id)))
                            .px(px(3.))
                            .rounded(px(4.))
                            .text_size(px(14.))
                            .text_color(rgb(0x93a0ad))
                            .hover(|s| s.bg(palette.control_line).text_color(rgb(0xffffff)))
                            .child("×")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.request_close_tab(&tid_close, cx);
                                }),
                            ),
                    )
            }));

        if multiple {
            v_flex()
                .w_full()
                .bg(palette.canvas)
                .border_b_1()
                .border_color(palette.line)
                .child(groups_el)
                .child(h_flex().w_full().px_2().child(tabs_el))
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .px_2()
                .gap_2()
                .items_center()
                .bg(palette.canvas)
                .border_b_1()
                .border_color(palette.line)
                .when(!self.sessions.is_empty(), |row| row.child(groups_el))
                .child(tabs_el)
                .into_any_element()
        }
    }

    fn render_start_workspace(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = DbGatePalette::for_cx(cx);
        let has_sessions = !self.sessions.is_empty();
        let lang_en = self.lang_en;

        if !has_sessions && !self.profiles.is_empty() {
            let any_connecting = !self.connecting_profiles.is_empty();
            let mut ordered = self.profiles.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|profile| {
                self.recent
                    .iter()
                    .position(|id| id == profile.id())
                    .unwrap_or(usize::MAX)
            });
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(440.))
                        .max_h_full()
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text)
                                .child(if any_connecting {
                                    if lang_en {
                                        "Connecting…"
                                    } else {
                                        tr!("연결 중…", "Connecting…")
                                    }
                                } else if lang_en {
                                    "Saved Connections"
                                } else {
                                    tr!("저장된 연결", "Saved connections")
                                }),
                        )
                        .child(
                            div()
                                .id("saved-connections-start-list")
                                .mt(px(10.))
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(v_flex().children(ordered.into_iter().map(|profile| {
                                    let pid = profile.id().to_string();
                                    let is_connecting = self.connecting_profiles.contains(&pid);
                                    let err = self.profile_errors.get(&pid).cloned();
                                    let db_part = match profile.engine() {
                                        EngineKind::Redis => {
                                            format!("db{}", profile.profile.db.unwrap_or(0))
                                        }
                                        EngineKind::Postgres => profile
                                            .profile
                                            .database
                                            .as_deref()
                                            .filter(|s| !s.is_empty())
                                            .or(profile.profile.user.as_deref())
                                            .unwrap_or("postgres")
                                            .to_string(),
                                    };
                                    let host_port = format!(
                                        "{}:{}",
                                        profile.profile.host, profile.profile.port
                                    );
                                    let title = if profile.name().trim().is_empty() {
                                        format!("{host_port} / {db_part}")
                                    } else {
                                        format!("{} / {db_part}", profile.name())
                                    };
                                    let show_host = !profile.name().trim().is_empty();
                                    let pid_click = pid.clone();

                                    h_flex()
                                        .id(SharedString::from(format!("start-conn-{pid}")))
                                        .w_full()
                                        .p_3()
                                        .gap_3()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(rgb(0x303b47))
                                        .when(!is_connecting, |row| {
                                            row.cursor_pointer().hover(|s| s.bg(rgb(0x202a35)))
                                        })
                                        .when(is_connecting, |row| row.opacity(0.65))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                if !is_connecting {
                                                    this.connect_saved_profile(
                                                        pid_click.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        )
                                        .child(engine_icon(profile.engine(), 18.))
                                        .when(self.recent.contains(&pid), |r| {
                                            r.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(palette.text_muted)
                                                    .child(tr!("최근", "Recent")),
                                            )
                                        })
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(4.))
                                                .child(
                                                    div()
                                                        .text_size(px(13.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text)
                                                        .truncate()
                                                        .child(title),
                                                )
                                                .when(show_host, |col| {
                                                    col.child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(palette.text_muted)
                                                            .truncate()
                                                            .child(host_port),
                                                    )
                                                })
                                                .when_some(err, |col, msg| {
                                                    col.child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(palette.prod_fg)
                                                            .truncate()
                                                            .child(msg),
                                                    )
                                                }),
                                        )
                                        .when(profile.is_production, |row| {
                                            row.child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(palette.prod_fg)
                                                    .child(if lang_en {
                                                        "⚠ Prod"
                                                    } else {
                                                        tr!("⚠ 운영", "⚠ Production")
                                                    }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(rgb(0x9acaff))
                                                .child(if is_connecting {
                                                    if lang_en {
                                                        "Connecting…"
                                                    } else {
                                                        tr!("연결 중…", "Connecting…")
                                                    }
                                                } else if lang_en {
                                                    "Connect"
                                                } else {
                                                    tr!("연결", "Connect")
                                                }),
                                        )
                                }))),
                        ),
                )
                .into_any_element();
        }

        if !has_sessions {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_7()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child(if lang_en {
                            "Connect to PostgreSQL or Redis"
                        } else {
                            tr!(
                                "PostgreSQL 또는 Redis 서버에 연결",
                                "Connect to PostgreSQL or Redis"
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(0x9ca9b6))
                        .child(if lang_en {
                            "Saved connection profiles sync with macOS Keychain."
                        } else {
                            tr!(
                                "저장된 연결 프로필은 macOS 키체인과 연동됩니다.",
                                "Saved profiles use macOS Keychain."
                            )
                        }),
                )
                .child(
                    Button::new("empty-new-conn-cta")
                        .label(if lang_en {
                            "+ New Connection (⌘N)"
                        } else {
                            tr!("+ 새 연결 (⌘N)", "+ New connection (⌘N)")
                        })
                        .small()
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_connect_modal(None, window, cx);
                        })),
                )
                .into_any_element();
        }

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_7()
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text)
                    .child(if lang_en {
                        "No open work tabs"
                    } else {
                        tr!("열린 작업 탭이 없습니다", "No open tabs")
                    }),
            )
            .child(
                div()
                    .max_w(px(460.))
                    .text_center()
                    .text_size(px(13.))
                    .text_color(rgb(0x9ca9b6))
                    .child(if lang_en {
                        "Choose an item from Quick Find above or open a new tab below."
                    } else {
                        tr!("상단의 테이블·키 찾기에서 작업할 항목을 선택하거나 아래에서 새 탭을 열 수 있습니다.", "Find a table or key above, or open a new tab below.")
                    }),
            )
            .child(
                h_flex()
                    .mt_1()
                    .max_w(px(640.))
                    .flex_wrap()
                    .justify_center()
                    .gap_2()
                    .children(self.sessions.iter().map(|sess| {
                        let cid = sess.connection_id().to_string();
                        let is_pg = sess.engine() == EngineKind::Postgres;
                        let target = match sess {
                            ConnectSession::Postgres { info, .. } => {
                                format!("{} @ {}", info.database, info.host)
                            }
                            ConnectSession::Redis { info, .. } => {
                                format!("db{} @ {}", info.db, info.host)
                            }
                        };
                        let label = if is_pg {
                            format!("+ SQL ({target})")
                        } else {
                            tr_fmt!("+ 콘솔 ({target})", "+ Console ({target})")
                        };
                        div()
                            .id(SharedString::from(format!("empty-open-{cid}")))
                            .px(px(13.))
                            .py(px(7.))
                            .rounded(px(7.))
                            .border_1()
                            .border_color(if is_pg { rgb(0x355880) } else { rgb(0x6d3d32) })
                            .bg(if is_pg { rgb(0x1e3148) } else { rgb(0x3b211c) })
                            .text_color(if is_pg { rgb(0xb4d9ff) } else { rgb(0xffb8a3) })
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .child(label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    let tid = if is_pg {
                                        this.open_pg_sql_tab(&cid, window, cx)
                                    } else {
                                        this.open_redis_browser_tab(
                                            &cid,
                                            None,
                                            RedisViewMode::Console,
                                            window,
                                            cx,
                                        )
                                    };
                                    this.select_tab(&tid, cx);
                                    if is_pg {
                                        this.focus_active_tab(window, cx);
                                    }
                                }),
                            )
                    })),
            )
            .into_any_element()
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
                                let badge = item.badge.clone();
                                let is_production = item.is_production;
                                let accent_hex = item.accent_hex;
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
                                                    badge: item.badge.clone(),
                                                    label: item.label.clone(),
                                                    subtitle: item.subtitle.clone(),
                                                    schema: item.schema.clone(),
                                                    name: item.name.clone(),
                                                    kind: item.kind.clone(),
                                                    is_production: item.is_production,
                                                    accent_hex: item.accent_hex,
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
                                            .child(engine_icon(item.engine, 16.))
                                            .child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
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
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .when(is_production, |row| {
                                                row.child(
                                                    div()
                                                        .text_color(palette.prod_fg)
                                                        .text_size(px(11.))
                                                        .child(tr!("⚠ 운영", "⚠ Production")),
                                                )
                                            })
                                            .when_some(accent_hex, |row, hex| {
                                                let accent: Hsla = rgb(hex).into();
                                                row.child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(accent)
                                                        .child(subtitle.clone()),
                                                )
                                            })
                                            .when(accent_hex.is_none(), |row| {
                                                row.child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(palette.text_muted)
                                                        .child(subtitle),
                                                )
                                            }),
                                    )
                            })),
                    ),
            )
    }

    fn render_guard_confirm_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.pending_guard.clone()?;
        let palette = DbGatePalette::for_cx(cx);
        let (title, lead, proceed_label) = match &prompt.action {
            PendingGuardAction::CloseTab { .. } => (
                tr!("저장하지 않은 변경 사항이 있습니다", "Unsaved changes"),
                tr_fmt!(
                    "이 탭에 아직 저장되지 않은 {}건의 변경 사항이 있습니다. 저장하지 않고 탭을 닫으시겠습니까?",
                    "This tab has {} unsaved changes. Close without saving?",
                    prompt.dirty_count
                ),
                tr!("저장하지 않고 탭 닫기", "Close without saving"),
            ),
            PendingGuardAction::Disconnect { .. } => (
                tr!("저장하지 않은 변경 사항이 있습니다", "Unsaved changes"),
                tr_fmt!(
                    "이 연결의 열린 탭에 저장되지 않은 {}건의 변경 사항이 있습니다. 저장하지 않고 연결을 해제하시겠습니까?",
                    "Open tabs on this connection have {} unsaved changes. Disconnect without saving?",
                    prompt.dirty_count
                ),
                tr!("저장하지 않고 연결 해제", "Disconnect without saving"),
            ),
            PendingGuardAction::SwitchDatabase { database, .. } => (
                tr!("저장하지 않은 변경 사항이 있습니다", "Unsaved changes"),
                tr_fmt!(
                    "데이터베이스를 '{database}'(으)로 전환하면 저장되지 않은 {}건의 변경 사항이 사라집니다. 계속하시겠습니까?",
                    "Switching to '{database}' will discard {} unsaved changes. Continue?",
                    prompt.dirty_count
                ),
                tr!("저장하지 않고 DB 전환", "Switch without saving"),
            ),
            PendingGuardAction::ExecuteRedisConsole { .. } => (
                tr!("저장하지 않은 변경 사항이 있습니다", "Unsaved changes"),
                tr_fmt!(
                    "이 Redis 콘솔 명령은 DB를 변경할 수 있으며, 실행 시 저장되지 않은 {}건의 초안이 사라질 수 있습니다. 계속 실행하시겠습니까?",
                    "This command may change the database and discard {} drafts. Run it anyway?",
                    prompt.dirty_count
                ),
                tr!("초안 무시하고 콘솔 실행", "Discard drafts and run"),
            ),
            PendingGuardAction::Quit => (
                tr!("저장하지 않은 변경 사항이 있습니다", "Unsaved changes"),
                tr_fmt!(
                    "열린 탭에 아직 적용되지 않은 {}건의 편집 내용이 있습니다. 저장하지 않고 DbGate.rs를 종료하시겠습니까?",
                    "You have {} pending edits in open tabs. Quit DbGate.rs without saving?",
                    prompt.dirty_count
                ),
                tr!("저장하지 않고 종료", "Quit without saving"),
            ),
        };

        Some(
            div()
                .id("guard-confirm-backdrop")
                .absolute()
                .inset_0()
                .bg(Hsla::black().opacity(0.6))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_pending_guard(cx);
                    }),
                )
                .child(
                    v_flex()
                        .w(px(450.))
                        .p_4()
                        .gap_3()
                        .rounded(px(10.))
                        .bg(palette.panel)
                        .border_1()
                        .border_color(palette.dirty_border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child(lead),
                        )
                        .when(!prompt.summary_items.is_empty(), |modal| {
                            modal.child(
                                v_flex()
                                    .p_2()
                                    .gap_1()
                                    .rounded(px(6.))
                                    .bg(palette.canvas)
                                    .border_1()
                                    .border_color(palette.line)
                                    .children(prompt.summary_items.iter().take(6).map(|item| {
                                        div()
                                            .text_xs()
                                            .text_color(palette.dirty_fg)
                                            .child(format!("• {item}"))
                                    })),
                            )
                        })
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .pt_1()
                                .child(
                                    Button::new("guard-cancel-btn")
                                        .label(tr!("취소", "Cancel"))
                                        .small()
                                        .ghost()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_pending_guard(cx);
                                        })),
                                )
                                .child(
                                    Button::new("guard-proceed-btn")
                                        .label(proceed_label)
                                        .small()
                                        .primary()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_pending_guard(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_delete_profile_confirm_overlay(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let profile = self.pending_delete_profile.clone()?;
        let palette = DbGatePalette::for_cx(cx);

        Some(
            div()
                .id("delete-profile-backdrop")
                .absolute()
                .inset_0()
                .bg(Hsla::black().opacity(0.6))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_delete_profile(cx);
                    }),
                )
                .child(
                    v_flex()
                        .w(px(440.))
                        .p_4()
                        .gap_3()
                        .rounded(px(10.))
                        .bg(palette.panel)
                        .border_1()
                        .border_color(palette.prod_fg.opacity(0.6))
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text)
                                        .child(tr!("연결 프로필을 삭제하시겠습니까?", "Delete connection profile?")),
                                )
                                .when(profile.is_production, |row| {
                                    row.child(
                                        div()
                                            .px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .bg(palette.prod_bg)
                                            .text_color(palette.prod_fg)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::BOLD)
                                            .child(tr!("▲ 운영 프로필", "▲ Production profile")),
                                    )
                                }),
                        )
                        .child(
                            v_flex()
                                .p_2()
                                .gap_1()
                                .rounded(px(6.))
                                .bg(palette.canvas)
                                .border_1()
                                .border_color(palette.line)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text)
                                        .child(profile.name().to_string()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .child(profile.endpoint_summary()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child(tr!("이 프로필과 macOS 키체인에 저장된 비밀번호·SSH 암호문·클라이언트 키 암호 등 모든 자격 증명도 함께 영구 삭제됩니다.", "This permanently deletes the profile and all associated macOS Keychain credentials.")),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .pt_1()
                                .child(
                                    Button::new("delete-profile-cancel-btn")
                                        .label(tr!("취소", "Cancel"))
                                        .small()
                                        .ghost()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_delete_profile(cx);
                                        })),
                                )
                                .child(
                                    Button::new("delete-profile-confirm-btn")
                                        .label(tr!("프로필 및 키체인 자격 증명 삭제", "Delete profile and credentials"))
                                        .small()
                                        .primary()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_delete_profile(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Focusable for WorkbenchApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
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
            .unwrap_or_else(|| self.render_start_workspace(cx));

        v_flex()
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .bg(palette.canvas)
            .text_color(palette.text)
            .text_size(px(13.))
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.finish_cycle(window, cx);
            }))
            .capture_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
                if event.keystroke.key == "tab" && !window.modifiers().control {
                    this.finish_cycle(window, cx);
                }
                if event.keystroke.key == "q" {
                    this.q_down = false;
                }
            }))
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                    if !event.modifiers.control {
                        this.finish_cycle(window, cx);
                    }
                    if !event.modifiers.platform {
                        this.q_down = false;
                    }
                }),
            )
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                let key = event.keystroke.key.as_str();
                if key != "q" {
                    this.disarm_quit(cx);
                }
                if key == "escape" && this.cycle.is_some() {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.cancel_cycle(cx);
                    this.focus_active_tab(window, cx);
                    return;
                }
                if key != "tab" || !mods.control {
                    this.finish_cycle(window, cx);
                }
                if mods.control
                    && !mods.platform
                    && !mods.alt
                    && key == "tab"
                    && this.pending_guard.is_none()
                    && this.connect_modal.is_none()
                    && this.pending_delete_profile.is_none()
                    && !this.finder_open
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.cycle_tab(mods.shift, window, cx);
                    return;
                }
                let cmd = event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt;
                if this.connect_modal.is_none()
                    && this.pending_guard.is_none()
                    && !this.finder_open
                    && this.pending_delete_profile.is_none()
                    && !this.sidebar.read(cx).editing_input(window, cx)
                    && let Some(active_content) = this
                        .tabs
                        .iter()
                        .find(|tab| Some(&tab.id) == this.active_tab_id.as_ref())
                        .map(|tab| &tab.content)
                {
                    match active_content {
                        WorkTabContent::PgData(grid)
                            if grid.update(cx, |grid, cx| {
                                grid.handle_shortcut(event, window, cx)
                            }) =>
                        {
                            cx.stop_propagation();
                            window.prevent_default();
                            return;
                        }
                        WorkTabContent::PgSql(editor)
                            if editor.update(cx, |ed, cx| {
                                ed.handle_completion_shortcut(event, window, cx)
                            }) =>
                        {
                            cx.stop_propagation();
                            window.prevent_default();
                            return;
                        }
                        _ => {}
                    }
                }
                if event.keystroke.key == "escape" {
                    if this.pending_guard.is_some() {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cancel_pending_guard(cx);
                    } else if this.pending_delete_profile.is_some() {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cancel_delete_profile(cx);
                    } else if let Some(ref modal) = this.connect_modal {
                        let busy = modal.read(cx).is_busy();
                        let ime_composing =
                            modal.update(cx, |m, cx| m.has_active_ime_composition(window, cx));
                        if !busy && !ime_composing {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.connect_modal = None;
                            this.connect_modal_sub = None;
                            cx.notify();
                        }
                    } else if this.finder_open {
                        let ime_composing = this.finder_input.update(cx, |input, cx| {
                            input.marked_text_range(window, cx).is_some()
                        });
                        if !ime_composing {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.finder_open = false;
                            cx.notify();
                        }
                    }
                } else if cmd
                    && event.keystroke.key == "n"
                    && this.connect_modal.is_none()
                    && this.pending_guard.is_none()
                    && this.pending_delete_profile.is_none()
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.open_connect_modal(None, window, cx);
                } else if cmd
                    && event.keystroke.key == "p"
                    && !this.sessions.is_empty()
                    && this.connect_modal.is_none()
                    && this.pending_guard.is_none()
                    && this.pending_delete_profile.is_none()
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.toggle_finder(window, cx);
                } else if cmd && event.keystroke.key == "b" {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.sidebar_open = !this.sidebar_open;
                    cx.notify();
                } else if cmd && (event.keystroke.key == "+" || event.keystroke.key == "=") {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.adjust_font_delta(1, window, cx);
                } else if cmd && event.keystroke.key == "-" {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.adjust_font_delta(-1, window, cx);
                } else if cmd && event.keystroke.key == "0" {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.reset_font_delta(window, cx);
                } else if cmd && event.keystroke.key == "q" {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.arm_quit(event.is_held, cx);
                } else if cmd
                    && !event.keystroke.modifiers.shift
                    && event.keystroke.key == "r"
                    && this.connect_modal.is_none()
                    && this.pending_guard.is_none()
                    && this.pending_delete_profile.is_none()
                    && !this.finder_open
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.refresh_active_tab(window, cx);
                } else if cmd
                    && event.keystroke.key == "w"
                    && this.connect_modal.is_none()
                    && this.pending_guard.is_none()
                    && this.pending_delete_profile.is_none()
                    && !this.finder_open
                    && let Some(id) = this.active_tab_id.clone()
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.request_close_tab(&id, cx);
                }
            }))
            .child(self.render_title_bar(cx))
            .when(self.quit_armed.is_some(), |root| {
                root.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(palette.dirty_bg)
                        .text_color(palette.dirty_fg)
                        .child(tr!(
                            "종료하려면 ⌘Q를 한 번 더 누르거나 1초 동안 길게 누르세요.",
                            "Press ⌘Q again or hold for one second to quit."
                        )),
                )
            })
            .when_some(self.render_banner(cx), |root, banner| root.child(banner))
            .child(
                div().flex_1().min_h_0().w_full().child(
                    h_resizable("dbgate-main-shell")
                        .child(
                            resizable_panel()
                                .size(px(280.))
                                .size_range(px(220.)..px(520.))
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
            .when_some(self.render_cycle(cx), |root, cycle| root.child(cycle))
            .when(self.finder_open, |root| {
                root.child(self.render_finder_overlay(cx))
            })
            .when_some(self.connect_modal.clone(), |root, modal| root.child(modal))
            .when_some(self.render_guard_confirm_overlay(cx), |root, modal| {
                root.child(modal)
            })
            .when_some(
                self.render_delete_profile_confirm_overlay(cx),
                |root, modal| root.child(modal),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{DemoScene, WorkbenchApp};
    use crate::backend::mock::MockBackend;
    use crate::backend::{
        BackendResult, ConnectInput, ConnectSecretsOverride, ConnectSession, DbGateBackend,
        PgApplyResult, PgDdl, PgQueryResult, PgTableChangesInput, PgTableData, PgTableQueryOptions,
        ProfileAppearance, RedisCommandOutput, RedisKeyDetail, RedisKeyMutationInput,
        RedisScanPage, RefreshResponse, ReorderConnectionsInput, SaveConnectionInput,
        SaveFolderInput, SavedFolder, SavedProfile, TestConnectionResponse, WorkspaceLayout,
    };
    use crate::tokio_bridge::TokioBridge;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    struct DelayedRedisExecBackend {
        inner: MockBackend,
        entered: Arc<AtomicBool>,
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl DbGateBackend for DelayedRedisExecBackend {
        fn is_mock(&self) -> bool {
            true
        }

        async fn list_workspace_layout(&self) -> BackendResult<WorkspaceLayout> {
            self.inner.list_workspace_layout().await
        }

        async fn save_connection(&self, input: SaveConnectionInput) -> BackendResult<SavedProfile> {
            self.inner.save_connection(input).await
        }

        async fn delete_saved_connection(&self, profile_id: &str) -> BackendResult<()> {
            self.inner.delete_saved_connection(profile_id).await
        }

        async fn save_connection_folder(
            &self,
            input: SaveFolderInput,
        ) -> BackendResult<SavedFolder> {
            self.inner.save_connection_folder(input).await
        }

        async fn delete_connection_folder(
            &self,
            folder_id: &str,
        ) -> BackendResult<WorkspaceLayout> {
            self.inner.delete_connection_folder(folder_id).await
        }

        async fn reorder_connections(
            &self,
            input: ReorderConnectionsInput,
        ) -> BackendResult<WorkspaceLayout> {
            self.inner.reorder_connections(input).await
        }

        async fn set_profile_appearance(
            &self,
            profile_id: &str,
            appearance: ProfileAppearance,
        ) -> BackendResult<()> {
            self.inner
                .set_profile_appearance(profile_id, appearance)
                .await
        }

        async fn connect(
            &self,
            input: ConnectInput,
            label: Option<String>,
            appearance: Option<ProfileAppearance>,
        ) -> BackendResult<ConnectSession> {
            self.inner.connect(input, label, appearance).await
        }

        async fn test_connection(
            &self,
            input: ConnectInput,
            profile_id: Option<&str>,
        ) -> BackendResult<TestConnectionResponse> {
            self.inner.test_connection(input, profile_id).await
        }

        async fn connect_saved_connection(
            &self,
            profile_id: &str,
            secrets: Option<ConnectSecretsOverride>,
            database_override: Option<&str>,
        ) -> BackendResult<ConnectSession> {
            self.inner
                .connect_saved_connection(profile_id, secrets, database_override)
                .await
        }

        async fn disconnect(&self, connection_id: &str) -> BackendResult<()> {
            self.inner.disconnect(connection_id).await
        }

        async fn disconnect_all(&self) -> BackendResult<()> {
            self.inner.disconnect_all().await
        }

        async fn refresh(&self, connection_id: &str) -> BackendResult<RefreshResponse> {
            self.inner.refresh(connection_id).await
        }

        async fn switch_database(
            &self,
            connection_id: &str,
            database: &str,
        ) -> BackendResult<ConnectSession> {
            self.inner.switch_database(connection_id, database).await
        }

        async fn execute(&self, connection_id: &str, sql: &str) -> BackendResult<PgQueryResult> {
            self.inner.execute(connection_id, sql).await
        }

        async fn pg_get_ddl(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
        ) -> BackendResult<PgDdl> {
            self.inner.pg_get_ddl(connection_id, schema, table).await
        }

        async fn pg_load_table_data(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
            options: PgTableQueryOptions,
        ) -> BackendResult<PgTableData> {
            self.inner
                .pg_load_table_data(connection_id, schema, table, options)
                .await
        }

        async fn pg_apply_table_changes(
            &self,
            connection_id: &str,
            changes: PgTableChangesInput,
        ) -> BackendResult<PgApplyResult> {
            self.inner
                .pg_apply_table_changes(connection_id, changes)
                .await
        }

        async fn redis_scan(
            &self,
            connection_id: &str,
            pattern: Option<&str>,
            cursor: Option<u64>,
            count: Option<usize>,
        ) -> BackendResult<RedisScanPage> {
            self.inner
                .redis_scan(connection_id, pattern, cursor, count)
                .await
        }

        async fn redis_get(&self, connection_id: &str, key: &str) -> BackendResult<RedisKeyDetail> {
            self.inner.redis_get(connection_id, key).await
        }

        async fn redis_mutate_key(
            &self,
            connection_id: &str,
            mutation: RedisKeyMutationInput,
        ) -> BackendResult<RedisKeyDetail> {
            self.inner.redis_mutate_key(connection_id, mutation).await
        }

        async fn redis_execute(
            &self,
            connection_id: &str,
            command: &str,
        ) -> BackendResult<RedisCommandOutput> {
            self.entered.store(true, Ordering::SeqCst);
            self.release.notified().await;
            self.inner.redis_execute(connection_id, command).await
        }

        async fn redis_current_db(&self, connection_id: &str) -> BackendResult<i64> {
            self.inner.redis_current_db(connection_id).await
        }
    }

    #[gpui::test]
    fn redis_console_db_change_reconciles_sibling_tab_even_when_console_tab_is_closed_in_flight(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(tokio::sync::Notify::new());
        let backend: Arc<dyn DbGateBackend> = Arc::new(DelayedRedisExecBackend {
            inner: MockBackend::new(),
            entered: entered.clone(),
            release: release.clone(),
        });

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let console_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        vcx.run_until_parked();

        let (browser_tab, weak_console) = {
            let mut views = vcx.update(|_, cx| wb.read(cx).redis_views());
            assert_eq!(views.len(), 2);
            let console_tab = views.pop().unwrap();
            let browser_tab = views.pop().unwrap();
            let weak_console = console_tab.downgrade();

            vcx.update(|window, cx| {
                let ta = console_tab.read(cx).console_input_state();
                ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
                console_tab.update(cx, |v, cx| v.execute_console(window, cx));
            });

            let deadline = Instant::now() + Duration::from_secs(5);
            while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(entered.load(Ordering::SeqCst));
            assert!(
                vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis"))
            );

            vcx.update(|_, cx| {
                wb.update(cx, |app, cx| app.close_tab_immediately(&console_tab_id, cx));
            });
            drop(console_tab);
            drop(views);
            (browser_tab, weak_console)
        };
        vcx.run_until_parked();
        assert!(
            weak_console.upgrade().is_none(),
            "console_tab entity must be dropped before releasing delayed SELECT 1"
        );

        release.notify_one();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-cache-redis")
                || browser_tab.read(cx).current_db() != 1
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 1);
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_db_switching()));
        let session_db = vcx.update(|_, cx| {
            wb.read(cx).sessions().iter().find_map(|s| match s {
                ConnectSession::Redis {
                    connection_id,
                    info,
                    ..
                } if connection_id == "conn-prof-cache-redis" => Some(info.db),
                _ => None,
            })
        });
        assert_eq!(session_db, Some(1));
    }
}
