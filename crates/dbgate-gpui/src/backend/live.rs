use super::*;
use dbgate_core::{
    ConnectResponse, DbGateService, PgTableDataQueryOptions, QueryResult, RedisCommandResult,
    RedisKeyPreview, RedisMutationOutcome,
};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};

const MAX_CORE_TABLE_LIMIT: usize = 5000;
const APPEARANCE_FILE_NAME: &str = "appearance.json";
static APPEARANCE_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub(crate) struct SessionMeta {
    pub profile_id: Option<String>,
    pub profile_name: String,
    pub is_production: bool,
    pub accent_hex: u32,
    pub endpoint: ConnectionEndpoint,
    pub reconnect_required: bool,
}

pub struct CoreBackend {
    service: DbGateService,
    session_meta: RwLock<HashMap<String, SessionMeta>>,
    appearances: RwLock<HashMap<String, ProfileAppearance>>,
    appearance_load_error: Option<String>,
    appearance_io_lock: Mutex<()>,
}

impl Default for CoreBackend {
    fn default() -> Self {
        Self::new_default()
    }
}

impl CoreBackend {
    pub fn new_default() -> Self {
        Self::from_service(DbGateService::new_default())
    }

    pub fn from_service(service: DbGateService) -> Self {
        let (initial_appearances, appearance_load_error) = Self::load_appearances_sync(&service);
        Self {
            service,
            session_meta: RwLock::new(HashMap::new()),
            appearances: RwLock::new(initial_appearances),
            appearance_load_error,
            appearance_io_lock: Mutex::new(()),
        }
    }

    pub fn service(&self) -> &DbGateService {
        &self.service
    }

    pub fn appearance_load_error(&self) -> Option<&str> {
        self.appearance_load_error.as_deref()
    }

    fn appearance_file_path(service: &DbGateService) -> BackendResult<PathBuf> {
        let profiles_path = service.resolve_profiles_path()?;
        let parent = profiles_path.parent().ok_or_else(|| {
            CommandError::validation(
                "표시 설정(appearance.json) 저장 디렉터리를 확인할 수 없습니다.",
                false,
            )
        })?;
        Ok(parent.join(APPEARANCE_FILE_NAME))
    }

    fn load_appearances_sync(
        service: &DbGateService,
    ) -> (HashMap<String, ProfileAppearance>, Option<String>) {
        let path = match Self::appearance_file_path(service) {
            Ok(p) => p,
            Err(err) => return (HashMap::new(), Some(err.message)),
        };
        match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<HashMap<String, ProfileAppearance>>(&raw) {
                Ok(map) => (map, None),
                Err(err) => (
                    HashMap::new(),
                    Some(format!(
                        "표시 설정 파일({})이 손상되어 파싱하지 못했습니다({err}). 기존 파일 보호를 위해 덮어쓰기를 중단했습니다.",
                        path.display()
                    )),
                ),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (HashMap::new(), None),
            Err(err) => (
                HashMap::new(),
                Some(format!(
                    "표시 설정 파일({})을 읽지 못했습니다({err}). 기존 파일 보호를 위해 덮어쓰기를 중단했습니다.",
                    path.display()
                )),
            ),
        }
    }

    async fn persist_appearances_snapshot(
        &self,
        snapshot: &HashMap<String, ProfileAppearance>,
    ) -> BackendResult<()> {
        let path = Self::appearance_file_path(&self.service)?;
        let json = serde_json::to_string_pretty(snapshot).map_err(|err| {
            CommandError::validation(
                format!("프로필 표시 설정 직렬화에 실패했습니다: {err}"),
                false,
            )
        })?;
        tokio::task::spawn_blocking(move || write_atomic_file(&path, json.as_bytes()))
            .await
            .map_err(|err| {
                CommandError::validation(
                    format!("프로필 표시 설정 저장 작업이 중단되었습니다: {err}"),
                    false,
                )
            })?
    }

    async fn prune_if_disconnected<T>(&self, connection_id: &str, result: &BackendResult<T>) {
        if let Err(err) = result
            && err.disconnected
        {
            self.session_meta.write().await.remove(connection_id);
        }
    }

    async fn execute_in_service(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
    ) -> BackendResult<QueryResult> {
        self.service
            .execute_in_database(connection_id, expected_database, sql)
            .await
    }

    async fn execute_script_in_service(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
        request_id: Option<&str>,
    ) -> BackendResult<ScriptExecutionResult> {
        self.service
            .execute_script_in_database_with_request(
                connection_id,
                expected_database,
                sql,
                request_id,
            )
            .await
    }

