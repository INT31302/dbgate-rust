#![allow(dead_code)]

use dbgate_core::{
    CommandError, PgIdentityMode, PgRowIdentity, PgTableChangesInput, RedisKeyMutationInput,
    TruncationReason,
};
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::backend::{
    ConnectInput, DbGateBackend, PgTableQueryOptions, ProfileAppearance, RedisMutationResult,
    SavedProfile,
};
use dbgate_gpui::ui::workbench::WorkbenchApp;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) struct GateCompletionGuard {
    completed_normally: Arc<std::sync::atomic::AtomicBool>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    finished: bool,
}

impl GateCompletionGuard {
    fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for GateCompletionGuard {
    fn drop(&mut self) {
        if self.finished {
            self.completed_normally
                .store(true, std::sync::atomic::Ordering::SeqCst);
        } else {
            self.cancelled
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

pub(crate) struct AsyncGate {
    entered: Arc<tokio::sync::Notify>,
    entered_flag: Arc<std::sync::atomic::AtomicBool>,
    release: Arc<tokio::sync::Notify>,
    completed_normally: Arc<std::sync::atomic::AtomicBool>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
}

impl AsyncGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Arc::new(tokio::sync::Notify::new()),
            entered_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            release: Arc::new(tokio::sync::Notify::new()),
            completed_normally: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    #[must_use]
    pub(crate) async fn wait(&self) -> GateCompletionGuard {
        let mut guard = GateCompletionGuard {
            completed_normally: self.completed_normally.clone(),
            cancelled: self.cancelled.clone(),
            finished: false,
        };
        self.entered_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.entered.notify_one();
        self.release.notified().await;
        guard.finish();
        guard
    }

    pub(crate) fn wait_until_entered(&self, vcx: &mut gpui::VisualTestContext) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.entered_flag.load(std::sync::atomic::Ordering::SeqCst)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            self.entered_flag.load(std::sync::atomic::Ordering::SeqCst),
            "timed out waiting for async backend task to enter gate"
        );
    }

    pub(crate) fn wait_until_completed(&self, vcx: &mut gpui::VisualTestContext) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self
            .completed_normally
            .load(std::sync::atomic::Ordering::SeqCst)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            self.completed_normally
                .load(std::sync::atomic::Ordering::SeqCst),
            "timed out waiting for async backend task to finish normally"
        );
        assert!(
            !self.cancelled.load(std::sync::atomic::Ordering::SeqCst),
            "expected normal completion, not cancellation"
        );
    }

    pub(crate) fn wait_until_cancelled(&self, vcx: &mut gpui::VisualTestContext) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.cancelled.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            self.cancelled.load(std::sync::atomic::Ordering::SeqCst),
            "timed out waiting for suspended async backend task to abort/drop"
        );
        assert!(
            !self
                .completed_normally
                .load(std::sync::atomic::Ordering::SeqCst),
            "cancelled task must not report normal completion"
        );
    }

    pub(crate) fn release(&self) {
        self.release.notify_one();
    }
}

pub(crate) struct SlowRedisGetGate {
    pub(crate) key: String,
    pub(crate) gate: Arc<AsyncGate>,
}

pub(crate) enum RedisScanOutcome {
    Page(dbgate_gpui::backend::RedisScanPage),
    Err(CommandError),
    PassThrough,
}

pub(crate) struct RedisScanBehavior {
    pub(crate) gate: Option<Arc<AsyncGate>>,
    pub(crate) outcome: RedisScanOutcome,
}

