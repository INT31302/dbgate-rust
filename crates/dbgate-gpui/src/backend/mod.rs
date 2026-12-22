pub mod live;
pub mod mock;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use dbgate_core::{
    CommandError, ConnectInput, ConnectSecretsOverride, ConnectionInfo, ErrorKind, ExportFormat,
    PgApplyChangesResult, PgCellValue, PgColumnMeta, PgDataRow, PgDeleteRowInput, PgFilterOperator,
    PgForeignKeyDirection, PgForeignKeyLink, PgIdentityMode, PgInsertRowInput, PgRowIdentity,
    PgSortDirection, PgTableChangesInput, PgTableDataResponse, PgTableFilterInput,
    PgTableSortInput, PgUpdateRowInput, PostgresConnectInput, ProfilePlacementInput, QueryResult,
    RedisConnectInput, RedisConnectionInfo, RedisKeyMutationInput, RedisListPushPosition,
    RedisValueKind, RefreshResponse, ReorderConnectionsInput, SaveConnectionInput, SaveFolderInput,
    SavedConnectionFolder, SavedConnectionProfile, SavedEngine, SavedSshTunnelProfile,
    SavedWorkspaceLayout, SqlInsertOptions, SshAuthMode, SshTunnelConfig, SshTunnelInfo,
    SslCertConfig, SslCertSummary, TestConnectionResponse, TruncationReason,
};

pub type BackendResult<T> = std::result::Result<T, CommandError>;
pub type EngineKind = SavedEngine;
pub type SavedFolder = SavedConnectionFolder;

/// Palette of accent colors matching DbGate.rs's connection appearance swatches.
pub const APPEARANCE_COLORS: &[u32] = &[
    0x74baff, // Sky Blue (default PG)
    0x60d6b0, // Mint
    0xf5c163, // Amber
    0xff8585, // Coral Red (default Prod)
    0xbf9cff, // Lavender
    0xff9d70, // Warm Orange (default Redis)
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

/// Client-side visual badge & color preferences stored alongside `connections.json`.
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

/// Saved connection profile combining `dbgate_core::SavedConnectionProfile` with client appearance.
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
    /// `"table"`, `"view"`, `"materialized_view"`, or `"foreign_table"`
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

#[derive(Debug, Clone)]
pub enum ConnectSession {
    Postgres {
        connection_id: String,
        profile_id: Option<String>,
        profile_name: String,
        is_production: bool,
        accent_hex: u32,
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
}

#[derive(Debug, Clone, Default)]
pub struct PgTableQueryOptions {
    pub limit: Option<usize>,
    pub offset: usize,
    pub quick_filter: Option<String>,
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
    /// `None` or negative means no expiry (`∞`).
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RedisScanPage {
    pub keys: Vec<RedisKeyEntry>,
    pub cursor: u64,
    pub has_more: bool,
    pub total_db_keys: u64,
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
    pub elapsed_ms: u64,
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
    pub elapsed_ms: u64,
}

/// Async backend contract mapped 1:1 onto `dbgate_core::DbGateService`.
///
/// Implemented by `CoreBackend` (production live backend) and `MockBackend` (`--mock` demo & tests).
#[async_trait]
pub trait DbGateBackend: Send + Sync + 'static {
    fn is_mock(&self) -> bool {
        false
    }

    fn default_table_limit(&self) -> Option<usize> {
        Some(100)
    }

    // --- Profiles & folders ---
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

    // --- Sessions ---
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

    // --- PostgreSQL ---
    async fn execute(&self, connection_id: &str, sql: &str) -> BackendResult<PgQueryResult>;
    async fn pg_get_ddl(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
    ) -> BackendResult<PgDdl>;
    async fn pg_load_table_data(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> BackendResult<PgTableData>;
    async fn pg_apply_table_changes(
        &self,
        connection_id: &str,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyResult>;

    // --- Redis ---
    async fn redis_scan(
        &self,
        connection_id: &str,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<RedisScanPage>;
    async fn redis_get(&self, connection_id: &str, key: &str) -> BackendResult<RedisKeyDetail>;
    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyDetail>;
    async fn redis_execute(
        &self,
        connection_id: &str,
        command: &str,
    ) -> BackendResult<RedisCommandOutput>;
}

pub fn format_ttl_short(ttl: Option<i64>) -> String {
    match ttl {
        None => "∞".to_string(),
        Some(s) if s < 0 => "∞".to_string(),
        Some(s) if s < 60 => format!("{s}초"),
        Some(s) if s < 3600 => format!("{}분", s / 60),
        Some(s) if s < 86_400 => format!("{}시간", s / 3600),
        Some(s) => format!("{}일", s / 86_400),
    }
}

pub fn format_ttl_full(ttl: Option<i64>) -> String {
    match ttl {
        None => "TTL 영구 (∞)".to_string(),
        Some(s) if s < 0 => "TTL 영구 (∞)".to_string(),
        Some(s) if s < 60 => format!("TTL {s}초"),
        Some(s) if s < 3600 => format!("TTL {}분 {}초", s / 60, s % 60),
        Some(s) => format!("TTL {}시간 {}분", s / 3600, (s % 3600) / 60),
    }
}
