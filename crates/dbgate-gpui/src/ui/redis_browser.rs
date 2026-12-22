use crate::backend::{
    CommandError, ConnectSession, DbGateBackend, EngineKind, REDIS_LIST_ITEM_CHANGED_CODE,
    RedisCommandOutput, RedisKeyDetail, RedisKeyEntry, RedisKeyMutationInput, RedisKeyType,
    RedisListPushPosition, RedisValuePayload, default_accent_for_engine,
    detect_redis_db_change_in_script, format_ttl_full, format_ttl_short,
    normalized_redis_databases, sanitize_redis_command_for_history, script_may_change_redis_db,
};
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use crate::ui::pg_sql_editor::resolve_execution_text;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::{ActiveTheme, Disableable, IconName, Sizable, h_flex, v_flex};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const REDIS_MUTATION_IN_FLIGHT_NOTICE: &str =
    "진행 중인 Redis 변경 작업이 완료된 뒤 다시 시도해 주세요.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedisMutatedKeyState {
    pub exists: bool,
    pub key_type: RedisKeyType,
    pub ttl_seconds: Option<i64>,
}

#[derive(Clone, Debug)]
pub enum RedisBrowserEvent {
    BackendError {
        connection_id: String,
        error: CommandError,
    },
    SessionUpdated(Box<ConnectSession>),
    ConsoleDbChanged {
        connection_id: String,
        db: i64,
    },
    SelectedKeyChanged {
        key: String,
    },
    RequestSwitchDatabase {
        connection_id: String,
        db: i64,
    },
    RequestConsoleExecution {
        connection_id: String,
        script: String,
    },
    KeysRefreshed {
        connection_id: String,
        db: i64,
        keys: Vec<RedisKeyEntry>,
        cursor: u64,
        has_more: bool,
        total_db_keys: u64,
        total_db_keys_known: bool,
        generation: u64,
        shared_scan_seq: u64,
        db_size_seq: u64,
    },
    KeysRefreshFailed {
        connection_id: String,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
    },
    UnfilteredScanStarted {
        connection_id: String,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
    },
    UnfilteredScanCancelled {
        connection_id: String,
        db: i64,
        generation: u64,
        shared_scan_seq: u64,
    },
    FilteredScanSucceeded {
        connection_id: String,
        db: i64,
        total_db_keys: u64,
        total_db_keys_known: bool,
        generation: u64,
        db_size_seq: u64,
    },
    DbSizeObserved {
        connection_id: String,
        db: i64,
        total_db_keys: u64,
        generation: u64,
        db_size_seq: u64,
    },
    KeyMutated {
        connection_id: String,
        db: i64,
        key: String,
        detail: Option<RedisMutatedKeyState>,
        generation: u64,
        shared_scan_seq: u64,
        db_size_seq: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetachedRedisCollectionEdit {
    List {
        value: String,
    },
    Hash {
        field: String,
        value: String,
    },
    CollectionDraft {
        key_type: RedisKeyType,
        field: String,
        value: String,
    },
}

fn format_detached_collection_edit(edit: &DetachedRedisCollectionEdit) -> String {
    match edit {
        DetachedRedisCollectionEdit::List { value } => {
            let display = if value.is_empty() {
                "(빈 문자열)"
            } else {
                value.as_str()
            };
            format!("List 편집 초안: {display}")
        }
        DetachedRedisCollectionEdit::Hash { field, value } => {
            let display = if value.is_empty() {
                "(빈 문자열)"
            } else {
                value.as_str()
            };
            format!("Hash 편집 초안 ({field}): {display}")
        }
        DetachedRedisCollectionEdit::CollectionDraft {
            key_type,
            field,
            value,
        } => {
            let value_display = if value.is_empty() {
                "(빈 문자열)"
            } else {
                value.as_str()
            };
            match key_type {
                RedisKeyType::Hash => {
                    let field_display = if field.is_empty() {
                        "필드 미입력"
                    } else {
                        field.as_str()
                    };
                    format!("Hash 신규 초안 ({field_display}): {value_display}")
                }
                RedisKeyType::ZSet => {
                    let score_display = if field.is_empty() {
                        "미입력"
                    } else {
                        field.as_str()
                    };
                    format!("ZSet 신규 초안 (점수={score_display}): {value_display}")
                }
                RedisKeyType::List => format!("List 신규 초안: {value_display}"),
                RedisKeyType::Set => format!("Set 신규 초안: {value_display}"),
                other => {
                    let field_display = if field.is_empty() {
                        "미입력"
                    } else {
                        field.as_str()
                    };
                    format!(
                        "{} 신규 초안 ({field_display}): {value_display}",
                        other.as_str()
                    )
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct SubmittedCollectionDraft {
    field_text: Option<String>,
    value_text: Option<String>,
    editing_hash_field: Option<String>,
    editing_list_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingRedisLocalAction {
    SelectKey(String),
    Refresh,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RedisViewMode {
    KeyBrowser,
    Console,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RedisTypeFilter {
    All,
    String,
    Hash,
    List,
    Set,
    ZSet,
}

impl RedisTypeFilter {
    fn matches(self, kt: &RedisKeyType) -> bool {
        match self {
            Self::All => true,
            Self::String => *kt == RedisKeyType::String,
            Self::Hash => *kt == RedisKeyType::Hash,
            Self::List => *kt == RedisKeyType::List,
            Self::Set => *kt == RedisKeyType::Set,
            Self::ZSet => *kt == RedisKeyType::ZSet,
        }
    }
}

pub struct RedisBrowserView {
    backend: Arc<dyn DbGateBackend>,
    connection_id: String,
    is_production: bool,
    accent_hex: u32,
    reconnect_required: bool,
    current_db: i64,
    databases: Vec<i64>,
    mode: RedisViewMode,
    type_filter: RedisTypeFilter,
    keys: Vec<RedisKeyEntry>,
    scan_cursor: u64,
    scan_has_more: bool,
    scan_count: usize,
    total_db_keys: u64,
    total_db_keys_known: bool,
    scan_elapsed_ms: u64,
    selected_key: Option<String>,
    key_detail: Option<RedisKeyDetail>,
    loaded_string_value: Option<String>,
    loaded_ttl_value: Option<String>,
    string_draft_recovery_notice: Option<String>,
    status_notice: Option<String>,
    error_message: Option<String>,
    loading_keys: bool,
    loading_detail: bool,
    mutating: bool,
    console_running: bool,
    db_switching: bool,
    disconnected: bool,
    pending_local_action: Option<PendingRedisLocalAction>,
    session_generation: u64,
    shared_keys_issued_seq: Arc<AtomicU64>,
    shared_keys_db_size_issued_seq: Arc<AtomicU64>,
    in_flight_unfiltered_scan_seq: Option<u64>,
    scan_seq: u64,
    key_load_seq: u64,
    settled_key_loads: u64,
    key_mutate_seq: u64,
    console_seq: u64,
    key_list_scroll: UniformListScrollHandle,

    // Inputs for key browser & editors
    pattern_input: Entity<InputState>,
    ttl_input: Entity<InputState>,
    string_editor: Entity<EditorState>,
    add_field_input: Entity<InputState>,
    add_value_input: Entity<InputState>,
    editing_hash_field: Option<String>,
    editing_hash_original_value: Option<String>,
    editing_list_index: Option<usize>,
    editing_list_original_value: Option<String>,
    collection_draft_origin_type: Option<RedisKeyType>,
    detached_collection_edits: Vec<DetachedRedisCollectionEdit>,

    // Inputs & state for Redis console mode
    console_input: Entity<TextareaState>,
    console_history: Vec<RedisCommandOutput>,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RedisBrowserEvent> for RedisBrowserView {}

impl RedisBrowserView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        current_db: i64,
        databases: Vec<i64>,
        initial_mode: RedisViewMode,
        initial_key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_session_state(
            backend,
            connection_id,
            false,
            default_accent_for_engine(EngineKind::Redis, false),
            current_db,
            databases,
            0,
            false,
            initial_mode,
            initial_key,
            false,
            0,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_session_state(
        backend: Arc<dyn DbGateBackend>,
        connection_id: String,
        is_production: bool,
        accent_hex: u32,
        current_db: i64,
        databases: Vec<i64>,
        initial_total_db_keys: u64,
        initial_total_db_keys_known: bool,
        initial_mode: RedisViewMode,
        initial_key: Option<String>,
        initial_db_switching: bool,
        initial_session_generation: u64,
        shared_keys_issued_seq: Arc<AtomicU64>,
        shared_keys_db_size_issued_seq: Arc<AtomicU64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_mock = backend.is_mock();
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
        let console_default = if is_mock {
            "HGETALL session:user:1042"
        } else {
            "PING"
        };
        let console_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Redis 명령 입력 (예: PING, DBSIZE, GET mykey) · ⌘Enter 실행")
                .default_value(console_default)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &pattern_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.scan_keys(true, window, cx);
                }
            },
        ));
        subscriptions.push(cx.observe(&ttl_input, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&string_editor, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&add_field_input, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&add_value_input, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&console_input, |_, _, cx| cx.notify()));

        let mut view = Self {
            backend,
            connection_id,
            is_production,
            accent_hex,
            reconnect_required: false,
            current_db,
            databases: normalized_redis_databases(&databases, current_db),
            mode: initial_mode,
            type_filter: RedisTypeFilter::All,
            keys: Vec::new(),
            scan_cursor: 0,
            scan_has_more: false,
            scan_count: 200,
            total_db_keys: if initial_total_db_keys_known {
                initial_total_db_keys
            } else {
                0
            },
            total_db_keys_known: initial_total_db_keys_known,
            scan_elapsed_ms: 0,
            selected_key: initial_key.clone(),
            key_detail: None,
            loaded_string_value: None,
            loaded_ttl_value: None,
            string_draft_recovery_notice: None,
            status_notice: None,
            error_message: None,
            loading_keys: !initial_db_switching,
            loading_detail: false,
            mutating: false,
            console_running: false,
            db_switching: initial_db_switching,
            disconnected: false,
            pending_local_action: None,
            session_generation: initial_session_generation,
            shared_keys_issued_seq,
            shared_keys_db_size_issued_seq,
            in_flight_unfiltered_scan_seq: None,
            scan_seq: 0,
            key_load_seq: 0,
            settled_key_loads: 0,
            key_mutate_seq: 0,
            console_seq: 0,
            key_list_scroll: UniformListScrollHandle::new(),
            pattern_input,
            ttl_input,
            string_editor,
            add_field_input,
            add_value_input,
            editing_hash_field: None,
            editing_hash_original_value: None,
            editing_list_index: None,
            editing_list_original_value: None,
            collection_draft_origin_type: None,
            detached_collection_edits: Vec::new(),
            console_input,
            console_history: Vec::new(),
            _subscriptions: subscriptions,
        };

        if !initial_db_switching {
            view.scan_keys_now(true, window, cx);
            if initial_mode == RedisViewMode::KeyBrowser
                && let Some(key) = initial_key
            {
                view.select_key_confirmed(key, window, cx);
            }
        }
        view
    }

    pub fn is_loading(&self) -> bool {
        self.loading_keys || self.loading_detail
    }

    pub fn is_loading_detail(&self) -> bool {
        self.loading_detail
    }

    pub fn is_mutating(&self) -> bool {
        self.mutating
    }

    pub fn is_console_running(&self) -> bool {
        self.console_running
    }

    pub fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    pub fn is_production(&self) -> bool {
        self.is_production
    }

    pub fn accent_hex(&self) -> u32 {
        self.accent_hex
    }

    pub fn reconnect_required(&self) -> bool {
        self.reconnect_required
    }

    pub fn settled_key_load_count(&self) -> u64 {
        self.settled_key_loads
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    pub fn status_notice(&self) -> Option<&str> {
        self.status_notice.as_deref()
    }

    pub fn set_pattern(
        &mut self,
        pattern: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = pattern.into();
        self.pattern_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    pub fn string_draft_recovery_notice(&self) -> Option<&str> {
        self.string_draft_recovery_notice.as_deref()
    }

    pub fn update_session_metadata(
        &mut self,
        is_production: bool,
        accent_hex: u32,
        cx: &mut Context<Self>,
    ) {
        self.is_production = is_production;
        self.accent_hex = accent_hex;
        self.reconnect_required = false;
        cx.notify();
    }

    pub fn set_reconnect_required(&mut self, reconnect_required: bool, cx: &mut Context<Self>) {
        self.reconnect_required = reconnect_required;
        cx.notify();
    }

    pub fn set_console_running(&mut self, running: bool, cx: &mut Context<Self>) {
        self.console_running = running;
        if running {
            self.error_message = None;
        }
        cx.notify();
    }

    pub fn apply_workbench_console_output(
        &mut self,
        mut out: RedisCommandOutput,
        cx: &mut Context<Self>,
    ) {
        self.console_running = false;
        out.command = sanitize_redis_command_for_history(&out.command);
        self.console_history.insert(0, out);
        self.error_message = None;
        cx.notify();
    }

    pub fn apply_workbench_console_error(&mut self, message: &str, cx: &mut Context<Self>) {
        self.console_running = false;
        self.error_message = Some(format!("명령 실행 실패: {message}"));
        cx.notify();
    }

    pub fn pending_local_action(&self) -> Option<&PendingRedisLocalAction> {
        self.pending_local_action.as_ref()
    }

    pub fn mutations_disabled(&self) -> bool {
        self.disconnected
            || self.db_switching
            || self.loading_detail
            || self.mutating
            || self.key_detail.as_ref().map(|d| d.key.as_str()) != self.selected_key.as_deref()
    }

    pub fn is_string_editor_readonly(&self) -> bool {
        if self.db_switching || self.loading_detail || self.mutating {
            return true;
        }
        if self.key_detail.is_none() {
            // When detail reload fails after a string/TTL write, keep the editor locally
            // editable for recovery while server writes stay blocked via `mutations_disabled()`.
            return self.loaded_string_value.is_none() || self.disconnected;
        }
        if self.mutations_disabled() {
            return true;
        }
        match self.key_detail.as_ref() {
            Some(detail) if detail.exists => {
                detail.truncated
                    || matches!(
                        detail.payload,
                        RedisValuePayload::String {
                            is_binary: true,
                            ..
                        }
                    )
            }
            _ => true,
        }
    }

    pub fn current_db(&self) -> i64 {
        self.current_db
    }

    pub fn session_generation(&self) -> u64 {
        self.session_generation
    }

    pub fn in_flight_unfiltered_scan_seq(&self) -> Option<u64> {
        self.in_flight_unfiltered_scan_seq
    }

    pub fn databases(&self) -> &[i64] {
        &self.databases
    }

    pub fn keys(&self) -> &[RedisKeyEntry] {
        &self.keys
    }

    pub fn total_db_keys(&self) -> u64 {
        self.total_db_keys
    }

    pub fn total_db_keys_known(&self) -> bool {
        self.total_db_keys_known
    }

    pub fn key_browser_header_label(&self) -> String {
        if self.total_db_keys_known {
            format!("키 브라우저 ({})", self.total_db_keys)
        } else {
            "키 브라우저 (?)".to_string()
        }
    }

    pub fn key_list_subtitle(&self, visible_count: usize) -> String {
        let total = if self.total_db_keys_known {
            self.total_db_keys.to_string()
        } else {
            "?".to_string()
        };
        format!(
            "DB {}개 중 {}개 로드 ({}개 표시) · {} ms",
            total,
            self.keys.len(),
            visible_count,
            self.scan_elapsed_ms
        )
    }

    pub fn shows_non_string_draft_recovery(&self, cx: &App) -> bool {
        if self.key_detail.is_some() || self.loading_detail {
            return false;
        }
        let has_string_draft = self.has_unsaved_string_draft(cx);
        let shows_string_recovery =
            has_string_draft || (!self.disconnected && self.loaded_string_value.is_some());
        if shows_string_recovery {
            return false;
        }
        self.has_unsaved_ttl_draft(cx) || self.has_unsaved_collection_draft(cx)
    }

    pub fn selected_key(&self) -> Option<&str> {
        self.selected_key.as_deref()
    }

    pub fn key_detail(&self) -> Option<&RedisKeyDetail> {
        self.key_detail.as_ref()
    }

    pub fn is_db_switching(&self) -> bool {
        self.db_switching
    }

    pub fn console_input_state(&self) -> Entity<TextareaState> {
        self.console_input.clone()
    }

    pub fn console_history(&self) -> &[RedisCommandOutput] {
        &self.console_history
    }

    pub fn ttl_input_text(&self, cx: &App) -> String {
        self.ttl_input.read(cx).value().to_string()
    }

    pub fn set_ttl_input_text(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        let value = text.into();
        self.ttl_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
        });
        cx.notify();
    }

    pub fn string_editor_text(&self, cx: &App) -> String {
        self.string_editor.read(cx).value().to_string()
    }

    pub fn set_string_editor_text(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_string_editor_readonly() {
            return;
        }
        let value = text.into();
        self.string_editor.update(cx, |editor, cx| {
            editor.set_value(value, window, cx);
        });
        cx.notify();
    }

    pub fn collection_draft_inputs(&self, cx: &App) -> (String, String) {
        (
            self.add_field_input.read(cx).value().to_string(),
            self.add_value_input.read(cx).value().to_string(),
        )
    }

    pub fn editing_hash_field(&self) -> Option<&str> {
        self.editing_hash_field.as_deref()
    }

    pub fn editing_list_index(&self) -> Option<usize> {
        self.editing_list_index
    }

    pub fn detached_collection_edits(&self) -> &[DetachedRedisCollectionEdit] {
        &self.detached_collection_edits
    }

    fn detach_active_list_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_list_index.take().is_some() {
            self.editing_list_original_value = None;
            let value = self.add_value_input.read(cx).value().to_string();
            self.detached_collection_edits
                .push(DetachedRedisCollectionEdit::List { value });
            self.add_value_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn detach_active_hash_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(orig_field) = self.editing_hash_field.take() {
            self.editing_hash_original_value = None;
            let field = self.add_field_input.read(cx).value().to_string();
            let value = self.add_value_input.read(cx).value().to_string();
            self.detached_collection_edits
                .push(DetachedRedisCollectionEdit::Hash {
                    field: if field.is_empty() { orig_field } else { field },
                    value,
                });
            self.add_field_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.add_value_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn detach_unsubmitted_collection_inputs(
        &mut self,
        key_type: RedisKeyType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing_hash_field.is_some() || self.editing_list_index.is_some() {
            return;
        }
        let field = self.add_field_input.read(cx).value().to_string();
        let value = self.add_value_input.read(cx).value().to_string();
        if field.is_empty() && value.is_empty() {
            return;
        }
        self.detached_collection_edits
            .push(DetachedRedisCollectionEdit::CollectionDraft {
                key_type,
                field,
                value,
            });
        self.add_field_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.add_value_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub fn set_collection_draft_inputs(
        &mut self,
        field: Option<&str>,
        value: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        if let Some(f) = field {
            let owned = f.to_owned();
            self.add_field_input
                .update(cx, |i, cx| i.set_value(owned, window, cx));
        }
        if let Some(v) = value {
            let owned = v.to_owned();
            self.add_value_input
                .update(cx, |i, cx| i.set_value(owned, window, cx));
        }
        cx.notify();
    }

    pub fn begin_edit_hash_field(
        &mut self,
        field: String,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        if self.editing_hash_field.as_deref() == Some(field.as_str()) {
            self.add_value_input.update(cx, |i, cx| {
                i.focus(window, cx);
            });
            cx.notify();
            return;
        }
        if let Some(prev_field) = self.editing_hash_field.clone() {
            let cur_field = self.add_field_input.read(cx).value().to_string();
            let cur_val = self.add_value_input.read(cx).value().to_string();
            if cur_field != prev_field
                || Some(cur_val.as_str()) != self.editing_hash_original_value.as_deref()
            {
                self.detach_active_hash_edit(window, cx);
            } else {
                self.editing_hash_field = None;
                self.editing_hash_original_value = None;
            }
        } else if !self.add_field_input.read(cx).value().is_empty()
            || !self.add_value_input.read(cx).value().is_empty()
        {
            self.detach_unsubmitted_collection_inputs(RedisKeyType::Hash, window, cx);
        }
        let original_from_detail = self.key_detail.as_ref().and_then(|detail| {
            if !detail.exists {
                return None;
            }
            match &detail.payload {
                RedisValuePayload::Hash(entries) => entries
                    .iter()
                    .find(|(entry_field, _)| entry_field == &field)
                    .map(|(_, entry_val)| entry_val.clone()),
                _ => None,
            }
        });
        self.editing_hash_field = Some(field.clone());
        self.editing_hash_original_value = original_from_detail.or_else(|| Some(value.clone()));
        self.add_field_input
            .update(cx, |i, cx| i.set_value(field, window, cx));
        self.add_value_input.update(cx, |i, cx| {
            i.set_value(value, window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    pub fn begin_edit_list_index(
        &mut self,
        index: usize,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        if self.editing_list_index == Some(index) {
            self.add_value_input.update(cx, |i, cx| {
                i.focus(window, cx);
            });
            cx.notify();
            return;
        }
        if self.editing_list_index.is_some() {
            let current_val = self.add_value_input.read(cx).value().to_string();
            if Some(current_val.as_str()) != self.editing_list_original_value.as_deref() {
                self.detach_active_list_edit(window, cx);
            } else {
                self.editing_list_index = None;
                self.editing_list_original_value = None;
            }
        } else if !self.add_value_input.read(cx).value().is_empty() {
            self.detach_unsubmitted_collection_inputs(RedisKeyType::List, window, cx);
        }
        let original_from_detail = self.key_detail.as_ref().and_then(|detail| {
            if !detail.exists {
                return None;
            }
            match &detail.payload {
                RedisValuePayload::List(items) => items.get(index).cloned(),
                _ => None,
            }
        });
        self.editing_list_index = Some(index);
        self.editing_list_original_value = original_from_detail.or_else(|| Some(value.clone()));
        self.add_value_input.update(cx, |i, cx| {
            i.set_value(value, window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    pub fn submit_string_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutations_disabled() {
            return;
        }
        let Some(detail) = self.key_detail.as_ref() else {
            return;
        };
        if !detail.exists
            || detail.truncated
            || !matches!(
                detail.payload,
                RedisValuePayload::String {
                    is_binary: false,
                    ..
                }
            )
        {
            return;
        }
        let key = detail.key.clone();
        let value = self.string_editor.read(cx).value().to_string();
        self.run_mutation(
            RedisKeyMutationInput::StringSet {
                key,
                value,
                ttl_seconds: None,
            },
            "String 값을 저장했습니다 (SET).",
            None,
            window,
            cx,
        );
    }

    pub fn submit_hash_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        let raw_field = self.add_field_input.read(cx).value().to_string();
        let field = raw_field.trim().to_string();
        if field.is_empty() {
            return;
        }
        let value = self.add_value_input.read(cx).value().to_string();
        let orig = self.editing_hash_field.clone();
        let submitted = SubmittedCollectionDraft {
            field_text: Some(raw_field),
            value_text: Some(value.clone()),
            editing_hash_field: orig.clone(),
            editing_list_index: None,
        };
        self.run_mutation(
            RedisKeyMutationInput::HashSet {
                key,
                field,
                value,
                original_field: orig,
            },
            "Hash 필드를 저장했습니다 (HSET).",
            Some(submitted),
            window,
            cx,
        );
    }

    pub fn submit_hash_delete(
        &mut self,
        field: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        self.run_mutation(
            RedisKeyMutationInput::HashDelete { key, field },
            "Hash 필드를 삭제했습니다 (HDEL).",
            None,
            window,
            cx,
        );
    }

    pub fn submit_list_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        let Some(ix) = self.editing_list_index else {
            return;
        };
        let value = self.add_value_input.read(cx).value().to_string();
        let submitted = SubmittedCollectionDraft {
            field_text: None,
            value_text: Some(value.clone()),
            editing_hash_field: None,
            editing_list_index: Some(ix),
        };
        self.run_mutation(
            RedisKeyMutationInput::ListSet {
                key,
                index: ix as i64,
                value,
                expected_value: self.editing_list_original_value.clone(),
            },
            "List 항목을 수정했습니다 (LSET).",
            Some(submitted),
            window,
            cx,
        );
    }

    pub fn submit_list_push(
        &mut self,
        position: RedisListPushPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        let value = self.add_value_input.read(cx).value().to_string();
        if value.is_empty() {
            return;
        }
        let notice = match position {
            RedisListPushPosition::Head => "List 앞에 추가했습니다 (LPUSH).",
            RedisListPushPosition::Tail => "List 뒤에 추가했습니다 (RPUSH).",
        };
        let submitted = SubmittedCollectionDraft {
            field_text: None,
            value_text: Some(value.clone()),
            editing_hash_field: None,
            editing_list_index: None,
        };
        self.run_mutation(
            RedisKeyMutationInput::ListPush {
                key,
                value,
                position: Some(position),
            },
            notice,
            Some(submitted),
            window,
            cx,
        );
    }

    pub fn submit_set_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        let raw_member = self.add_value_input.read(cx).value().to_string();
        let member = raw_member.trim().to_string();
        if member.is_empty() {
            return;
        }
        let submitted = SubmittedCollectionDraft {
            field_text: None,
            value_text: Some(raw_member),
            editing_hash_field: None,
            editing_list_index: None,
        };
        self.run_mutation(
            RedisKeyMutationInput::SetAdd { key, member },
            "Set 멤버를 추가했습니다 (SADD).",
            Some(submitted),
            window,
            cx,
        );
    }

    pub fn submit_set_remove(
        &mut self,
        member: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        self.run_mutation(
            RedisKeyMutationInput::SetRemove { key, member },
            "Set 멤버를 제거했습니다 (SREM).",
            None,
            window,
            cx,
        );
    }

    pub fn submit_zset_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        let raw_score = self.add_field_input.read(cx).value().to_string();
        let Ok(score) = raw_score.trim().parse::<f64>() else {
            self.error_message = Some("유효한 숫자 점수(Score)를 입력하세요.".into());
            cx.notify();
            return;
        };
        let raw_member = self.add_value_input.read(cx).value().to_string();
        let member = raw_member.trim().to_string();
        if member.is_empty() {
            return;
        }
        let submitted = SubmittedCollectionDraft {
            field_text: Some(raw_score),
            value_text: Some(raw_member),
            editing_hash_field: None,
            editing_list_index: None,
        };
        self.run_mutation(
            RedisKeyMutationInput::ZsetAdd { key, member, score },
            "ZSet 멤버를 추가/갱신했습니다 (ZADD).",
            Some(submitted),
            window,
            cx,
        );
    }

    pub fn submit_zset_remove(
        &mut self,
        member: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutations_disabled() {
            return;
        }
        let Some(key) = self.selected_key.clone() else {
            return;
        };
        self.run_mutation(
            RedisKeyMutationInput::ZsetRemove { key, member },
            "ZSet 멤버를 제거했습니다 (ZREM).",
            None,
            window,
            cx,
        );
    }

    pub fn active_console_command(&self, cx: &App) -> String {
        let state = self.console_input.read(cx);
        let full = state.value();
        let selected = state.selected_value();
        resolve_execution_text(&full, &selected).trim().to_owned()
    }

    pub fn has_unsaved_string_draft(&self, cx: &App) -> bool {
        let current = self.string_editor.read(cx).value();
        self.loaded_string_value
            .as_deref()
            .is_some_and(|loaded| current.as_str() != loaded)
    }

    pub fn has_unsaved_collection_draft(&self, cx: &App) -> bool {
        let field_val = self.add_field_input.read(cx).value();
        let value_val = self.add_value_input.read(cx).value();
        self.editing_hash_field.is_some()
            || self.editing_list_index.is_some()
            || !self.detached_collection_edits.is_empty()
            || !field_val.is_empty()
            || !value_val.is_empty()
    }

    pub fn has_unsaved_ttl_draft(&self, cx: &App) -> bool {
        let current = self.ttl_input.read(cx).value();
        let current_trimmed = current.trim();
        self.loaded_ttl_value
            .as_deref()
            .is_some_and(|loaded| current_trimmed != loaded)
    }

    pub fn has_unsaved_draft(&self, cx: &App) -> bool {
        self.has_unsaved_string_draft(cx)
            || self.has_unsaved_collection_draft(cx)
            || self.has_unsaved_ttl_draft(cx)
    }

    pub fn dirty_count(&self, cx: &App) -> usize {
        usize::from(self.has_unsaved_draft(cx))
    }

    pub fn set_db_switching(
        &mut self,
        switching: bool,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.db_switching = switching;
        self.session_generation = generation;
        if switching {
            self.in_flight_unfiltered_scan_seq = None;
            self.scan_seq = self.scan_seq.wrapping_add(1);
            self.key_load_seq = self.key_load_seq.wrapping_add(1);
            self.key_mutate_seq = self.key_mutate_seq.wrapping_add(1);
            self.console_seq = self.console_seq.wrapping_add(1);
            self.loading_keys = false;
            self.loading_detail = false;
            self.mutating = false;
            self.console_running = false;
            self.pending_local_action = None;
        }
        cx.notify();
    }

    /// Marks the browser disconnected while keeping any unsaved draft visible for review or discard.
    pub fn mark_disconnected(&mut self, cx: &mut Context<Self>) {
        self.disconnected = true;
        self.db_switching = false;
        self.loading_keys = false;
        self.loading_detail = false;
        self.mutating = false;
        self.console_running = false;
        self.pending_local_action = None;
        self.status_notice = None;
        self.in_flight_unfiltered_scan_seq = None;
        self.scan_seq = self.scan_seq.wrapping_add(1);
        self.key_load_seq = self.key_load_seq.wrapping_add(1);
        self.key_mutate_seq = self.key_mutate_seq.wrapping_add(1);
        self.console_seq = self.console_seq.wrapping_add(1);
        cx.notify();
    }

    pub fn discard_detached_collection_edits(&mut self, cx: &mut Context<Self>) {
        if self.mutating {
            return;
        }
        self.detached_collection_edits.clear();
        cx.notify();
    }

    pub fn discard_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        if let Some(loaded) = self.loaded_string_value.clone() {
            self.string_editor.update(cx, |editor, cx| {
                editor.set_value(loaded, window, cx);
            });
            if self.key_detail.is_none() {
                self.loaded_string_value = None;
            }
        }
        if let Some(loaded_ttl) = self.loaded_ttl_value.clone() {
            self.ttl_input.update(cx, |input, cx| {
                input.set_value(loaded_ttl, window, cx);
            });
            if self.key_detail.is_none() {
                self.loaded_ttl_value = None;
            }
        }
        if let Some(recovery_notice) = self.string_draft_recovery_notice.take()
            && self.error_message.as_deref() == Some(recovery_notice.as_str())
        {
            self.error_message = None;
        }
        self.editing_hash_field = None;
        self.editing_hash_original_value = None;
        self.editing_list_index = None;
        self.editing_list_original_value = None;
        self.collection_draft_origin_type = None;
        self.detached_collection_edits.clear();
        self.pending_local_action = None;
        self.add_field_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.add_value_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.status_notice = Some("저장되지 않은 초안을 취소했습니다.".into());
        cx.notify();
    }

    pub fn cancel_pending_local_action(&mut self, cx: &mut Context<Self>) {
        self.pending_local_action = None;
        cx.notify();
    }

    pub fn confirm_pending_local_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        let Some(action) = self.pending_local_action.take() else {
            return;
        };
        if self.db_switching || self.disconnected {
            cx.notify();
            return;
        }
        match action {
            PendingRedisLocalAction::SelectKey(key) => {
                self.select_key_confirmed(key, window, cx);
            }
            PendingRedisLocalAction::Refresh => {
                self.scan_keys_now(true, window, cx);
                if let Some(key) = self.selected_key.clone() {
                    self.select_key_confirmed(key, window, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn request_switch_db(&mut self, db: i64, cx: &mut Context<Self>) {
        if db == self.current_db || self.db_switching || self.disconnected {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        cx.emit(RedisBrowserEvent::RequestSwitchDatabase {
            connection_id: self.connection_id.clone(),
            db,
        });
    }

    pub fn request_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.db_switching || self.disconnected {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        if self.has_unsaved_draft(cx) {
            self.pending_local_action = Some(PendingRedisLocalAction::Refresh);
            cx.notify();
            return;
        }
        self.scan_keys_now(true, window, cx);
        if let Some(key) = self.selected_key.clone() {
            self.select_key_confirmed(key, window, cx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reset_state_for_db(
        &mut self,
        db: i64,
        databases: Vec<i64>,
        total_db_keys: u64,
        total_db_keys_known: bool,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.current_db = db;
        self.session_generation = generation;
        self.db_switching = false;
        self.databases = normalized_redis_databases(&databases, db);
        self.in_flight_unfiltered_scan_seq = None;
        self.scan_seq = self.scan_seq.wrapping_add(1);
        self.key_load_seq = self.key_load_seq.wrapping_add(1);
        self.key_mutate_seq = self.key_mutate_seq.wrapping_add(1);
        self.console_seq = self.console_seq.wrapping_add(1);
        self.selected_key = None;
        self.key_detail = None;
        self.loaded_string_value = None;
        self.loaded_ttl_value = None;
        self.string_draft_recovery_notice = None;
        self.status_notice = None;
        self.editing_hash_field = None;
        self.editing_hash_original_value = None;
        self.editing_list_index = None;
        self.editing_list_original_value = None;
        self.collection_draft_origin_type = None;
        self.detached_collection_edits.clear();
        self.loading_keys = false;
        self.loading_detail = false;
        self.mutating = false;
        self.console_running = false;
        self.pending_local_action = None;
        self.keys.clear();
        self.scan_cursor = 0;
        self.scan_has_more = false;
        self.total_db_keys = if total_db_keys_known {
            total_db_keys
        } else {
            0
        };
        self.total_db_keys_known = total_db_keys_known;
        self.ttl_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.string_editor
            .update(cx, |editor, cx| editor.set_value("", window, cx));
        self.add_field_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.add_value_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_db_state(
        &mut self,
        db: i64,
        databases: Vec<i64>,
        total_db_keys: u64,
        total_db_keys_known: bool,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.reset_state_for_db(
            db,
            databases,
            total_db_keys,
            total_db_keys_known,
            generation,
            window,
            cx,
        );
        self.scan_keys_now(true, window, cx)
    }

    pub fn sync_db_state_without_scan(
        &mut self,
        db: i64,
        databases: Vec<i64>,
        generation: u64,
        error_message: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_state_for_db(db, databases, 0, false, generation, window, cx);
        self.error_message = error_message;
        cx.notify();
    }

    pub fn select_key(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.db_switching || self.disconnected {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        if self.has_unsaved_draft(cx) {
            self.pending_local_action = Some(PendingRedisLocalAction::SelectKey(key));
            cx.notify();
            return;
        }
        self.select_key_confirmed(key, window, cx);
    }

    fn select_key_confirmed(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.db_switching || self.disconnected {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        self.mode = RedisViewMode::KeyBrowser;
        self.selected_key = Some(key.clone());
        self.key_detail = None;
        self.pending_local_action = None;
        self.editing_hash_field = None;
        self.editing_hash_original_value = None;
        self.editing_list_index = None;
        self.editing_list_original_value = None;
        self.collection_draft_origin_type = None;
        self.detached_collection_edits.clear();
        self.loaded_string_value = None;
        self.loaded_ttl_value = None;
        self.string_draft_recovery_notice = None;
        self.ttl_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.string_editor
            .update(cx, |editor, cx| editor.set_value("", window, cx));
        self.add_field_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.add_value_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.loading_detail = true;
        self.error_message = None;
        self.key_load_seq = self.key_load_seq.wrapping_add(1);
        cx.emit(RedisBrowserEvent::SelectedKeyChanged { key: key.clone() });
        let req_seq = self.key_load_seq;
        let expected_gen = self.session_generation;
        let expected_db = self.current_db;
        let expected_key = key.clone();

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend.redis_get_in_db(&conn_id, Some(expected_db), &key).await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.settled_key_loads = view.settled_key_loads.wrapping_add(1);
                if view.key_load_seq != req_seq
                    || view.session_generation != expected_gen
                    || view.current_db != expected_db
                    || view.selected_key.as_deref() != Some(expected_key.as_str())
                {
                    cx.notify();
                    return;
                }
                view.loading_detail = false;
                match res {
                    Ok(detail) => {
                        view.apply_loaded_detail(detail, false, false, true, window, cx);
                    }
                    Err(err) => {
                        view.key_detail = None;
                        view.error_message = Some(format!("키 조회 실패: {}", err.message));
                        cx.emit(RedisBrowserEvent::BackendError {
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

    fn apply_loaded_detail(
        &mut self,
        detail: RedisKeyDetail,
        preserve_string_draft: bool,
        preserve_ttl_draft: bool,
        clear_collection_targets: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_collection_type = self.collection_draft_origin_type.clone().or_else(|| {
            self.key_detail
                .as_ref()
                .filter(|d| {
                    d.exists
                        && matches!(
                            d.key_type,
                            RedisKeyType::Hash
                                | RedisKeyType::List
                                | RedisKeyType::Set
                                | RedisKeyType::ZSet
                        )
                })
                .map(|d| d.key_type.clone())
        });
        let keep_string_draft = preserve_string_draft && self.has_unsaved_string_draft(cx);
        let keep_ttl_draft = preserve_ttl_draft && self.has_unsaved_ttl_draft(cx);
        let is_editable_string = detail.exists
            && !detail.truncated
            && matches!(
                detail.payload,
                RedisValuePayload::String {
                    is_binary: false,
                    ..
                }
            );
        if keep_string_draft && !is_editable_string {
            let reason = if !detail.exists {
                "TTL 변경 후 재조회한 키가 만료되었거나 존재하지 않습니다.".to_string()
            } else if matches!(
                detail.payload,
                RedisValuePayload::String {
                    is_binary: true,
                    ..
                }
            ) {
                "TTL 변경 후 재조회한 키가 바이너리 String 데이터로 변경되었습니다.".to_string()
            } else if detail.truncated && matches!(detail.payload, RedisValuePayload::String { .. })
            {
                "TTL 변경 후 재조회한 String 값이 크기 제한을 초과해 일부 미리보기만 반환되었습니다."
                    .to_string()
            } else if detail.key_type != RedisKeyType::String {
                format!(
                    "TTL 변경 후 재조회한 키 타입이 `{}`(으)로 변경되었습니다.",
                    detail.key_type.as_str()
                )
            } else {
                format!(
                    "TTL 변경 후 재조회한 키(`{}`)를 편집 가능한 String으로 표시할 수 없습니다.",
                    detail.key_type.as_str()
                )
            };
            let recovery_notice = format!(
                "{reason} 작성 중이던 미저장 String 초안은 안전하게 보존되었으며, 새로고침하거나 초안을 폐기하기 전까지 서버 저장(SET/TTL)이 차단됩니다."
            );
            self.key_detail = None;
            self.loaded_ttl_value = None;
            self.ttl_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.detach_active_hash_edit(window, cx);
            self.detach_active_list_edit(window, cx);
            if let Some(orig_type) = prev_collection_type.clone()
                && (!detail.exists || detail.key_type != orig_type)
            {
                self.detach_unsubmitted_collection_inputs(orig_type, window, cx);
            }
            self.collection_draft_origin_type = None;
            self.status_notice = None;
            self.string_draft_recovery_notice = Some(recovery_notice.clone());
            self.error_message = Some(recovery_notice);
            return;
        }
        if keep_ttl_draft && !detail.exists {
            let recovery_notice = "변경 후 재조회한 키가 만료되었거나 존재하지 않습니다. 입력 중이던 미저장 TTL 초안은 안전하게 보존되었으며, 새로고침하거나 초안을 폐기하기 전까지 서버 저장(SET/TTL)이 차단됩니다.".to_string();
            self.key_detail = None;
            self.loaded_string_value = None;
            self.detach_active_hash_edit(window, cx);
            self.detach_active_list_edit(window, cx);
            if let Some(orig_type) = prev_collection_type.clone()
                && (!detail.exists || detail.key_type != orig_type)
            {
                self.detach_unsubmitted_collection_inputs(orig_type, window, cx);
            }
            self.collection_draft_origin_type = None;
            self.status_notice = None;
            self.string_draft_recovery_notice = Some(recovery_notice.clone());
            self.error_message = Some(recovery_notice);
            return;
        }
        self.string_draft_recovery_notice = None;
        if detail.exists {
            let ttl_str = detail
                .ttl_seconds
                .filter(|t| *t > 0)
                .map(|t| t.to_string())
                .unwrap_or_default();
            self.loaded_ttl_value = Some(ttl_str.clone());
            if !keep_ttl_draft {
                self.ttl_input.update(cx, |input, cx| {
                    input.set_value(ttl_str, window, cx);
                });
            }
        } else {
            self.loaded_ttl_value = None;
            self.ttl_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        if detail.exists
            && let RedisValuePayload::String {
                ref value,
                is_binary,
            } = detail.payload
        {
            if !detail.truncated && !is_binary {
                self.loaded_string_value = Some(value.clone());
                if !keep_string_draft {
                    let text_clone = value.clone();
                    self.string_editor.update(cx, |editor, cx| {
                        editor.set_value(text_clone, window, cx);
                    });
                }
            } else {
                self.loaded_string_value = None;
                let text_clone = value.clone();
                self.string_editor.update(cx, |editor, cx| {
                    editor.set_value(text_clone, window, cx);
                });
            }
        } else {
            self.loaded_string_value = None;
        }
        let (field_ph, val_ph) = match detail.key_type {
            RedisKeyType::Hash => ("새 필드 이름", "값"),
            RedisKeyType::ZSet => ("점수 (Score)", "멤버"),
            RedisKeyType::List => ("필드", "새 List 항목 값"),
            RedisKeyType::Set => ("필드", "새 Set 멤버"),
            _ => ("필드", "값"),
        };
        self.add_field_input
            .update(cx, |input, cx| input.set_placeholder(field_ph, window, cx));
        self.add_value_input
            .update(cx, |input, cx| input.set_placeholder(val_ph, window, cx));
        if clear_collection_targets {
            self.editing_hash_field = None;
            self.editing_hash_original_value = None;
            self.editing_list_index = None;
            self.editing_list_original_value = None;
        } else {
            if let Some(ix) = self.editing_list_index {
                let list_target_still_valid = detail.exists
                    && match &detail.payload {
                        RedisValuePayload::List(items) => items.get(ix).is_some_and(|current| {
                            self.editing_list_original_value
                                .as_deref()
                                .is_none_or(|orig| orig == current.as_str())
                        }),
                        _ => false,
                    };
                if !list_target_still_valid {
                    self.detach_active_list_edit(window, cx);
                }
            }
            if let Some(ref field) = self.editing_hash_field {
                let hash_target_still_valid = detail.exists
                    && match &detail.payload {
                        RedisValuePayload::Hash(entries) => {
                            entries.iter().any(|(entry_field, _)| entry_field == field)
                        }
                        _ => false,
                    };
                if !hash_target_still_valid {
                    self.detach_active_hash_edit(window, cx);
                }
            }
            if let Some(orig_type) = prev_collection_type
                && (!detail.exists || detail.key_type != orig_type)
            {
                self.detach_unsubmitted_collection_inputs(orig_type, window, cx);
            }
        }
        self.collection_draft_origin_type = if detail.exists
            && matches!(
                detail.key_type,
                RedisKeyType::Hash | RedisKeyType::List | RedisKeyType::Set | RedisKeyType::ZSet
            )
        {
            Some(detail.key_type.clone())
        } else {
            None
        };
        self.key_detail = Some(detail);
    }

    pub fn scan_keys(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.db_switching || self.disconnected {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        if reset && self.has_unsaved_draft(cx) {
            self.pending_local_action = Some(PendingRedisLocalAction::Refresh);
            cx.notify();
            return;
        }
        self.scan_keys_now(reset, window, cx);
    }

    fn scan_keys_now(
        &mut self,
        reset: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if self.db_switching || self.disconnected {
            return None;
        }
        let prev_in_flight_unfiltered = self.in_flight_unfiltered_scan_seq.take();
        self.loading_keys = true;
        self.scan_seq = self.scan_seq.wrapping_add(1);
        let req_seq = self.scan_seq;
        let expected_gen = self.session_generation;
        let expected_db = self.current_db;
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let raw_pat = self.pattern_input.read(cx).value().trim().to_string();
        let pattern = if raw_pat.is_empty() || raw_pat == "*" {
            None
        } else {
            Some(raw_pat)
        };
        let is_filtered = pattern.is_some();
        let is_unfiltered_reset = reset && !is_filtered;
        let is_filtered_reset = reset && is_filtered;
        let shared_scan_seq = is_unfiltered_reset
            .then(|| self.shared_keys_issued_seq.fetch_add(1, Ordering::SeqCst) + 1);
        let db_size_seq = self
            .shared_keys_db_size_issued_seq
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        self.in_flight_unfiltered_scan_seq = shared_scan_seq;
        if let Some(next_seq) = shared_scan_seq {
            cx.emit(RedisBrowserEvent::UnfilteredScanStarted {
                connection_id: self.connection_id.clone(),
                db: expected_db,
                generation: expected_gen,
                shared_scan_seq: next_seq,
            });
        } else if let Some(cancelled_seq) = prev_in_flight_unfiltered {
            cx.emit(RedisBrowserEvent::UnfilteredScanCancelled {
                connection_id: self.connection_id.clone(),
                db: expected_db,
                generation: expected_gen,
                shared_scan_seq: cancelled_seq,
            });
        }
        let cursor = if reset { Some(0) } else { Some(self.scan_cursor) };
        let count = Some(self.scan_count);

        let task = TokioBridge::spawn(cx, async move {
            backend
                .redis_scan_in_db(&conn_id, Some(expected_db), pattern.as_deref(), cursor, count)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.scan_seq != req_seq
                    || view.session_generation != expected_gen
                    || view.current_db != expected_db
                {
                    return;
                }
                if shared_scan_seq.is_some()
                    && view.in_flight_unfiltered_scan_seq == shared_scan_seq
                {
                    view.in_flight_unfiltered_scan_seq = None;
                }
                view.loading_keys = false;
                match res {
                    Ok(page) => {
                        if view.string_draft_recovery_notice.is_none() {
                            view.error_message = None;
                        }
                        if reset {
                            view.keys = page.keys;
                        } else {
                            let mut seen: HashSet<String> =
                                view.keys.iter().map(|k| k.key.clone()).collect();
                            for entry in page.keys {
                                if seen.insert(entry.key.clone()) {
                                    view.keys.push(entry);
                                }
                            }
                        }
                        view.scan_cursor = page.cursor;
                        view.scan_has_more = page.has_more;
                        if page.total_db_keys_known {
                            view.total_db_keys = page.total_db_keys;
                            view.total_db_keys_known = true;
                        } else if is_unfiltered_reset && !page.has_more {
                            view.total_db_keys = view.keys.len() as u64;
                            view.total_db_keys_known = true;
                        } else if !is_filtered
                            && view.total_db_keys_known
                            && view.total_db_keys < view.keys.len() as u64
                        {
                            view.total_db_keys = view.keys.len() as u64;
                        }
                        view.scan_elapsed_ms = page.elapsed_ms;
                        if let Some(shared_scan_seq) = shared_scan_seq {
                            cx.emit(RedisBrowserEvent::KeysRefreshed {
                                connection_id: view.connection_id.clone(),
                                db: view.current_db,
                                keys: view.keys.clone(),
                                cursor: view.scan_cursor,
                                has_more: view.scan_has_more,
                                total_db_keys: page.total_db_keys,
                                total_db_keys_known: page.total_db_keys_known,
                                generation: view.session_generation,
                                shared_scan_seq,
                                db_size_seq,
                            });
                        } else if is_filtered_reset {
                            cx.emit(RedisBrowserEvent::FilteredScanSucceeded {
                                connection_id: view.connection_id.clone(),
                                db: view.current_db,
                                total_db_keys: page.total_db_keys,
                                total_db_keys_known: page.total_db_keys_known,
                                generation: view.session_generation,
                                db_size_seq,
                            });
                        } else if !reset && page.total_db_keys_known {
                            cx.emit(RedisBrowserEvent::DbSizeObserved {
                                connection_id: view.connection_id.clone(),
                                db: view.current_db,
                                total_db_keys: page.total_db_keys,
                                generation: view.session_generation,
                                db_size_seq,
                            });
                        }
                        if reset
                            && view.mode == RedisViewMode::KeyBrowser
                            && view.selected_key.is_none()
                            && !view.mutating
                            && let Some(first) = view.keys.first().map(|k| k.key.clone())
                        {
                            view.select_key_confirmed(first, window, cx);
                        }
                    }
                    Err(err) => {
                        let disconnected = err.disconnected;
                        view.error_message = Some(format!("SCAN 실패: {}", err.message));
                        if !disconnected
                            && let Some(shared_scan_seq) = shared_scan_seq
                        {
                            cx.emit(RedisBrowserEvent::KeysRefreshFailed {
                                connection_id: view.connection_id.clone(),
                                db: view.current_db,
                                generation: view.session_generation,
                                shared_scan_seq,
                            });
                        }
                        cx.emit(RedisBrowserEvent::BackendError {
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
        shared_scan_seq
    }

    pub fn switch_db(&mut self, db: i64, window: &mut Window, cx: &mut Context<Self>) {
        if db == self.current_db
            || self.db_switching
            || self.disconnected
            || self.console_running
        {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        self.db_switching = true;
        self.loading_keys = true;
        self.error_message = None;
        self.pending_local_action = None;
        self.mutating = false;
        self.console_running = false;
        self.in_flight_unfiltered_scan_seq = None;
        self.scan_seq = self.scan_seq.wrapping_add(1);
        self.key_load_seq = self.key_load_seq.wrapping_add(1);
        self.key_mutate_seq = self.key_mutate_seq.wrapping_add(1);
        self.console_seq = self.console_seq.wrapping_add(1);
        let expected_gen = self.session_generation;
        let previous_db = self.current_db;
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let db_str = db.to_string();
        let task = TokioBridge::spawn(cx, async move {
            let res = backend.switch_database(&conn_id, &db_str).await;
            let observed_db = match &res {
                Err(err) if !err.disconnected => backend.redis_current_db(&conn_id).await.ok(),
                _ => None,
            };
            Ok((res, observed_db))
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.session_generation != expected_gen {
                    return;
                }
                view.db_switching = false;
                view.loading_keys = false;
                let (switch_res, observed_db) = match res {
                    Ok(pair) => pair,
                    Err(err) => (Err(err), None),
                };
                match switch_res {
                    Ok(session) => {
                        if let ConnectSession::Redis {
                            ref info,
                            ref keys,
                            cursor,
                            has_more,
                            ref databases,
                            ..
                        } = session
                        {
                            view.current_db = info.db;
                            view.databases = normalized_redis_databases(databases, info.db);
                            view.keys = keys.clone();
                            view.scan_cursor = cursor;
                            view.scan_has_more = has_more;
                            view.total_db_keys = if info.db_size_known {
                                info.db_size
                            } else {
                                0
                            };
                            view.total_db_keys_known = info.db_size_known;
                            view.selected_key = None;
                            view.key_detail = None;
                            view.loaded_string_value = None;
                            view.loaded_ttl_value = None;
                            view.string_draft_recovery_notice = None;
                            view.editing_hash_field = None;
                            view.editing_hash_original_value = None;
                            view.editing_list_index = None;
                            view.editing_list_original_value = None;
                            view.collection_draft_origin_type = None;
                            view.detached_collection_edits.clear();
                            view.ttl_input
                                .update(cx, |i, cx| i.set_value("", window, cx));
                            view.add_field_input
                                .update(cx, |i, cx| i.set_value("", window, cx));
                            view.add_value_input
                                .update(cx, |i, cx| i.set_value("", window, cx));
                            view.string_editor
                                .update(cx, |e, cx| e.set_value("", window, cx));
                            view.status_notice = Some(format!("db{} 로 전환했습니다.", info.db));
                            if view.mode == RedisViewMode::KeyBrowser
                                && let Some(first) = view.keys.first().map(|k| k.key.clone())
                            {
                                view.select_key_confirmed(first, window, cx);
                            }
                        }
                        cx.emit(RedisBrowserEvent::SessionUpdated(Box::new(session)));
                    }
                    Err(err) => {
                        if !err.disconnected
                            && let Some(actual_db) = observed_db
                            && actual_db != previous_db
                        {
                            let dbs = normalized_redis_databases(&view.databases, actual_db);
                            view.sync_db_state_without_scan(
                                actual_db,
                                dbs,
                                expected_gen,
                                Some(format!(
                                    "db{actual_db} 로 전환되었으나 키 조회에 실패했습니다: {}",
                                    err.message
                                )),
                                window,
                                cx,
                            );
                            cx.emit(RedisBrowserEvent::ConsoleDbChanged {
                                connection_id: view.connection_id.clone(),
                                db: actual_db,
                            });
                        } else {
                            view.error_message = Some(format!("DB 전환 실패: {}", err.message));
                        }
                        cx.emit(RedisBrowserEvent::BackendError {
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

    pub fn apply_ttl(
        &mut self,
        key: String,
        ttl_seconds: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let notice = if ttl_seconds == -1 {
            "키 만료(TTL)를 해제했습니다 (PERSIST)."
        } else {
            "TTL을 업데이트했습니다."
        };
        self.run_mutation(
            RedisKeyMutationInput::SetTtl { key, ttl_seconds },
            notice,
            None,
            window,
            cx,
        );
    }

    fn run_mutation(
        &mut self,
        mutation: RedisKeyMutationInput,
        notice: &'static str,
        submitted_draft: Option<SubmittedCollectionDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_ttl_only = matches!(mutation, RedisKeyMutationInput::SetTtl { .. });
        let submitted_string_value = match &mutation {
            RedisKeyMutationInput::StringSet { value, .. } => Some(value.clone()),
            _ => None,
        };
        let submitted_ttl_value = match &mutation {
            RedisKeyMutationInput::SetTtl { ttl_seconds, .. } => Some(if *ttl_seconds > 0 {
                ttl_seconds.to_string()
            } else {
                String::new()
            }),
            _ => None,
        };
        let is_list_push = matches!(mutation, RedisKeyMutationInput::ListPush { .. });
        let deleted_hash_field = match &mutation {
            RedisKeyMutationInput::HashDelete { field, .. } => Some(field.clone()),
            _ => None,
        };
        let target_key = match &mutation {
            RedisKeyMutationInput::StringSet { key, .. }
            | RedisKeyMutationInput::SetTtl { key, .. }
            | RedisKeyMutationInput::HashSet { key, .. }
            | RedisKeyMutationInput::HashDelete { key, .. }
            | RedisKeyMutationInput::ListPush { key, .. }
            | RedisKeyMutationInput::ListSet { key, .. }
            | RedisKeyMutationInput::SetAdd { key, .. }
            | RedisKeyMutationInput::SetRemove { key, .. }
            | RedisKeyMutationInput::ZsetAdd { key, .. }
            | RedisKeyMutationInput::ZsetRemove { key, .. } => key.clone(),
        };
        if self.db_switching
            || self.disconnected
            || self.loading_detail
            || self.mutating
            || self.selected_key.as_deref() != Some(target_key.as_str())
            || self.key_detail.as_ref().map(|d| d.key.as_str()) != Some(target_key.as_str())
        {
            return;
        }
        self.mutating = true;
        self.key_mutate_seq = self.key_mutate_seq.wrapping_add(1);
        let req_seq = self.key_mutate_seq;
        let expected_gen = self.session_generation;
        let expected_db = self.current_db;

        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .redis_mutate_key_outcome_in_db(&conn_id, Some(expected_db), mutation)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.key_mutate_seq != req_seq
                    || view.session_generation != expected_gen
                    || view.current_db != expected_db
                {
                    return;
                }
                view.mutating = false;
                if view.selected_key.as_deref() != Some(target_key.as_str()) {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(outcome) => {
                        let mut cleared_submitted_value = false;
                        if let Some(submitted) = submitted_draft {
                            if let Some(expected_field) = submitted.field_text
                                && view.add_field_input.read(cx).value().as_str()
                                    == expected_field.as_str()
                            {
                                view.add_field_input
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                            }
                            if let Some(expected_value) = submitted.value_text
                                && view.add_value_input.read(cx).value().as_str()
                                    == expected_value.as_str()
                            {
                                view.add_value_input
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                cleared_submitted_value = true;
                            }
                            if submitted.editing_hash_field.is_some()
                                && view.editing_hash_field == submitted.editing_hash_field
                            {
                                view.editing_hash_field = None;
                                view.editing_hash_original_value = None;
                            }
                            if submitted.editing_list_index.is_some()
                                && view.editing_list_index == submitted.editing_list_index
                            {
                                view.editing_list_index = None;
                                view.editing_list_original_value = None;
                            }
                        }
                        if is_list_push {
                            if cleared_submitted_value {
                                view.editing_list_index = None;
                                view.editing_list_original_value = None;
                            } else {
                                view.detach_active_list_edit(window, cx);
                            }
                        }
                        if let Some(deleted_field) = deleted_hash_field
                            && view.editing_hash_field.as_deref() == Some(deleted_field.as_str())
                        {
                            view.detach_active_hash_edit(window, cx);
                        }
                        match (outcome.preview, outcome.reload_error) {
                            (Some(detail), None) => {
                                let mutation_seq = view
                                    .shared_keys_issued_seq
                                    .fetch_add(1, Ordering::SeqCst)
                                    + 1;
                                let db_size_seq = view
                                    .shared_keys_db_size_issued_seq
                                    .fetch_add(1, Ordering::SeqCst)
                                    + 1;
                                cx.emit(RedisBrowserEvent::KeyMutated {
                                    connection_id: view.connection_id.clone(),
                                    db: view.current_db,
                                    key: detail.key.clone(),
                                    detail: Some(RedisMutatedKeyState {
                                        exists: detail.exists,
                                        key_type: detail.key_type.clone(),
                                        ttl_seconds: detail.ttl_seconds,
                                    }),
                                    generation: view.session_generation,
                                    shared_scan_seq: mutation_seq,
                                    db_size_seq,
                                });
                                view.status_notice = Some(notice.to_string());
                                view.error_message = None;
                                view.apply_loaded_detail(
                                    detail,
                                    is_ttl_only,
                                    !is_ttl_only,
                                    false,
                                    window,
                                    cx,
                                );
                                view.scan_keys_now(true, window, cx);
                            }
                            (_, Some(reload_err)) => {
                                // Write committed on Redis but detail reload failed: clear stale
                                // key_detail and detach active positional/field targets to prevent
                                // shifted LSET/double writes until the user refreshes, while
                                // preserving unsubmitted inline edits (including empty strings),
                                // keeping string draft tracking intact for TTL-only writes,
                                // keeping unsubmitted TTL drafts intact for non-TTL writes, and
                                // updating baselines for committed StringSet / SetTtl writes.
                                let mutation_seq = view
                                    .shared_keys_issued_seq
                                    .fetch_add(1, Ordering::SeqCst)
                                    + 1;
                                let db_size_seq = view
                                    .shared_keys_db_size_issued_seq
                                    .fetch_add(1, Ordering::SeqCst)
                                    + 1;
                                view.detach_active_list_edit(window, cx);
                                view.detach_active_hash_edit(window, cx);
                                view.key_detail = None;
                                if let Some(submitted) = submitted_string_value {
                                    view.loaded_string_value = Some(submitted);
                                } else if !is_ttl_only {
                                    view.loaded_string_value = None;
                                }
                                if let Some(submitted_ttl) = submitted_ttl_value {
                                    view.ttl_input.update(cx, |input, cx| {
                                        input.set_value(submitted_ttl.clone(), window, cx);
                                    });
                                    view.loaded_ttl_value = Some(submitted_ttl);
                                }
                                view.string_draft_recovery_notice = if view
                                    .loaded_string_value
                                    .is_some()
                                {
                                    Some(format!(
                                        "변경은 서버에 적용되었으나 상세 재조회에 실패했습니다 ({}). 서버 저장(SET/TTL)은 차단되어 있으며, 초안을 복사·정리한 뒤 새로고침하거나 초안을 폐기하세요.",
                                        reload_err.message
                                    ))
                                } else {
                                    None
                                };
                                view.status_notice = None;
                                view.error_message = Some(format!(
                                    "변경은 서버에 적용되었으나 상세 재조회에 실패했습니다: {} 새로고침해 주세요.",
                                    reload_err.message
                                ));
                                cx.emit(RedisBrowserEvent::KeyMutated {
                                    connection_id: view.connection_id.clone(),
                                    db: view.current_db,
                                    key: target_key,
                                    detail: None,
                                    generation: view.session_generation,
                                    shared_scan_seq: mutation_seq,
                                    db_size_seq,
                                });
                                cx.emit(RedisBrowserEvent::BackendError {
                                    connection_id: view.connection_id.clone(),
                                    error: reload_err,
                                });
                            }
                            (None, None) => {
                                let mutation_seq = view
                                    .shared_keys_issued_seq
                                    .fetch_add(1, Ordering::SeqCst)
                                    + 1;
                                let db_size_seq = view
                                    .shared_keys_db_size_issued_seq
                                    .fetch_add(1, Ordering::SeqCst)
                                    + 1;
                                view.detach_active_list_edit(window, cx);
                                view.detach_active_hash_edit(window, cx);
                                view.key_detail = None;
                                if let Some(submitted) = submitted_string_value {
                                    view.loaded_string_value = Some(submitted);
                                } else if !is_ttl_only {
                                    view.loaded_string_value = None;
                                }
                                if let Some(submitted_ttl) = submitted_ttl_value {
                                    view.ttl_input.update(cx, |input, cx| {
                                        input.set_value(submitted_ttl.clone(), window, cx);
                                    });
                                    view.loaded_ttl_value = Some(submitted_ttl);
                                }
                                view.string_draft_recovery_notice = if view
                                    .loaded_string_value
                                    .is_some()
                                {
                                    Some(
                                        "변경은 서버에 적용되었으나 상세 재조회 결과를 받지 못했습니다. 서버 저장(SET/TTL)은 차단되어 있으며, 초안을 복사·정리한 뒤 새로고침하거나 초안을 폐기하세요."
                                            .into(),
                                    )
                                } else {
                                    None
                                };
                                view.status_notice = None;
                                view.error_message = Some(
                                    "변경은 서버에 적용되었으나 상세 재조회 결과를 받지 못했습니다. 새로고침해 주세요."
                                        .into(),
                                );
                                cx.emit(RedisBrowserEvent::KeyMutated {
                                    connection_id: view.connection_id.clone(),
                                    db: view.current_db,
                                    key: target_key,
                                    detail: None,
                                    generation: view.session_generation,
                                    shared_scan_seq: mutation_seq,
                                    db_size_seq,
                                });
                            }
                        }
                    }
                    Err(err) => {
                        view.status_notice = None;
                        if err.code.as_deref() == Some(REDIS_LIST_ITEM_CHANGED_CODE) {
                            view.detach_active_list_edit(window, cx);
                            view.error_message = Some(err.message.clone());
                        } else {
                            view.error_message = Some(format!("Redis 변경 실패: {}", err.message));
                        }
                        cx.emit(RedisBrowserEvent::BackendError {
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

    fn apply_console_db_transition(
        &mut self,
        next_db: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.current_db = next_db;
        self.databases = normalized_redis_databases(&self.databases, next_db);
        self.selected_key = None;
        self.key_detail = None;
        self.loaded_string_value = None;
        self.loaded_ttl_value = None;
        self.string_draft_recovery_notice = None;
        self.status_notice = None;
        self.editing_hash_field = None;
        self.editing_hash_original_value = None;
        self.editing_list_index = None;
        self.editing_list_original_value = None;
        self.collection_draft_origin_type = None;
        self.detached_collection_edits.clear();
        self.pending_local_action = None;
        self.loading_detail = false;
        self.mutating = false;
        self.ttl_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.string_editor
            .update(cx, |e, cx| e.set_value("", window, cx));
        self.add_field_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.add_value_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.keys.clear();
        self.scan_cursor = 0;
        self.scan_has_more = false;
        self.total_db_keys = 0;
        self.total_db_keys_known = false;
        self.in_flight_unfiltered_scan_seq = None;
        self.scan_keys_now(true, window, cx);
        cx.emit(RedisBrowserEvent::ConsoleDbChanged {
            connection_id: self.connection_id.clone(),
            db: next_db,
        });
    }

    pub fn execute_console(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.db_switching || self.console_running || self.disconnected {
            return;
        }
        if self.mutating {
            self.status_notice = Some(REDIS_MUTATION_IN_FLIGHT_NOTICE.into());
            cx.notify();
            return;
        }
        let cmd = self.active_console_command(cx);
        if cmd.is_empty() {
            return;
        }
        if script_may_change_redis_db(&cmd) {
            cx.emit(RedisBrowserEvent::RequestConsoleExecution {
                connection_id: self.connection_id.clone(),
                script: cmd,
            });
            return;
        }
        self.execute_console_confirmed(cmd, window, cx);
    }

    pub fn execute_console_confirmed(
        &mut self,
        cmd: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.db_switching || self.console_running || self.disconnected || self.mutating {
            return;
        }
        let cmd = cmd.trim().to_owned();
        if cmd.is_empty() {
            return;
        }
        self.console_running = true;
        self.console_seq = self.console_seq.wrapping_add(1);
        let req_seq = self.console_seq;
        let expected_gen = self.session_generation;
        let expected_db = self.current_db;
        let executed_cmd = cmd.clone();
        let may_change_db = script_may_change_redis_db(&executed_cmd);
        let backend = self.backend.clone();
        let conn_id = self.connection_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            let exec_res = backend
                .redis_execute_in_db(&conn_id, Some(expected_db), &cmd)
                .await;
            let disconnected_err = exec_res.as_ref().is_err_and(|e| e.disconnected);
            let observed_db = if may_change_db && !disconnected_err {
                backend.redis_current_db(&conn_id).await.ok()
            } else {
                None
            };
            Ok((exec_res, observed_db))
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.console_seq != req_seq || view.session_generation != expected_gen {
                    return;
                }
                view.console_running = false;
                let (exec_res, observed_db) = match res {
                    Ok(pair) => pair,
                    Err(err) => (Err(err), None),
                };
                match exec_res {
                    Ok(mut out) => {
                        let detected_db = observed_db
                            .or(out.current_db)
                            .or_else(|| detect_redis_db_change_in_script(&executed_cmd));
                        out.command = sanitize_redis_command_for_history(&out.command);
                        view.console_history.insert(0, out);
                        view.error_message = None;
                        if let Some(next_db) = detected_db
                            && next_db != view.current_db
                        {
                            view.apply_console_db_transition(next_db, window, cx);
                        }
                    }
                    Err(err) => {
                        if !err.disconnected
                            && let Some(next_db) = observed_db
                            && next_db != view.current_db
                        {
                            view.apply_console_db_transition(next_db, window, cx);
                        }
                        view.error_message = Some(format!("명령 실행 실패: {}", err.message));
                        cx.emit(RedisBrowserEvent::BackendError {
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

    fn visible_keys(&self) -> Vec<RedisKeyEntry> {
        self.keys
            .iter()
            .filter(|e| self.type_filter.matches(&e.key_type))
            .cloned()
            .collect()
    }

    fn render_key_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let filtered_keys = self.visible_keys();
        let key_count = filtered_keys.len();

        let type_buttons: &[(RedisTypeFilter, &'static str)] = &[
            (RedisTypeFilter::All, "전체"),
            (RedisTypeFilter::String, "STR"),
            (RedisTypeFilter::Hash, "HASH"),
            (RedisTypeFilter::List, "LIST"),
            (RedisTypeFilter::Set, "SET"),
            (RedisTypeFilter::ZSet, "ZSET"),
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
                                    .disabled(
                                        self.loading_keys
                                            || self.db_switching
                                            || self.disconnected
                                            || self.mutating,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.scan_keys(true, window, cx);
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
                                        cx.listener(move |this, _, _, cx| {
                                            this.type_filter = next_filter;
                                            cx.notify();
                                        }),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child(self.key_list_subtitle(key_count)),
                    ),
            )
            // Virtualized key list
            .child(
                div().flex_1().min_h_0().w_full().child(
                    uniform_list(
                        "redis-key-virtual-list",
                        key_count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                            let palette = DbGatePalette::for_cx(cx);
                            range
                                .map(|ix| {
                                    let entry = &filtered_keys[ix];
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
            // Real SCAN cursor pagination Load More footer
            .when(self.scan_has_more, |list| {
                list.child(
                    h_flex()
                        .p_2()
                        .justify_center()
                        .border_t_1()
                        .border_color(palette.line)
                        .child(
                            Button::new("redis-scan-more")
                                .label(if self.loading_keys {
                                    "불러오는 중...".to_string()
                                } else {
                                    format!("더 불러오기 (cursor {})", self.scan_cursor)
                                })
                                .xsmall()
                                .disabled(
                                    self.loading_keys
                                        || self.db_switching
                                        || self.disconnected
                                        || self.mutating,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.scan_keys(false, window, cx);
                                })),
                        ),
                )
            })
    }

    fn render_key_detail(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let Some(detail) = self.key_detail.clone() else {
            let has_string_draft = self.has_unsaved_string_draft(cx);
            let has_ttl_draft = self.has_unsaved_ttl_draft(cx);
            let has_collection_draft = self.has_unsaved_collection_draft(cx);
            if !self.loading_detail
                && (has_string_draft
                    || (!self.disconnected && self.loaded_string_value.is_some()))
            {
                let key_label = self
                    .selected_key
                    .clone()
                    .unwrap_or_else(|| "Redis String".to_string());
                let (badge_fg, badge_bg) = palette.redis_type_colors("string");
                let string_readonly = self.is_string_editor_readonly();
                let has_any_recovery_draft =
                    has_string_draft || has_ttl_draft || has_collection_draft;
                let detached_edits = self.detached_collection_edits.clone();
                let ttl_draft_display = {
                    let trimmed = self.ttl_input.read(cx).value().trim().to_string();
                    if trimmed.is_empty() {
                        "(비어 있음)".to_string()
                    } else if trimmed.parse::<i64>().is_ok() {
                        format!("{trimmed}초")
                    } else {
                        trimmed
                    }
                };
                let notice_text = if self.disconnected {
                    "상세 재조회 중 연결이 끊어졌습니다. 서버 저장은 차단되어 있으며, 아래 초안을 복사하거나 폐기할 수 있습니다."
                        .to_string()
                } else {
                    self.string_draft_recovery_notice
                        .clone()
                        .unwrap_or_else(|| {
                            "상세 재조회에 실패하여 서버 저장(SET/TTL)이 차단되어 있습니다. 초안을 복사·정리한 뒤 새로고침하거나 초안을 폐기하세요."
                                .to_string()
                        })
                };

                return v_flex()
                    .size_full()
                    .bg(palette.canvas)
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
                                            .child("STR"),
                                    )
                                    .child(
                                        div()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text)
                                            .truncate()
                                            .child(key_label),
                                    )
                                    .when(has_any_recovery_draft, |row| {
                                        row.child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.dirty_bg)
                                                .text_color(palette.dirty_fg)
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("미저장 초안"),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .when(has_any_recovery_draft, |row| {
                                        row.child(
                                            Button::new("redis-reload-failed-discard-draft")
                                                .label("초안 폐기")
                                                .xsmall()
                                                .ghost()
                                                .disabled(self.mutating)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.discard_draft(window, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new("refresh-redis-key-recovery")
                                            .label("새로고침")
                                            .xsmall()
                                            .disabled(
                                                self.db_switching
                                                    || self.disconnected
                                                    || self.mutating,
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.request_refresh(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1p5()
                            .bg(palette.dirty_bg)
                            .border_b_1()
                            .border_color(palette.dirty_border)
                            .text_xs()
                            .text_color(palette.dirty_fg)
                            .child(notice_text),
                    )
                    .when(has_ttl_draft, |wrap| {
                        wrap.child(
                            div()
                                .px_3()
                                .py_1()
                                .bg(palette.panel)
                                .border_b_1()
                                .border_color(palette.line)
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(palette.dirty_fg)
                                .child(format!("미저장 TTL 초안: {ttl_draft_display}")),
                        )
                    })
                    .when(!detached_edits.is_empty(), |wrap| {
                        let mono_font = cx.theme().mono_font_family.clone();
                        wrap.child(
                            v_flex()
                                .px_3()
                                .py_1p5()
                                .gap_1()
                                .bg(palette.panel)
                                .border_b_1()
                                .border_color(palette.line)
                                .children(detached_edits.iter().map(|edit| {
                                    div()
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(palette.dirty_fg)
                                        .child(format_detached_collection_edit(edit))
                                })),
                        )
                    })
                    .child(
                        div().flex_1().min_h_0().p_3().child(
                            Editor::new(&self.string_editor)
                                .h_full()
                                .readonly(string_readonly),
                        ),
                    )
                    .into_any_element();
            }
            if !self.loading_detail && (has_ttl_draft || has_collection_draft) {
                let key_label = self
                    .selected_key
                    .clone()
                    .unwrap_or_else(|| "Redis Key".to_string());
                let ttl_trimmed = self.ttl_input.read(cx).value().trim().to_string();
                let ttl_display = if ttl_trimmed.is_empty() {
                    "(비어 있음)".to_string()
                } else if ttl_trimmed.parse::<i64>().is_ok() {
                    format!("{ttl_trimmed}초")
                } else {
                    ttl_trimmed
                };
                let loaded_ttl_display = self
                    .loaded_ttl_value
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(|v| format!("{v}초"))
                    .unwrap_or_else(|| "만료 없음".to_string());
                let badge_label = match (has_ttl_draft, has_collection_draft) {
                    (true, false) => "미저장 TTL 초안",
                    (false, true) => "미저장 컬렉션 초안",
                    _ => "미저장 초안",
                };
                let draft_subject = match (has_ttl_draft, has_collection_draft) {
                    (true, false) => "TTL 초안",
                    (false, true) => "컬렉션 입력 초안",
                    _ => "TTL 및 컬렉션 입력 초안",
                };
                let notice_text = if self.disconnected {
                    format!(
                        "상세 재조회 중 연결이 끊어졌습니다. 서버 저장은 차단되어 있으며, 입력 중이던 {draft_subject}을 확인하거나 폐기할 수 있습니다."
                    )
                } else {
                    self.string_draft_recovery_notice
                        .clone()
                        .unwrap_or_else(|| {
                            format!(
                                "상세 재조회에 실패하여 서버 저장이 차단되어 있습니다. 입력 중이던 {draft_subject}을 확인한 뒤 새로고침하거나 초안을 폐기하세요."
                            )
                        })
                };
                let (draft_field, draft_value) = self.collection_draft_inputs(cx);
                let editing_hash = self.editing_hash_field.clone();
                let editing_list = self.editing_list_index;
                let detached_edits = self.detached_collection_edits.clone();

                return v_flex()
                    .size_full()
                    .bg(palette.canvas)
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
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text)
                                            .truncate()
                                            .child(key_label),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(palette.dirty_bg)
                                            .text_color(palette.dirty_fg)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(badge_label),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("redis-draft-recovery-discard-draft")
                                            .label("초안 폐기")
                                            .xsmall()
                                            .ghost()
                                            .disabled(self.mutating)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.discard_draft(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("refresh-redis-draft-recovery")
                                            .label("새로고침")
                                            .xsmall()
                                            .disabled(
                                                self.db_switching
                                                    || self.disconnected
                                                    || self.mutating,
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.request_refresh(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1p5()
                            .bg(palette.dirty_bg)
                            .border_b_1()
                            .border_color(palette.dirty_border)
                            .text_xs()
                            .text_color(palette.dirty_fg)
                            .child(notice_text),
                    )
                    .child(
                        v_flex()
                            .p_4()
                            .gap_2()
                            .when(has_ttl_draft, |wrap| {
                                wrap.child(
                                    v_flex()
                                        .w(px(440.))
                                        .p_3()
                                        .gap_1p5()
                                        .rounded(px(8.))
                                        .bg(palette.panel)
                                        .border_1()
                                        .border_color(palette.dirty_border)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.dirty_fg)
                                                .child("보존된 TTL 입력값"),
                                        )
                                        .child(
                                            div()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_sm()
                                                .text_color(palette.text)
                                                .child(format!("입력 TTL: {ttl_display}")),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(palette.text_muted)
                                                .child(format!("기존 TTL: {loaded_ttl_display}")),
                                        ),
                                )
                            })
                            .when(has_collection_draft, |wrap| {
                                wrap.child(
                                    v_flex()
                                        .w(px(440.))
                                        .p_3()
                                        .gap_1p5()
                                        .rounded(px(8.))
                                        .bg(palette.panel)
                                        .border_1()
                                        .border_color(palette.dirty_border)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.dirty_fg)
                                                .child("보존된 컬렉션 입력 초안"),
                                        )
                                        .when_some(editing_hash, |card, field| {
                                            card.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(palette.text_secondary)
                                                    .child(format!(
                                                        "편집 중이던 Hash 필드: {field}"
                                                    )),
                                            )
                                        })
                                        .when_some(editing_list, |card, ix| {
                                            card.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(palette.text_secondary)
                                                    .child(format!(
                                                        "편집 중이던 List 인덱스: [{ix}]"
                                                    )),
                                            )
                                        })
                                        .when(!draft_field.is_empty(), |card| {
                                            card.child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .text_color(palette.text)
                                                    .child(format!("필드/점수: {draft_field}")),
                                            )
                                        })
                                        .when(!draft_value.is_empty(), |card| {
                                            card.child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .text_color(palette.text)
                                                    .child(format!("값/멤버: {draft_value}")),
                                            )
                                        })
                                        .children(detached_edits.iter().map(|edit| {
                                            div()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .text_color(palette.text)
                                                .child(format_detached_collection_edit(edit))
                                        })),
                                )
                            }),
                    )
                    .into_any_element();
            }
            let empty_msg = if self.loading_detail {
                "키 세부 정보를 불러오는 중..."
            } else if self.selected_key.is_some() && self.error_message.is_some() {
                "키 정보를 불러오지 못했습니다. 새로고침하여 다시 시도하세요."
            } else {
                "좌측 목록에서 Redis 키를 선택하세요."
            };
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(palette.text_muted)
                .child(empty_msg)
                .into_any_element();
        };
        if !detail.exists {
            let has_collection_draft = self.has_unsaved_collection_draft(cx);
            let (draft_field, draft_value) = self.collection_draft_inputs(cx);
            let editing_hash = self.editing_hash_field.clone();
            let editing_list = self.editing_list_index;
            let detached_edits = self.detached_collection_edits.clone();
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .text_color(palette.prod_fg)
                        .child(format!(
                            "키 `{}` 가 존재하지 않거나 만료되었습니다.",
                            detail.key
                        )),
                )
                .when(has_collection_draft, |wrap| {
                    wrap.child(
                        v_flex()
                            .w(px(440.))
                            .p_3()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(palette.dirty_bg)
                            .border_1()
                            .border_color(palette.dirty_border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.dirty_fg)
                                            .child("삭제된 키에 작성 중이던 미저장 초안"),
                                    )
                                    .child(
                                        Button::new("redis-deleted-key-discard-draft")
                                            .label("초안 폐기")
                                            .xsmall()
                                            .ghost()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.discard_draft(window, cx);
                                            })),
                                    ),
                            )
                            .when_some(editing_hash, |card, field| {
                                card.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.text_secondary)
                                        .child(format!("편집 중이던 Hash 필드: {field}")),
                                )
                            })
                            .when_some(editing_list, |card, ix| {
                                card.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.text_secondary)
                                        .child(format!("편집 중이던 List 인덱스: [{ix}]")),
                                )
                            })
                            .when(!draft_field.is_empty(), |card| {
                                card.child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(palette.text)
                                        .child(format!("필드/점수: {draft_field}")),
                                )
                            })
                            .when(!draft_value.is_empty(), |card| {
                                card.child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(palette.text)
                                        .child(format!("값/멤버: {draft_value}")),
                                )
                            })
                            .children(detached_edits.iter().map(|edit| {
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(palette.text)
                                    .child(format_detached_collection_edit(edit))
                            })),
                    )
                })
                .into_any_element();
        }

        let (badge_fg, badge_bg) = palette.redis_type_colors(detail.key_type.as_str());
        let trunc_note = if detail.truncated { " (일부 미리보기)" } else { "" };
        let item_summary = match &detail.payload {
            RedisValuePayload::String { .. } => {
                format!("{} bytes{trunc_note} · {} ms", detail.total_length, detail.elapsed_ms)
            }
            RedisValuePayload::Hash(_)
            | RedisValuePayload::List(_)
            | RedisValuePayload::Stream(_) => {
                format!("{}개 항목{trunc_note} · {} ms", detail.total_length, detail.elapsed_ms)
            }
            RedisValuePayload::Set(_) | RedisValuePayload::ZSet(_) => {
                format!("{}개 멤버{trunc_note} · {} ms", detail.total_length, detail.elapsed_ms)
            }
            RedisValuePayload::Unsupported(_) => format!("{} ms", detail.elapsed_ms),
        };
        let key_for_ttl = detail.key.clone();
        let key_for_persist = detail.key.clone();
        let mutations_disabled = self.mutations_disabled();
        let has_ttl_draft = self.has_unsaved_ttl_draft(cx);
        let detached_edits = self.detached_collection_edits.clone();

        v_flex()
            .size_full()
            .bg(palette.canvas)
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
                            .child(
                                div().w(px(76.)).child(
                                    Input::new(&self.ttl_input)
                                        .xsmall()
                                        .disabled(mutations_disabled),
                                ),
                            )
                            .when(has_ttl_draft, |row| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.dirty_bg)
                                        .text_color(palette.dirty_fg)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("TTL 미저장"),
                                )
                            })
                            .child(
                                Button::new("apply-ttl")
                                    .label("TTL")
                                    .xsmall()
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let raw =
                                            this.ttl_input.read(cx).value().trim().to_string();
                                        match raw.parse::<i64>() {
                                            Ok(sec) if sec >= 1 => {
                                                this.apply_ttl(
                                                    key_for_ttl.clone(),
                                                    sec,
                                                    window,
                                                    cx,
                                                );
                                            }
                                            _ => {
                                                this.error_message = Some(
                                                    "TTL은 1 이상의 정수(초)를 입력하세요.".into(),
                                                );
                                                cx.notify();
                                            }
                                        }
                                    })),
                            )
                            .child(
                                Button::new("persist-ttl")
                                    .label("영구")
                                    .xsmall()
                                    .ghost()
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_ttl(key_for_persist.clone(), -1, window, cx);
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
                                    .disabled(
                                        self.db_switching || self.disconnected || self.mutating,
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.request_refresh(window, cx);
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
            .when(!detached_edits.is_empty(), |this| {
                let mono_font = cx.theme().mono_font_family.clone();
                this.child(
                    v_flex()
                        .px_3()
                        .py_1p5()
                        .gap_1()
                        .bg(palette.dirty_bg)
                        .border_b_1()
                        .border_color(palette.dirty_border)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.dirty_fg)
                                        .child("대상이 변경되어 분리된 미저장 편집 초안"),
                                )
                                .child(
                                    Button::new("redis-live-detached-discard-draft")
                                        .label("분리 초안 폐기")
                                        .xsmall()
                                        .ghost()
                                        .disabled(self.mutating)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.discard_detached_collection_edits(cx);
                                        })),
                                ),
                        )
                        .children(detached_edits.iter().map(|edit| {
                            div()
                                .font_family(mono_font.clone())
                                .text_xs()
                                .text_color(palette.text)
                                .child(format_detached_collection_edit(edit))
                        })),
                )
            })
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
        let mutations_disabled = self.mutations_disabled();

        match detail.payload {
            RedisValuePayload::String { is_binary, .. } => {
                let has_string_draft = self.has_unsaved_string_draft(cx);
                let string_readonly = self.is_string_editor_readonly();
                v_flex()
                    .size_full()
                    .p_3()
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if is_binary || detail.truncated {
                                                palette.dirty_fg
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(if is_binary {
                                                "바이너리 데이터(미리보기 전용 · UTF-8 손실 방지를 위해 저장 비활성화)"
                                            } else if detail.truncated {
                                                "대용량 문자열 일부 미리보기(읽기 전용 · 데이터 손실 방지를 위해 편집 및 저장 비활성화)"
                                            } else {
                                                "String 값 편집 (JSON 하이라이팅 지원 · 기존 TTL 유지)"
                                            }),
                                    )
                                    .when(has_string_draft, |row| {
                                        row.child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.dirty_bg)
                                                .text_color(palette.dirty_fg)
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("미저장 변경"),
                                        )
                                    }),
                            )
                            .child(
                                Button::new("save-string")
                                    .label("저장 (SET)")
                                    .xsmall()
                                    .primary()
                                    .disabled(is_binary || detail.truncated || mutations_disabled)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_string_save(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div().flex_1().min_h_0().child(
                            Editor::new(&self.string_editor)
                                .h_full()
                                .readonly(string_readonly),
                        ),
                    )
                    .into_any_element()
            }

            RedisValuePayload::Hash(pairs) => {
                let editing_field = self.editing_hash_field.clone();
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
                                div().w(px(220.)).child(
                                    Input::new(&self.add_field_input)
                                        .small()
                                        .disabled(mutations_disabled),
                                ),
                            )
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.add_value_input)
                                        .small()
                                        .disabled(mutations_disabled),
                                ),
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
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_hash_save(window, cx);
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
                            .child(div().w(px(220.)).child("field"))
                            .child(div().flex_1().child("value"))
                            .child(div().w(px(110.)).text_right().child("작업")),
                    )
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
                                                    .disabled(mutations_disabled)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.begin_edit_hash_field(
                                                                f_edit.clone(),
                                                                v_edit.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("hash-del", ix))
                                                    .label("삭제")
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(mutations_disabled)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.submit_hash_delete(
                                                                f_del.clone(),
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
                                div().flex_1().child(
                                    Input::new(&self.add_value_input)
                                        .small()
                                        .disabled(mutations_disabled),
                                ),
                            )
                            .when_some(editing_ix, |row, ix| {
                                row.child(
                                    Button::new("list-save-edit")
                                        .label(format!("[{ix}] LSET 저장"))
                                        .xsmall()
                                        .primary()
                                        .disabled(mutations_disabled)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.submit_list_edit(window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("list-lpush")
                                    .label("LPUSH")
                                    .xsmall()
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_list_push(
                                            RedisListPushPosition::Head,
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
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_list_push(
                                            RedisListPushPosition::Tail,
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
                                        Button::new(("list-edit", ix))
                                            .label("편집 (LSET)")
                                            .xsmall()
                                            .disabled(mutations_disabled)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.begin_edit_list_index(
                                                    ix,
                                                    v_edit.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                            })),
                    )
                    .into_any_element()
            }

            RedisValuePayload::Set(members) => {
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
                                div().flex_1().child(
                                    Input::new(&self.add_value_input)
                                        .small()
                                        .disabled(mutations_disabled),
                                ),
                            )
                            .child(
                                Button::new("set-add")
                                    .label("+ SADD")
                                    .xsmall()
                                    .primary()
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_set_add(window, cx);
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
                                            .disabled(mutations_disabled)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.submit_set_remove(m_del.clone(), window, cx);
                                            })),
                                    )
                            })),
                    )
                    .into_any_element()
            }

            RedisValuePayload::ZSet(members) => {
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
                                div().w(px(130.)).child(
                                    Input::new(&self.add_field_input)
                                        .small()
                                        .disabled(mutations_disabled),
                                ),
                            )
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.add_value_input)
                                        .small()
                                        .disabled(mutations_disabled),
                                ),
                            )
                            .child(
                                Button::new("zset-add")
                                    .label("+ ZADD")
                                    .xsmall()
                                    .primary()
                                    .disabled(mutations_disabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_zset_add(window, cx);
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
                                            .child(score),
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
                                                .disabled(mutations_disabled)
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.submit_zset_remove(
                                                            m_del.clone(),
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

            RedisValuePayload::Stream(entries) => v_flex()
                .size_full()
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
                        .child(div().w(px(190.)).child("entry id"))
                        .child(div().flex_1().child("fields")),
                )
                .child(
                    div()
                        .id("redis-stream-rows")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(entries.into_iter().map(|(id, fields)| {
                            h_flex()
                                .px_3()
                                .py_1p5()
                                .border_b_1()
                                .border_color(palette.line_subtle)
                                .child(
                                    div()
                                        .w(px(190.))
                                        .pr_2()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(px(12.))
                                        .text_color(palette.text_secondary)
                                        .child(id),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(px(12.))
                                        .text_color(palette.text)
                                        .child(fields),
                                )
                        })),
                )
                .into_any_element(),

            RedisValuePayload::Unsupported(msg) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .text_xs()
                .text_color(palette.text_muted)
                .child(msg)
                .into_any_element(),
        }
    }

    fn render_console(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let presets: &[&str] = if self.backend.is_mock() {
            &[
                "PING",
                "DBSIZE",
                "HGETALL session:user:1042",
                "GET rate:api:checkout",
                "KEYS session:*",
            ]
        } else {
            &["PING", "DBSIZE", "INFO server", "SCAN 0 COUNT 20"]
        };

        let has_selection = !self.console_input.read(cx).selected_value().trim().is_empty();
        let console_disabled = self.db_switching || self.console_running || self.disconnected;

        v_flex()
            .size_full()
            .bg(palette.canvas)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let is_run = event.keystroke.key == "enter"
                    && event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt;
                if is_run {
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
                                    .disabled(console_disabled)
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
                            .label(if self.disconnected {
                                "연결 끊김"
                            } else if self.db_switching {
                                "전환 중..."
                            } else if self.console_running {
                                "실행 중..."
                            } else if has_selection {
                                "▶ 선택 실행 (⌘Enter)"
                            } else {
                                "▶ 실행 (⌘Enter)"
                            })
                            .xsmall()
                            .primary()
                            .disabled(console_disabled)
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
                                                    .child(format!(
                                                        "> {}",
                                                        sanitize_redis_command_for_history(
                                                            &item.command
                                                        )
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "{:?} · {} ms{}",
                                                        item.kind,
                                                        item.elapsed_ms,
                                                        if item.truncated {
                                                            " (truncated)"
                                                        } else {
                                                            ""
                                                        }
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
                                                .children(item.rows.iter().take(50).map(|row| {
                                                    h_flex()
                                                        .px_2()
                                                        .py(px(3.))
                                                        .border_b_1()
                                                        .border_color(palette.line_subtle)
                                                        .children(row.iter().map(|cell| {
                                                            let display = cell
                                                                .clone()
                                                                .unwrap_or_else(|| "(nil)".into());
                                                            div()
                                                                .flex_1()
                                                                .truncate()
                                                                .font_family(
                                                                    cx.theme()
                                                                        .mono_font_family
                                                                        .clone(),
                                                                )
                                                                .text_size(px(12.))
                                                                .text_color(if cell.is_some() {
                                                                    palette.text
                                                                } else {
                                                                    palette.null_fg
                                                                })
                                                                .child(display)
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
            // Mode strip + DB Switcher
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("redis-mode-browser")
                                    .icon(IconName::Search)
                                    .label(self.key_browser_header_label())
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
                            .when(self.is_production, |row| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.prod_bg)
                                        .border_1()
                                        .border_color(palette.prod_fg.opacity(0.45))
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.prod_fg)
                                        .child("▲ 운영"),
                                )
                            })
                            .when(!self.disconnected && self.reconnect_required, |row| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.dirty_bg)
                                        .border_1()
                                        .border_color(palette.dirty_border)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.dirty_fg)
                                        .child("재연결 필요"),
                                )
                            })
                            .when(
                                self.db_switching || self.loading_keys || self.loading_detail,
                                |row| {
                                    row.child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.text_muted)
                                            .child(if self.db_switching {
                                                "DB 전환 중..."
                                            } else {
                                                "동기화 중..."
                                            }),
                                    )
                                },
                            ),
                    )
                    // Real Redis DB Switcher (renders every database including db8+ and current_db)
                    .child({
                        let all_dbs = normalized_redis_databases(&self.databases, self.current_db);
                        h_flex()
                            .gap(px(3.))
                            .flex_wrap()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child("DB"),
                            )
                            .children(all_dbs.into_iter().map(|db| {
                                let active = db == self.current_db;
                                Button::new(SharedString::from(format!("rb-db-{db}")))
                                    .label(format!("db{db}"))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .when(!active, |b| b.ghost())
                                    .disabled(
                                        self.db_switching || self.disconnected || self.mutating,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_switch_db(db, cx);
                                    }))
                            }))
                    }),
            )
            .when(!self.disconnected && self.reconnect_required, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .bg(palette.dirty_bg)
                        .border_b_1()
                        .border_color(palette.dirty_border)
                        .text_xs()
                        .text_color(palette.dirty_fg)
                        .child("프로필 접속 대상이 변경되었습니다. 기존 세션은 이전 서버에 연결되어 있으므로 재연결하세요."),
                )
            })
            .when(self.disconnected, |this| {
                let has_draft = self.has_unsaved_draft(cx);
                this.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .bg(palette.prod_bg)
                        .border_b_1()
                        .border_color(palette.prod_fg.opacity(0.4))
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.prod_fg)
                                .child("서버 연결이 끊어졌습니다. 저장되지 않은 초안은 검토 또는 취소를 위해 안전하게 유지됩니다."),
                        )
                        .when(has_draft, |row| {
                            row.child(
                                Button::new("redis-disconnected-discard")
                                    .label("초안 취소")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.discard_draft(window, cx);
                                    })),
                            )
                        }),
                )
            })
            .when_some(self.pending_local_action.clone(), |this, action| {
                let prompt = match action {
                    PendingRedisLocalAction::SelectKey(target) => format!(
                        "저장되지 않은 초안이 있습니다. 키 `{target}`(으)로 전환하면 현재 초안이 사라집니다."
                    ),
                    PendingRedisLocalAction::Refresh => {
                        "저장되지 않은 초안이 있습니다. 새로고침하면 현재 초안이 사라집니다."
                            .to_string()
                    }
                };
                this.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .bg(palette.dirty_bg)
                        .border_b_1()
                        .border_color(palette.dirty_border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.dirty_fg)
                                .child(prompt),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    Button::new("redis-local-cancel")
                                        .label("취소")
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_pending_local_action(cx);
                                        })),
                                )
                                .child(
                                    Button::new("redis-local-confirm")
                                        .label("초안 버리고 계속")
                                        .xsmall()
                                        .primary()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_pending_local_action(window, cx);
                                        })),
                                ),
                        ),
                )
            })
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