pub(crate) struct TestBackendHarness {
    pub(crate) inner: MockBackend,
    pub(crate) executed_sql: std::sync::Mutex<Vec<String>>,
    pub(crate) executed_redis: std::sync::Mutex<Vec<String>>,
    pub(crate) apply_calls: std::sync::atomic::AtomicUsize,
    pub(crate) ddl_calls: std::sync::atomic::AtomicUsize,
    pub(crate) pg_load_calls: std::sync::atomic::AtomicUsize,
    pub(crate) refresh_calls: std::sync::atomic::AtomicUsize,
    pub(crate) redis_scan_calls: std::sync::atomic::AtomicUsize,
    pub(crate) redis_get_calls: std::sync::atomic::AtomicUsize,
    pub(crate) redis_mutate_calls: std::sync::atomic::AtomicUsize,
    pub(crate) apply_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
    pub(crate) apply_fail_once: std::sync::atomic::AtomicBool,
    pub(crate) pg_load_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
    pub(crate) pg_load_error_next: std::sync::Mutex<Option<CommandError>>,
    pub(crate) switch_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
    pub(crate) switch_fail_once: std::sync::atomic::AtomicBool,
    pub(crate) switch_error_next: std::sync::Mutex<Option<CommandError>>,
    pub(crate) redis_switch_partial_fail_to_db: std::sync::Mutex<Option<i64>>,
    pub(crate) sql_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
    pub(crate) sql_fail_next: std::sync::atomic::AtomicBool,
    pub(crate) redis_execute_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
    pub(crate) redis_partial_fail_to_db: std::sync::Mutex<Option<i64>>,
    pub(crate) redis_get_slow_key: std::sync::Mutex<Option<SlowRedisGetGate>>,
    pub(crate) redis_get_fail_once_key: std::sync::Mutex<Option<String>>,
    pub(crate) redis_scan_queue: std::sync::Mutex<std::collections::VecDeque<RedisScanBehavior>>,
    pub(crate) redis_mutate_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
    pub(crate) redis_mutate_error_next: std::sync::Mutex<Option<CommandError>>,
    pub(crate) redis_mutate_reload_error_next: std::sync::Mutex<Option<CommandError>>,
    pub(crate) redis_mutate_missing_preview_next: std::sync::atomic::AtomicBool,
    pub(crate) redis_mutate_preview_override_next:
        std::sync::Mutex<Option<dbgate_gpui::backend::RedisKeyDetail>>,
    pub(crate) redis_truncated_key: std::sync::Mutex<Option<String>>,
    pub(crate) appearance_fail_once: std::sync::atomic::AtomicBool,
    pub(crate) delete_partial_fail_once: std::sync::atomic::AtomicBool,
    pub(crate) positional_row_ids: std::sync::atomic::AtomicBool,
    pub(crate) non_pk_mode: std::sync::atomic::AtomicBool,
    pub(crate) zero_row_bytes_truncated: std::sync::atomic::AtomicBool,
    pub(crate) fake_live_mode: std::sync::atomic::AtomicBool,
}

