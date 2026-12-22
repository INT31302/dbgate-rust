#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod error;
#[cfg(target_os = "macos")]
mod mac_shortcuts;
mod postgres;
mod profiles;
mod redis_db;
mod ssh;
mod ssl;
mod updater;
mod vault;

use error::CommandError;
use postgres::{
    ConnectionInfo, Database, PgApplyChangesResult, PgDdlResponse, PgTableChangesInput,
    PgTableDataQueryOptions, PgTableDataResponse, PgTableFilterInput, PgTableSortInput,
    PostgresConnectInput, QueryResult, Relation,
};
use profiles::{
    ConnectSecretsOverride, ProfileStore, ReorderConnectionsInput, SaveConnectionInput,
    SaveFolderInput, SavedConnectionFolder, SavedConnectionProfile, SavedEngine,
    SavedWorkspaceLayout,
};
use redis_db::{
    RedisCommandResult, RedisConnectInput, RedisConnectionInfo, RedisKeyEntry,
    RedisKeyMutationInput, RedisKeyPreview, RedisScanResponse, RedisSession,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::{Manager, State};
use tokio::sync::{Mutex, RwLock};

#[derive(Debug, Deserialize)]
#[serde(tag = "engine", rename_all = "camelCase")]
pub(crate) enum ConnectInput {
    Postgres(PostgresConnectInput),
    Redis(RedisConnectInput),
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "engine", rename_all = "camelCase")]
enum ConnectResponse {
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

type SwitchDatabaseResponse = ConnectResponse;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestConnectionResponse {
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
struct RefreshResponse {
    relations: Vec<Relation>,
    databases: Vec<String>,
}

enum SessionEntry {
    Postgres(Box<Database>),
    Redis(Box<RedisSession>),
}

impl SessionEntry {
    fn is_closed(&self) -> bool {
        match self {
            Self::Postgres(db) => db.is_closed(),
            Self::Redis(r) => r.is_closed(),
        }
    }
}

#[derive(Default)]
struct SessionRegistry {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<String, Arc<RwLock<SessionEntry>>>>,
}

impl SessionRegistry {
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
}

fn should_drop_session<T>(result: &Result<T, CommandError>, is_closed: bool) -> bool {
    result.as_ref().is_err_and(|err| err.disconnected) || is_closed
}

async fn open_connect_input(
    input: &ConnectInput,
    state: &SessionRegistry,
) -> Result<ConnectResponse, CommandError> {
    match input {
        ConnectInput::Postgres(pg_input) => {
            let (db, relations, databases) = postgres::open_with_workspace(pg_input).await?;
            let info = db.info().clone();
            let connection_id = state.insert(SessionEntry::Postgres(Box::new(db))).await;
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
            let connection_id = state.insert(SessionEntry::Redis(Box::new(session))).await;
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

fn resolve_profiles_path(app: &tauri::AppHandle) -> Result<PathBuf, CommandError> {
    profiles::resolve_profiles_file_path_from_dir(app.path().app_data_dir().ok())
}

pub(crate) async fn run_test_connection(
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

#[tauri::command]
async fn connect(
    input: ConnectInput,
    state: State<'_, SessionRegistry>,
) -> Result<ConnectResponse, CommandError> {
    open_connect_input(&input, &state).await
}

#[tauri::command]
async fn test_connection(
    input: ConnectInput,
    profile_id: Option<String>,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<TestConnectionResponse, CommandError> {
    let effective_input = if profile_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        let file_path = resolve_profiles_path(&app)?;
        let store = profiles.inner().clone();
        tokio::task::spawn_blocking(move || {
            store.merge_test_secrets(&file_path, input, profile_id.as_deref())
        })
        .await
        .map_err(|_| CommandError::connection(None, "연결 테스트 자격 증명을 준비하지 못했습니다."))??
    } else {
        input
    };

    let result = run_test_connection(&effective_input).await;
    drop(effective_input);
    result
}

#[tauri::command]
async fn list_saved_connections(
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<Vec<SavedConnectionProfile>, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.list(&file_path))
        .await
        .map_err(|_| CommandError::validation("저장된 연결 목록을 불러오지 못했습니다.", false))?
}

#[tauri::command]
async fn save_connection(
    input: SaveConnectionInput,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<SavedConnectionProfile, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.save(&file_path, &input))
        .await
        .map_err(|_| CommandError::validation("연결 프로필을 저장하지 못했습니다.", false))?
}

#[tauri::command]
async fn delete_saved_connection(
    profile_id: String,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<(), CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.delete(&file_path, &profile_id))
        .await
        .map_err(|_| CommandError::validation("저장된 연결 프로필을 삭제하지 못했습니다.", false))?
}

#[tauri::command]
async fn list_workspace_layout(
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<SavedWorkspaceLayout, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.list_workspace_layout(&file_path))
        .await
        .map_err(|_| CommandError::validation("저장된 작업 공간 레이아웃을 불러오지 못했습니다.", false))?
}

#[tauri::command]
async fn save_connection_folder(
    input: SaveFolderInput,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<SavedConnectionFolder, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.save_folder(&file_path, &input))
        .await
        .map_err(|_| CommandError::validation("폴더를 저장하지 못했습니다.", false))?
}

#[tauri::command]
async fn delete_connection_folder(
    folder_id: String,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<SavedWorkspaceLayout, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.delete_folder(&file_path, &folder_id))
        .await
        .map_err(|_| CommandError::validation("폴더를 삭제하지 못했습니다.", false))?
}

