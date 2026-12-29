pub mod live;
pub mod mock;
mod mock_where;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use dbgate_core::{
    CommandError, ConnectInput, ConnectSecretsOverride, ConnectionInfo, ErrorKind, ExplainMode,
    ExportFormat, PgApplyChangesResult, PgCatalogColumn, PgCatalogFunction, PgCatalogKeyword,
    PgCatalogRelation, PgCellValue, PgColumnMeta, PgDataRow, PgDeleteRowInput, PgExplainPlan,
    PgFilterOperator, PgForeignKeyDirection, PgForeignKeyLink, PgIdentityMode, PgInsertRowInput,
    PgPlanBuffers, PgPlanNode, PgRowIdentity, PgSchemaCatalog, PgSortDirection,
    PgTableChangesInput, PgTableDataResponse, PgTableFilterInput, PgTableSortInput,
    PgUpdateRowInput, PostgresConnectInput, ProfilePlacementInput, QueryResult,
    REDIS_LIST_ITEM_CHANGED_CODE, RedisConnectInput, RedisConnectionInfo, RedisKeyMutationInput,
    RedisListPushPosition, RedisValueKind, RefreshResponse, ReorderConnectionsInput,
    SaveConnectionInput, SaveFolderInput, SavedConnectionFolder, SavedConnectionProfile,
    SavedEngine, SavedSshTunnelProfile, SavedWorkspaceLayout, ScriptExecutionResult,
    SqlDiagnosticKind, SqlInsertOptions, SqlStatement, SqlSyntaxDiagnostic, SshAuthMode,
    SshTunnelConfig, SshTunnelInfo, SslCertConfig, SslCertSummary, StatementExecutionOutcome,
    StatementExecutionStatus, TestConnectionResponse, TruncationReason, build_explain_sql,
    char_pos_to_byte_offset, diagnose_sql_syntax, flatten_plan_nodes, format_sql,
    format_sql_selection, is_offset_in_comment_or_string, is_potentially_mutating_sql,
    offset_to_line_col,
    parse_explain_json, parse_pg_major_version, parse_pg_version_num, resolve_statement_at_cursor,
    split_sql_statements, strip_explain_prefix_offset, summarize_sql_preview,
};

pub type BackendResult<T> = std::result::Result<T, CommandError>;
pub type EngineKind = SavedEngine;
pub type SavedFolder = SavedConnectionFolder;

pub const APPEARANCE_COLORS: &[u32] = &[
    0x74baff,
    0x60d6b0,
    0xf5c163,
    0xff8585,
    0xbf9cff,
    0xff9d70,
];

