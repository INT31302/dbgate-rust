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
    pub current_db: Option<i64>,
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
    async fn execute_in_database(
        &self,
        connection_id: &str,
        _expected_database: Option<&str>,
        sql: &str,
    ) -> BackendResult<PgQueryResult> {
        self.execute(connection_id, sql).await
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

    // --- Redis ---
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

/// Normalizes a Redis database list so all reported databases are preserved in sorted order
/// and `current_db` is always included even if it falls outside the default list.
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

#[derive(Debug, Clone)]
struct RedisTokenSpan {
    start: usize,
    end: usize,
    unquoted: String,
}

fn tokenize_redis_line(line: &str) -> Vec<RedisTokenSpan> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let start = i;
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            i += 1;
            let mut unquoted = String::new();
            while i < len {
                let b = bytes[i];
                if b == b'\\' && i + 1 < len {
                    let next_ch = line[i + 1..].chars().next().unwrap();
                    match next_ch {
                        'n' => unquoted.push('\n'),
                        'r' => unquoted.push('\r'),
                        't' => unquoted.push('\t'),
                        other => unquoted.push(other),
                    }
                    i += 1 + next_ch.len_utf8();
                } else if b == quote {
                    i += 1;
                    break;
                } else {
                    let ch = line[i..].chars().next().unwrap();
                    unquoted.push(ch);
                    i += ch.len_utf8();
                }
            }
            tokens.push(RedisTokenSpan {
                start,
                end: i,
                unquoted,
            });
        } else {
            while i < len && !bytes[i].is_ascii_whitespace() {
                let ch = line[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
            tokens.push(RedisTokenSpan {
                start,
                end: i,
                unquoted: line[start..i].to_owned(),
            });
        }
    }
    tokens
}

