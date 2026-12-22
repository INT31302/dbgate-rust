//! Tauri-independent Rust core for DbGate.rs (PostgreSQL, Redis, SSH tunneling, TLS/SSL,
//! connection profiles + OS Keychain secrets, and the shared async session/service layer).

pub mod error;
pub mod postgres;
pub mod profiles;
pub mod redis_db;
pub mod service;
pub mod ssh;
pub mod ssl;

pub use error::{
    CommandError, ErrorKind, TruncationReason, CONNECT_TIMEOUT_SECS, MAX_PREVIEW_BYTES,
    MAX_PREVIEW_ROWS, QUERY_TIMEOUT_SECS,
};
pub use postgres::{
    ConnectionInfo, Database, PgApplyChangesResult, PgCellValue, PgColumnMeta, PgDataRow,
    PgDdlResponse, PgDeleteRowInput, PgFilterOperator, PgForeignKeyDirection, PgForeignKeyLink,
    PgIdentityMode, PgInsertRowInput, PgRowIdentity, PgSortDirection, PgTableChangesInput,
    PgTableDataQueryOptions, PgTableDataResponse, PgTableFilterInput, PgTableSortInput,
    PgUpdateRowInput, PostgresConnectInput, QueryResult, Relation, TlsPolicy,
};
pub use profiles::{
    default_app_data_dir, resolve_default_profiles_file_path,
    resolve_profiles_file_path_from_dir, ConnectSecretsOverride, KeyringSecretStore,
    ProfilePlacementInput, ProfileStore, ReorderConnectionsInput, SaveConnectionInput,
    SaveFolderInput, SavedConnectionFolder, SavedConnectionProfile, SavedEngine,
    SavedSshTunnelProfile, SavedWorkspaceLayout, SecretBundle, SecretStore,
    DEFAULT_APP_IDENTIFIER, DEFAULT_KEYCHAIN_SERVICE,
};
pub use redis_db::{
    ensure_rustls_crypto_provider, parse_redis_commands, RedisCommandResult, RedisConnectInput,
    RedisConnectionInfo, RedisKeyEntry, RedisKeyMutationInput, RedisKeyPreview,
    RedisListPushPosition, RedisScanResponse, RedisSession, RedisValueKind,
};
pub use service::{
    normalize_export_extension, resolve_save_dialog_title, run_test_connection,
    sanitize_export_file_name, write_utf8_text_file, ConnectInput, ConnectResponse, DbGateService,
    RefreshResponse, SessionRegistry, SwitchDatabaseResponse, TestConnectionResponse,
};
pub use ssh::{default_ssh_key_dir, expand_tilde, SshAuthMode, SshTunnel, SshTunnelConfig, SshTunnelInfo};
pub use ssl::{
    default_ssl_file_start_dir, resolve_ssl_file_dialog_title, SslCertConfig, SslCertSummary,
};

/// Ensures the process-wide rustls CryptoProvider is installed before any TLS connection.
pub fn init_crypto_provider() {
    redis_db::ensure_rustls_crypto_provider();
}

#[cfg(test)]
pub(crate) fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::sync::OnceLock;
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let rt = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to initialize tokio test runtime")
    });
    rt.block_on(fut)
}