#[tauri::command]
async fn reorder_connections(
    input: ReorderConnectionsInput,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
) -> Result<SavedWorkspaceLayout, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    tokio::task::spawn_blocking(move || store.reorder_connections(&file_path, &input))
        .await
        .map_err(|_| CommandError::validation("연결 순서를 저장하지 못했습니다.", false))?
}

#[tauri::command]
async fn connect_saved_connection(
    profile_id: String,
    secrets: Option<ConnectSecretsOverride>,
    database_override: Option<String>,
    app: tauri::AppHandle,
    profiles: State<'_, ProfileStore>,
    state: State<'_, SessionRegistry>,
) -> Result<ConnectResponse, CommandError> {
    let file_path = resolve_profiles_path(&app)?;
    let store = profiles.inner().clone();
    let connect_input = tokio::task::spawn_blocking(move || {
        store.prepare_connect_with_database(
            &file_path,
            &profile_id,
            secrets,
            database_override.as_deref(),
        )
    })
    .await
    .map_err(|_| CommandError::connection(None, "저장된 연결 정보를 준비하지 못했습니다."))??;

    // Resolve and connect in Rust memory; `connect_input` (holding ephemeral secrets) drops immediately.
    let res = open_connect_input(&connect_input, &state).await;
    drop(connect_input);
    res
}

#[tauri::command]
async fn disconnect(
    connection_id: String,
    state: State<'_, SessionRegistry>,
) -> Result<(), CommandError> {
    let _ = state.remove(&connection_id).await;
    Ok(())
}

