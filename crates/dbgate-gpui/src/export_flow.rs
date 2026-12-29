use crate::backend::{
    BackendResult, ExportFormat, PgQueryResult, PgTableData, PgTableDataResponse,
};
pub use dbgate_core::{SqlExportCell, export_pg_table_cells};
use dbgate_core::{
    build_export_filename, export_pg_table_data, export_query_result, resolve_save_dialog_title,
    sanitize_export_file_name, write_utf8_text_file,
};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPayload {
    pub default_filename: String,
    pub extension: &'static str,
    pub filter_label: &'static str,
    pub content: String,
}

pub fn prepare_pg_table_cells_export(
    table: &PgTableDataResponse,
    rows: &[Vec<SqlExportCell>],
    format: ExportFormat,
) -> ExportPayload {
    let content = export_pg_table_cells(table, rows, format);
    let raw_name = build_export_filename(
        &format!("{}_{}", table.schema, table.name),
        format.extension(),
    );
    ExportPayload {
        default_filename: sanitize_export_file_name(&raw_name),
        extension: format.extension(),
        filter_label: format.label(),
        content,
    }
}

pub fn prepare_pg_table_response_export(
    core_resp: &PgTableDataResponse,
    format: ExportFormat,
) -> ExportPayload {
    let content = export_pg_table_data(core_resp, format);
    let raw_name = build_export_filename(
        &format!("{}_{}", core_resp.schema, core_resp.name),
        format.extension(),
    );
    ExportPayload {
        default_filename: sanitize_export_file_name(&raw_name),
        extension: format.extension(),
        filter_label: format.label(),
        content,
    }
}

pub fn prepare_pg_table_export(data: &PgTableData, format: ExportFormat) -> ExportPayload {
    let core_resp = data.to_core_response();
    prepare_pg_table_response_export(&core_resp, format)
}

pub fn prepare_pg_query_export(
    query_result: &PgQueryResult,
    base_name: &str,
    format: ExportFormat,
) -> ExportPayload {
    let content = export_query_result(&query_result.result, format, None);
    let raw_name = build_export_filename(base_name, format.extension());
    ExportPayload {
        default_filename: sanitize_export_file_name(&raw_name),
        extension: format.extension(),
        filter_label: format.label(),
        content,
    }
}

pub async fn write_export_to_path(path: PathBuf, content: String) -> BackendResult<String> {
    write_utf8_text_file(path, content).await
}

pub fn save_export_with_dialog(
    payload: ExportPayload,
) -> impl Future<Output = BackendResult<Option<String>>> + Send {
    let title = export_dialog_title(payload.filter_label);
    save_with_title(payload, title)
}

fn export_dialog_title(label: &str) -> String {
    resolve_save_dialog_title(Some(&tr_fmt!("{} 내보내기", "Export {}", label)))
}

async fn save_with_title(payload: ExportPayload, title: String) -> BackendResult<Option<String>> {
    let handle = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_file_name(&payload.default_filename)
        .add_filter(payload.filter_label, &[payload.extension])
        .save_file()
        .await;

    let Some(file) = handle else {
        return Ok(None);
    };
    let saved = write_export_to_path(file.path().to_path_buf(), payload.content).await?;
    Ok(Some(saved))
}

pub async fn pick_file_with_dialog(title: String, start_dir: Option<PathBuf>) -> Option<String> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    if let Some(dir) = start_dir
        && dir.exists()
    {
        dialog = dialog.set_directory(dir);
    }
    dialog
        .pick_file()
        .await
        .map(|f| f.path().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{PgColumnMeta, PgIdentityMode};

    #[test]
    fn prepare_pg_table_cells_export_preserves_unquoted_default_vs_null_in_sql_insert() {
        let table = PgTableDataResponse {
            schema: "public".into(),
            name: "orders".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            serial_columns: vec![],
            read_only_reason: None,
            columns: vec![
                PgColumnMeta {
                    name: "id".into(),
                    type_name: "bigint".into(),
                    type_oid: 20,
                    nullable: false,
                    has_default: true,
                    is_primary_key: true,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: true,
                    editable: false,
                },
                PgColumnMeta {
                    name: "status".into(),
                    type_name: "varchar".into(),
                    type_oid: 1043,
                    nullable: false,
                    has_default: true,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "amount".into(),
                    type_name: "integer".into(),
                    type_oid: 23,
                    nullable: false,
                    has_default: false,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "memo".into(),
                    type_name: "text".into(),
                    type_oid: 25,
                    nullable: true,
                    has_default: false,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "created_at".into(),
                    type_name: "timestamptz".into(),
                    type_oid: 1184,
                    nullable: false,
                    has_default: true,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
            ],
            foreign_keys: vec![],
            limit: 10,
            rows: vec![],
            truncated: false,
            truncation_reason: None,
        };

        let rows = vec![vec![
            SqlExportCell::Default,
            SqlExportCell::Default,
            SqlExportCell::Value("55000".into()),
            SqlExportCell::Null,
            SqlExportCell::Default,
        ]];
        let payload = prepare_pg_table_cells_export(&table, &rows, ExportFormat::SqlInsert);
        assert_eq!(
            payload.content,
            r#"INSERT INTO "public"."orders" ("id", "status", "amount", "memo", "created_at") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, DEFAULT, 55000, NULL, DEFAULT);"#
        );
    }

    #[tokio::test]
    async fn export_dialog_title_captures_locale_and_write_export_to_path_writes_utf8() {
        crate::locale::set_english(false);
        assert_eq!(export_dialog_title("CSV"), "CSV 내보내기");
        crate::locale::set_english(true);
        assert_eq!(export_dialog_title("CSV"), "Export CSV");
        crate::locale::set_english(false);

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("dbgate-export-flow-{unique}.csv"));
        let query = PgQueryResult {
            result: dbgate_core::QueryResult {
                columns: vec!["id".into(), "name".into()],
                rows: vec![vec![Some("1".into()), Some("한글".into())]],
                count: 1,
                truncated: false,
                truncation_reason: None,
                statement_count: 1,
            },
            elapsed_ms: 1,
            summary: "1 row".into(),
        };
        let payload = prepare_pg_query_export(&query, "주문 목록", ExportFormat::Csv);
        assert_eq!(payload.extension, "csv");
        assert!(payload.default_filename.ends_with(".csv"));
        assert!(payload.content.contains("한글"));

        let saved = write_export_to_path(path.clone(), payload.content.clone())
            .await
            .unwrap();
        assert_eq!(saved, path.to_string_lossy());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), payload.content);
        let _ = std::fs::remove_file(&path);
    }
}
