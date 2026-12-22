pub mod mock;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EngineKind {
    Postgres,
    Redis,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFolder {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedProfile {
    pub id: String,
    pub name: String,
    pub engine: EngineKind,
    pub host: String,
    pub port: u16,
    pub database: Option<String>,
    pub db: Option<i64>,
    pub user: Option<String>,
    pub folder_id: Option<String>,
    pub ssh_tunnel: bool,
    pub is_production: bool,
    pub accent_hex: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub estimated_rows: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgConnectionInfo {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub server_version: String,
    pub ssl_active: bool,
    pub ssh_tunnel: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisConnectionInfo {
    pub host: String,
    pub port: u16,
    pub db: i64,
    pub server_version: String,
    pub db_size: u64,
    pub tls_active: bool,
    pub ssh_tunnel: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectSession {
    Postgres {
        connection_id: String,
        profile_id: String,
        profile_name: String,
        is_production: bool,
        accent_hex: u32,
        info: PgConnectionInfo,
        relations: Vec<PgRelation>,
        databases: Vec<String>,
    },
    Redis {
        connection_id: String,
        profile_id: String,
        profile_name: String,
        is_production: bool,
        accent_hex: u32,
        info: RedisConnectionInfo,
        keys: Vec<RedisKeyEntry>,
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

    pub fn profile_id(&self) -> &str {
        match self {
            Self::Postgres { profile_id, .. } | Self::Redis { profile_id, .. } => profile_id,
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
            Self::Postgres { info, .. } => info.ssh_tunnel,
            Self::Redis { info, .. } => info.ssh_tunnel,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgSortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Default)]
pub struct PgTableQueryOptions {
    pub limit: Option<usize>,
    pub quick_filter: Option<String>,
    pub sort_column: Option<String>,
    pub sort_direction: Option<PgSortDirection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgColumnMeta {
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_foreign_key: bool,
    pub editable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgDataRow {
    pub row_id: String,
    pub cells: Vec<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgTableData {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub editable: bool,
    pub columns: Vec<PgColumnMeta>,
    pub rows: Vec<PgDataRow>,
    pub total_rows: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PgCellEditValue {
    Value(String),
    Null,
}

#[derive(Debug, Clone, Default)]
pub struct PgTableChanges {
    pub schema: String,
    pub name: String,
    /// Map of `row_id -> (col_index -> new value)`
    pub updates: BTreeMap<String, BTreeMap<usize, PgCellEditValue>>,
    pub inserts: Vec<Vec<Option<String>>>,
    pub deletes: Vec<String>,
}

#[derive(Debug, Clone)]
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
    pub ddl: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct PgQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub affected_rows: u64,
    pub elapsed_ms: u64,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisKeyType {
    String,
    Hash,
    List,
    Set,
    ZSet,
}

impl RedisKeyType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Hash => "hash",
            Self::List => "list",
            Self::Set => "set",
            Self::ZSet => "zset",
        }
    }

    pub fn badge(&self) -> &'static str {
        match self {
            Self::String => "STR",
            Self::Hash => "HASH",
            Self::List => "LIST",
            Self::Set => "SET",
            Self::ZSet => "ZSET",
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
    pub total_db_keys: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub enum RedisValuePayload {
    String(String),
    Hash(Vec<(String, String)>),
    List(Vec<String>),
    Set(Vec<String>),
    ZSet(Vec<(String, f64)>),
}

#[derive(Debug, Clone)]
pub struct RedisKeyDetail {
    pub key: String,
    pub exists: bool,
    pub key_type: RedisKeyType,
    pub ttl_seconds: Option<i64>,
    pub payload: RedisValuePayload,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub enum RedisMutation {
    SetString {
        key: String,
        value: String,
    },
    SetTtl {
        key: String,
        ttl_seconds: Option<i64>,
    },
    HashSet {
        key: String,
        field: String,
        value: String,
        original_field: Option<String>,
    },
    HashDelete {
        key: String,
        field: String,
    },
    ListPush {
        key: String,
        value: String,
        head: bool,
    },
    ListSet {
        key: String,
        index: usize,
        value: String,
    },
    ListDelete {
        key: String,
        index: usize,
    },
    SetAdd {
        key: String,
        member: String,
    },
    SetRemove {
        key: String,
        member: String,
    },
    ZSetAdd {
        key: String,
        member: String,
        score: f64,
    },
    ZSetRemove {
        key: String,
        member: String,
    },
}

#[derive(Debug, Clone)]
pub struct RedisCommandOutput {
    pub command: String,
    pub kind: String,
    pub text: String,
    pub rows: Vec<Vec<String>>,
    pub columns: Vec<String>,
    pub elapsed_ms: u64,
}

/// Async backend contract designed to map 1:1 onto `dbgate-core`'s future `DbGateService`.
///
/// Every method executes on the shared `TokioBridge` runtime so swapping `MockBackend`
/// for a `CoreBackend(Arc<dbgate_core::DbGateService>)` requires zero UI rewrites.
#[async_trait]
pub trait DbGateBackend: Send + Sync + 'static {
    async fn list_workspace_layout(&self) -> Result<WorkspaceLayout>;
    async fn connect_profile(&self, profile_id: &str) -> Result<ConnectSession>;
    async fn disconnect(&self, connection_id: &str) -> Result<()>;
    async fn switch_database(&self, connection_id: &str, database: &str) -> Result<ConnectSession>;

    async fn pg_load_table_data(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> Result<PgTableData>;

    async fn pg_apply_table_changes(
        &self,
        connection_id: &str,
        changes: PgTableChanges,
    ) -> Result<PgApplyResult>;

    async fn pg_get_ddl(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
    ) -> Result<PgDdl>;

    async fn pg_execute_sql(&self, connection_id: &str, sql: &str) -> Result<PgQueryResult>;

    async fn redis_scan(
        &self,
        connection_id: &str,
        pattern: &str,
        type_filter: Option<RedisKeyType>,
    ) -> Result<RedisScanPage>;

    async fn redis_get_key(&self, connection_id: &str, key: &str) -> Result<RedisKeyDetail>;

    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisMutation,
    ) -> Result<RedisKeyDetail>;

    async fn redis_execute_command(
        &self,
        connection_id: &str,
        command: &str,
    ) -> Result<RedisCommandOutput>;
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