    async fn pg_get_ddl_in_service(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> BackendResult<dbgate_core::PgDdlResponse> {
        self.service
            .pg_get_ddl_in_database(connection_id, expected_database, schema, table)
            .await
    }

    async fn pg_load_table_data_in_service(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        table: &str,
        opts: PgTableDataQueryOptions,
    ) -> BackendResult<PgTableDataResponse> {
        self.service
            .pg_load_table_data_in_database(connection_id, expected_database, schema, table, opts)
            .await
    }

    async fn pg_apply_table_changes_in_service(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyChangesResult> {
        self.service
            .pg_apply_table_changes_in_database(connection_id, expected_database, changes)
            .await
    }

    async fn redis_scan_in_service(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<dbgate_core::RedisScanResponse> {
        self.service
            .redis_scan_in_db(
                connection_id,
                expected_db,
                pattern.map(str::to_owned),
                cursor,
                count,
            )
            .await
    }

    async fn redis_get_in_service(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        key: &str,
    ) -> BackendResult<RedisKeyPreview> {
        self.service
            .redis_get_in_db(connection_id, expected_db, key.to_owned())
            .await
    }

    async fn redis_mutate_key_in_service(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyPreview> {
        self.service
            .redis_mutate_key_in_db(connection_id, expected_db, mutation)
            .await
    }

    async fn redis_mutate_key_outcome_in_service(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisMutationOutcome> {
        self.service
            .redis_mutate_key_outcome_in_db(connection_id, expected_db, mutation)
            .await
    }

    async fn redis_execute_in_service(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        command: &str,
    ) -> BackendResult<RedisCommandResult> {
        self.service
            .redis_execute_in_db(connection_id, expected_db, command.to_owned())
            .await
    }

    async fn redis_current_db_in_service(&self, connection_id: &str) -> BackendResult<i64> {
        self.service.redis_current_db(connection_id).await
    }
}

pub(crate) fn write_atomic_file(path: &Path, contents: &[u8]) -> BackendResult<()> {
    let parent = path.parent().ok_or_else(|| {
        CommandError::validation(
            format!("파일 저장 경로의 상위 디렉터리를 확인할 수 없습니다: {}", path.display()),
            false,
        )
    })?;
    std::fs::create_dir_all(parent).map_err(|err| {
        CommandError::validation(
            format!(
                "설정 디렉터리({})를 생성하지 못했습니다: {err}",
                parent.display()
            ),
            false,
        )
    })?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(APPEARANCE_FILE_NAME);
    let seq = APPEARANCE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(CommandError::validation(
            format!("표시 설정 임시 파일 저장에 실패했습니다: {err}"),
            false,
        ));
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(CommandError::validation(
            format!(
                "표시 설정 파일({})을 원자적으로 교체하지 못했습니다: {err}",
                path.display()
            ),
            false,
        ));
    }

    Ok(())
}

pub(crate) fn derive_connect_label(resp: &ConnectResponse, override_label: Option<&str>) -> String {
    if let Some(label) = override_label.map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_owned();
    }
    match resp {
        ConnectResponse::Postgres { info, .. } => format!("{}:{}", info.host, info.port),
        ConnectResponse::Redis { info, .. } => format!("{}:{}", info.host, info.port),
    }
}

pub(crate) fn endpoint_from_connect_response(resp: &ConnectResponse) -> ConnectionEndpoint {
    match resp {
        ConnectResponse::Postgres { info, .. } => ConnectionEndpoint::from_pg_info(info),
        ConnectResponse::Redis { info, .. } => ConnectionEndpoint::from_redis_info(info),
    }
}

pub(crate) fn convert_connect_response(
    resp: ConnectResponse,
    meta: &SessionMeta,
) -> ConnectSession {
    match resp {
        ConnectResponse::Postgres {
            connection_id,
            info,
            relations,
            databases,
        } => ConnectSession::Postgres {
            connection_id,
            profile_id: meta.profile_id.clone(),
            profile_name: meta.profile_name.clone(),
            is_production: meta.is_production,
            accent_hex: meta.accent_hex,
            endpoint: meta.endpoint.clone(),
            reconnect_required: meta.reconnect_required,
            info,
            relations: relations.into_iter().map(PgRelation::from).collect(),
            databases,
        },
        ConnectResponse::Redis {
            connection_id,
            info,
            keys,
            cursor,
            has_more,
            databases,
        } => ConnectSession::Redis {
            connection_id,
            profile_id: meta.profile_id.clone(),
            profile_name: meta.profile_name.clone(),
            is_production: meta.is_production,
            accent_hex: meta.accent_hex,
            endpoint: meta.endpoint.clone(),
            reconnect_required: meta.reconnect_required,
            keys_stale: false,
            info,
            keys: keys
                .into_iter()
                .map(|k| RedisKeyEntry {
                    key: k.key,
                    key_type: RedisKeyType::from_redis_type(&k.key_type),
                    ttl_seconds: k.ttl_seconds,
                })
                .collect(),
            cursor,
            has_more,
            databases,
        },
    }
}

pub(crate) fn convert_pg_table_data(
    resp: PgTableDataResponse,
    offset: usize,
    requested_page_size: usize,
    elapsed_ms: u64,
) -> PgTableData {
    let fetched_len = resp.rows.len();
    let page_rows: Vec<PgDataRow> = resp
        .rows
        .into_iter()
        .skip(offset)
        .take(requested_page_size)
        .collect();

    let hit_core_cap = offset.saturating_add(requested_page_size) >= MAX_CORE_TABLE_LIMIT;
    let byte_capped = resp.truncation_reason == Some(TruncationReason::Bytes);
    let has_more = fetched_len > offset.saturating_add(requested_page_size)
        || (resp.truncated && !byte_capped && !hit_core_cap);

    PgTableData {
        schema: resp.schema,
        name: resp.name,
        kind: resp.kind,
        editable: resp.editable,
        identity_mode: resp.identity_mode,
        primary_key_columns: resp.primary_key_columns,
        serial_columns: resp.serial_columns,
        read_only_reason: resp.read_only_reason,
        columns: resp.columns,
        foreign_keys: resp.foreign_keys,
        rows: page_rows,
        limit: requested_page_size,
        offset,
        has_more,
        total_rows: None,
        truncated: resp.truncated,
        truncation_reason: resp.truncation_reason,
        elapsed_ms,
    }
}

pub(crate) fn convert_pg_query_result(result: QueryResult, elapsed_ms: u64) -> PgQueryResult {
    let summary = if !result.columns.is_empty() {
        if result.truncated {
            format!("{}행 (미리보기 제한)", result.rows.len())
        } else {
            format!("{}행", result.rows.len())
        }
    } else if result.count > 0 {
        format!("{}행 영향받음", result.count)
    } else {
        "실행 완료".to_string()
    };
    PgQueryResult {
        result,
        elapsed_ms,
        summary,
    }
}

pub(crate) fn convert_redis_preview(preview: RedisKeyPreview, elapsed_ms: u64) -> RedisKeyDetail {
    let key_type = RedisKeyType::from_redis_type(&preview.key_type);
    let payload = if !preview.exists {
        RedisValuePayload::String {
            value: String::new(),
            is_binary: false,
        }
    } else {
        match &key_type {
            RedisKeyType::String => RedisValuePayload::String {
                value: preview.string_value.unwrap_or_default(),
                is_binary: preview.is_binary,
            },
            RedisKeyType::Hash => RedisValuePayload::Hash(
                preview
                    .rows
                    .into_iter()
                    .map(|mut r| {
                        let v = if r.len() >= 2 { r.remove(1) } else { String::new() };
                        let f = if !r.is_empty() { r.remove(0) } else { String::new() };
                        (f, v)
                    })
                    .collect(),
            ),
            RedisKeyType::List => RedisValuePayload::List(
                preview
                    .rows
                    .into_iter()
                    .map(|mut r| {
                        if r.len() >= 2 {
                            r.remove(1)
                        } else if !r.is_empty() {
                            r.remove(0)
                        } else {
                            String::new()
                        }
                    })
                    .collect(),
            ),
            RedisKeyType::Set => RedisValuePayload::Set(
                preview
                    .rows
                    .into_iter()
                    .map(|mut r| if !r.is_empty() { r.remove(0) } else { String::new() })
                    .collect(),
            ),
            RedisKeyType::ZSet => RedisValuePayload::ZSet(
                preview
                    .rows
                    .into_iter()
                    .map(|mut r| {
                        let score = if r.len() >= 2 { r.remove(1) } else { "0".into() };
                        let member = if !r.is_empty() { r.remove(0) } else { String::new() };
                        (member, score)
                    })
                    .collect(),
            ),
            RedisKeyType::Stream => RedisValuePayload::Stream(
                preview
                    .rows
                    .into_iter()
                    .map(|mut r| {
                        let fields = if r.len() >= 2 { r.remove(1) } else { String::new() };
                        let id = if !r.is_empty() { r.remove(0) } else { String::new() };
                        (id, fields)
                    })
                    .collect(),
            ),
            RedisKeyType::Other(_) => RedisValuePayload::Unsupported(
                preview.string_value.unwrap_or_else(|| {
                    format!("'{}' 타입은 미리보기를 지원하지 않습니다.", preview.key_type)
                }),
            ),
        }
    };

    RedisKeyDetail {
        key: preview.key,
        exists: preview.exists,
        key_type,
        ttl_seconds: preview.ttl_seconds,
        total_length: preview.total_length,
        truncated: preview.truncated,
        truncation_reason: preview.truncation_reason,
        payload,
        row_is_binary: preview.row_is_binary,
        elapsed_ms,
    }
}

pub(crate) fn convert_redis_command_result(
    command: &str,
    result: RedisCommandResult,
    elapsed_ms: u64,
) -> RedisCommandOutput {
    RedisCommandOutput {
        command: sanitize_redis_command_for_history(command),
        kind: result.kind,
        text: result.formatted,
        rows: result.rows,
        columns: result.columns,
        count: result.count,
        truncated: result.truncated,
        truncation_reason: result.truncation_reason,
        command_count: result.command_count,
        current_db: Some(result.current_db),
        elapsed_ms,
    }
}

#[async_trait]
impl DbGateBackend for CoreBackend {
    fn workspace_path(&self) -> Option<PathBuf> {
        Some(
            self.service
                .resolve_profiles_path()
                .ok()?
                .with_file_name("gpui-workspace.json"),
        )
    }

    fn appearance_load_warning(&self) -> Option<String> {
        self.appearance_load_error.clone()
    }

    async fn list_workspace_layout(&self) -> BackendResult<WorkspaceLayout> {
        let layout = self.service.list_workspace_layout().await?;
        let appearances = self.appearances.read().await;
        let profiles = layout
            .profiles
            .into_iter()
            .map(|p| {
                let app = appearances.get(&p.id).copied();
                SavedProfile::from_core(p, app)
            })
            .collect();
        Ok(WorkspaceLayout {
            folders: layout.folders,
            profiles,
        })
    }

    async fn save_connection(&self, input: SaveConnectionInput) -> BackendResult<SavedProfile> {
        let saved = self.service.save_connection(input).await?;
        let app = self.appearances.read().await.get(&saved.id).copied();
        let saved_endpoint = ConnectionEndpoint::from_saved_profile(&saved);
        {
            let mut metas = self.session_meta.write().await;
            for meta in metas.values_mut() {
                if meta.profile_id.as_deref() == Some(saved.id.as_str()) {
                    if meta.endpoint == saved_endpoint {
                        meta.profile_name = saved.name.clone();
                        meta.reconnect_required = false;
                        if let Some(appearance) = app {
                            meta.is_production = appearance.is_production;
                            meta.accent_hex = appearance.accent_hex;
                        }
                    } else {
                        meta.reconnect_required = true;
                    }
                }
            }
        }
        Ok(SavedProfile::from_core(saved, app))
    }

    async fn delete_saved_connection(&self, profile_id: &str) -> BackendResult<()> {
        self.service.delete_saved_connection(profile_id).await?;
        let _io_guard = self.appearance_io_lock.lock().await;
        if let Some(load_err) = self.appearance_load_error.as_deref() {
            return Err(CommandError::validation(
                format!(
                    "연결 프로필과 자격 증명은 삭제되었지만 표시 설정(appearance.json) 정리를 건너뛰었습니다: {load_err}"
                ),
                false,
            ));
        }
        let next_snapshot = {
            let mut map = self.appearances.read().await.clone();
            if map.remove(profile_id).is_none() {
                return Ok(());
            }
            map
        };
        if let Err(err) = self.persist_appearances_snapshot(&next_snapshot).await {
            return Err(CommandError::validation(
                format!(
                    "연결 프로필과 자격 증명은 삭제되었지만 표시 설정(appearance.json) 정리에 실패했습니다: {}",
                    err.message
                ),
                false,
            ));
        }
        *self.appearances.write().await = next_snapshot;
        Ok(())
    }

    async fn save_connection_folder(&self, input: SaveFolderInput) -> BackendResult<SavedFolder> {
        self.service.save_connection_folder(input).await
    }

    async fn delete_connection_folder(&self, folder_id: &str) -> BackendResult<WorkspaceLayout> {
        let layout = self.service.delete_connection_folder(folder_id).await?;
        let appearances = self.appearances.read().await;
        let profiles = layout
            .profiles
            .into_iter()
            .map(|p| {
                let app = appearances.get(&p.id).copied();
                SavedProfile::from_core(p, app)
            })
            .collect();
        Ok(WorkspaceLayout {
            folders: layout.folders,
            profiles,
        })
    }

    async fn reorder_connections(
        &self,
        input: ReorderConnectionsInput,
    ) -> BackendResult<WorkspaceLayout> {
        let layout = self.service.reorder_connections(input).await?;
        let appearances = self.appearances.read().await;
        let profiles = layout
            .profiles
            .into_iter()
            .map(|p| {
                let app = appearances.get(&p.id).copied();
                SavedProfile::from_core(p, app)
            })
            .collect();
        Ok(WorkspaceLayout {
            folders: layout.folders,
            profiles,
        })
    }

    async fn set_profile_appearance(
        &self,
        profile_id: &str,
        appearance: ProfileAppearance,
    ) -> BackendResult<()> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "프로필 ID가 비어 있어 표시 설정을 저장할 수 없습니다.",
                false,
            ));
        }
        let _io_guard = self.appearance_io_lock.lock().await;
        if let Some(load_err) = self.appearance_load_error.as_deref() {
            return Err(CommandError::validation(
                format!("표시 설정을 저장할 수 없습니다: {load_err}"),
                false,
            ));
        }
        let next_snapshot = {
            let mut map = self.appearances.read().await.clone();
            map.insert(trimmed.to_owned(), appearance);
            map
        };
        self.persist_appearances_snapshot(&next_snapshot).await?;
        *self.appearances.write().await = next_snapshot;
        {
            let mut metas = self.session_meta.write().await;
            for meta in metas.values_mut() {
                if meta.profile_id.as_deref() == Some(trimmed) && !meta.reconnect_required {
                    meta.is_production = appearance.is_production;
                    meta.accent_hex = appearance.accent_hex;
                }
            }
        }
        Ok(())
    }

    async fn connect(
        &self,
        input: ConnectInput,
        label: Option<String>,
        appearance: Option<ProfileAppearance>,
    ) -> BackendResult<ConnectSession> {
        let engine = match &input {
            ConnectInput::Postgres(_) => EngineKind::Postgres,
            ConnectInput::Redis(_) => EngineKind::Redis,
        };
        let resp = self.service.connect(&input).await?;
        let app = appearance.unwrap_or_else(|| ProfileAppearance::default_for(engine));
        let meta = SessionMeta {
            profile_id: None,
            profile_name: derive_connect_label(&resp, label.as_deref()),
            is_production: app.is_production,
            accent_hex: app.accent_hex,
            endpoint: endpoint_from_connect_response(&resp),
            reconnect_required: false,
        };
        let session = convert_connect_response(resp, &meta);
        self.session_meta
            .write()
            .await
            .insert(session.connection_id().to_owned(), meta);
        Ok(session)
    }

    async fn test_connection(
        &self,
        input: ConnectInput,
        profile_id: Option<&str>,
    ) -> BackendResult<TestConnectionResponse> {
        self.service.test_connection(input, profile_id).await
    }

    async fn connect_saved_connection(
        &self,
        profile_id: &str,
        secrets: Option<ConnectSecretsOverride>,
        database_override: Option<&str>,
    ) -> BackendResult<ConnectSession> {
        let layout = self.service.list_workspace_layout().await?;
        let saved_profile = layout.profiles.iter().find(|p| p.id == profile_id).cloned();
        let resp = self
            .service
            .connect_saved_connection(profile_id, secrets, database_override)
            .await?;

        let engine = match &resp {
            ConnectResponse::Postgres { .. } => EngineKind::Postgres,
            ConnectResponse::Redis { .. } => EngineKind::Redis,
        };
        let app = self
            .appearances
            .read()
            .await
            .get(profile_id)
            .copied()
            .unwrap_or_else(|| ProfileAppearance::default_for(engine));

        let profile_name = saved_profile
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| derive_connect_label(&resp, None));

        let endpoint = saved_profile
            .as_ref()
            .map(ConnectionEndpoint::from_saved_profile)
            .unwrap_or_else(|| endpoint_from_connect_response(&resp));

        let meta = SessionMeta {
            profile_id: Some(profile_id.to_owned()),
            profile_name,
            is_production: app.is_production,
            accent_hex: app.accent_hex,
            endpoint,
            reconnect_required: false,
        };
        let session = convert_connect_response(resp, &meta);
        self.session_meta
            .write()
            .await
            .insert(session.connection_id().to_owned(), meta);
        Ok(session)
    }

    async fn disconnect(&self, connection_id: &str) -> BackendResult<()> {
        self.session_meta.write().await.remove(connection_id);
        self.service.disconnect(connection_id).await
    }

    async fn disconnect_all(&self) -> BackendResult<()> {
        self.session_meta.write().await.clear();
        self.service.disconnect_all().await;
        Ok(())
    }

    async fn refresh(&self, connection_id: &str) -> BackendResult<RefreshResponse> {
        let res = self.service.refresh(connection_id).await;
        self.prune_if_disconnected(connection_id, &res).await;
        res
    }

    async fn switch_database(
        &self,
        connection_id: &str,
        database: &str,
    ) -> BackendResult<ConnectSession> {
        let res = self.service.switch_database(connection_id, database).await;
        self.prune_if_disconnected(connection_id, &res).await;
        let resp = res?;
        let engine = match &resp {
            ConnectResponse::Postgres { .. } => EngineKind::Postgres,
            ConnectResponse::Redis { .. } => EngineKind::Redis,
        };
        let meta = self
            .session_meta
            .read()
            .await
            .get(connection_id)
            .cloned()
            .unwrap_or_else(|| {
                let app = ProfileAppearance::default_for(engine);
                SessionMeta {
                    profile_id: None,
                    profile_name: derive_connect_label(&resp, None),
                    is_production: app.is_production,
                    accent_hex: app.accent_hex,
                    endpoint: endpoint_from_connect_response(&resp),
                    reconnect_required: false,
                }
            });
        Ok(convert_connect_response(resp, &meta))
    }

    async fn execute(&self, connection_id: &str, sql: &str) -> BackendResult<PgQueryResult> {
        self.execute_in_database(connection_id, None, sql).await
    }

    async fn execute_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
    ) -> BackendResult<PgQueryResult> {
        let started = Instant::now();
        let res = self
            .execute_in_service(connection_id, expected_database, sql)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let qr = res?;
        Ok(convert_pg_query_result(qr, started.elapsed().as_millis() as u64))
    }

    async fn execute_script_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
    ) -> BackendResult<ScriptExecutionResult> {
        self.execute_script_in_database_with_request(connection_id, expected_database, sql, None)
            .await
    }

    async fn execute_script_in_database_with_request(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
        request_id: Option<&str>,
    ) -> BackendResult<ScriptExecutionResult> {
        let res = self
            .execute_script_in_service(connection_id, expected_database, sql, request_id)
            .await;
        if res.as_ref().is_ok_and(|script| script.disconnected) {
            self.session_meta.write().await.remove(connection_id);
        } else {
            self.prune_if_disconnected(connection_id, &res).await;
        }
        res
    }

    async fn cancel_pg_query(&self, connection_id: &str) -> bool {
        self.service.cancel_pg_query(connection_id).await
    }

    async fn cancel_pg_request(&self, _connection_id: &str, request_id: &str) -> bool {
        self.service.cancel_pg_request(request_id).await
    }

    async fn explain_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
        mode: ExplainMode,
    ) -> BackendResult<PgExplainPlan> {
        self.explain_in_database_with_request(connection_id, expected_database, sql, mode, None)
            .await
    }

    async fn explain_in_database_with_request(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
        mode: ExplainMode,
        request_id: Option<&str>,
    ) -> BackendResult<PgExplainPlan> {
        let res = self
            .service
            .explain_in_database_with_request(
                connection_id,
                expected_database,
                sql,
                mode,
                request_id,
            )
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        res
    }

    async fn pg_schema_catalog_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
    ) -> BackendResult<PgSchemaCatalog> {
        let res = self
            .service
            .pg_schema_catalog_in_database(connection_id, expected_database)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        res
    }

    async fn pg_get_ddl(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
    ) -> BackendResult<PgDdl> {
        self.pg_get_ddl_in_database(connection_id, None, schema, table)
            .await
    }

    async fn pg_get_ddl_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> BackendResult<PgDdl> {
        let started = Instant::now();
        let res = self
            .pg_get_ddl_in_service(connection_id, expected_database, schema, table)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let ddl = res?;
        Ok(PgDdl {
            schema: ddl.schema,
            name: ddl.name,
            kind: ddl.kind,
            ddl: ddl.ddl,
            notes: ddl.notes,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn pg_load_table_data(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> BackendResult<PgTableData> {
        self.pg_load_table_data_in_database(connection_id, None, schema, table, options)
            .await
    }

    async fn pg_load_table_data_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> BackendResult<PgTableData> {
        let started = Instant::now();
        let page_size = options.limit.unwrap_or(100).clamp(1, MAX_CORE_TABLE_LIMIT);
        let offset = options.offset.min(MAX_CORE_TABLE_LIMIT.saturating_sub(1));
        let fetch_limit = offset.saturating_add(page_size).clamp(1, MAX_CORE_TABLE_LIMIT);

        let core_opts = PgTableDataQueryOptions {
            limit: Some(fetch_limit),
            quick_filter: options.quick_filter,
            where_clause: options.where_clause,
            filters: options.filters,
            sort: options.sort,
        };
        let res = self
            .pg_load_table_data_in_service(
                connection_id,
                expected_database,
                schema,
                table,
                core_opts,
            )
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let resp = res?;
        Ok(convert_pg_table_data(
            resp,
            offset,
            page_size,
            started.elapsed().as_millis() as u64,
        ))
    }

    async fn pg_apply_table_changes(
        &self,
        connection_id: &str,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyResult> {
        self.pg_apply_table_changes_in_database(connection_id, None, changes)
            .await
    }

    async fn pg_apply_table_changes_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyResult> {
        let started = Instant::now();
        let res = self
            .pg_apply_table_changes_in_service(connection_id, expected_database, changes)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let applied = res?;
        Ok(PgApplyResult {
            updated: applied.updated,
            inserted: applied.inserted,
            deleted: applied.deleted,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn redis_scan(
        &self,
        connection_id: &str,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<RedisScanPage> {
        self.redis_scan_in_db(connection_id, None, pattern, cursor, count)
            .await
    }

    async fn redis_scan_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<RedisScanPage> {
        let started = Instant::now();
        let res = self
            .redis_scan_in_service(connection_id, expected_db, pattern, cursor, count)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let scan = res?;
        Ok(RedisScanPage {
            keys: scan
                .keys
                .into_iter()
                .map(|k| RedisKeyEntry {
                    key: k.key,
                    key_type: RedisKeyType::from_redis_type(&k.key_type),
                    ttl_seconds: k.ttl_seconds,
                })
                .collect(),
            cursor: scan.cursor,
            has_more: scan.has_more,
            total_db_keys: scan.db_size,
            total_db_keys_known: scan.db_size_known,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn redis_get(&self, connection_id: &str, key: &str) -> BackendResult<RedisKeyDetail> {
        self.redis_get_in_db(connection_id, None, key).await
    }

    async fn redis_get_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        key: &str,
    ) -> BackendResult<RedisKeyDetail> {
        let started = Instant::now();
        let res = self
            .redis_get_in_service(connection_id, expected_db, key)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let preview = res?;
        Ok(convert_redis_preview(
            preview,
            started.elapsed().as_millis() as u64,
        ))
    }

    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyDetail> {
        self.redis_mutate_key_in_db(connection_id, None, mutation)
            .await
    }

    async fn redis_mutate_key_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyDetail> {
        let started = Instant::now();
        let res = self
            .redis_mutate_key_in_service(connection_id, expected_db, mutation)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let preview = res?;
        Ok(convert_redis_preview(
            preview,
            started.elapsed().as_millis() as u64,
        ))
    }

    async fn redis_mutate_key_outcome_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisMutationResult> {
        let started = Instant::now();
        let res = self
            .redis_mutate_key_outcome_in_service(connection_id, expected_db, mutation)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let outcome = res?;
        if outcome
            .reload_error
            .as_ref()
            .is_some_and(|err| err.disconnected)
        {
            self.session_meta.write().await.remove(connection_id);
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(RedisMutationResult {
            preview: outcome
                .preview
                .map(|p| convert_redis_preview(p, elapsed_ms)),
            reload_error: outcome.reload_error,
        })
    }

    async fn redis_execute(
        &self,
        connection_id: &str,
        command: &str,
    ) -> BackendResult<RedisCommandOutput> {
        self.redis_execute_in_db(connection_id, None, command).await
    }

    async fn redis_execute_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        command: &str,
    ) -> BackendResult<RedisCommandOutput> {
        let started = Instant::now();
        let res = self
            .redis_execute_in_service(connection_id, expected_db, command)
            .await;
        self.prune_if_disconnected(connection_id, &res).await;
        let output = res?;
        Ok(convert_redis_command_result(
            command,
            output,
            started.elapsed().as_millis() as u64,
        ))
    }

    async fn redis_current_db(&self, connection_id: &str) -> BackendResult<i64> {
        let res = self.redis_current_db_in_service(connection_id).await;
        self.prune_if_disconnected(connection_id, &res).await;
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_pg_table_data_handles_offset_slice_and_has_more() {
        let rows: Vec<PgDataRow> = (1..=5)
            .map(|i| PgDataRow {
                row_id: i.to_string(),
                identity: PgRowIdentity::PrimaryKey {
                    values: vec![i.to_string()],
                },
                cells: vec![Some(i.to_string())],
            })
            .collect();
        let resp = PgTableDataResponse {
            schema: "public".into(),
            name: "items".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            serial_columns: vec![],
            read_only_reason: None,
            columns: vec![],
            foreign_keys: vec![],
            limit: 4,
            rows,
            truncated: true,
            truncation_reason: Some(TruncationReason::Rows),
        };

        let page2 = convert_pg_table_data(resp, 2, 2, 7);
        assert_eq!(page2.offset, 2);
        assert_eq!(page2.limit, 2);
        assert_eq!(page2.rows.len(), 2);
        assert_eq!(page2.rows[0].row_id, "3");
        assert_eq!(page2.rows[1].row_id, "4");
        assert!(page2.has_more);
        assert_eq!(page2.elapsed_ms, 7);

        let byte_capped_resp = PgTableDataResponse {
            schema: "public".into(),
            name: "blobs".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            serial_columns: vec![],
            read_only_reason: None,
            columns: vec![],
            foreign_keys: vec![],
            limit: 100,
            rows: vec![PgDataRow {
                row_id: "1".into(),
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                cells: vec![Some("1".into())],
            }],
            truncated: true,
            truncation_reason: Some(TruncationReason::Bytes),
        };
        let byte_page = convert_pg_table_data(byte_capped_resp, 0, 100, 3);
        assert!(byte_page.truncated);
        assert!(!byte_page.has_more);
    }

    #[tokio::test]
    async fn set_profile_appearance_rejects_empty_profile_id() {
        let backend = CoreBackend::from_service(DbGateService::new(None));
        let err = backend
            .set_profile_appearance(
                "   ",
                ProfileAppearance {
                    is_production: true,
                    accent_hex: 0xff8585,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Validation);
        assert!(!err.disconnected);
    }

    #[test]
    fn convert_redis_preview_maps_all_redis_types_and_missing_keys() {
        let missing = convert_redis_preview(
            RedisKeyPreview {
                key: "gone".into(),
                exists: false,
                key_type: "none".into(),
                ttl_seconds: None,
                total_length: 0,
                truncated: false,
                truncation_reason: None,
                string_value: None,
                is_binary: false,
                columns: vec![],
                rows: vec![],
                row_is_binary: vec![],
            },
            1,
        );
        assert!(!missing.exists);

        let zset = convert_redis_preview(
            RedisKeyPreview {
                key: "lb".into(),
                exists: true,
                key_type: "zset".into(),
                ttl_seconds: Some(30),
                total_length: 1,
                truncated: false,
                truncation_reason: None,
                string_value: None,
                is_binary: false,
                columns: vec!["member".into(), "score".into()],
                rows: vec![vec!["김민지".into(), "99.5".into()]],
                row_is_binary: vec![false],
            },
            2,
        );
        assert_eq!(zset.key_type, RedisKeyType::ZSet);
        assert_eq!(zset.ttl_seconds, Some(30));
        match zset.payload {
            RedisValuePayload::ZSet(items) => {
                assert_eq!(items, vec![("김민지".into(), "99.5".into())]);
            }
            _ => panic!("expected ZSet payload"),
        }

        let stream = convert_redis_preview(
            RedisKeyPreview {
                key: "events".into(),
                exists: true,
                key_type: "stream".into(),
                ttl_seconds: None,
                total_length: 1,
                truncated: false,
                truncation_reason: None,
                string_value: None,
                is_binary: false,
                columns: vec!["id".into(), "fields".into()],
                rows: vec![vec!["170000-0".into(), "a=1".into()]],
                row_is_binary: vec![],
            },
            3,
        );
        assert_eq!(stream.key_type, RedisKeyType::Stream);
        match stream.payload {
            RedisValuePayload::Stream(items) => {
                assert_eq!(items, vec![("170000-0".into(), "a=1".into())]);
            }
            _ => panic!("expected Stream payload"),
        }
    }

    #[test]
    fn convert_pg_query_result_and_redis_command_preserve_metadata() {
        let qr = convert_pg_query_result(
            QueryResult {
                columns: vec!["id".into()],
                rows: vec![vec![Some("1".into())]],
                count: 1,
                truncated: true,
                truncation_reason: Some(TruncationReason::Rows),
                statement_count: 1,
            },
            5,
        );
        assert!(qr.summary.contains("미리보기 제한"));
        assert_eq!(qr.elapsed_ms, 5);

        let cmd = convert_redis_command_result(
            "  PING  ",
            RedisCommandResult {
                kind: RedisValueKind::Simple,
                formatted: "PONG".into(),
                columns: vec![],
                rows: vec![],
                count: 0,
                truncated: false,
                truncation_reason: None,
                command_count: 1,
                current_db: 0,
            },
            2,
        );
        assert_eq!(cmd.command, "PING");
        assert_eq!(cmd.kind, RedisValueKind::Simple);
        assert_eq!(cmd.text, "PONG");
        assert_eq!(cmd.current_db, Some(0));

        let auth_cmd = convert_redis_command_result(
            "AUTH default s3cr3t\nSELECT 4",
            RedisCommandResult {
                kind: RedisValueKind::Simple,
                formatted: "OK".into(),
                columns: vec![],
                rows: vec![],
                count: 0,
                truncated: false,
                truncation_reason: None,
                command_count: 2,
                current_db: 4,
            },
            3,
        );
        assert_eq!(auth_cmd.command, "AUTH *** ***\nSELECT 4");
        assert!(!auth_cmd.command.contains("s3cr3t"));
        assert_eq!(auth_cmd.current_db, Some(4));
    }

    #[tokio::test]
    async fn appearance_persistence_writes_atomically_and_propagates_io_errors() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!(
            "dbgate_gpui_appearance_test_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let backend = CoreBackend::from_service(DbGateService::new(Some(tmp_dir.clone())));
        let app = ProfileAppearance {
            is_production: true,
            accent_hex: 0xff8585,
        };
        backend
            .set_profile_appearance("prof-1", app)
            .await
            .expect("atomic appearance save should succeed");

        let appearance_path = tmp_dir.join(APPEARANCE_FILE_NAME);
        let raw = std::fs::read_to_string(&appearance_path).unwrap();
        let loaded: HashMap<String, ProfileAppearance> = serde_json::from_str(&raw).unwrap();
        assert_eq!(loaded.get("prof-1"), Some(&app));

        let leftover_tmps: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover_tmps.is_empty(), "temp file must not remain after atomic rename");

        std::fs::remove_file(&appearance_path).unwrap();
        std::fs::create_dir_all(&appearance_path).unwrap();

        let err = backend
            .set_profile_appearance(
                "prof-2",
                ProfileAppearance {
                    is_production: false,
                    accent_hex: 0x74baff,
                },
            )
            .await
            .expect_err("write failure must propagate as CommandError");
        assert_eq!(err.kind, ErrorKind::Validation);
        assert!(!err.disconnected);
        assert!(!backend.appearances.read().await.contains_key("prof-2"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn corrupt_appearance_file_surfaces_load_error_and_refuses_overwrite() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!(
            "dbgate_gpui_corrupt_appearance_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let appearance_path = tmp_dir.join(APPEARANCE_FILE_NAME);
        let corrupt_payload = "{ not valid json ::: ";
        std::fs::write(&appearance_path, corrupt_payload).unwrap();

        #[derive(Default)]
        struct NoopSecrets;
        impl dbgate_core::SecretStore for NoopSecrets {
            fn get(&self, _: &str) -> Result<Option<dbgate_core::SecretBundle>, CommandError> {
                Ok(None)
            }
            fn set(&self, _: &str, _: &dbgate_core::SecretBundle) -> Result<(), CommandError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), CommandError> {
                Ok(())
            }
        }

        let store = dbgate_core::ProfileStore::with_secret_store(std::sync::Arc::new(NoopSecrets));
        let service = DbGateService::with_profile_store(Some(tmp_dir.clone()), store);
        let backend = CoreBackend::from_service(service);

        let warning = backend
            .appearance_load_warning()
            .expect("corrupt appearance.json must expose a startup load warning");
        assert!(warning.contains("appearance.json"));

        let err = backend
            .set_profile_appearance(
                "prof-1",
                ProfileAppearance {
                    is_production: true,
                    accent_hex: 0xff8585,
                },
            )
            .await
            .expect_err("corrupt appearance.json must block overwriting");
        assert_eq!(err.kind, ErrorKind::Validation);
        assert!(!err.disconnected);
        assert_eq!(
            std::fs::read_to_string(&appearance_path).unwrap(),
            corrupt_payload,
            "corrupt appearance.json contents must remain untouched on disk"
        );

        let saved = backend
            .save_connection(SaveConnectionInput {
                id: None,
                name: Some("Partial Delete Test".into()),
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(5432),
                    database: Some("postgres".into()),
                    user: "postgres".into(),
                    password: None,
                    ssl_mode: Some("prefer".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: false,
            })
            .await
            .expect("saving profile itself must succeed");
        let del_err = backend
            .delete_saved_connection(saved.id())
            .await
            .expect_err("delete must report skipped appearance cleanup when file is corrupt");
        assert!(del_err.message.contains("삭제되었지만"));
        assert_eq!(
            std::fs::read_to_string(&appearance_path).unwrap(),
            corrupt_payload
        );
        let layout_after = backend.list_workspace_layout().await.unwrap();
        assert!(
            layout_after.profiles.is_empty(),
            "profile must already be removed even when appearance cleanup fails"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn delete_saved_connection_reports_partial_failure_when_appearance_write_fails() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!(
            "dbgate_gpui_delete_partial_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        #[derive(Default)]
        struct NoopSecrets;
        impl dbgate_core::SecretStore for NoopSecrets {
            fn get(&self, _: &str) -> Result<Option<dbgate_core::SecretBundle>, CommandError> {
                Ok(None)
            }
            fn set(&self, _: &str, _: &dbgate_core::SecretBundle) -> Result<(), CommandError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), CommandError> {
                Ok(())
            }
        }

        let store = dbgate_core::ProfileStore::with_secret_store(std::sync::Arc::new(NoopSecrets));
        let service = DbGateService::with_profile_store(Some(tmp_dir.clone()), store);
        let backend = CoreBackend::from_service(service);

        let saved = backend
            .save_connection(SaveConnectionInput {
                id: None,
                name: Some("IO Fail Delete".into()),
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(5432),
                    database: Some("postgres".into()),
                    user: "postgres".into(),
                    password: None,
                    ssl_mode: Some("prefer".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: false,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved.id(),
                ProfileAppearance {
                    is_production: true,
                    accent_hex: 0xff8585,
                },
            )
            .await
            .unwrap();

        let appearance_path = tmp_dir.join(APPEARANCE_FILE_NAME);
        std::fs::remove_file(&appearance_path).unwrap();
        std::fs::create_dir_all(&appearance_path).unwrap();

        let err = backend
            .delete_saved_connection(saved.id())
            .await
            .expect_err("appearance cleanup failure must surface partial-failure error");
        assert!(err.message.contains("삭제되었지만"));
        let layout_after = backend.list_workspace_layout().await.unwrap();
        assert!(
            layout_after.profiles.is_empty(),
            "saved profile must already be deleted from connections.json"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn live_backend_preserves_session_prod_metadata_when_saved_endpoint_changes() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!(
            "dbgate_gpui_endpoint_guard_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        #[derive(Default)]
        struct NoopSecrets;
        impl dbgate_core::SecretStore for NoopSecrets {
            fn get(&self, _: &str) -> Result<Option<dbgate_core::SecretBundle>, CommandError> {
                Ok(None)
            }
            fn set(&self, _: &str, _: &dbgate_core::SecretBundle) -> Result<(), CommandError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), CommandError> {
                Ok(())
            }
        }

        let store = dbgate_core::ProfileStore::with_secret_store(std::sync::Arc::new(NoopSecrets));
        let service = DbGateService::with_profile_store(Some(tmp_dir.clone()), store);
        let backend = CoreBackend::from_service(service);

        let saved = backend
            .save_connection(SaveConnectionInput {
                id: None,
                name: Some("Prod Orders".into()),
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "prod-db.internal".into(),
                    port: Some(5432),
                    database: Some("commerce".into()),
                    user: "admin".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: false,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved.id(),
                ProfileAppearance {
                    is_production: true,
                    accent_hex: 0xff8585,
                },
            )
            .await
            .unwrap();

        let prod_endpoint = ConnectionEndpoint::from_saved_profile(&saved.profile);
        backend.session_meta.write().await.insert(
            "conn-live-prod".into(),
            SessionMeta {
                profile_id: Some(saved.id().to_owned()),
                profile_name: "Prod Orders".into(),
                is_production: true,
                accent_hex: 0xff8585,
                endpoint: prod_endpoint.clone(),
                reconnect_required: false,
            },
        );

        backend
            .save_connection(SaveConnectionInput {
                id: Some(saved.id().to_owned()),
                name: Some("Dev Orders".into()),
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "dev-db.local".into(),
                    port: Some(5432),
                    database: Some("commerce".into()),
                    user: "admin".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: true,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved.id(),
                ProfileAppearance {
                    is_production: false,
                    accent_hex: 0x60d6b0,
                },
            )
            .await
            .unwrap();

        let meta_after_drift = backend
            .session_meta
            .read()
            .await
            .get("conn-live-prod")
            .cloned()
            .unwrap();
        assert_eq!(meta_after_drift.profile_name, "Prod Orders");
        assert!(meta_after_drift.is_production);
        assert_eq!(meta_after_drift.accent_hex, 0xff8585);
        assert!(meta_after_drift.reconnect_required);
        assert_eq!(meta_after_drift.endpoint, prod_endpoint);

        backend
            .save_connection(SaveConnectionInput {
                id: Some(saved.id().to_owned()),
                name: Some("Prod Orders Primary".into()),
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "prod-db.internal".into(),
                    port: Some(5432),
                    database: Some("commerce".into()),
                    user: "admin".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: true,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved.id(),
                ProfileAppearance {
                    is_production: true,
                    accent_hex: 0xbf9cff,
                },
            )
            .await
            .unwrap();

        let meta_after_revert = backend
            .session_meta
            .read()
            .await
            .get("conn-live-prod")
            .cloned()
            .unwrap();
        assert_eq!(meta_after_revert.profile_name, "Prod Orders Primary");
        assert!(meta_after_revert.is_production);
        assert_eq!(meta_after_revert.accent_hex, 0xbf9cff);
        assert!(!meta_after_revert.reconnect_required);

        backend
            .save_connection(SaveConnectionInput {
                id: Some(saved.id().to_owned()),
                name: Some("Dev Orders Same Host".into()),
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "prod-db.internal".into(),
                    port: Some(5432),
                    database: Some("dev_db".into()),
                    user: "admin".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: true,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved.id(),
                ProfileAppearance {
                    is_production: false,
                    accent_hex: 0x60d6b0,
                },
            )
            .await
            .unwrap();

        let meta_after_db_drift = backend
            .session_meta
            .read()
            .await
            .get("conn-live-prod")
            .cloned()
            .unwrap();
        assert_eq!(meta_after_db_drift.profile_name, "Prod Orders Primary");
        assert!(meta_after_db_drift.is_production);
        assert_eq!(meta_after_db_drift.accent_hex, 0xbf9cff);
        assert!(meta_after_db_drift.reconnect_required);
        assert_eq!(meta_after_db_drift.endpoint, prod_endpoint);

        let saved_redis = backend
            .save_connection(SaveConnectionInput {
                id: None,
                name: Some("Prod Cache".into()),
                connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                    host: "cache.prod.internal".into(),
                    port: Some(6379),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: None,
                    ssh_tunnel: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: false,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved_redis.id(),
                ProfileAppearance {
                    is_production: true,
                    accent_hex: 0xff8585,
                },
            )
            .await
            .unwrap();
        let prod_redis_ep = ConnectionEndpoint::from_saved_profile(&saved_redis.profile);
        backend.session_meta.write().await.insert(
            "conn-live-redis-prod".into(),
            SessionMeta {
                profile_id: Some(saved_redis.id().to_owned()),
                profile_name: "Prod Cache".into(),
                is_production: true,
                accent_hex: 0xff8585,
                endpoint: prod_redis_ep.clone(),
                reconnect_required: false,
            },
        );
        backend
            .save_connection(SaveConnectionInput {
                id: Some(saved_redis.id().to_owned()),
                name: Some("Dev Cache".into()),
                connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                    host: "cache.prod.internal".into(),
                    port: Some(6379),
                    db: Some(1),
                    username: None,
                    password: None,
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: None,
                    ssh_tunnel: None,
                }),
                folder_id: None,
                save_secrets: false,
                keep_existing_secrets: true,
            })
            .await
            .unwrap();
        backend
            .set_profile_appearance(
                saved_redis.id(),
                ProfileAppearance {
                    is_production: false,
                    accent_hex: 0x60d6b0,
                },
            )
            .await
            .unwrap();

        let redis_meta_after_drift = backend
            .session_meta
            .read()
            .await
            .get("conn-live-redis-prod")
            .cloned()
            .unwrap();
        assert_eq!(redis_meta_after_drift.profile_name, "Prod Cache");
        assert!(redis_meta_after_drift.is_production);
        assert_eq!(redis_meta_after_drift.accent_hex, 0xff8585);
        assert!(redis_meta_after_drift.reconnect_required);
        assert_eq!(redis_meta_after_drift.endpoint, prod_redis_ep);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