/// Masks credentials in single-line and multi-line Redis `AUTH` and `HELLO ... AUTH ...`
/// commands (case-insensitive, supporting quoted arguments) before storing or rendering
/// commands in console history.
pub fn sanitize_redis_command_for_history(script: &str) -> String {
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut sanitized_lines = Vec::new();
    for raw_line in trimmed.lines() {
        let line_trimmed = raw_line.trim_start();
        if line_trimmed.is_empty()
            || line_trimmed.starts_with('#')
            || line_trimmed.starts_with("//")
        {
            sanitized_lines.push(raw_line.to_owned());
            continue;
        }

        let tokens = tokenize_redis_line(raw_line);
        if tokens.is_empty() {
            sanitized_lines.push(raw_line.to_owned());
            continue;
        }

        let mut redact_indices: Vec<usize> = Vec::new();
        let verb = tokens[0].unquoted.to_ascii_uppercase();
        match verb.as_str() {
            "AUTH" => {
                for idx in 1..tokens.len() {
                    redact_indices.push(idx);
                }
            }
            "HELLO" => {
                let mut idx = 1;
                while idx < tokens.len() {
                    if tokens[idx].unquoted.eq_ignore_ascii_case("AUTH") {
                        if idx + 1 < tokens.len() {
                            redact_indices.push(idx + 1);
                        }
                        if idx + 2 < tokens.len() {
                            redact_indices.push(idx + 2);
                        }
                        idx += 3;
                    } else if tokens[idx].unquoted.eq_ignore_ascii_case("SETNAME") {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
            }
            _ => {}
        }

        if redact_indices.is_empty() {
            sanitized_lines.push(raw_line.to_owned());
        } else {
            let mut rebuilt = String::with_capacity(raw_line.len());
            let mut cursor = 0usize;
            for idx in redact_indices {
                let span = &tokens[idx];
                rebuilt.push_str(&raw_line[cursor..span.start]);
                rebuilt.push_str("[REDACTED]");
                cursor = span.end;
            }
            rebuilt.push_str(&raw_line[cursor..]);
            sanitized_lines.push(rebuilt);
        }
    }

    sanitized_lines.join("\n")
}

/// Detects the final target DB index if a Redis command script contains one or more
/// `SELECT <db>` statements (case-insensitive, supporting quoted integers and multi-line scripts).
pub fn detect_redis_select_db(script: &str) -> Option<i64> {
    let mut selected_db = None;
    for raw_line in script.lines() {
        let line_trimmed = raw_line.trim();
        if line_trimmed.is_empty()
            || line_trimmed.starts_with('#')
            || line_trimmed.starts_with("//")
        {
            continue;
        }
        let tokens = tokenize_redis_line(line_trimmed);
        if tokens.len() == 2
            && tokens[0].unquoted.eq_ignore_ascii_case("SELECT")
            && let Ok(db) = tokens[1].unquoted.parse::<i64>()
            && db >= 0
        {
            selected_db = Some(db);
        }
    }
    selected_db
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_redis_command_masks_auth_and_hello_auth_variants() {
        assert_eq!(
            sanitize_redis_command_for_history("AUTH s3cr3t"),
            "AUTH [REDACTED]"
        );
        assert_eq!(
            sanitize_redis_command_for_history("auth default s3cr3t"),
            "auth [REDACTED] [REDACTED]"
        );
        assert_eq!(
            sanitize_redis_command_for_history(r#"AUTH "admin user" "my \"quoted\" pass""#),
            "AUTH [REDACTED] [REDACTED]"
        );
        assert_eq!(
            sanitize_redis_command_for_history("AUTH 'single quoted secret'"),
            "AUTH [REDACTED]"
        );
        assert_eq!(
            sanitize_redis_command_for_history("HELLO 3 AUTH default topsecret SETNAME dbgate"),
            "HELLO 3 AUTH [REDACTED] [REDACTED] SETNAME dbgate"
        );
        assert_eq!(
            sanitize_redis_command_for_history(
                r#"hello 3 SETNAME AUTH auth "alice" "p@ss word""#
            ),
            "hello 3 SETNAME AUTH auth [REDACTED] [REDACTED]"
        );
        assert_eq!(sanitize_redis_command_for_history("HELLO 3"), "HELLO 3");
        assert_eq!(
            sanitize_redis_command_for_history("GET auth"),
            "GET auth"
        );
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
            "PING\nAUTH [REDACTED]\nSELECT 2\nHELLO 3 AUTH [REDACTED] [REDACTED] SETNAME cli\nGET foo"
        );

        // Escaped multi-byte UTF-8 characters (Korean & 4-byte emoji) after backslash must not panic.
        let korean_esc = r#"AUTH "비밀\한글""#;
        assert_eq!(sanitize_redis_command_for_history(korean_esc), "AUTH [REDACTED]");
        let emoji_esc = r#"HELLO 3 AUTH "u\한" "p\🚀" SETNAME cli"#;
        assert_eq!(
            sanitize_redis_command_for_history(emoji_esc),
            "HELLO 3 AUTH [REDACTED] [REDACTED] SETNAME cli"
        );
        let single_quoted_emoji = r#"AUTH '암호\🔥끝'"#;
        assert_eq!(
            sanitize_redis_command_for_history(single_quoted_emoji),
            "AUTH [REDACTED]"
        );
    }

    #[test]
    fn detect_redis_select_db_handles_single_multiline_and_quoted_args() {
        assert_eq!(detect_redis_select_db("PING"), None);
        assert_eq!(detect_redis_select_db("SELECT 3"), Some(3));
        assert_eq!(detect_redis_select_db("select \"12\""), Some(12));
        assert_eq!(detect_redis_select_db("SELECT -1"), None);
        assert_eq!(detect_redis_select_db("SELECT 1\nSET a b\nSELECT 9"), Some(9));
    }

    #[test]
    fn normalized_redis_databases_preserves_all_dbs_and_active_out_of_range_db() {
        assert_eq!(normalized_redis_databases(&[], 0), (0..16).collect::<Vec<_>>());
        let with_high = normalized_redis_databases(&(0..16).collect::<Vec<_>>(), 20);
        assert_eq!(with_high.len(), 17);
        assert!(with_high.contains(&15));
        assert!(with_high.contains(&20));
    }
}
