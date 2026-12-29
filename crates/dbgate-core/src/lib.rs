pub mod error;
pub mod export;
pub mod pg_explain;
pub mod pg_sql;
pub mod pg_type_editor;
pub mod postgres;
pub mod profiles;
pub mod redis_db;
pub mod service;
pub mod ssh;
pub mod ssl;
pub mod vault;

pub use error::{
    CommandError, ErrorKind, TruncationReason, CONNECT_TIMEOUT_SECS, MAX_PREVIEW_BYTES,
    MAX_PREVIEW_ROWS, QUERY_TIMEOUT_SECS,
};
pub use export::{
    build_export_filename, disambiguate_columns, export_pg_table_cells, export_pg_table_data,
    export_pg_table_data_to_file, export_query_result, export_query_result_to_file, export_rows,
    export_rows_to_file, format_csv, format_csv_values, format_json, format_json_values,
    format_markdown, format_row_json, format_row_tsv, format_sql_insert, format_sql_insert_cells,
    format_sql_insert_values, format_tsv, quote_sql_ident, ExportFormat, SqlExportCell,
    SqlInsertOptions,
};
pub use pg_explain::{
    build_explain_sql, flatten_plan_nodes, is_potentially_mutating_sql, parse_explain_json,
    strip_explain_prefix_offset, ExplainMode, PgExplainPlan, PgPlanBuffers, PgPlanNode,
};
pub use pg_sql::{
    char_pos_to_byte_offset, diagnose_sql_syntax, format_sql, format_sql_selection,
    is_offset_in_comment_or_string, offset_to_line_col, resolve_statement_at_cursor,
    split_sql_statements, summarize_sql_preview, SqlDiagnosticKind, SqlStatement,
    SqlSyntaxDiagnostic,
};
pub use pg_type_editor::{
    apply_picker_value_to_pg_string, classify_pg_type, detect_pg_editor_kind, format_byte_size,
    format_cell_display, format_pg_datetime_parts, format_tz_offset_minutes, generate_uuid_v7,
    get_utf8_byte_length, is_long_or_multiline_text, is_pg_array_type, is_pg_temporal_kind,
    is_pg_text_column_type, is_pg_time_with_tz, normalize_pg_boolean, normalize_pg_type_name,
    parse_pg_datetime_for_picker, validate_and_format_json, validate_and_normalize_cell_str,
    validate_and_normalize_pg_cell, validate_and_normalize_table_changes, validate_json,
    validate_pg_cell_value, CellDisplay, CellValidationError, JsonValidationResult, PgEditorKind,
    PgTypeClass, DEFAULT_CELL_DISPLAY_MAX_CHARS, DEFAULT_LONG_TEXT_THRESHOLD,
};
pub use postgres::{
    normalize_custom_where_clause, parse_pg_major_version, parse_pg_version_num, ConnectionInfo,
    Database, PgApplyChangesResult, PgCatalogColumn, PgCatalogFunction, PgCatalogKeyword,
    PgCatalogRelation, PgCellValue, PgColumnMeta, PgDataRow, PgDdlResponse, PgDeleteRowInput,
    PgFilterOperator, PgForeignKeyDirection, PgForeignKeyLink, PgIdentityMode, PgInsertRowInput,
    PgRowIdentity, PgSchemaCatalog, PgSortDirection, PgTableChangesInput, PgTableDataQueryOptions,
    PgTableDataResponse, PgTableFilterInput, PgTableSortInput, PgUpdateRowInput,
    PostgresConnectInput, QueryResult, Relation, ScriptExecutionResult, StatementExecutionOutcome,
    StatementExecutionStatus, TlsPolicy,
};
pub use profiles::{
    default_app_data_dir, resolve_default_profiles_file_path,
    resolve_profiles_file_path_from_dir, ConnectSecretsOverride, ProfilePlacementInput,
    ProfileStore, ReorderConnectionsInput, SaveConnectionInput, SaveFolderInput,
    SavedConnectionFolder, SavedConnectionProfile, SavedEngine, SavedSshTunnelProfile,
    SavedWorkspaceLayout, SecretBundle, SecretStore, DEFAULT_APP_IDENTIFIER,
    DEFAULT_KEYCHAIN_SERVICE,
};
pub use redis_db::{
    detect_redis_db_change_in_script, ensure_rustls_crypto_provider, parse_redis_command_line,
    parse_redis_commands, sanitize_redis_script_for_history, script_may_change_redis_db,
    RedisCommandResult, RedisConnectInput, RedisConnectionInfo, RedisKeyEntry,
    RedisKeyMutationInput, RedisKeyPreview, RedisListPushPosition, RedisMutationOutcome,
    RedisScanResponse, RedisSession, RedisValueKind, REDIS_LIST_ITEM_CHANGED_CODE,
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
pub use vault::{VaultManager, VAULT_FILE_NAME};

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

#[cfg(test)]
mod tests {
    use super::init_crypto_provider;

    #[test]
    fn init_crypto_provider_is_idempotent_and_installs_rustls_default() {
        init_crypto_provider();
        init_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }
}