pub fn default_accent_for_engine(engine: EngineKind, is_production: bool) -> u32 {
    if is_production {
        0xff8585
    } else {
        match engine {
            EngineKind::Postgres => 0x74baff,
            EngineKind::Redis => 0xff9d70,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileAppearance {
    pub is_production: bool,
    pub accent_hex: u32,
}

impl ProfileAppearance {
    pub fn default_for(engine: EngineKind) -> Self {
        Self {
            is_production: false,
            accent_hex: default_accent_for_engine(engine, false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedProfile {
    #[serde(flatten)]
    pub profile: SavedConnectionProfile,
    pub is_production: bool,
    pub accent_hex: u32,
}

impl SavedProfile {
    pub fn from_core(profile: SavedConnectionProfile, appearance: Option<ProfileAppearance>) -> Self {
        let app = appearance.unwrap_or_else(|| ProfileAppearance::default_for(profile.engine));
        Self {
            profile,
            is_production: app.is_production,
            accent_hex: app.accent_hex,
        }
    }

    pub fn id(&self) -> &str {
        &self.profile.id
    }

    pub fn name(&self) -> &str {
        &self.profile.name
    }

    pub fn engine(&self) -> EngineKind {
        self.profile.engine
    }

    pub fn folder_id(&self) -> Option<&str> {
        self.profile.folder_id.as_deref()
    }

    pub fn has_ssh_tunnel(&self) -> bool {
        self.profile.ssh_tunnel.is_some()
    }

    pub fn endpoint_summary(&self) -> String {
        match self.profile.engine {
            EngineKind::Postgres => {
                let db = self.profile.database.as_deref().unwrap_or("postgres");
                format!("{}:{}/{db}", self.profile.host, self.profile.port)
            }
            EngineKind::Redis => {
                let db = self.profile.db.unwrap_or(0);
                format!("{}:{}/db{db}", self.profile.host, self.profile.port)
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceLayout {
    pub folders: Vec<SavedFolder>,
    pub profiles: Vec<SavedProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgRelation {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub estimated_rows: Option<u64>,
}

impl From<dbgate_core::Relation> for PgRelation {
    fn from(rel: dbgate_core::Relation) -> Self {
        Self {
            schema: rel.schema,
            name: rel.name,
            kind: rel.kind,
            estimated_rows: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionEndpoint {
    pub engine: EngineKind,
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub configured_database: Option<String>,
    pub configured_db: Option<i64>,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_user: Option<String>,
    pub ssl_mode: Option<String>,
    pub ca_cert_path: Option<String>,
    pub client_cert_path: Option<String>,
}

fn normalize_optional_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn normalize_host(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn normalize_pg_ssl_mode(raw: Option<&str>) -> Option<String> {
    let mode = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("prefer")
        .to_ascii_lowercase();
    Some(mode)
}

fn normalize_redis_ssl_mode(tls_active: bool, tls_verified: bool) -> Option<String> {
    let label = if tls_active {
        if tls_verified { "tls-verify" } else { "tls" }
    } else {
        "plain"
    };
    Some(label.to_owned())
}

impl ConnectionEndpoint {
    pub fn from_pg_info(info: &ConnectionInfo) -> Self {
        Self {
            engine: EngineKind::Postgres,
            host: normalize_host(&info.host),
            port: info.port,
            user: normalize_optional_str(Some(&info.user)),
            configured_database: normalize_optional_str(Some(&info.database)),
            configured_db: None,
            ssh_host: info.ssh_tunnel.as_ref().map(|s| normalize_host(&s.host)),
            ssh_port: info.ssh_tunnel.as_ref().map(|s| s.port),
            ssh_user: info
                .ssh_tunnel
                .as_ref()
                .and_then(|s| normalize_optional_str(Some(&s.user))),
            ssl_mode: normalize_pg_ssl_mode(Some(&info.ssl_mode)),
            ca_cert_path: info
                .ssl_certs
                .as_ref()
                .and_then(|c| normalize_optional_str(c.ca_cert_path.as_deref())),
            client_cert_path: info
                .ssl_certs
                .as_ref()
                .and_then(|c| normalize_optional_str(c.client_cert_path.as_deref())),
        }
    }

    pub fn from_redis_info(info: &RedisConnectionInfo) -> Self {
        Self {
            engine: EngineKind::Redis,
            host: normalize_host(&info.host),
            port: info.port,
            user: normalize_optional_str(info.username.as_deref()),
            configured_database: None,
            configured_db: Some(info.db),
            ssh_host: info.ssh_tunnel.as_ref().map(|s| normalize_host(&s.host)),
            ssh_port: info.ssh_tunnel.as_ref().map(|s| s.port),
            ssh_user: info
                .ssh_tunnel
                .as_ref()
                .and_then(|s| normalize_optional_str(Some(&s.user))),
            ssl_mode: normalize_redis_ssl_mode(info.tls_active, info.tls_verified),
            ca_cert_path: info
                .ssl_certs
                .as_ref()
                .and_then(|c| normalize_optional_str(c.ca_cert_path.as_deref())),
            client_cert_path: info
                .ssl_certs
                .as_ref()
                .and_then(|c| normalize_optional_str(c.client_cert_path.as_deref())),
        }
    }

    pub fn from_saved_profile(profile: &SavedConnectionProfile) -> Self {
        let (user, configured_database, configured_db, ssl_mode) = match profile.engine {
            EngineKind::Postgres => (
                normalize_optional_str(profile.user.as_deref()),
                normalize_optional_str(profile.database.as_deref()),
                None,
                normalize_pg_ssl_mode(profile.ssl_mode.as_deref()),
            ),
            EngineKind::Redis => {
                let tls = profile.tls.unwrap_or(false);
                let tls_verify = profile.tls_verify.unwrap_or(true);
                (
                    normalize_optional_str(profile.username.as_deref()),
                    None,
                    Some(profile.db.unwrap_or(0)),
                    normalize_redis_ssl_mode(tls, tls_verify),
                )
            }
        };
        Self {
            engine: profile.engine,
            host: normalize_host(&profile.host),
            port: profile.port,
            user,
            configured_database,
            configured_db,
            ssh_host: profile.ssh_tunnel.as_ref().map(|s| normalize_host(&s.host)),
            ssh_port: profile.ssh_tunnel.as_ref().map(|s| s.port),
            ssh_user: profile
                .ssh_tunnel
                .as_ref()
                .and_then(|s| normalize_optional_str(Some(&s.user))),
            ssl_mode,
            ca_cert_path: profile
                .ssl_certs
                .as_ref()
                .and_then(|c| normalize_optional_str(c.ca_cert_path.as_deref())),
            client_cert_path: profile
                .ssl_certs
                .as_ref()
                .and_then(|c| normalize_optional_str(c.client_cert_path.as_deref())),
        }
    }
}

#[derive(Debug, Clone)]
pub enum ConnectSession {
    Postgres {
        connection_id: String,
        profile_id: Option<String>,
        profile_name: String,
        is_production: bool,
        accent_hex: u32,
        endpoint: ConnectionEndpoint,
        reconnect_required: bool,
        info: ConnectionInfo,
        relations: Vec<PgRelation>,
        databases: Vec<String>,
    },
    Redis {
        connection_id: String,
        profile_id: Option<String>,
        profile_name: String,
        is_production: bool,
        accent_hex: u32,
        endpoint: ConnectionEndpoint,
        reconnect_required: bool,
        keys_stale: bool,
        info: RedisConnectionInfo,
        keys: Vec<RedisKeyEntry>,
        cursor: u64,
        has_more: bool,
        databases: Vec<i64>,
    },
}

impl ConnectSession {
    pub fn connection_id(&self) -> &str {
        match self {
            Self::Postgres { connection_id, .. } | Self::Redis { connection_id, .. } => {
                connection_id
            }
        }
    }

    pub fn profile_id(&self) -> Option<&str> {
        match self {
            Self::Postgres { profile_id, .. } | Self::Redis { profile_id, .. } => {
                profile_id.as_deref()
            }
        }
    }

    pub fn profile_name(&self) -> &str {
        match self {
            Self::Postgres { profile_name, .. } | Self::Redis { profile_name, .. } => profile_name,
        }
    }

    pub fn engine(&self) -> EngineKind {
        match self {
            Self::Postgres { .. } => EngineKind::Postgres,
            Self::Redis { .. } => EngineKind::Redis,
        }
    }

    pub fn is_production(&self) -> bool {
        match self {
            Self::Postgres { is_production, .. } | Self::Redis { is_production, .. } => {
                *is_production
            }
        }
    }

    pub fn ssh_tunnel(&self) -> bool {
        match self {
            Self::Postgres { info, .. } => info.ssh_tunnel.is_some(),
            Self::Redis { info, .. } => info.ssh_tunnel.is_some(),
        }
    }

    pub fn tls_active(&self) -> bool {
        match self {
            Self::Postgres { info, .. } => info.ssl_active,
            Self::Redis { info, .. } => info.tls_active,
        }
    }

    pub fn server_version(&self) -> &str {
        match self {
            Self::Postgres { info, .. } => &info.server_version,
            Self::Redis { info, .. } => &info.server_version,
        }
    }

    pub fn server_version_display(&self) -> String {
        format_server_version(self.engine(), self.server_version())
            .unwrap_or_else(|| tr!("버전 확인 불가", "Version unavailable").to_owned())
    }

    pub fn db_label(&self) -> String {
        match self {
            Self::Postgres { info, .. } => info.database.clone(),
            Self::Redis { info, .. } => format!("db{}", info.db),
        }
    }

    pub fn accent_hex(&self) -> u32 {
        match self {
            Self::Postgres { accent_hex, .. } | Self::Redis { accent_hex, .. } => *accent_hex,
        }
    }

    pub fn endpoint(&self) -> &ConnectionEndpoint {
        match self {
            Self::Postgres { endpoint, .. } | Self::Redis { endpoint, .. } => endpoint,
        }
    }

    pub fn reconnect_required(&self) -> bool {
        match self {
            Self::Postgres {
                reconnect_required, ..
            }
            | Self::Redis {
                reconnect_required, ..
            } => *reconnect_required,
        }
    }

    pub fn keys_stale(&self) -> bool {
        match self {
            Self::Postgres { .. } => false,
            Self::Redis { keys_stale, .. } => *keys_stale,
        }
    }
}

pub fn format_server_version(engine: EngineKind, server_version: &str) -> Option<String> {
    let trimmed = server_version.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        return None;
    }
    let engine_name = match engine {
        EngineKind::Postgres => "PostgreSQL",
        EngineKind::Redis => "Redis",
    };
    let already_prefixed = trimmed
        .get(..engine_name.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(engine_name))
        && trimmed[engine_name.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '/' || c == '-');
    if already_prefixed {
        Some(trimmed.to_owned())
    } else {
        Some(format!("{engine_name} {trimmed}"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct PgTableQueryOptions {
    pub limit: Option<usize>,
    pub offset: usize,
    pub quick_filter: Option<String>,
    pub where_clause: Option<String>,
    pub filters: Vec<PgTableFilterInput>,
    pub sort: Vec<PgTableSortInput>,
}

#[derive(Debug, Clone)]
pub struct PgTableData {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub editable: bool,
    pub identity_mode: PgIdentityMode,
    pub primary_key_columns: Vec<String>,
    pub serial_columns: Vec<String>,
    pub read_only_reason: Option<String>,
    pub columns: Vec<PgColumnMeta>,
    pub foreign_keys: Vec<PgForeignKeyLink>,
    pub rows: Vec<PgDataRow>,
    pub limit: usize,
    pub offset: usize,
    pub has_more: bool,
    pub total_rows: Option<usize>,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
    pub elapsed_ms: u64,
}

impl PgTableData {
    pub fn to_core_response(&self) -> PgTableDataResponse {
        PgTableDataResponse {
            schema: self.schema.clone(),
            name: self.name.clone(),
            kind: self.kind.clone(),
            editable: self.editable,
            identity_mode: self.identity_mode,
            primary_key_columns: self.primary_key_columns.clone(),
            serial_columns: self.serial_columns.clone(),
            read_only_reason: self.read_only_reason.clone(),
            columns: self.columns.clone(),
            foreign_keys: self.foreign_keys.clone(),
            limit: self.limit,
            rows: self.rows.clone(),
            truncated: self.truncated,
            truncation_reason: self.truncation_reason,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgApplyResult {
    pub updated: usize,
    pub inserted: usize,
    pub deleted: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct PgDdl {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub ddl: String,
    pub notes: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct PgQueryResult {
    pub result: QueryResult,
    pub elapsed_ms: u64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisKeyType {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
    Other(String),
}

impl RedisKeyType {
    pub fn from_redis_type(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "string" => Self::String,
            "hash" => Self::Hash,
            "list" => Self::List,
            "set" => Self::Set,
            "zset" => Self::ZSet,
            "stream" => Self::Stream,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::String => "string",
            Self::Hash => "hash",
            Self::List => "list",
            Self::Set => "set",
            Self::ZSet => "zset",
            Self::Stream => "stream",
            Self::Other(s) => s.as_str(),
        }
    }

    pub fn badge(&self) -> String {
        match self {
            Self::String => "STR".to_string(),
            Self::Hash => "HASH".to_string(),
            Self::List => "LIST".to_string(),
            Self::Set => "SET".to_string(),
            Self::ZSet => "ZSET".to_string(),
            Self::Stream => "STRM".to_string(),
            Self::Other(s) => s.chars().take(4).collect::<String>().to_ascii_uppercase(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisKeyEntry {
    pub key: String,
    pub key_type: RedisKeyType,
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RedisScanPage {
    pub keys: Vec<RedisKeyEntry>,
    pub cursor: u64,
    pub has_more: bool,
    pub total_db_keys: u64,
    pub total_db_keys_known: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub enum RedisValuePayload {
    String { value: String, is_binary: bool },
    Hash(Vec<(String, String)>),
    List(Vec<String>),
    Set(Vec<String>),
    ZSet(Vec<(String, String)>),
    Stream(Vec<(String, String)>),
    Unsupported(String),
}

#[derive(Debug, Clone)]
pub struct RedisKeyDetail {
    pub key: String,
    pub exists: bool,
    pub key_type: RedisKeyType,
    pub ttl_seconds: Option<i64>,
    pub total_length: u64,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
    pub payload: RedisValuePayload,
    pub row_is_binary: Vec<bool>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RedisMutationResult {
    pub preview: Option<RedisKeyDetail>,
    pub reload_error: Option<CommandError>,
}

#[derive(Debug, Clone)]
pub struct RedisCommandOutput {
    pub command: String,
    pub kind: RedisValueKind,
    pub text: String,
    pub rows: Vec<Vec<Option<String>>>,
    pub columns: Vec<String>,
    pub count: u64,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
    pub command_count: usize,
    pub current_db: Option<i64>,
    pub elapsed_ms: u64,
}

#[async_trait]
pub trait DbGateBackend: Send + Sync + 'static {
    fn workspace_path(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn is_mock(&self) -> bool {
        false
    }

    fn default_table_limit(&self) -> Option<usize> {
        Some(100)
    }

    fn appearance_load_warning(&self) -> Option<String> {
        None
    }

    async fn list_workspace_layout(&self) -> BackendResult<WorkspaceLayout>;
    async fn save_connection(&self, input: SaveConnectionInput) -> BackendResult<SavedProfile>;
    async fn delete_saved_connection(&self, profile_id: &str) -> BackendResult<()>;
    async fn save_connection_folder(&self, input: SaveFolderInput) -> BackendResult<SavedFolder>;
    async fn delete_connection_folder(&self, folder_id: &str) -> BackendResult<WorkspaceLayout>;
    async fn reorder_connections(
        &self,
        input: ReorderConnectionsInput,
    ) -> BackendResult<WorkspaceLayout>;
    async fn set_profile_appearance(
        &self,
        profile_id: &str,
        appearance: ProfileAppearance,
    ) -> BackendResult<()>;

    async fn connect(
        &self,
        input: ConnectInput,
        label: Option<String>,
        appearance: Option<ProfileAppearance>,
    ) -> BackendResult<ConnectSession>;
    async fn test_connection(
        &self,
        input: ConnectInput,
        profile_id: Option<&str>,
    ) -> BackendResult<TestConnectionResponse>;
    async fn connect_saved_connection(
        &self,
        profile_id: &str,
        secrets: Option<ConnectSecretsOverride>,
        database_override: Option<&str>,
    ) -> BackendResult<ConnectSession>;
    async fn disconnect(&self, connection_id: &str) -> BackendResult<()>;
    async fn disconnect_all(&self) -> BackendResult<()>;
    async fn refresh(&self, connection_id: &str) -> BackendResult<RefreshResponse>;
    async fn switch_database(
        &self,
        connection_id: &str,
        database: &str,
    ) -> BackendResult<ConnectSession>;

    async fn execute(&self, connection_id: &str, sql: &str) -> BackendResult<PgQueryResult>;
    async fn execute_in_database(
        &self,
        connection_id: &str,
        _expected_database: Option<&str>,
        sql: &str,
    ) -> BackendResult<PgQueryResult> {
        self.execute(connection_id, sql).await
    }
    async fn execute_script_in_database(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
    ) -> BackendResult<ScriptExecutionResult> {
        let parsed = split_sql_statements(sql);
        if parsed.is_empty() {
            return Err(CommandError::validation(
                "실행할 SQL 문을 입력하세요.",
                false,
            ));
        }
        let total_started = std::time::Instant::now();
        let mut outcomes = Vec::with_capacity(parsed.len());
        let mut succeeded_count = 0usize;
        let mut failed_index = None;
        let mut disconnected = false;

        for (ix, stmt) in parsed.iter().enumerate() {
            let stmt_started = std::time::Instant::now();
            match self
                .execute_in_database(connection_id, expected_database, &stmt.text)
                .await
            {
                Ok(qr) => {
                    succeeded_count += 1;
                    outcomes.push(StatementExecutionOutcome {
                        index: stmt.index,
                        sql: stmt.text.clone(),
                        preview: stmt.preview.clone(),
                        start_line: stmt.start_line,
                        end_line: stmt.end_line,
                        byte_start: stmt.range.start,
                        byte_end: stmt.range.end,
                        status: StatementExecutionStatus::Success,
                        result: Some(qr.result),
                        error: None,
                        error_position: None,
                        elapsed_ms: qr
                            .elapsed_ms
                            .max(stmt_started.elapsed().as_millis() as u64),
                    });
                }
                Err(err) => {
                    if err.disconnected {
                        disconnected = true;
                    }
                    failed_index = Some(stmt.index);
                    outcomes.push(StatementExecutionOutcome {
                        index: stmt.index,
                        sql: stmt.text.clone(),
                        preview: stmt.preview.clone(),
                        start_line: stmt.start_line,
                        end_line: stmt.end_line,
                        byte_start: stmt.range.start,
                        byte_end: stmt.range.end,
                        status: StatementExecutionStatus::Error,
                        result: None,
                        error: Some(err),
                        error_position: None,
                        elapsed_ms: stmt_started.elapsed().as_millis() as u64,
                    });
                    for skipped in &parsed[ix + 1..] {
                        outcomes.push(StatementExecutionOutcome {
                            index: skipped.index,
                            sql: skipped.text.clone(),
                            preview: skipped.preview.clone(),
                            start_line: skipped.start_line,
                            end_line: skipped.end_line,
                            byte_start: skipped.range.start,
                            byte_end: skipped.range.end,
                            status: StatementExecutionStatus::Skipped,
                            result: None,
                            error: None,
                            error_position: None,
                            elapsed_ms: 0,
                        });
                    }
                    break;
                }
            }
        }

        Ok(ScriptExecutionResult {
            statements: outcomes,
            total_elapsed_ms: total_started.elapsed().as_millis() as u64,
            succeeded_count,
            failed_index,
            cancelled: false,
            disconnected,
        })
    }
    async fn execute_script_in_database_with_request(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
        _request_id: Option<&str>,
    ) -> BackendResult<ScriptExecutionResult> {
        self.execute_script_in_database(connection_id, expected_database, sql)
            .await
    }
    async fn cancel_pg_query(&self, _connection_id: &str) -> bool {
        false
    }
    async fn cancel_pg_request(&self, connection_id: &str, _request_id: &str) -> bool {
        self.cancel_pg_query(connection_id).await
    }
    async fn explain_in_database(
        &self,
        _connection_id: &str,
        _expected_database: Option<&str>,
        _sql: &str,
        _mode: ExplainMode,
    ) -> BackendResult<PgExplainPlan> {
        Err(CommandError::validation(
            "이 백엔드에서는 실행 계획(EXPLAIN)을 지원하지 않습니다.",
            false,
        ))
    }
    async fn explain_in_database_with_request(
        &self,
        connection_id: &str,
        expected_database: Option<&str>,
        sql: &str,
        mode: ExplainMode,
        _request_id: Option<&str>,
    ) -> BackendResult<PgExplainPlan> {
        self.explain_in_database(connection_id, expected_database, sql, mode)
            .await
    }
    async fn pg_schema_catalog_in_database(
        &self,
        _connection_id: &str,
        _expected_database: Option<&str>,
    ) -> BackendResult<PgSchemaCatalog> {
        Ok(PgSchemaCatalog::default())
    }
    async fn pg_get_ddl(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
    ) -> BackendResult<PgDdl>;
    async fn pg_get_ddl_in_database(
        &self,
        connection_id: &str,
        _expected_database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> BackendResult<PgDdl> {
        self.pg_get_ddl(connection_id, schema, table).await
    }
    async fn pg_load_table_data(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> BackendResult<PgTableData>;
    async fn pg_load_table_data_in_database(
        &self,
        connection_id: &str,
        _expected_database: Option<&str>,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> BackendResult<PgTableData> {
        self.pg_load_table_data(connection_id, schema, table, options)
            .await
    }
    async fn pg_apply_table_changes(
        &self,
        connection_id: &str,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyResult>;
    async fn pg_apply_table_changes_in_database(
        &self,
        connection_id: &str,
        _expected_database: Option<&str>,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyResult> {
        self.pg_apply_table_changes(connection_id, changes).await
    }

    async fn redis_scan(
        &self,
        connection_id: &str,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<RedisScanPage>;
    async fn redis_scan_in_db(
        &self,
        connection_id: &str,
        _expected_db: Option<i64>,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<RedisScanPage> {
        self.redis_scan(connection_id, pattern, cursor, count).await
    }
    async fn redis_get(&self, connection_id: &str, key: &str) -> BackendResult<RedisKeyDetail>;
    async fn redis_get_in_db(
        &self,
        connection_id: &str,
        _expected_db: Option<i64>,
        key: &str,
    ) -> BackendResult<RedisKeyDetail> {
        self.redis_get(connection_id, key).await
    }
    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyDetail>;
    async fn redis_mutate_key_in_db(
        &self,
        connection_id: &str,
        _expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyDetail> {
        self.redis_mutate_key(connection_id, mutation).await
    }
    async fn redis_mutate_key_outcome_in_db(
        &self,
        connection_id: &str,
        expected_db: Option<i64>,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisMutationResult> {
        let detail = self
            .redis_mutate_key_in_db(connection_id, expected_db, mutation)
            .await?;
        Ok(RedisMutationResult {
            preview: Some(detail),
            reload_error: None,
        })
    }
    async fn redis_execute(
        &self,
        connection_id: &str,
        command: &str,
    ) -> BackendResult<RedisCommandOutput>;
    async fn redis_execute_in_db(
        &self,
        connection_id: &str,
        _expected_db: Option<i64>,
        command: &str,
    ) -> BackendResult<RedisCommandOutput> {
        self.redis_execute(connection_id, command).await
    }
    async fn redis_current_db(&self, connection_id: &str) -> BackendResult<i64>;
}

pub fn format_ttl_short(ttl: Option<i64>) -> String {
    match ttl {
        None => "∞".to_string(),
        Some(s) if s < 0 => "∞".to_string(),
        Some(s) if s < 60 => tr_fmt!("{s}초", "{s}s"),
        Some(s) if s < 3600 => tr_fmt!("{}분", "{}m", s / 60),
        Some(s) if s < 86_400 => tr_fmt!("{}시간", "{}h", s / 3600),
        Some(s) => tr_fmt!("{}일", "{}d", s / 86_400),
    }
}

pub fn format_ttl_full(ttl: Option<i64>) -> String {
    match ttl {
        None => tr!("TTL 영구 (∞)", "TTL persistent (∞)").to_string(),
        Some(s) if s < 0 => tr!("TTL 영구 (∞)", "TTL persistent (∞)").to_string(),
        Some(s) if s < 60 => tr_fmt!("TTL {s}초", "TTL {s}s"),
        Some(s) if s < 3600 => tr_fmt!("TTL {}분 {}초", "TTL {}m {}s", s / 60, s % 60),
        Some(s) => tr_fmt!("TTL {}시간 {}분", "TTL {}h {}m", s / 3600, (s % 3600) / 60),
    }
}

pub fn normalized_redis_databases(databases: &[i64], current_db: i64) -> Vec<i64> {
    let mut out: Vec<i64> = if databases.is_empty() {
        (0..16).collect()
    } else {
        databases.to_vec()
    };
    if !out.contains(&current_db) {
        out.push(current_db);
    }
    out.sort_unstable();
    out.dedup();
    out
}

pub fn sanitize_redis_command_for_history(script: &str) -> String {
    dbgate_core::sanitize_redis_script_for_history(script.trim())
}

pub fn detect_redis_db_change_in_script(script: &str) -> Option<i64> {
    dbgate_core::detect_redis_db_change_in_script(script)
}

pub fn script_may_change_redis_db(script: &str) -> bool {
    dbgate_core::script_may_change_redis_db(script)
}

pub fn detect_redis_select_db(script: &str) -> Option<i64> {
    dbgate_core::detect_redis_db_change_in_script(script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_redis_command_masks_auth_and_hello_auth_variants() {
        assert_eq!(sanitize_redis_command_for_history("AUTH s3cr3t"), "AUTH ***");
        assert_eq!(
            sanitize_redis_command_for_history("auth default s3cr3t"),
            "auth *** ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history(r#"AUTH "admin user" "my \"quoted\" pass""#),
            "AUTH *** ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history("AUTH 'single quoted secret'"),
            "AUTH ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history("HELLO 3 AUTH default topsecret SETNAME dbgate"),
            "HELLO 3 AUTH *** *** SETNAME dbgate"
        );
        assert_eq!(
            sanitize_redis_command_for_history(
                r#"hello 3 SETNAME AUTH auth "alice" "p@ss word""#
            ),
            "hello 3 SETNAME AUTH auth *** ***"
        );
        assert_eq!(sanitize_redis_command_for_history("HELLO 3"), "HELLO 3");
        assert_eq!(sanitize_redis_command_for_history("GET auth"), "GET auth");
        assert_eq!(
            sanitize_redis_command_for_history("SET auth_key my_value"),
            "SET auth_key my_value"
        );

        let multi = "PING\nAUTH supersecret\nSELECT 2\nHELLO 3 AUTH admin \"p@ss 123\" SETNAME cli\nGET foo";
        let sanitized = sanitize_redis_command_for_history(multi);
        assert!(!sanitized.contains("supersecret"));
        assert!(!sanitized.contains("admin"));
        assert!(!sanitized.contains("p@ss 123"));
        assert_eq!(
            sanitized,
            "PING\nAUTH ***\nSELECT 2\nHELLO 3 AUTH *** *** SETNAME cli\nGET foo"
        );

        let korean_esc = r#"AUTH "비밀\한글""#;
        assert_eq!(sanitize_redis_command_for_history(korean_esc), "AUTH ***");
        let emoji_esc = r#"HELLO 3 AUTH "u\한" "p\🚀" SETNAME cli"#;
        assert_eq!(
            sanitize_redis_command_for_history(emoji_esc),
            "HELLO 3 AUTH *** *** SETNAME cli"
        );
        let single_quoted_emoji = r#"AUTH '암호\🔥끝'"#;
        assert_eq!(
            sanitize_redis_command_for_history(single_quoted_emoji),
            "AUTH ***"
        );

        assert_eq!(
            sanitize_redis_command_for_history(r#"AU"TH" topsecret"#),
            "AUTH ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history(r#"HEL'LO' 3 AU"TH" alice my"sec"ret SETNAME app"#),
            "HELLO 3 AUTH *** *** SETNAME app"
        );

        assert_eq!(
            sanitize_redis_command_for_history(r#"AUTH pass\ word"#),
            "AUTH ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history(r#"AU\TH default s3cr3t\!"#),
            "AUTH *** ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history(r#"HELLO 3 AUTH user\ name my\ pass SETNAME cli"#),
            "HELLO 3 AUTH *** *** SETNAME cli"
        );

        assert_eq!(
            sanitize_redis_command_for_history("AUTH\u{3000}s3cr3t"),
            "AUTH ***"
        );
        assert_eq!(
            sanitize_redis_command_for_history("HELLO\u{00A0}3\u{2003}AUTH\u{3000}admin\u{00A0}secret"),
            "HELLO 3 AUTH *** ***"
        );

        let unclosed = sanitize_redis_command_for_history("AUTH \"unclosed supersecret");
        assert_eq!(unclosed, "<redacted: invalid command syntax>");
        assert!(!unclosed.contains("supersecret"));

        let unclosed_hello =
            sanitize_redis_command_for_history("PING\nHELLO 3 AUTH admin \"unclosed_pw\nGET k");
        assert_eq!(
            unclosed_hello,
            "PING\n<redacted: invalid command syntax>\nGET k"
        );
        assert!(!unclosed_hello.contains("admin"));
        assert!(!unclosed_hello.contains("unclosed_pw"));

        let trailing_escape = sanitize_redis_command_for_history("AUTH \"secret\\");
        assert_eq!(trailing_escape, "<redacted: invalid command syntax>");
        assert!(!trailing_escape.contains("secret"));
    }

    #[test]
    fn detect_redis_db_change_and_may_change_handle_select_reset_quotes_and_multiline() {
        assert_eq!(detect_redis_db_change_in_script("PING"), None);
        assert!(!script_may_change_redis_db("PING\nGET foo"));

        assert_eq!(detect_redis_db_change_in_script("SELECT 3"), Some(3));
        assert!(script_may_change_redis_db("SELECT 3"));

        assert_eq!(detect_redis_db_change_in_script("select \"12\""), Some(12));
        assert_eq!(detect_redis_db_change_in_script(r#"SEL"ECT" 5"#), Some(5));
        assert!(script_may_change_redis_db(r#"SEL"ECT" 5"#));

        assert_eq!(detect_redis_db_change_in_script("SELECT -1"), None);
        assert!(script_may_change_redis_db("SELECT -1"));

        assert_eq!(detect_redis_db_change_in_script("RESET"), Some(0));
        assert!(script_may_change_redis_db("RESET"));
        assert!(script_may_change_redis_db(r#"RE\SET"#));

        assert_eq!(
            detect_redis_db_change_in_script("SELECT 1\nSET a b\nSELECT 9"),
            Some(9)
        );
        assert_eq!(
            detect_redis_db_change_in_script("SELECT 4\nRESET"),
            Some(0)
        );
        assert!(script_may_change_redis_db("PING\nSELECT 2\nBADCMD"));
        assert!(script_may_change_redis_db("MULTI\nSELECT 1\nEXEC"));
    }

    #[test]
    fn normalized_redis_databases_preserves_all_dbs_and_active_out_of_range_db() {
        assert_eq!(normalized_redis_databases(&[], 0), (0..16).collect::<Vec<_>>());
        let with_high = normalized_redis_databases(&(0..16).collect::<Vec<_>>(), 20);
        assert_eq!(with_high.len(), 17);
        assert!(with_high.contains(&15));
        assert!(with_high.contains(&20));
    }

    #[test]
    fn connection_endpoint_matches_identical_targets_and_detects_target_changes() {
        let pg_info = ConnectionInfo {
            host: "Shop-DB.Prod.Internal".into(),
            port: 5432,
            database: "commerce".into(),
            user: "commerce_admin".into(),
            ssl_mode: "verify-full".into(),
            ssl_active: true,
            server_version: "16.4".into(),
            ssh_tunnel: Some(SshTunnelInfo {
                host: "bastion.prod.internal".into(),
                port: 22,
                user: "ec2-user".into(),
                auth_mode: SshAuthMode::KeyFile,
            }),
            ssl_certs: Some(SslCertSummary {
                ca_cert_path: Some("/certs/ca.pem".into()),
                client_cert_path: Some("/certs/client.pem".into()),
                client_key_path: None,
            }),
        };
        let mut profile = SavedConnectionProfile {
            id: "prof-1".into(),
            name: "Shop".into(),
            engine: EngineKind::Postgres,
            host: "shop-db.prod.internal".into(),
            port: 5432,
            database: Some("commerce".into()),
            user: Some("commerce_admin".into()),
            ssl_mode: Some("VERIFY-FULL".into()),
            pg_options: None,
            ssh_tunnel: Some(SavedSshTunnelProfile {
                host: "bastion.prod.internal".into(),
                port: 22,
                user: "ec2-user".into(),
                auth_mode: SshAuthMode::KeyFile,
                private_key_path: Some("~/.ssh/id_ed25519".into()),
                strict_host_key_check: true,
            }),
            db: None,
            username: None,
            tls: None,
            tls_verify: None,
            ssl_certs: Some(SslCertSummary {
                ca_cert_path: Some("/certs/ca.pem".into()),
                client_cert_path: Some("/certs/client.pem".into()),
                client_key_path: None,
            }),
            folder_id: None,
            sort_order: 0,
            save_secrets: true,
            has_saved_password: true,
            has_saved_ssh_password: false,
            has_saved_ssh_passphrase: false,
            has_saved_client_key_password: false,
            updated_at: 0,
        };

        let live_ep = ConnectionEndpoint::from_pg_info(&pg_info);
        assert_eq!(live_ep, ConnectionEndpoint::from_saved_profile(&profile));

        let mut db_changed = profile.clone();
        db_changed.database = Some("dev_db".into());
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&db_changed));

        let mut db_cleared = profile.clone();
        db_cleared.database = None;
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&db_cleared));

        let mut host_changed = profile.clone();
        host_changed.host = "dev-db.local".into();
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&host_changed));

        let mut port_changed = profile.clone();
        port_changed.port = 5433;
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&port_changed));

        let mut user_changed = profile.clone();
        user_changed.user = Some("readonly_user".into());
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&user_changed));

        let mut ssl_changed = profile.clone();
        ssl_changed.ssl_mode = Some("disable".into());
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&ssl_changed));

        let mut cert_changed = profile.clone();
        cert_changed.ssl_certs.as_mut().unwrap().ca_cert_path = Some("/certs/other-ca.pem".into());
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&cert_changed));

        profile.ssh_tunnel = None;
        assert_ne!(live_ep, ConnectionEndpoint::from_saved_profile(&profile));

        let redis_info = RedisConnectionInfo {
            host: "cache.prod.internal".into(),
            port: 6379,
            db: 0,
            username: Some("default".into()),
            tls_active: true,
            tls_verified: true,
            server_version: "7.4.1".into(),
            db_size: 42,
            db_size_known: true,
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let redis_profile = SavedConnectionProfile {
            id: "prof-redis-1".into(),
            name: "Cache".into(),
            engine: EngineKind::Redis,
            host: "CACHE.PROD.INTERNAL".into(),
            port: 6379,
            database: None,
            user: None,
            ssl_mode: None,
            pg_options: None,
            ssh_tunnel: None,
            db: None,
            username: Some("default".into()),
            tls: Some(true),
            tls_verify: Some(true),
            ssl_certs: None,
            folder_id: None,
            sort_order: 0,
            save_secrets: true,
            has_saved_password: true,
            has_saved_ssh_password: false,
            has_saved_ssh_passphrase: false,
            has_saved_client_key_password: false,
            updated_at: 0,
        };
        let redis_live_ep = ConnectionEndpoint::from_redis_info(&redis_info);
        assert_eq!(
            redis_live_ep,
            ConnectionEndpoint::from_saved_profile(&redis_profile),
            "unset Redis db defaults to 0"
        );
        let mut redis_db_changed = redis_profile.clone();
        redis_db_changed.db = Some(1);
        assert_ne!(
            redis_live_ep,
            ConnectionEndpoint::from_saved_profile(&redis_db_changed)
        );
    }

    #[test]
    fn format_server_version_normalizes_engine_prefix_and_unknown_values() {
        assert_eq!(
            format_server_version(EngineKind::Postgres, "16.4"),
            Some("PostgreSQL 16.4".into())
        );
        assert_eq!(
            format_server_version(EngineKind::Postgres, "16.4 (Debian 16.4-1.pgdg120+1)"),
            Some("PostgreSQL 16.4 (Debian 16.4-1.pgdg120+1)".into())
        );
        assert_eq!(
            format_server_version(EngineKind::Postgres, "PostgreSQL 16.4 (Mock)"),
            Some("PostgreSQL 16.4 (Mock)".into())
        );
        assert_eq!(
            format_server_version(EngineKind::Redis, "7.4.1"),
            Some("Redis 7.4.1".into())
        );
        assert_eq!(
            format_server_version(EngineKind::Redis, "Redis 7.4.1 (Mock)"),
            Some("Redis 7.4.1 (Mock)".into())
        );
        assert_eq!(format_server_version(EngineKind::Redis, "unknown"), None);
        assert_eq!(format_server_version(EngineKind::Postgres, "   "), None);
    }

    #[test]
    fn appearance_palette_workspace_path_and_select_db_alias_contracts() {
        assert_eq!(APPEARANCE_COLORS.len(), 6);
        let unique: std::collections::HashSet<u32> = APPEARANCE_COLORS.iter().copied().collect();
        assert_eq!(unique.len(), APPEARANCE_COLORS.len());
        assert_eq!(ProfileAppearance::default_for(EngineKind::Postgres).accent_hex, APPEARANCE_COLORS[0]);
        assert_eq!(ProfileAppearance::default_for(EngineKind::Redis).accent_hex, APPEARANCE_COLORS[5]);

        let mock = crate::backend::mock::MockBackend::new();
        assert!(mock.workspace_path().is_none());

        assert_eq!(detect_redis_select_db("SELECT 3"), Some(3));
        assert_eq!(detect_redis_select_db("RESET"), Some(0));
        assert_eq!(detect_redis_select_db("GET foo"), None);
    }
}