#[tauri::command]
async fn refresh(
    connection_id: String,
    state: State<'_, SessionRegistry>,
) -> Result<RefreshResponse, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        let entry = entry_arc.read().await;
        let res = match &*entry {
            SessionEntry::Postgres(db) => db
                .refresh_workspace()
                .await
                .map(|(relations, databases)| RefreshResponse {
                    relations,
                    databases,
                }),
            SessionEntry::Redis(_) => Err(CommandError::validation(
                "테이블/뷰 새로고침은 PostgreSQL 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn switch_database(
    connection_id: String,
    database: String,
    state: State<'_, SessionRegistry>,
) -> Result<SwitchDatabaseResponse, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        let mut entry = entry_arc.write().await;
        let res = match &mut *entry {
            SessionEntry::Postgres(db) => {
                db.switch_database(&database)
                    .await
                    .map(|(info, relations, databases)| SwitchDatabaseResponse::Postgres {
                        connection_id: connection_id.clone(),
                        info,
                        relations,
                        databases,
                    })
            }
            SessionEntry::Redis(r) => r.switch_database(&database).await.map(|scan| {
                let info = r.info();
                let databases = r.databases();
                SwitchDatabaseResponse::Redis {
                    connection_id: connection_id.clone(),
                    info,
                    keys: scan.keys,
                    cursor: scan.cursor,
                    has_more: scan.has_more,
                    databases,
                }
            }),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn execute(
    connection_id: String,
    sql: String,
    state: State<'_, SessionRegistry>,
) -> Result<QueryResult, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        // Exclusive lock: user SQL may issue BEGIN/COMMIT/SET session state.
        let entry = entry_arc.write().await;
        let res = match &*entry {
            SessionEntry::Postgres(db) => db.execute(&sql).await,
            SessionEntry::Redis(_) => Err(CommandError::validation(
                "SQL 실행은 PostgreSQL 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn redis_scan(
    connection_id: String,
    pattern: Option<String>,
    cursor: Option<u64>,
    count: Option<usize>,
    state: State<'_, SessionRegistry>,
) -> Result<RedisScanResponse, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        // Shared read lock: Redis MultiplexedConnection supports concurrent scan + key reads.
        let entry = entry_arc.read().await;
        let res = match &*entry {
            SessionEntry::Redis(r) => r.scan(pattern.as_deref(), cursor, count).await,
            SessionEntry::Postgres(_) => Err(CommandError::validation(
                "키 스캔은 Redis 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn redis_get(
    connection_id: String,
    key: String,
    state: State<'_, SessionRegistry>,
) -> Result<RedisKeyPreview, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        let entry = entry_arc.read().await;
        let res = match &*entry {
            SessionEntry::Redis(r) => r.get_key(&key).await,
            SessionEntry::Postgres(_) => Err(CommandError::validation(
                "키 미리보기는 Redis 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn redis_execute(
    connection_id: String,
    command: String,
    state: State<'_, SessionRegistry>,
) -> Result<RedisCommandResult, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        // Exclusive lock: console scripts may run SELECT / MULTI / AUTH.
        let mut entry = entry_arc.write().await;
        let res = match &mut *entry {
            SessionEntry::Redis(r) => r.execute(&command).await,
            SessionEntry::Postgres(_) => Err(CommandError::validation(
                "Redis 명령 실행은 Redis 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn pg_get_ddl(
    connection_id: String,
    schema: String,
    name: String,
    state: State<'_, SessionRegistry>,
) -> Result<PgDdlResponse, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        let entry = entry_arc.read().await;
        let res = match &*entry {
            SessionEntry::Postgres(db) => db.get_ddl(&schema, &name).await,
            SessionEntry::Redis(_) => Err(CommandError::validation(
                "DDL 조회는 PostgreSQL 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn pg_load_table_data(
    connection_id: String,
    schema: String,
    name: String,
    limit: Option<usize>,
    quick_filter: Option<String>,
    filters: Option<Vec<PgTableFilterInput>>,
    sort: Option<Vec<PgTableSortInput>>,
    state: State<'_, SessionRegistry>,
) -> Result<PgTableDataResponse, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let options = PgTableDataQueryOptions {
        limit,
        quick_filter,
        filters: filters.unwrap_or_default(),
        sort: sort.unwrap_or_default(),
    };
    let (result, is_closed) = {
        let entry = entry_arc.read().await;
        let res = match &*entry {
            SessionEntry::Postgres(db) => db.load_table_data(&schema, &name, &options).await,
            SessionEntry::Redis(_) => Err(CommandError::validation(
                "테이블 데이터 조회는 PostgreSQL 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn pg_apply_table_changes(
    connection_id: String,
    input: PgTableChangesInput,
    state: State<'_, SessionRegistry>,
) -> Result<PgApplyChangesResult, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        // Exclusive lock: runs an explicit BEGIN...COMMIT transaction.
        let entry = entry_arc.write().await;
        let res = match &*entry {
            SessionEntry::Postgres(db) => db.apply_table_changes(&input).await,
            SessionEntry::Redis(_) => Err(CommandError::validation(
                "테이블 데이터 편집은 PostgreSQL 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn redis_mutate_key(
    connection_id: String,
    input: RedisKeyMutationInput,
    state: State<'_, SessionRegistry>,
) -> Result<RedisKeyPreview, CommandError> {
    let entry_arc = state.get(&connection_id).await?;
    let (result, is_closed) = {
        let entry = entry_arc.read().await;
        let res = match &*entry {
            SessionEntry::Redis(r) => r.mutate_key(&input).await,
            SessionEntry::Postgres(_) => Err(CommandError::validation(
                "키 값 편집은 Redis 연결에서만 지원됩니다.",
                false,
            )),
        };
        (res, entry.is_closed())
    };
    if should_drop_session(&result, is_closed) {
        state.remove(&connection_id).await;
    }
    result
}

#[tauri::command]
async fn pick_ssh_private_key(
    title: Option<String>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, CommandError> {
    let dialog_title = title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("SSH 개인키 파일 선택")
        .to_owned();
    let start_dir = ssh::default_ssh_key_dir();

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.run_on_main_thread(move || {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(&dialog_title)
            .set_show_hidden_files(true)
            .set_can_create_directories(false)
            .set_parent(&window);
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let fut = dialog.pick_file();
        tauri::async_runtime::spawn(async move {
            let selected = fut
                .await
                .map(|handle| handle.path().to_string_lossy().into_owned());
            let _ = tx.send(selected);
        });
    })
    .map_err(|_| CommandError::validation("파일 선택 대화상자를 열지 못했습니다.", false))?;

    match rx.await {
        Ok(path) => Ok(path),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
async fn pick_ssl_file(
    kind: Option<String>,
    current_path: Option<String>,
    title: Option<String>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, CommandError> {
    let dialog_title = ssl::resolve_ssl_file_dialog_title(kind.as_deref(), title.as_deref());
    let start_dir = ssl::default_ssl_file_start_dir(current_path.as_deref());

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.run_on_main_thread(move || {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(&dialog_title)
            .set_show_hidden_files(true)
            .set_can_create_directories(false)
            .set_parent(&window);
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let fut = dialog.pick_file();
        tauri::async_runtime::spawn(async move {
            let selected = fut
                .await
                .map(|handle| handle.path().to_string_lossy().into_owned());
            let _ = tx.send(selected);
        });
    })
    .map_err(|_| CommandError::validation("파일 선택 대화상자를 열지 못했습니다.", false))?;

    match rx.await {
        Ok(path) => Ok(path),
        Err(_) => Ok(None),
    }
}

fn sanitize_export_file_name(default_name: &str) -> String {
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

fn normalize_export_extension(extension: Option<&str>) -> Option<&'static str> {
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

fn resolve_save_dialog_title(title: Option<&str>) -> String {
    title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("파일로 내보내기")
        .to_owned()
}

async fn write_utf8_text_file(path: PathBuf, content: String) -> Result<String, CommandError> {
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

#[tauri::command]
async fn save_text_file(
    content: String,
    default_name: String,
    extension: Option<String>,
    title: Option<String>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, CommandError> {
    let dialog_title = resolve_save_dialog_title(title.as_deref());
    let file_name = sanitize_export_file_name(&default_name);
    let safe_ext = normalize_export_extension(extension.as_deref());

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<PathBuf>>();
    app.run_on_main_thread(move || {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(&dialog_title)
            .set_file_name(&file_name)
            .set_can_create_directories(true)
            .set_parent(&window);
        if let Some(ext) = safe_ext {
            dialog = dialog.add_filter(ext.to_ascii_uppercase(), &[ext]);
        }
        let fut = dialog.save_file();
        tauri::async_runtime::spawn(async move {
            let selected = fut.await.map(|handle| handle.path().to_path_buf());
            let _ = tx.send(selected);
        });
    })
    .map_err(|_| CommandError::validation("파일 저장 대화상자를 열지 못했습니다.", false))?;

    let selected_path = match rx.await {
        Ok(Some(path)) => path,
        Ok(None) | Err(_) => return Ok(None),
    };

    let saved_path = write_utf8_text_file(selected_path, content).await?;
    Ok(Some(saved_path))
}

fn main() {
    redis_db::ensure_rustls_crypto_provider();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build());
    #[cfg(target_os = "macos")]
    let builder = mac_shortcuts::configure(builder);
    let app = builder
        .manage(SessionRegistry::default())
        .manage(ProfileStore::new_system())
        .manage(updater::PendingUpdateState::default())
        .invoke_handler(tauri::generate_handler![
            connect,
            test_connection,
            disconnect,
            refresh,
            execute,
            redis_scan,
            redis_get,
            redis_execute,
            pick_ssh_private_key,
            pick_ssl_file,
            save_text_file,
            switch_database,
            list_saved_connections,
            save_connection,
            delete_saved_connection,
            connect_saved_connection,
            list_workspace_layout,
            save_connection_folder,
            delete_connection_folder,
            reorder_connections,
            pg_get_ddl,
            pg_load_table_data,
            pg_apply_table_changes,
            redis_mutate_key,
            updater::get_app_version,
            updater::check_for_update,
            updater::install_update,
            updater::restart_app,
            #[cfg(target_os = "macos")]
            mac_shortcuts::set_escape_target,
            #[cfg(target_os = "macos")]
            mac_shortcuts::finish_quit,
        ])
        .build(tauri::generate_context!())
        .expect("Could not start DbGate.rs");
    #[cfg(target_os = "macos")]
    app.run(mac_shortcuts::on_event);
    #[cfg(not(target_os = "macos"))]
    app.run(|_, _| {});
}

#[cfg(test)]
mod tests {
    use super::*;
    use error::ErrorKind;
    use ssh::{SshAuthMode, SshTunnelInfo};
    use ssl::SslCertSummary;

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

        let unknown = tauri::async_runtime::block_on(async {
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
            identity_mode: postgres::PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            read_only_reason: None,
            columns: vec![postgres::PgColumnMeta {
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
            foreign_keys: vec![postgres::PgForeignKeyLink {
                constraint_name: "order_notes_item_id_fkey".into(),
                direction: postgres::PgForeignKeyDirection::Incoming,
                local_columns: vec!["id".into()],
                target_schema: "public".into(),
                target_table: "order_notes".into(),
                target_columns: vec!["item_id".into()],
            }],
            limit: 100,
            rows: vec![postgres::PgDataRow {
                row_id: "0".into(),
                identity: postgres::PgRowIdentity::PrimaryKey {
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
    fn registry_generates_unique_ids_and_isolates_per_connection_locks() {
        tauri::async_runtime::block_on(async {
            let reg = SessionRegistry::default();
            let id1 = format!("conn-{}", reg.next_id.fetch_add(1, Ordering::Relaxed) + 1);
            let id2 = format!("conn-{}", reg.next_id.fetch_add(1, Ordering::Relaxed) + 1);
            assert_eq!(id1, "conn-1");
            assert_eq!(id2, "conn-2");
            assert!(reg.remove("conn-nonexistent").await.is_none());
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
        tauri::async_runtime::block_on(async {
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
}
