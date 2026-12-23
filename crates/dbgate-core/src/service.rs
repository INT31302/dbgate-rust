use crate::error::CommandError;
use crate::postgres::{
    self, ConnectionInfo, Database, PgApplyChangesResult, PgDdlResponse, PgTableChangesInput,
    PgTableDataQueryOptions, PgTableDataResponse, PostgresConnectInput, QueryResult, Relation,
};
use crate::profiles::{
    self, ConnectSecretsOverride, ProfileStore, ReorderConnectionsInput, SaveConnectionInput,
    SaveFolderInput, SavedConnectionFolder, SavedConnectionProfile, SavedEngine,
    SavedWorkspaceLayout,
};
use crate::redis_db::{
    self, RedisCommandResult, RedisConnectInput, RedisConnectionInfo, RedisKeyEntry,
    RedisKeyMutationInput, RedisKeyPreview, RedisMutationOutcome, RedisScanResponse, RedisSession,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

#[derive(Debug, Deserialize)]
#[serde(tag = "engine", rename_all = "camelCase")]
pub enum ConnectInput {
    Postgres(PostgresConnectInput),
    Redis(RedisConnectInput),
}

impl ConnectInput {
    /// Reuse the profile parser when a URI is saved without retaining its password.
    /// The override is held only for the immediate connection attempt.
    pub fn uri_password(&self) -> Result<Option<String>, CommandError> {
        match self {
            Self::Postgres(input @ PostgresConnectInput::Uri { .. }) =>
                Ok(postgres::extract_profile_parts(input)?.password),
            Self::Redis(input @ RedisConnectInput::Uri { .. }) =>
                Ok(redis_db::extract_profile_parts(input)?.password),
            _ => Ok(None),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "engine", rename_all = "camelCase")]
pub enum ConnectResponse {
    #[serde(rename_all = "camelCase")]
    Postgres {
        connection_id: String,
        info: ConnectionInfo,
        relations: Vec<Relation>,
        databases: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Redis {
        connection_id: String,
        info: RedisConnectionInfo,
        keys: Vec<RedisKeyEntry>,
        cursor: u64,
        has_more: bool,
        databases: Vec<i64>,
    },
}

pub type SwitchDatabaseResponse = ConnectResponse;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestConnectionResponse {
    pub engine: SavedEngine,
    pub host: String,
    pub port: u16,
    pub database: Option<String>,
    pub db: Option<i64>,
    pub server_version: String,
    pub tls_active: bool,
    pub tls_verified: bool,
    pub ssl_mode: Option<String>,
    pub ssh_active: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshResponse {
    pub relations: Vec<Relation>,
    pub databases: Vec<String>,
}

const STALE_DATABASE_ERROR_MESSAGE: &str =
    "데이터베이스가 전환되어 이전 대상에 대한 요청을 중단했습니다. 화면을 새로고침해 주세요.";

fn validate_expected_pg_database(
    current_database: &str,
    expected_database: Option<&str>,
) -> Result<(), CommandError> {
    if let Some(expected) = expected_database {
        if current_database != expected {
            return Err(CommandError::validation(
                STALE_DATABASE_ERROR_MESSAGE,
                false,
            ));
        }
    }
    Ok(())
}

fn validate_expected_redis_db(
    current_db: i64,
    expected_db: Option<i64>,
) -> Result<(), CommandError> {
    if let Some(expected) = expected_db {
        if current_db != expected {
            return Err(CommandError::validation(
                STALE_DATABASE_ERROR_MESSAGE,
                false,
            ));
        }
    }
    Ok(())
}

enum SessionKind {
    Postgres(Box<Database>),
    Redis(Box<RedisSession>),
}

struct SessionEntry {
    kind: SessionKind,
    generation: u64,
}

impl SessionEntry {
    fn new_postgres(db: Database) -> Self {
        Self {
            kind: SessionKind::Postgres(Box::new(db)),
            generation: 0,
        }
    }

    fn new_redis(session: RedisSession) -> Self {
        Self {
            kind: SessionKind::Redis(Box::new(session)),
            generation: 0,
        }
    }

    fn is_closed(&self) -> bool {
        match &self.kind {
            SessionKind::Postgres(db) => db.is_closed(),
            SessionKind::Redis(r) => r.is_closed(),
        }
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }
}

#[derive(Default)]
pub struct SessionRegistry {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<String, Arc<RwLock<SessionEntry>>>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    async fn insert(&self, entry: SessionEntry) -> String {
        let id = format!("conn-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let mut map = self.sessions.lock().await;
        map.insert(id.clone(), Arc::new(RwLock::new(entry)));
        id
    }

    async fn get(&self, connection_id: &str) -> Result<Arc<RwLock<SessionEntry>>, CommandError> {
        let map = self.sessions.lock().await;
        map.get(connection_id)
            .cloned()
            .ok_or_else(CommandError::not_connected)
    }

    async fn remove(&self, connection_id: &str) -> Option<Arc<RwLock<SessionEntry>>> {
        let mut map = self.sessions.lock().await;
        map.remove(connection_id)
    }

    pub async fn disconnect(&self, connection_id: &str) -> bool {
        self.remove(connection_id).await.is_some()
    }

    pub async fn disconnect_all(&self) {
        let mut map = self.sessions.lock().await;
        map.clear();
    }

    pub async fn active_connection_ids(&self) -> Vec<String> {
        let map = self.sessions.lock().await;
        let mut ids: Vec<String> = map.keys().cloned().collect();
        ids.sort();
        ids
    }
}

fn should_drop_session<T>(result: &Result<T, CommandError>, is_closed: bool) -> bool {
    result.as_ref().is_err_and(|err| err.disconnected) || is_closed
}

fn should_drop_session_for_mutation_outcome(
    result: &Result<RedisMutationOutcome, CommandError>,
    is_closed: bool,
) -> bool {
    is_closed
        || match result {
            Err(err) => err.disconnected,
            Ok(outcome) => outcome
                .reload_error
                .as_ref()
                .is_some_and(|err| err.disconnected),
        }
}

async fn open_connect_input(
    input: &ConnectInput,
    state: &SessionRegistry,
) -> Result<ConnectResponse, CommandError> {
    match input {
        ConnectInput::Postgres(pg_input) => {
            let (db, relations, databases) = postgres::open_with_workspace(pg_input).await?;
            let info = db.info().clone();
            let connection_id = state.insert(SessionEntry::new_postgres(db)).await;
            Ok(ConnectResponse::Postgres {
                connection_id,
                info,
                relations,
                databases,
            })
        }
        ConnectInput::Redis(redis_input) => {
            let (session, scan) = redis_db::open(redis_input).await?;
            let info = session.info();
            let databases = session.databases();
            let connection_id = state.insert(SessionEntry::new_redis(session)).await;
            Ok(ConnectResponse::Redis {
                connection_id,
                info,
                keys: scan.keys,
                cursor: scan.cursor,
                has_more: scan.has_more,
                databases,
            })
        }
    }
}

pub async fn run_test_connection(
    input: &ConnectInput,
) -> Result<TestConnectionResponse, CommandError> {
    let started = std::time::Instant::now();
    match input {
        ConnectInput::Postgres(pg_input) => {
            let db = postgres::open(pg_input).await?;
            let info = db.info().clone();
            // Immediately drop DB session & any SSH tunnel without registering in SessionRegistry.
            drop(db);
            let tls_verified = info.ssl_active
                && matches!(info.ssl_mode.as_str(), "verify-ca" | "verify-full");
            Ok(TestConnectionResponse {
                engine: SavedEngine::Postgres,
                host: info.host,
                port: info.port,
                database: Some(info.database),
                db: None,
                server_version: info.server_version,
                tls_active: info.ssl_active,
                tls_verified,
                ssl_mode: Some(info.ssl_mode),
                ssh_active: info.ssh_tunnel.is_some(),
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        }
        ConnectInput::Redis(redis_input) => {
            // Fast probe: skips full key SCAN, TYPE/TTL, DBSIZE, and CONFIG GET.
            let info = redis_db::open_probe(redis_input).await?;
            Ok(TestConnectionResponse {
                engine: SavedEngine::Redis,
                host: info.host,
                port: info.port,
                database: None,
                db: Some(info.db),
                server_version: info.server_version,
                tls_active: info.tls_active,
                tls_verified: info.tls_verified,
                ssl_mode: None,
                ssh_active: info.ssh_tunnel.is_some(),
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        }
    }
}

/// Shared async backend service owning active DB sessions and profile storage.
///
/// Cheap to clone (`Arc`-backed session registry & profile store) so it can be shared across
/// GPUI async tasks and background workers.
#[derive(Clone)]
pub struct DbGateService {
    sessions: Arc<SessionRegistry>,
    profiles: ProfileStore,
    app_data_dir: Option<PathBuf>,
}

impl Default for DbGateService {
    fn default() -> Self {
        Self::new_default()
    }
}

impl DbGateService {
    /// Creates a service with an explicit `app_data_dir` and the OS Keychain-backed `ProfileStore`.
    pub fn new(app_data_dir: Option<PathBuf>) -> Self {
        Self::with_profile_store(app_data_dir, ProfileStore::new_system())
    }

    /// Creates a service pointing at the standard DbGate.rs application data directory
    /// (respecting `DBGATE_TAURI_CONFIG_DIR`) and the OS Keychain-backed `ProfileStore`.
    pub fn new_default() -> Self {
        Self::new(profiles::default_app_data_dir())
    }

    /// Creates a service with a custom `ProfileStore` (e.g. in-memory `SecretStore` for tests).
    pub fn with_profile_store(app_data_dir: Option<PathBuf>, profiles: ProfileStore) -> Self {
        redis_db::ensure_rustls_crypto_provider();
        Self {
            sessions: Arc::new(SessionRegistry::default()),
            profiles,
            app_data_dir,
        }
    }

    /// Returns a cheap clone sharing the same session registry and profile store, bound to a
    /// specific `app_data_dir`.
    pub fn with_app_data_dir(&self, app_data_dir: Option<PathBuf>) -> Self {
        Self {
            sessions: Arc::clone(&self.sessions),
            profiles: self.profiles.clone(),
            app_data_dir,
        }
    }

    pub fn sessions(&self) -> &SessionRegistry {
        &self.sessions
    }

    pub fn profiles(&self) -> &ProfileStore {
        &self.profiles
    }

    pub fn resolve_profiles_path(&self) -> Result<PathBuf, CommandError> {
        profiles::resolve_profiles_file_path_from_dir(self.app_data_dir.clone())
    }

    pub async fn connect(&self, input: &ConnectInput) -> Result<ConnectResponse, CommandError> {
        open_connect_input(input, &self.sessions).await
    }

    pub async fn test_connection(
        &self,
        input: ConnectInput,
        profile_id: Option<&str>,
    ) -> Result<TestConnectionResponse, CommandError> {
        let effective_input = if let Some(pid) = profile_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        {
            let file_path = self.resolve_profiles_path()?;
            let store = self.profiles.clone();
            tokio::task::spawn_blocking(move || {
                store.merge_test_secrets(&file_path, input, Some(pid.as_str()))
            })
            .await
            .map_err(|_| {
                CommandError::connection(None, "연결 테스트 자격 증명을 준비하지 못했습니다.")
            })??
        } else {
            input
        };

        let result = run_test_connection(&effective_input).await;
        drop(effective_input);
        result
    }

    pub async fn list_saved_connections(&self) -> Result<Vec<SavedConnectionProfile>, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        tokio::task::spawn_blocking(move || store.list(&file_path))
            .await
            .map_err(|_| {
                CommandError::validation("저장된 연결 목록을 불러오지 못했습니다.", false)
            })?
    }

    pub async fn save_connection(
        &self,
        input: SaveConnectionInput,
    ) -> Result<SavedConnectionProfile, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        tokio::task::spawn_blocking(move || store.save(&file_path, &input))
            .await
            .map_err(|_| CommandError::validation("연결 프로필을 저장하지 못했습니다.", false))?
    }

    pub async fn delete_saved_connection(&self, profile_id: &str) -> Result<(), CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        let profile_id = profile_id.to_owned();
        tokio::task::spawn_blocking(move || store.delete(&file_path, &profile_id))
            .await
            .map_err(|_| {
                CommandError::validation("저장된 연결 프로필을 삭제하지 못했습니다.", false)
            })?
    }

    pub async fn list_workspace_layout(&self) -> Result<SavedWorkspaceLayout, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        tokio::task::spawn_blocking(move || store.list_workspace_layout(&file_path))
            .await
            .map_err(|_| {
                CommandError::validation("저장된 작업 공간 레이아웃을 불러오지 못했습니다.", false)
            })?
    }

    pub async fn save_connection_folder(
        &self,
        input: SaveFolderInput,
    ) -> Result<SavedConnectionFolder, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        tokio::task::spawn_blocking(move || store.save_folder(&file_path, &input))
            .await
            .map_err(|_| CommandError::validation("폴더를 저장하지 못했습니다.", false))?
    }

    pub async fn delete_connection_folder(
        &self,
        folder_id: &str,
    ) -> Result<SavedWorkspaceLayout, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        let folder_id = folder_id.to_owned();
        tokio::task::spawn_blocking(move || store.delete_folder(&file_path, &folder_id))
            .await
            .map_err(|_| CommandError::validation("폴더를 삭제하지 못했습니다.", false))?
    }

    pub async fn reorder_connections(
        &self,
        input: ReorderConnectionsInput,
    ) -> Result<SavedWorkspaceLayout, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        tokio::task::spawn_blocking(move || store.reorder_connections(&file_path, &input))
            .await
            .map_err(|_| CommandError::validation("연결 순서를 저장하지 못했습니다.", false))?
    }

    pub async fn connect_saved_connection(
        &self,
        profile_id: &str,
        secrets: Option<ConnectSecretsOverride>,
        database_override: Option<&str>,
    ) -> Result<ConnectResponse, CommandError> {
        let file_path = self.resolve_profiles_path()?;
        let store = self.profiles.clone();
        let profile_id = profile_id.to_owned();
        let database_override = database_override.map(str::to_owned);
        let connect_input = tokio::task::spawn_blocking(move || {
            store.prepare_connect_with_database(
                &file_path,
                &profile_id,
                secrets,
                database_override.as_deref(),
            )
        })
        .await
        .map_err(|_| {
            CommandError::connection(None, "저장된 연결 정보를 준비하지 못했습니다.")
        })??;

        // Resolve and connect in Rust memory; `connect_input` (holding ephemeral secrets) drops immediately.
        let res = open_connect_input(&connect_input, &self.sessions).await;
        drop(connect_input);
        res
    }

    pub async fn disconnect(&self, connection_id: &str) -> Result<(), CommandError> {
        let _ = self.sessions.remove(connection_id).await;
        Ok(())
    }

    pub async fn disconnect_all(&self) {
        self.sessions.disconnect_all().await;
    }

    pub async fn active_connection_ids(&self) -> Vec<String> {
        self.sessions.active_connection_ids().await
    }

    pub async fn session_generation(&self, connection_id: &str) -> Result<u64, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let entry = entry_arc.read().await;
        Ok(entry.generation)
    }

    /// Returns the authoritative active Redis database index for an open Redis session.
    pub async fn redis_current_db(&self, connection_id: &str) -> Result<i64, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Redis(r) => {
                    if r.is_closed() {
                        Err(CommandError::connection_closed(
                            None,
                            "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
                        ))
                    } else {
                        Ok(r.info().db)
                    }
                }
                SessionKind::Postgres(_) => Err(CommandError::validation(
                    "Redis 데이터베이스 조회는 Redis 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn refresh(&self, connection_id: &str) -> Result<RefreshResponse, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Postgres(db) => db
                    .refresh_workspace()
                    .await
                    .map(|(relations, databases)| RefreshResponse {
                        relations,
                        databases,
                    }),
                SessionKind::Redis(_) => Err(CommandError::validation(
                    "테이블/뷰 새로고침은 PostgreSQL 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn switch_database(
        &self,
        connection_id: &str,
        database: &str,
    ) -> Result<SwitchDatabaseResponse, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let mut entry = entry_arc.write().await;
            let mut db_changed = false;
            let res = match &mut entry.kind {
                SessionKind::Postgres(db) => {
                    db.switch_database(database)
                        .await
                        .map(|(info, relations, databases)| SwitchDatabaseResponse::Postgres {
                            connection_id: connection_id.to_owned(),
                            info,
                            relations,
                            databases,
                        })
                }
                SessionKind::Redis(r) => {
                    let before_db = r.info().db;
                    let switch_res = r.switch_database(database).await.map(|scan| {
                        let info = r.info();
                        let databases = r.databases();
                        SwitchDatabaseResponse::Redis {
                            connection_id: connection_id.to_owned(),
                            info,
                            keys: scan.keys,
                            cursor: scan.cursor,
                            has_more: scan.has_more,
                            databases,
                        }
                    });
                    if r.info().db != before_db {
                        db_changed = true;
                    }
                    switch_res
                }
            };
            if res.is_ok() || db_changed {
                entry.bump_generation();
            }
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn execute(
        &self,
        connection_id: &str,
        sql: &str,
    ) -> Result<QueryResult, CommandError> {
        self.execute_in_database(connection_id, None, sql).await
    }

    /// Executes SQL after verifying under the exclusive session lock that the active PostgreSQL
    /// database still matches `expected_database` (when provided).
    pub async fn execute_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
    ) -> Result<QueryResult, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            // Exclusive lock: user SQL may issue BEGIN/COMMIT/SET session state.
            let entry = entry_arc.write().await;
            let res = match &entry.kind {
                SessionKind::Postgres(db) => {
                    match validate_expected_pg_database(&db.info().database, expected_database) {
                        Ok(()) => db.execute(sql).await,
                        Err(err) => Err(err),
                    }
                }
                SessionKind::Redis(_) => Err(CommandError::validation(
                    "SQL 실행은 PostgreSQL 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn redis_scan(
        &self,
        connection_id: &str,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> Result<RedisScanResponse, CommandError> {
        self.redis_scan_inner(connection_id, None, pattern, cursor, count)
            .await
    }

    /// Scans Redis keys after verifying under the session lock that the active Redis DB index
    /// still matches `expected_db` (when provided).
    pub async fn redis_scan_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        pattern: Option<String>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> Result<RedisScanResponse, CommandError> {
        self.redis_scan_inner(connection_id, expected_db, pattern.as_deref(), cursor, count)
            .await
    }

    async fn redis_scan_inner(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> Result<RedisScanResponse, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            // Shared read lock: Redis MultiplexedConnection supports concurrent scan + key reads.
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Redis(r) => match validate_expected_redis_db(r.info().db, expected_db)
                {
                    Ok(()) => r.scan(pattern, cursor, count).await,
                    Err(err) => Err(err),
                },
                SessionKind::Postgres(_) => Err(CommandError::validation(
                    "키 스캔은 Redis 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn redis_get(
        &self,
        connection_id: &str,
        key: &str,
    ) -> Result<RedisKeyPreview, CommandError> {
        self.redis_get_inner(connection_id, None, key).await
    }

    /// Reads a Redis key preview after verifying under the session lock that the active Redis DB
    /// index still matches `expected_db` (when provided).
    pub async fn redis_get_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        key: String,
    ) -> Result<RedisKeyPreview, CommandError> {
        self.redis_get_inner(connection_id, expected_db, &key).await
    }

    async fn redis_get_inner(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        key: &str,
    ) -> Result<RedisKeyPreview, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Redis(r) => match validate_expected_redis_db(r.info().db, expected_db)
                {
                    Ok(()) => r.get_key(key).await,
                    Err(err) => Err(err),
                },
                SessionKind::Postgres(_) => Err(CommandError::validation(
                    "키 미리보기는 Redis 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn redis_execute(
        &self,
        connection_id: &str,
        command: &str,
    ) -> Result<RedisCommandResult, CommandError> {
        self.redis_execute_inner(connection_id, None, command).await
    }

    /// Executes a Redis console script after verifying under the exclusive session lock that the
    /// active Redis DB index still matches `expected_db` (when provided).
    pub async fn redis_execute_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        script: String,
    ) -> Result<RedisCommandResult, CommandError> {
        self.redis_execute_inner(connection_id, expected_db, &script)
            .await
    }

    async fn redis_execute_inner(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        command: &str,
    ) -> Result<RedisCommandResult, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            // Exclusive lock: console scripts may run SELECT / MULTI / AUTH.
            let mut entry = entry_arc.write().await;
            let mut db_changed = false;
            let res = match &mut entry.kind {
                SessionKind::Redis(r) => {
                    let prev_db = r.info().db;
                    match validate_expected_redis_db(prev_db, expected_db) {
                        Ok(()) => {
                            let exec_res = r.execute(command).await;
                            if r.info().db != prev_db {
                                db_changed = true;
                            }
                            exec_res
                        }
                        Err(err) => Err(err),
                    }
                }
                SessionKind::Postgres(_) => Err(CommandError::validation(
                    "Redis 명령 실행은 Redis 연결에서만 지원됩니다.",
                    false,
                )),
            };
            if db_changed {
                entry.bump_generation();
            }
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn pg_get_ddl(
        &self,
        connection_id: &str,
        schema: &str,
        name: &str,
    ) -> Result<PgDdlResponse, CommandError> {
        self.pg_get_ddl_in_database(connection_id, None, schema, name)
            .await
    }

    /// Loads PostgreSQL DDL after verifying under the session lock that the active PostgreSQL
    /// database still matches `expected_database` (when provided).
    pub async fn pg_get_ddl_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> Result<PgDdlResponse, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Postgres(db) => {
                    match validate_expected_pg_database(&db.info().database, expected_database) {
                        Ok(()) => db.get_ddl(schema, table).await,
                        Err(err) => Err(err),
                    }
                }
                SessionKind::Redis(_) => Err(CommandError::validation(
                    "DDL 조회는 PostgreSQL 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn pg_load_table_data(
        &self,
        connection_id: &str,
        schema: &str,
        name: &str,
        options: &PgTableDataQueryOptions,
    ) -> Result<PgTableDataResponse, CommandError> {
        self.pg_load_table_data_inner(connection_id, None, schema, name, options)
            .await
    }

    /// Loads PostgreSQL table data after verifying under the session lock that the active
    /// PostgreSQL database still matches `expected_database` (when provided).
    pub async fn pg_load_table_data_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        table: &str,
        options: PgTableDataQueryOptions,
    ) -> Result<PgTableDataResponse, CommandError> {
        self.pg_load_table_data_inner(connection_id, expected_database, schema, table, &options)
            .await
    }

    async fn pg_load_table_data_inner(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        name: &str,
        options: &PgTableDataQueryOptions,
    ) -> Result<PgTableDataResponse, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Postgres(db) => {
                    match validate_expected_pg_database(&db.info().database, expected_database) {
                        Ok(()) => db.load_table_data(schema, name, options).await,
                        Err(err) => Err(err),
                    }
                }
                SessionKind::Redis(_) => Err(CommandError::validation(
                    "테이블 데이터 조회는 PostgreSQL 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn pg_apply_table_changes(
        &self,
        connection_id: &str,
        input: &PgTableChangesInput,
    ) -> Result<PgApplyChangesResult, CommandError> {
        self.pg_apply_table_changes_inner(connection_id, None, input)
            .await
    }

    /// Applies PostgreSQL table edits after verifying under the exclusive session lock that the
    /// active PostgreSQL database still matches `expected_database` (when provided).
    pub async fn pg_apply_table_changes_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        input: PgTableChangesInput,
    ) -> Result<PgApplyChangesResult, CommandError> {
        self.pg_apply_table_changes_inner(connection_id, expected_database, &input)
            .await
    }

    async fn pg_apply_table_changes_inner(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        input: &PgTableChangesInput,
    ) -> Result<PgApplyChangesResult, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            // Exclusive lock: runs an explicit BEGIN...COMMIT transaction.
            let entry = entry_arc.write().await;
            let res = match &entry.kind {
                SessionKind::Postgres(db) => {
                    match validate_expected_pg_database(&db.info().database, expected_database) {
                        Ok(()) => db.apply_table_changes(input).await,
                        Err(err) => Err(err),
                    }
                }
                SessionKind::Redis(_) => Err(CommandError::validation(
                    "테이블 데이터 편집은 PostgreSQL 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }

    pub async fn redis_mutate_key(
        &self,
        connection_id: &str,
        input: &RedisKeyMutationInput,
    ) -> Result<RedisKeyPreview, CommandError> {
        self.redis_mutate_key_inner(connection_id, None, input)
            .await
    }

    /// Mutates a Redis key after verifying under the session lock that the active Redis DB index
    /// still matches `expected_db` (when provided).
    pub async fn redis_mutate_key_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        input: RedisKeyMutationInput,
    ) -> Result<RedisKeyPreview, CommandError> {
        self.redis_mutate_key_inner(connection_id, expected_db, &input)
            .await
    }

    /// Mutates a Redis key after verifying under the session lock that the active Redis DB index
    /// still matches `expected_db` (when provided), preserving write success when a follow-up
    /// `get_key` reload fails. Drops the session if the write error, reload error, or underlying
    /// connection indicates disconnect.
    pub async fn redis_mutate_key_outcome_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        input: RedisKeyMutationInput,
    ) -> Result<RedisMutationOutcome, CommandError> {
        self.redis_mutate_key_outcome_inner(connection_id, expected_db, &input)
            .await
    }

    async fn redis_mutate_key_inner(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        input: &RedisKeyMutationInput,
    ) -> Result<RedisKeyPreview, CommandError> {
        let outcome = self
            .redis_mutate_key_outcome_inner(connection_id, expected_db, input)
            .await?;
        if let Some(preview) = outcome.preview {
            Ok(preview)
        } else if let Some(err) = outcome.reload_error {
            Err(err)
        } else {
            Err(CommandError::redis_command(
                None,
                "키 변경 후 최신 값을 불러오지 못했습니다.",
            ))
        }
    }

    async fn redis_mutate_key_outcome_inner(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        input: &RedisKeyMutationInput,
    ) -> Result<RedisMutationOutcome, CommandError> {
        let entry_arc = self.sessions.get(connection_id).await?;
        let (result, is_closed) = {
            let entry = entry_arc.read().await;
            let res = match &entry.kind {
                SessionKind::Redis(r) => match validate_expected_redis_db(r.info().db, expected_db)
                {
                    Ok(()) => r.mutate_key_with_outcome(input).await,
                    Err(err) => Err(err),
                },
                SessionKind::Postgres(_) => Err(CommandError::validation(
                    "키 값 편집은 Redis 연결에서만 지원됩니다.",
                    false,
                )),
            };
            (res, entry.is_closed())
        };
        if should_drop_session_for_mutation_outcome(&result, is_closed) {
            self.sessions.remove(connection_id).await;
        }
        result
    }
}

pub fn sanitize_export_file_name(default_name: &str) -> String {
    let cleaned: String = default_name
        .chars()
        .filter(|&c| c != '/' && c != '\\' && c != '\0' && !c.is_control())
        .collect();
    let trimmed = cleaned
        .trim_start_matches(|c: char| c.is_whitespace() || c == '.')
        .trim_end();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "export.txt".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn normalize_export_extension(extension: Option<&str>) -> Option<&'static str> {
    let ext = extension?.trim().trim_start_matches('.');
    match ext.to_ascii_lowercase().as_str() {
        "csv" => Some("csv"),
        "tsv" => Some("tsv"),
        "json" => Some("json"),
        "sql" => Some("sql"),
        "md" => Some("md"),
        "txt" => Some("txt"),
        _ => None,
    }
}

pub fn resolve_save_dialog_title(title: Option<&str>) -> String {
    title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("파일로 내보내기")
        .to_owned()
}

pub async fn write_utf8_text_file(path: PathBuf, content: String) -> Result<String, CommandError> {
    let path_string = path.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || std::fs::write(&path, content.as_bytes()))
        .await
        .map_err(|_| {
            CommandError::validation(
                "파일을 저장하는 동안 내부 작업이 중단되었습니다.",
                false,
            )
        })?
        .map_err(|err| {
            CommandError::validation(format!("파일을 저장하지 못했습니다: {err}"), false)
        })?;
    Ok(path_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::postgres::{
        PgColumnMeta, PgDataRow, PgForeignKeyDirection, PgForeignKeyLink, PgIdentityMode,
        PgRowIdentity, PgTableFilterInput, PgTableSortInput,
    };
    use crate::profiles::{ProfilePlacementInput, SecretBundle, SecretStore};
    use crate::ssh::{SshAuthMode, SshTunnelInfo};
    use crate::ssl::SslCertSummary;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct InMemorySecretStore {
        entries: StdMutex<HashMap<String, SecretBundle>>,
    }

    impl SecretStore for InMemorySecretStore {
        fn get(&self, profile_id: &str) -> Result<Option<SecretBundle>, CommandError> {
            Ok(self.entries.lock().unwrap().get(profile_id).cloned())
        }

        fn set(&self, profile_id: &str, bundle: &SecretBundle) -> Result<(), CommandError> {
            self.entries
                .lock()
                .unwrap()
                .insert(profile_id.to_owned(), bundle.clone());
            Ok(())
        }

        fn delete(&self, profile_id: &str) -> Result<(), CommandError> {
            self.entries.lock().unwrap().remove(profile_id);
            Ok(())
        }
    }

    #[test]
    fn connect_input_deserializes_all_four_engine_and_mode_variants() {
        let pg_params: ConnectInput = serde_json::from_value(serde_json::json!({
            "engine": "postgres",
            "mode": "params",
            "host": "localhost",
            "port": 55432,
            "database": "mvp_primary",
            "user": "mvp_user",
            "password": "pw",
            "sslMode": "verify-full",
            "sslCerts": {
                "caCertPath": "/tmp/ca.crt",
                "clientCertPath": "/tmp/client.crt",
                "clientKeyPath": "/tmp/client.key",
                "clientKeyPassword": "keypw"
            },
            "sshTunnel": {
                "host": "127.0.0.1",
                "port": 52222,
                "user": "mvp_ssh_user",
                "authMode": "keyFile",
                "privateKeyPath": "~/.ssh/id_ed25519",
                "passphrase": "secret",
                "strictHostKeyCheck": false
            }
        }))
        .unwrap();
        assert!(matches!(
            pg_params,
            ConnectInput::Postgres(PostgresConnectInput::Params {
                ssh_tunnel: Some(_),
                ssl_certs: Some(_),
                ..
            })
        ));

        let pg_uri: ConnectInput = serde_json::from_value(serde_json::json!({
            "engine": "postgres",
            "mode": "uri",
            "uri": "postgresql://mvp_user:pw@localhost:55432/mvp_primary?sslmode=prefer",
            "sshTunnel": null,
            "sslCerts": {
                "caCertPath": "/tmp/ca.crt"
            }
        }))
        .unwrap();
        assert!(matches!(
            pg_uri,
            ConnectInput::Postgres(PostgresConnectInput::Uri {
                ssh_tunnel: None,
                ssl_certs: Some(_),
                ..
            })
        ));

        let redis_params: ConnectInput = serde_json::from_value(serde_json::json!({
            "engine": "redis",
            "mode": "params",
            "host": "127.0.0.1",
            "port": 56379,
            "db": 0,
            "username": null,
            "password": "pw",
            "tls": false,
            "sshTunnel": {
                "host": "bastion.example.com",
                "user": "tester",
                "authMode": "password",
                "password": "mock"
            },
            "tlsVerify": true,
            "sslCerts": {
                "caCertPath": "/tmp/ca.crt",
                "clientCertPath": "/tmp/client.crt",
                "clientKeyPath": "/tmp/client.key",
                "clientKeyPassword": "keypw"
            }
        }))
        .unwrap();
        assert!(matches!(
            redis_params,
            ConnectInput::Redis(RedisConnectInput::Params {
                ssh_tunnel: Some(_),
                ssl_certs: Some(_),
                ..
            })
        ));

        let pg_no_db: ConnectInput = serde_json::from_value(serde_json::json!({
            "engine": "postgres",
            "mode": "params",
            "host": "localhost",
            "port": 55432,
            "user": "mvp_user",
            "password": "pw",
            "sslMode": "prefer"
        }))
        .unwrap();
        assert!(matches!(
            pg_no_db,
            ConnectInput::Postgres(PostgresConnectInput::Params {
                database: None,
                ssl_certs: None,
                ..
            })
        ));

        let redis_uri: ConnectInput = serde_json::from_value(serde_json::json!({
            "engine": "redis",
            "mode": "uri",
            "uri": "rediss://:pw@localhost:56380/0",
            "sshTunnel": {
                "host": "bastion.example.com",
                "user": "tester",
                "authMode": "keyFile",
                "privateKeyPath": "~/.ssh/id_test"
            },
            "tlsVerify": true,
            "sslCerts": {
                "caCertPath": "/tmp/ca.crt"
            }
        }))
        .unwrap();
        assert!(matches!(
            redis_uri,
            ConnectInput::Redis(RedisConnectInput::Uri {
                ssh_tunnel: Some(_),
                tls_verify: Some(true),
                ssl_certs: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn connect_response_serializes_to_canonical_ipc_contract() {
        let pg = ConnectResponse::Postgres {
            connection_id: "conn-1".into(),
            info: ConnectionInfo {
                host: "pg-internal.mvp.test".into(),
                port: 55432,
                database: "mvp_primary".into(),
                user: "mvp_user".into(),
                ssl_mode: "verify-full".into(),
                ssl_active: true,
                server_version: "19.0".into(),
                ssh_tunnel: Some(SshTunnelInfo {
                    host: "127.0.0.1".into(),
                    port: 52222,
                    user: "mvp_ssh_user".into(),
                    auth_mode: SshAuthMode::KeyFile,
                }),
                ssl_certs: Some(SslCertSummary {
                    ca_cert_path: Some("/tmp/ca.crt".into()),
                    client_cert_path: Some("/tmp/client.crt".into()),
                    client_key_path: Some("/tmp/client.key".into()),
                }),
            },
            relations: vec![Relation {
                schema: "public".into(),
                name: "order items".into(),
                kind: "table".into(),
            }],
            databases: vec!["mvp_primary".into(), "mvp_secondary".into(), "postgres".into()],
        };
        let pg_json = serde_json::to_value(&pg).unwrap();
        assert_eq!(pg_json["engine"], "postgres");
        assert_eq!(pg_json["connectionId"], "conn-1");
        assert_eq!(pg_json["info"]["sshTunnel"]["authMode"], "keyFile");
        assert_eq!(pg_json["info"]["sslActive"], true);
        assert_eq!(
            pg_json["info"]["sslCerts"],
            serde_json::json!({
                "caCertPath": "/tmp/ca.crt",
                "clientCertPath": "/tmp/client.crt",
                "clientKeyPath": "/tmp/client.key"
            })
        );
        assert!(pg_json["info"]["sslCerts"].get("clientKeyPassword").is_none());
        assert_eq!(
            pg_json["databases"],
            serde_json::json!(["mvp_primary", "mvp_secondary", "postgres"])
        );

        let redis = ConnectResponse::Redis {
            connection_id: "conn-2".into(),
            info: RedisConnectionInfo {
                ssh_tunnel: None,
                host: "localhost".into(),
                port: 56380,
                db: 0,
                username: None,
                tls_active: true,
                tls_verified: true,
                server_version: "7.4.7".into(),
                db_size: 12,
                db_size_known: true,
                ssl_certs: Some(SslCertSummary {
                    ca_cert_path: Some("/tmp/ca.crt".into()),
                    client_cert_path: None,
                    client_key_path: None,
                }),
            },
            keys: vec![RedisKeyEntry {
                key: "app:greeting".into(),
                key_type: "string".into(),
                ttl_seconds: Some(3600),
            }],
            cursor: 0,
            has_more: false,
            databases: vec![0, 1, 2],
        };
        let redis_json = serde_json::to_value(&redis).unwrap();
        assert_eq!(redis_json["engine"], "redis");
        assert_eq!(redis_json["connectionId"], "conn-2");
        assert_eq!(redis_json["info"]["tlsActive"], true);
        assert_eq!(redis_json["info"]["dbSize"], 12);
        assert_eq!(redis_json["info"]["dbSizeKnown"], true);
        assert_eq!(
            redis_json["info"]["sslCerts"],
            serde_json::json!({
                "caCertPath": "/tmp/ca.crt",
                "clientCertPath": null,
                "clientKeyPath": null
            })
        );
        assert!(redis_json["info"]["sslCerts"].get("clientKeyPassword").is_none());
        assert_eq!(redis_json["keys"][0]["ttlSeconds"], 3600);
        assert_eq!(redis_json["hasMore"], false);
        assert_eq!(redis_json["databases"], serde_json::json!([0, 1, 2]));

        let refresh_json = serde_json::to_value(RefreshResponse {
            relations: vec![],
            databases: vec!["postgres".into()],
        })
        .unwrap();
        assert_eq!(
            refresh_json,
            serde_json::json!({ "relations": [], "databases": ["postgres"] })
        );
    }

    #[test]
    fn session_drops_immediately_when_error_marks_disconnected_even_before_driver_closes() {
        let timeout_err: Result<QueryResult, CommandError> = Err(CommandError::timeout("timeout"));
        assert!(should_drop_session(&timeout_err, false));

        let closed_err: Result<QueryResult, CommandError> =
            Err(CommandError::connection_closed(Some("57P01".into()), "closed"));
        assert!(should_drop_session(&closed_err, false));
    }

    #[test]
    fn session_persists_on_sql_and_redis_command_errors_when_driver_is_open() {
        let sql_err: Result<QueryResult, CommandError> =
            Err(CommandError::sql(Some("22012".into()), "division by zero"));
        assert!(!should_drop_session(&sql_err, false));
        assert!(should_drop_session(&sql_err, true));

        let redis_err: Result<RedisCommandResult, CommandError> = Err(CommandError::redis_command(
            Some("WRONGTYPE".into()),
            "wrong type",
        ));
        assert!(!should_drop_session(&redis_err, false));
        assert!(should_drop_session(&redis_err, true));

        let unknown = crate::block_on(async {
            SessionRegistry::default().get("conn-999").await.err().unwrap()
        });
        assert_eq!(unknown.kind, ErrorKind::ConnectionClosed);
        assert!(unknown.disconnected);
    }

    #[test]
    fn saved_connection_ipc_types_match_canonical_camel_case_contract() {
        let save_req: SaveConnectionInput = serde_json::from_value(serde_json::json!({
            "id": "prof-1",
            "name": "Local PG",
            "folderId": "fld-1",
            "connectInput": {
                "engine": "postgres",
                "mode": "params",
                "host": "localhost",
                "port": 55432,
                "database": "mvp_primary",
                "user": "mvp_user",
                "password": "pw",
                "sslMode": "verify-full"
            },
            "saveSecrets": true,
            "keepExistingSecrets": true
        }))
        .unwrap();
        assert_eq!(save_req.id.as_deref(), Some("prof-1"));
        assert_eq!(save_req.folder_id.as_deref(), Some("fld-1"));
        assert!(save_req.save_secrets);
        assert!(save_req.keep_existing_secrets);

        let folder_req: SaveFolderInput = serde_json::from_value(serde_json::json!({
            "id": "fld-1",
            "name": "운영 DB",
            "collapsed": true
        }))
        .unwrap();
        assert_eq!(folder_req.id.as_deref(), Some("fld-1"));
        assert_eq!(folder_req.collapsed, Some(true));

        let reorder_req: ReorderConnectionsInput = serde_json::from_value(serde_json::json!({
            "folderOrder": ["fld-2", "fld-1"],
            "profilePlacements": [
                { "id": "prof-1", "folderId": "fld-2", "sortOrder": 0 },
                { "id": "prof-2", "folderId": null, "sortOrder": 0 }
            ]
        }))
        .unwrap();
        assert_eq!(reorder_req.folder_order.as_ref().unwrap().len(), 2);
        assert_eq!(reorder_req.profile_placements.as_ref().unwrap().len(), 2);

        let layout_json = serde_json::to_value(SavedWorkspaceLayout {
            folders: vec![SavedConnectionFolder {
                id: "fld-1".into(),
                name: "운영 DB".into(),
                sort_order: 0,
                collapsed: false,
                updated_at: 1234,
            }],
            profiles: vec![],
        })
        .unwrap();
        assert_eq!(layout_json["folders"][0]["sortOrder"], 0);
        assert_eq!(layout_json["folders"][0]["collapsed"], false);
        assert_eq!(layout_json["folders"][0]["updatedAt"], 1234);

        let override_req: ConnectSecretsOverride = serde_json::from_value(serde_json::json!({
            "password": "db-pw",
            "sshPassword": "ssh-pw",
            "sshPassphrase": "ssh-pp",
            "clientKeyPassword": "key-pw"
        }))
        .unwrap();
        let dbg = format!("{override_req:?}");
        assert!(!dbg.contains("db-pw"));
        assert!(!dbg.contains("ssh-pw"));
        assert!(!dbg.contains("ssh-pp"));
        assert!(!dbg.contains("key-pw"));
    }

    #[test]
    fn ddl_table_data_and_redis_mutation_ipc_types_match_spec_contract() {
        let ddl = PgDdlResponse {
            schema: "public".into(),
            name: "order items".into(),
            kind: "table".into(),
            ddl: "CREATE TABLE \"public\".\"order items\" ();".into(),
            notes: vec![],
        };
        let ddl_json = serde_json::to_value(&ddl).unwrap();
        assert_eq!(ddl_json["schema"], "public");
        assert_eq!(ddl_json["name"], "order items");
        assert_eq!(ddl_json["kind"], "table");

        let table_data = PgTableDataResponse {
            schema: "public".into(),
            name: "order items".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            read_only_reason: None,
            columns: vec![PgColumnMeta {
                name: "id".into(),
                type_name: "integer".into(),
                type_oid: 23,
                nullable: false,
                has_default: false,
                is_primary_key: true,
                is_foreign_key: false,
                is_generated: false,
                is_identity: false,
                editable: true,
            }],
            foreign_keys: vec![PgForeignKeyLink {
                constraint_name: "order_notes_item_id_fkey".into(),
                direction: PgForeignKeyDirection::Incoming,
                local_columns: vec!["id".into()],
                target_schema: "public".into(),
                target_table: "order_notes".into(),
                target_columns: vec!["item_id".into()],
            }],
            limit: 100,
            rows: vec![PgDataRow {
                row_id: "0".into(),
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                cells: vec![Some("1".into())],
            }],
            truncated: false,
            truncation_reason: None,
        };
        let td_json = serde_json::to_value(&table_data).unwrap();
        assert_eq!(td_json["identityMode"], "primary_key");
        assert_eq!(td_json["primaryKeyColumns"], serde_json::json!(["id"]));
        assert_eq!(td_json["limit"], 100);
        assert_eq!(td_json["columns"][0]["typeName"], "integer");
        assert_eq!(td_json["columns"][0]["typeOid"], 23);
        assert_eq!(td_json["columns"][0]["isForeignKey"], false);
        assert_eq!(td_json["foreignKeys"][0]["direction"], "incoming");
        assert_eq!(
            td_json["foreignKeys"][0]["constraintName"],
            "order_notes_item_id_fkey"
        );
        assert_eq!(td_json["foreignKeys"][0]["targetSchema"], "public");
        assert_eq!(td_json["foreignKeys"][0]["targetTable"], "order_notes");
        assert_eq!(
            td_json["foreignKeys"][0]["localColumns"],
            serde_json::json!(["id"])
        );
        assert_eq!(
            td_json["foreignKeys"][0]["targetColumns"],
            serde_json::json!(["item_id"])
        );
        assert_eq!(td_json["rows"][0]["rowId"], "0");
        assert_eq!(td_json["rows"][0]["identity"]["kind"], "primary_key");

        let filter_in: PgTableFilterInput = serde_json::from_value(serde_json::json!({
            "column": "item_id",
            "operator": "equals",
            "value": "1"
        }))
        .unwrap();
        assert_eq!(filter_in.column, "item_id");

        let sort_in: PgTableSortInput = serde_json::from_value(serde_json::json!({
            "column": "id",
            "direction": "desc"
        }))
        .unwrap();
        assert_eq!(sort_in.column, "id");

        let test_pg_json = serde_json::to_value(TestConnectionResponse {
            engine: SavedEngine::Postgres,
            host: "localhost".into(),
            port: 55432,
            database: Some("mvp_primary".into()),
            db: None,
            server_version: "18.0".into(),
            tls_active: true,
            tls_verified: true,
            ssl_mode: Some("verify-full".into()),
            ssh_active: true,
            elapsed_ms: 42,
        })
        .unwrap();
        assert_eq!(
            test_pg_json,
            serde_json::json!({
                "engine": "postgres",
                "host": "localhost",
                "port": 55432,
                "database": "mvp_primary",
                "db": null,
                "serverVersion": "18.0",
                "tlsActive": true,
                "tlsVerified": true,
                "sslMode": "verify-full",
                "sshActive": true,
                "elapsedMs": 42
            })
        );

        let changes: PgTableChangesInput = serde_json::from_value(serde_json::json!({
            "schema": "public",
            "name": "order items",
            "identityMode": "primary_key",
            "inserts": [{
                "values": {
                    "id": { "kind": "value", "value": "3" },
                    "label": { "kind": "null" },
                    "note": { "kind": "default" }
                }
            }],
            "updates": [{
                "identity": { "kind": "primary_key", "values": ["1"] },
                "expectedCells": { "label": "old" },
                "changes": { "label": { "kind": "value", "value": "" } }
            }],
            "deletes": [{
                "identity": { "kind": "primary_key", "values": ["2"] },
                "expectedCells": {}
            }]
        }))
        .unwrap();
        assert_eq!(changes.inserts.len(), 1);
        assert_eq!(changes.updates.len(), 1);
        assert_eq!(changes.deletes.len(), 1);

        let apply_res_json = serde_json::to_value(PgApplyChangesResult {
            inserted: 1,
            updated: 1,
            deleted: 1,
        })
        .unwrap();
        assert_eq!(
            apply_res_json,
            serde_json::json!({ "inserted": 1, "updated": 1, "deleted": 1 })
        );

        // Verify all 10 RedisKeyMutationInput variants deserialize cleanly
        let redis_ops = [
            serde_json::json!({ "op": "string_set", "key": "k", "value": "v", "ttlSeconds": 60 }),
            serde_json::json!({ "op": "set_ttl", "key": "k", "ttlSeconds": -1 }),
            serde_json::json!({ "op": "hash_set", "key": "k", "field": "f2", "value": "v", "originalField": "f1" }),
            serde_json::json!({ "op": "hash_delete", "key": "k", "field": "f" }),
            serde_json::json!({ "op": "list_set", "key": "k", "index": 0, "value": "v" }),
            serde_json::json!({ "op": "list_push", "key": "k", "value": "v", "position": "head" }),
            serde_json::json!({ "op": "set_add", "key": "k", "member": "m" }),
            serde_json::json!({ "op": "set_remove", "key": "k", "member": "m" }),
            serde_json::json!({ "op": "zset_add", "key": "k", "member": "m", "score": 12.5 }),
            serde_json::json!({ "op": "zset_remove", "key": "k", "member": "m" }),
        ];
        for op_json in redis_ops {
            let _: RedisKeyMutationInput = serde_json::from_value(op_json).unwrap();
        }
    }

    #[test]
    fn expected_database_guards_reject_stale_targets_without_disconnecting() {
        assert!(validate_expected_pg_database("mvp_primary", None).is_ok());
        assert!(validate_expected_pg_database("mvp_primary", Some("mvp_primary")).is_ok());
        let pg_err = validate_expected_pg_database("mvp_secondary", Some("mvp_primary"))
            .unwrap_err();
        assert_eq!(pg_err.kind, ErrorKind::Validation);
        assert!(!pg_err.disconnected);
        assert_eq!(pg_err.message, STALE_DATABASE_ERROR_MESSAGE);

        assert!(validate_expected_redis_db(1, None).is_ok());
        assert!(validate_expected_redis_db(1, Some(1)).is_ok());
        let redis_err = validate_expected_redis_db(1, Some(0)).unwrap_err();
        assert_eq!(redis_err.kind, ErrorKind::Validation);
        assert!(!redis_err.disconnected);
        assert_eq!(redis_err.message, STALE_DATABASE_ERROR_MESSAGE);

        crate::block_on(async {
            let service = DbGateService::with_profile_store(
                None,
                ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default())),
            );
            let pg_missing = service
                .execute_in_database("conn-missing", Some("mvp_primary"), "SELECT 1")
                .await
                .unwrap_err();
            assert_eq!(pg_missing.kind, ErrorKind::ConnectionClosed);
            assert!(pg_missing.disconnected);

            let ddl_missing = service
                .pg_get_ddl_in_database("conn-missing", Some("mvp_primary"), "public", "t")
                .await
                .unwrap_err();
            assert_eq!(ddl_missing.kind, ErrorKind::ConnectionClosed);

            let load_missing = service
                .pg_load_table_data_in_database(
                    "conn-missing",
                    Some("mvp_primary"),
                    "public",
                    "t",
                    PgTableDataQueryOptions::default(),
                )
                .await
                .unwrap_err();
            assert_eq!(load_missing.kind, ErrorKind::ConnectionClosed);

            let apply_missing = service
                .pg_apply_table_changes_in_database(
                    "conn-missing",
                    Some("mvp_primary"),
                    PgTableChangesInput {
                        schema: "public".into(),
                        name: "t".into(),
                        identity_mode: PgIdentityMode::PrimaryKey,
                        inserts: vec![],
                        updates: vec![],
                        deletes: vec![],
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(apply_missing.kind, ErrorKind::ConnectionClosed);

            let scan_missing = service
                .redis_scan_in_db("conn-missing", Some(0), None, None, None)
                .await
                .unwrap_err();
            assert_eq!(scan_missing.kind, ErrorKind::ConnectionClosed);

            let get_missing = service
                .redis_get_in_db("conn-missing", Some(0), "k".into())
                .await
                .unwrap_err();
            assert_eq!(get_missing.kind, ErrorKind::ConnectionClosed);

            let mut_missing = service
                .redis_mutate_key_in_db(
                    "conn-missing",
                    Some(0),
                    RedisKeyMutationInput::SetTtl {
                        key: "k".into(),
                        ttl_seconds: -1,
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(mut_missing.kind, ErrorKind::ConnectionClosed);

            let outcome_missing = service
                .redis_mutate_key_outcome_in_db(
                    "conn-missing",
                    Some(0),
                    RedisKeyMutationInput::SetTtl {
                        key: "k".into(),
                        ttl_seconds: -1,
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(outcome_missing.kind, ErrorKind::ConnectionClosed);

            let exec_missing = service
                .redis_execute_in_db("conn-missing", Some(0), "PING".into())
                .await
                .unwrap_err();
            assert_eq!(exec_missing.kind, ErrorKind::ConnectionClosed);

            let gen_missing = service.session_generation("conn-missing").await.unwrap_err();
            assert_eq!(gen_missing.kind, ErrorKind::ConnectionClosed);

            let db_missing = service.redis_current_db("conn-missing").await.unwrap_err();
            assert_eq!(db_missing.kind, ErrorKind::ConnectionClosed);
            assert!(db_missing.disconnected);
        });
    }

    #[test]
    fn registry_generates_unique_ids_and_isolates_per_connection_locks() {
        crate::block_on(async {
            let reg = SessionRegistry::default();
            let id1 = format!("conn-{}", reg.next_id.fetch_add(1, Ordering::Relaxed) + 1);
            let id2 = format!("conn-{}", reg.next_id.fetch_add(1, Ordering::Relaxed) + 1);
            assert_eq!(id1, "conn-1");
            assert_eq!(id2, "conn-2");
            assert!(reg.remove("conn-nonexistent").await.is_none());
        });
    }

    #[test]
    fn service_async_workspace_and_session_lifecycle() {
        crate::block_on(async {
            let _env_guard = crate::error::test_env::EnvVarGuard::remove("DBGATE_TAURI_CONFIG_DIR");
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("dbgate_service_test_{unique}"));
            std::fs::create_dir_all(&dir).unwrap();

            let store = ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default()));
            let service = DbGateService::with_profile_store(Some(dir.clone()), store);

            // Empty workspace initially
            let initial = service.list_workspace_layout().await.unwrap();
            assert!(initial.folders.is_empty());
            assert!(initial.profiles.is_empty());

            // Create folder + profile, reorder, and delete via async service API
            let folder = service
                .save_connection_folder(SaveFolderInput {
                    id: None,
                    name: "Production".into(),
                    collapsed: Some(false),
                })
                .await
                .unwrap();

            let profile = service
                .save_connection(SaveConnectionInput {
                    id: None,
                    name: Some("Primary PG".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "localhost".into(),
                        port: Some(5432),
                        database: Some("app".into()),
                        user: "postgres".into(),
                        password: Some("secret-pw".into()),
                        ssl_mode: Some("prefer".into()),
                        ssh_tunnel: None,
                        ssl_certs: None,
                    }),
                    folder_id: Some(folder.id.clone()),
                    save_secrets: true,
                    keep_existing_secrets: false,
                })
                .await
                .unwrap();
            assert!(profile.has_saved_password);
            assert_eq!(profile.folder_id.as_deref(), Some(folder.id.as_str()));

            let list = service.list_saved_connections().await.unwrap();
            assert_eq!(list.len(), 1);

            let reordered = service
                .reorder_connections(ReorderConnectionsInput {
                    folder_order: Some(vec![folder.id.clone()]),
                    profile_placements: Some(vec![ProfilePlacementInput {
                        id: profile.id.clone(),
                        folder_id: None,
                        sort_order: 0,
                    }]),
                })
                .await
                .unwrap();
            assert_eq!(reordered.profiles[0].folder_id, None);

            let after_del_folder = service.delete_connection_folder(&folder.id).await.unwrap();
            assert!(after_del_folder.folders.is_empty());

            service.delete_saved_connection(&profile.id).await.unwrap();
            assert!(service.list_saved_connections().await.unwrap().is_empty());

            // Unknown connection operations return ConnectionClosed + disconnected=true
            let err = service.execute("conn-missing", "SELECT 1").await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::ConnectionClosed);
            assert!(err.disconnected);
            let err_redis = service.redis_get("conn-missing", "k").await.unwrap_err();
            assert_eq!(err_redis.kind, ErrorKind::ConnectionClosed);
            assert!(err_redis.disconnected);

            // Disconnect / disconnect_all on empty registry succeed cleanly
            service.disconnect("conn-missing").await.unwrap();
            service.disconnect_all().await;
            assert!(service.active_connection_ids().await.is_empty());

            // with_app_data_dir shares session registry & profile store while rebinding config dir
            let rebound = service.with_app_data_dir(Some(dir.join("sub")));
            assert_eq!(
                rebound.resolve_profiles_path().unwrap(),
                dir.join("sub").join("connections.json")
            );
            assert!(Arc::ptr_eq(&service.sessions, &rebound.sessions));

            // default_app_data_dir matches the app bundle identifier org.dbgate.postgres
            if let Some(default_dir) = profiles::default_app_data_dir() {
                assert!(default_dir.ends_with(profiles::DEFAULT_APP_IDENTIFIER));
            }

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn save_text_file_helpers_sanitize_names_extensions_titles_and_write_utf8() {
        // Filename sanitization (strip path separators, prevent traversal, fallback "export.txt")
        assert_eq!(sanitize_export_file_name("order_items.csv"), "order_items.csv");
        assert_eq!(sanitize_export_file_name("  주문 내역.json  "), "주문 내역.json");
        assert_eq!(sanitize_export_file_name("../secret.sql"), "secret.sql");
        assert_eq!(sanitize_export_file_name("../../etc/passwd"), "etcpasswd");
        assert_eq!(sanitize_export_file_name("dir\\sub\\data.tsv"), "dirsubdata.tsv");
        assert_eq!(sanitize_export_file_name("a/b\0c\n.md"), "abc.md");
        assert_eq!(sanitize_export_file_name(""), "export.txt");
        assert_eq!(sanitize_export_file_name("   "), "export.txt");
        assert_eq!(sanitize_export_file_name("."), "export.txt");
        assert_eq!(sanitize_export_file_name(".."), "export.txt");
        assert_eq!(sanitize_export_file_name("../../"), "export.txt");
        assert_eq!(sanitize_export_file_name("///\\\\\\"), "export.txt");

        // Extension allowlist
        for (input, expected) in [
            (Some("csv"), Some("csv")),
            (Some("TSV"), Some("tsv")),
            (Some(".json"), Some("json")),
            (Some("  sql "), Some("sql")),
            (Some("MD"), Some("md")),
            (Some("txt"), Some("txt")),
            (Some("exe"), None),
            (Some("../csv"), None),
            (Some(""), None),
            (None, None),
        ] {
            assert_eq!(normalize_export_extension(input), expected);
        }

        // Dialog title default & trim
        assert_eq!(resolve_save_dialog_title(None), "파일로 내보내기");
        assert_eq!(resolve_save_dialog_title(Some("   ")), "파일로 내보내기");
        assert_eq!(resolve_save_dialog_title(Some(" CSV 저장 ")), "CSV 저장");

        // UTF-8 file write success & Korean validation error on failure
        crate::block_on(async {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("dbgate_save_text_test_{unique}"));
            std::fs::create_dir_all(&dir).unwrap();
            let file_path = dir.join("export_utf8.csv");
            let payload = "id,label\n1,\"한글, 테스트\"\n".to_owned();

            let written_path = write_utf8_text_file(file_path.clone(), payload.clone())
                .await
                .unwrap();
            assert_eq!(written_path, file_path.to_string_lossy());
            assert_eq!(std::fs::read_to_string(&file_path).unwrap(), payload);

            // Writing directly to a directory path fails with Korean Validation error
            let err = write_utf8_text_file(dir.clone(), "data".into())
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::Validation);
            assert!(!err.disconnected);
            assert!(err.message.contains("파일을 저장하지 못했습니다"));

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn redis_switch_database_bumps_generation_when_select_succeeds_but_scan_fails() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            if reader.read_line(&mut header).ok()? == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut current_db: i64 = 0;

            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SELECT" => {
                        if let Some(db) = args.get(1).and_then(|s| s.parse::<i64>().ok()) {
                            if (0..16).contains(&db) {
                                current_db = db;
                                let _ = writer.write_all(b"+OK\r\n");
                            } else {
                                let _ = writer.write_all(b"-ERR DB index is out of range\r\n");
                            }
                        } else {
                            let _ = writer.write_all(b"-ERR invalid DB index\r\n");
                        }
                    }
                    "SCAN" => {
                        if current_db == 1 {
                            // Return a non-UTF-8 key name so SCAN fails after SELECT 1 succeeded.
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$2\r\n\xff\xfe\r\n");
                        } else {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        }
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "PING" => {
                        let _ = writer.write_all(b"+PONG\r\n");
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let service = DbGateService::with_profile_store(
                None,
                ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default())),
            );
            let connected = service
                .connect(&ConnectInput::Redis(RedisConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(false),
                    tls_verify: None,
                    ssl_certs: None,
                    ssh_tunnel: None,
                }))
                .await
                .unwrap();
            let conn_id = match connected {
                ConnectResponse::Redis {
                    connection_id,
                    info,
                    ..
                } => {
                    assert_eq!(info.db, 0);
                    connection_id
                }
                ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
            };
            assert_eq!(service.redis_current_db(&conn_id).await.unwrap(), 0);
            assert_eq!(service.session_generation(&conn_id).await.unwrap(), 0);

            // SELECT 1 succeeds, then SCAN fails on non-UTF-8 key: DB and generation must update.
            let switch_err = service.switch_database(&conn_id, "1").await.unwrap_err();
            assert_eq!(switch_err.kind, ErrorKind::RedisCommand);
            assert!(!switch_err.disconnected);
            assert_eq!(service.redis_current_db(&conn_id).await.unwrap(), 1);
            assert_eq!(service.session_generation(&conn_id).await.unwrap(), 1);

            // Stale requests targeting DB 0 are rejected; requests targeting DB 1 succeed.
            let stale = service
                .redis_execute_in_db(&conn_id, Some(0), "PING".into())
                .await
                .unwrap_err();
            assert_eq!(stale.kind, ErrorKind::Validation);
            assert!(!stale.disconnected);
            let ok_db1 = service
                .redis_execute_in_db(&conn_id, Some(1), "PING".into())
                .await
                .unwrap();
            assert_eq!(ok_db1.formatted, "PONG");
            assert_eq!(ok_db1.current_db, 1);

            // Out-of-range SELECT fails before changing DB: neither DB nor generation changes.
            let bad_db = service.switch_database(&conn_id, "99").await.unwrap_err();
            assert_eq!(bad_db.kind, ErrorKind::RedisCommand);
            assert!(!bad_db.disconnected);
            assert_eq!(service.redis_current_db(&conn_id).await.unwrap(), 1);
            assert_eq!(service.session_generation(&conn_id).await.unwrap(), 1);

            service.disconnect(&conn_id).await.unwrap();
        });

        let _ = server.join();
    }

    #[test]
    fn redis_mutate_key_outcome_in_db_guards_db_and_drops_session_only_on_disconnect() {
        use crate::redis_db::RedisListPushPosition;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            if reader.read_line(&mut header).ok()? == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "LPUSH" => {
                        let _ = writer.write_all(b":2\r\n");
                        let _ = writer.flush();
                        if key == "drop_after_write" {
                            // Close socket right after write succeeds so follow-up get_key disconnects.
                            drop(writer);
                            break;
                        }
                        continue;
                    }
                    "TYPE" => {
                        let _ = writer.write_all(
                            b"-NOPERM User has no permissions to run the 'type' command\r\n",
                        );
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let service = DbGateService::with_profile_store(
                None,
                ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default())),
            );
            let connected = service
                .connect(&ConnectInput::Redis(RedisConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(false),
                    tls_verify: None,
                    ssl_certs: None,
                    ssh_tunnel: None,
                }))
                .await
                .unwrap();
            let conn_id = match connected {
                ConnectResponse::Redis { connection_id, .. } => connection_id,
                ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
            };

            // Stale expected_db is rejected before touching the server, keeping session alive
            let stale = service
                .redis_mutate_key_outcome_in_db(
                    &conn_id,
                    Some(2),
                    RedisKeyMutationInput::ListPush {
                        key: "noperm_list".into(),
                        value: "x".into(),
                        position: Some(RedisListPushPosition::Head),
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(stale.kind, ErrorKind::Validation);
            assert!(!stale.disconnected);
            assert_eq!(service.active_connection_ids().await, vec![conn_id.clone()]);

            // Non-disconnecting reload error preserves write success and keeps session open
            let noperm = service
                .redis_mutate_key_outcome_in_db(
                    &conn_id,
                    Some(0),
                    RedisKeyMutationInput::ListPush {
                        key: "noperm_list".into(),
                        value: "x".into(),
                        position: Some(RedisListPushPosition::Head),
                    },
                )
                .await
                .unwrap();
            assert!(noperm.preview.is_none());
            let reload_err = noperm.reload_error.expect("expected reload_error");
            assert_eq!(reload_err.code.as_deref(), Some("NOPERM"));
            assert!(!reload_err.disconnected);
            assert_eq!(service.active_connection_ids().await, vec![conn_id.clone()]);

            // Disconnecting reload error still preserves write success AND drops dead session
            let dropped = service
                .redis_mutate_key_outcome_in_db(
                    &conn_id,
                    Some(0),
                    RedisKeyMutationInput::ListPush {
                        key: "drop_after_write".into(),
                        value: "x".into(),
                        position: Some(RedisListPushPosition::Head),
                    },
                )
                .await
                .unwrap();
            assert!(dropped.preview.is_none());
            let disc_err = dropped
                .reload_error
                .expect("expected disconnected reload_error");
            assert!(disc_err.disconnected);
            assert!(service.active_connection_ids().await.is_empty());
        });

        let _ = server.join();
    }
}