impl TestBackendHarness {
    pub(crate) fn new() -> Self {
        Self {
            inner: MockBackend::new(),
            executed_sql: std::sync::Mutex::new(Vec::new()),
            executed_redis: std::sync::Mutex::new(Vec::new()),
            apply_calls: std::sync::atomic::AtomicUsize::new(0),
            ddl_calls: std::sync::atomic::AtomicUsize::new(0),
            pg_load_calls: std::sync::atomic::AtomicUsize::new(0),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            redis_scan_calls: std::sync::atomic::AtomicUsize::new(0),
            redis_get_calls: std::sync::atomic::AtomicUsize::new(0),
            redis_mutate_calls: std::sync::atomic::AtomicUsize::new(0),
            apply_gate: std::sync::Mutex::new(None),
            apply_fail_once: std::sync::atomic::AtomicBool::new(false),
            pg_load_gate: std::sync::Mutex::new(None),
            pg_load_error_next: std::sync::Mutex::new(None),
            switch_gate: std::sync::Mutex::new(None),
            switch_fail_once: std::sync::atomic::AtomicBool::new(false),
            switch_error_next: std::sync::Mutex::new(None),
            redis_switch_partial_fail_to_db: std::sync::Mutex::new(None),
            sql_gate: std::sync::Mutex::new(None),
            sql_fail_next: std::sync::atomic::AtomicBool::new(false),
            redis_execute_gate: std::sync::Mutex::new(None),
            redis_partial_fail_to_db: std::sync::Mutex::new(None),
            redis_get_slow_key: std::sync::Mutex::new(None),
            redis_get_fail_once_key: std::sync::Mutex::new(None),
            redis_scan_queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
            redis_mutate_gate: std::sync::Mutex::new(None),
            redis_mutate_error_next: std::sync::Mutex::new(None),
            redis_mutate_reload_error_next: std::sync::Mutex::new(None),
            redis_mutate_missing_preview_next: std::sync::atomic::AtomicBool::new(false),
            redis_mutate_preview_override_next: std::sync::Mutex::new(None),
            redis_truncated_key: std::sync::Mutex::new(None),
            appearance_fail_once: std::sync::atomic::AtomicBool::new(false),
            delete_partial_fail_once: std::sync::atomic::AtomicBool::new(false),
            positional_row_ids: std::sync::atomic::AtomicBool::new(false),
            non_pk_mode: std::sync::atomic::AtomicBool::new(false),
            zero_row_bytes_truncated: std::sync::atomic::AtomicBool::new(false),
            fake_live_mode: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

#[async_trait::async_trait]
impl DbGateBackend for TestBackendHarness {
    fn is_mock(&self) -> bool {
        !self
            .fake_live_mode
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn default_table_limit(&self) -> Option<usize> {
        Some(10)
    }

    async fn list_workspace_layout(
        &self,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::WorkspaceLayout> {
        self.inner.list_workspace_layout().await
    }

    async fn save_connection(
        &self,
        input: dbgate_gpui::backend::SaveConnectionInput,
    ) -> dbgate_gpui::backend::BackendResult<SavedProfile> {
        self.inner.save_connection(input).await
    }

    async fn delete_saved_connection(
        &self,
        profile_id: &str,
    ) -> dbgate_gpui::backend::BackendResult<()> {
        self.inner.delete_saved_connection(profile_id).await?;
        if self
            .delete_partial_fail_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(CommandError::validation(
                "연결 프로필과 자격 증명은 삭제되었지만 표시 설정(appearance.json) 정리에 실패했습니다.",
                false,
            ));
        }
        Ok(())
    }

    async fn save_connection_folder(
        &self,
        input: dbgate_gpui::backend::SaveFolderInput,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::SavedFolder> {
        self.inner.save_connection_folder(input).await
    }

    async fn delete_connection_folder(
        &self,
        folder_id: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::WorkspaceLayout> {
        self.inner.delete_connection_folder(folder_id).await
    }

    async fn reorder_connections(
        &self,
        input: dbgate_gpui::backend::ReorderConnectionsInput,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::WorkspaceLayout> {
        self.inner.reorder_connections(input).await
    }

    async fn set_profile_appearance(
        &self,
        profile_id: &str,
        appearance: ProfileAppearance,
    ) -> dbgate_gpui::backend::BackendResult<()> {
        if self
            .appearance_fail_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(CommandError::validation(
                "표시 설정(appearance.json) 저장에 실패했습니다.",
                false,
            ));
        }
        self.inner
            .set_profile_appearance(profile_id, appearance)
            .await
    }

    async fn connect(
        &self,
        input: ConnectInput,
        label: Option<String>,
        appearance: Option<ProfileAppearance>,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::ConnectSession> {
        self.inner.connect(input, label, appearance).await
    }

    async fn test_connection(
        &self,
        input: ConnectInput,
        profile_id: Option<&str>,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::TestConnectionResponse> {
        self.inner.test_connection(input, profile_id).await
    }

    async fn connect_saved_connection(
        &self,
        profile_id: &str,
        secrets: Option<dbgate_gpui::backend::ConnectSecretsOverride>,
        database_override: Option<&str>,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::ConnectSession> {
        self.inner
            .connect_saved_connection(profile_id, secrets, database_override)
            .await
    }

    async fn disconnect(&self, connection_id: &str) -> dbgate_gpui::backend::BackendResult<()> {
        self.inner.disconnect(connection_id).await
    }

    async fn disconnect_all(&self) -> dbgate_gpui::backend::BackendResult<()> {
        self.inner.disconnect_all().await
    }

    async fn refresh(
        &self,
        connection_id: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RefreshResponse> {
        self.refresh_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.refresh(connection_id).await
    }

    async fn switch_database(
        &self,
        connection_id: &str,
        database: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::ConnectSession> {
        let gate = self.switch_gate.lock().unwrap().take();
        let _gate_done = if let Some(gate) = gate {
            Some(gate.wait().await)
        } else {
            None
        };
        let partial_db = self.redis_switch_partial_fail_to_db.lock().unwrap().take();
        if let Some(next_db) = partial_db {
            let _ = self
                .inner
                .redis_execute(connection_id, &format!("SELECT {next_db}"))
                .await;
            return Err(CommandError::redis_command(
                Some("NOPERM".into()),
                "NOPERM this user has no permissions to run the 'scan' command",
            ));
        }
        if let Some(err) = self.switch_error_next.lock().unwrap().take() {
            return Err(err);
        }
        if self
            .switch_fail_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(CommandError::connection(
                None,
                "대상 데이터베이스 전환에 실패했습니다.",
            ));
        }
        self.inner.switch_database(connection_id, database).await
    }

    async fn execute(
        &self,
        connection_id: &str,
        sql: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgQueryResult> {
        self.executed_sql.lock().unwrap().push(sql.to_owned());
        let gate = self.sql_gate.lock().unwrap().take();
        let _gate_done = if let Some(gate) = gate {
            Some(gate.wait().await)
        } else {
            None
        };
        if self
            .sql_fail_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(CommandError::sql(Some("42601".into()), "syntax error"));
        }
        self.inner.execute(connection_id, sql).await
    }

    async fn pg_get_ddl(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgDdl> {
        let n = self
            .ddl_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let mut ddl = self.inner.pg_get_ddl(connection_id, schema, table).await?;
        ddl.ddl = format!("-- revision {n}\n{}", ddl.ddl);
        Ok(ddl)
    }

    async fn pg_load_table_data(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgTableData> {
        self.pg_load_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = self.pg_load_gate.lock().unwrap().take();
        let _gate_done = if let Some(gate) = gate {
            Some(gate.wait().await)
        } else {
            None
        };
        if let Some(err) = self.pg_load_error_next.lock().unwrap().take() {
            return Err(err);
        }
        let mut data = self
            .inner
            .pg_load_table_data(connection_id, schema, table, options)
            .await?;
        if self
            .zero_row_bytes_truncated
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            data.rows.clear();
            data.total_rows = None;
            data.has_more = false;
            data.truncated = true;
            data.truncation_reason = Some(TruncationReason::Bytes);
            return Ok(data);
        }
        if self.non_pk_mode.load(std::sync::atomic::Ordering::SeqCst) {
            data.identity_mode = PgIdentityMode::Ctid;
            for (ix, row) in data.rows.iter_mut().enumerate() {
                row.row_id = ix.to_string();
                row.identity = PgRowIdentity::Ctid {
                    ctid: format!("(0,{})", ix + 1),
                };
            }
        } else if self
            .positional_row_ids
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            for (ix, row) in data.rows.iter_mut().enumerate() {
                row.row_id = ix.to_string();
            }
        }
        Ok(data)
    }

    async fn pg_apply_table_changes(
        &self,
        connection_id: &str,
        changes: PgTableChangesInput,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgApplyResult> {
        self.apply_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = self.apply_gate.lock().unwrap().take();
        let _gate_done = if let Some(gate) = gate {
            Some(gate.wait().await)
        } else {
            None
        };
        if self
            .apply_fail_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(CommandError::sql(
                Some("40001".into()),
                "serialization failure",
            ));
        }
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
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisScanPage> {
        self.redis_scan_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let queued = self.redis_scan_queue.lock().unwrap().pop_front();
        if let Some(behavior) = queued {
            let _gate_done = if let Some(gate) = behavior.gate {
                Some(gate.wait().await)
            } else {
                None
            };
            return match behavior.outcome {
                RedisScanOutcome::Page(page) => Ok(page),
                RedisScanOutcome::Err(err) => Err(err),
                RedisScanOutcome::PassThrough => {
                    self.inner
                        .redis_scan(connection_id, pattern, cursor, count)
                        .await
                }
            };
        }
        self.inner
            .redis_scan(connection_id, pattern, cursor, count)
            .await
    }

    async fn redis_get(
        &self,
        connection_id: &str,
        key: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisKeyDetail> {
        self.redis_get_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let slow_gate = {
            let mut guard = self.redis_get_slow_key.lock().unwrap();
            if guard.as_ref().is_some_and(|g| g.key == key) {
                guard.take()
            } else {
                None
            }
        };
        let _gate_done = if let Some(slow) = slow_gate {
            Some(slow.gate.wait().await)
        } else {
            None
        };
        let fail_this_key = {
            let mut guard = self.redis_get_fail_once_key.lock().unwrap();
            if guard.as_deref() == Some(key) {
                guard.take();
                true
            } else {
                false
            }
        };
        if fail_this_key {
            return Err(CommandError::redis_command(
                Some("ERR".into()),
                format!("ERR simulated key load failure for {key}"),
            ));
        }
        let mut detail = self.inner.redis_get(connection_id, key).await?;
        if self.redis_truncated_key.lock().unwrap().as_deref() == Some(key) {
            detail.truncated = true;
            detail.truncation_reason = Some(TruncationReason::Bytes);
        }
        Ok(detail)
    }

    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisKeyMutationInput,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisKeyDetail> {
        self.redis_mutate_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = self.redis_mutate_gate.lock().unwrap().take();
        let _gate_done = if let Some(gate) = gate {
            Some(gate.wait().await)
        } else {
            None
        };
        if let Some(err) = self.redis_mutate_error_next.lock().unwrap().take() {
            return Err(err);
        }
        self.inner.redis_mutate_key(connection_id, mutation).await
    }

    async fn redis_mutate_key_outcome_in_db(
        &self,
        connection_id: &str,
        _expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> dbgate_gpui::backend::BackendResult<RedisMutationResult> {
        let detail = self.redis_mutate_key(connection_id, mutation).await?;
        if let Some(reload_err) = self.redis_mutate_reload_error_next.lock().unwrap().take() {
            return Ok(RedisMutationResult {
                preview: None,
                reload_error: Some(reload_err),
            });
        }
        if self
            .redis_mutate_missing_preview_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(RedisMutationResult {
                preview: None,
                reload_error: None,
            });
        }
        if let Some(override_detail) = self
            .redis_mutate_preview_override_next
            .lock()
            .unwrap()
            .take()
        {
            return Ok(RedisMutationResult {
                preview: Some(override_detail),
                reload_error: None,
            });
        }
        Ok(RedisMutationResult {
            preview: Some(detail),
            reload_error: None,
        })
    }

    async fn redis_execute(
        &self,
        connection_id: &str,
        command: &str,
    ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisCommandOutput> {
        self.executed_redis.lock().unwrap().push(command.to_owned());
        let gate = self.redis_execute_gate.lock().unwrap().take();
        let _gate_done = if let Some(gate) = gate {
            Some(gate.wait().await)
        } else {
            None
        };
        let partial_db = self.redis_partial_fail_to_db.lock().unwrap().take();
        if let Some(next_db) = partial_db {
            let _ = self
                .inner
                .redis_execute(connection_id, &format!("SELECT {next_db}"))
                .await;
            return Err(CommandError::redis_command(
                Some("ERR".into()),
                "ERR unknown command 'BADCMD'",
            ));
        }
        self.inner.redis_execute(connection_id, command).await
    }

    async fn redis_current_db(
        &self,
        connection_id: &str,
    ) -> dbgate_gpui::backend::BackendResult<i64> {
        self.inner.redis_current_db(connection_id).await
    }
}

pub(crate) fn read_shared_state_stale(app: &WorkbenchApp, cx: &gpui::App) -> bool {
    app.sidebar_sessions(cx)
        .into_iter()
        .find(|s| s.connection_id() == "conn-prof-cache-redis")
        .is_none_or(|s| s.keys_stale())
}
