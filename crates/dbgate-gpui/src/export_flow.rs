//! Pure-Rust export payload preparation (via `dbgate_core::export`) plus native
//! `rfd::AsyncFileDialog` save & file-picker integration.

use crate::backend::{
    BackendResult, ExportFormat, PgQueryResult, PgTableData, PgTableDataResponse,
};
use dbgate_core::{
    build_export_filename, disambiguate_columns, export_pg_table_data, export_query_result,
    export_rows, quote_sql_ident, resolve_save_dialog_title, sanitize_export_file_name,
    write_utf8_text_file,
};
use std::path::PathBuf;

/// Tri-state cell value preserving `Value` vs `NULL` vs `DEFAULT` for SQL INSERT recovery exports.
///
/// Mirrors `dbgate_core::SqlExportCell` for drop-in integration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportCellValue {
    Value(String),
    Null,
    Default,
}

/// Prepared export text and suggested filename ready for headless disk writes or native save dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPayload {
    pub default_filename: String,
    pub extension: &'static str,
    pub filter_label: &'static str,
    pub content: String,
}

fn has_word_array(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = b"array";
    if bytes.len() < needle.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for start in 0..=(bytes.len() - needle.len()) {
        if &bytes[start..start + needle.len()] == needle {
            let left_ok = start == 0 || !is_word(bytes[start - 1]);
            let end = start + needle.len();
            let right_ok = end == bytes.len() || !is_word(bytes[end]);
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

fn normalize_pg_type_base(type_name: &str) -> String {
    let raw = type_name.trim().to_ascii_lowercase();
    if raw.is_empty() || raw.contains('[') || raw.starts_with('_') || has_word_array(&raw) {
        return String::new();
    }
    let without_catalog = raw.strip_prefix("pg_catalog.").unwrap_or(&raw);
    let mut no_parens = String::with_capacity(without_catalog.len());
    let mut depth = 0usize;
    for ch in without_catalog.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => no_parens.push(ch),
            _ => {}
        }
    }
    no_parens.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_pg_numeric_base_type(base: &str) -> bool {
    matches!(
        base,
        "smallint"
            | "integer"
            | "bigint"
            | "int"
            | "int2"
            | "int4"
            | "int8"
            | "smallserial"
            | "serial"
            | "bigserial"
            | "serial2"
            | "serial4"
            | "serial8"
            | "decimal"
            | "numeric"
            | "real"
            | "float4"
            | "float8"
            | "double precision"
            | "oid"
    )
}

fn is_pg_boolean_base_type(base: &str) -> bool {
    matches!(base, "bool" | "boolean")
}

fn is_valid_sql_numeric_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    if bytes[i] == b'-' {
        i += 1;
        if i >= bytes.len() {
            return false;
        }
    }
    match bytes[i] {
        b'0' => {
            i += 1;
        }
        b'1'..=b'9' => {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        _ => return false,
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == bytes.len()
}

fn format_sql_export_cell(cell: &ExportCellValue, col_type: Option<&str>) -> String {
    match cell {
        ExportCellValue::Default => "DEFAULT".to_owned(),
        ExportCellValue::Null => "NULL".to_owned(),
        ExportCellValue::Value(str_val) => {
            let base_type = col_type.map(normalize_pg_type_base).unwrap_or_default();
            if !base_type.is_empty() && is_pg_boolean_base_type(&base_type) {
                let lower = str_val.trim().to_ascii_lowercase();
                if lower == "true" || lower == "t" {
                    return "TRUE".to_owned();
                }
                if lower == "false" || lower == "f" {
                    return "FALSE".to_owned();
                }
            }
            if !base_type.is_empty() && is_pg_numeric_base_type(&base_type) {
                let trimmed = str_val.trim();
                if is_valid_sql_numeric_literal(trimmed) {
                    return trimmed.to_owned();
                }
            }
            format!("'{}'", str_val.replace('\'', "''"))
        }
    }
}

/// Swap boundary for `dbgate_core::export_pg_table_cells` formatting tri-state cells while
/// preserving unquoted `DEFAULT` vs `NULL` in SQL `INSERT` statements.
pub fn export_pg_table_cells(
    table: &PgTableDataResponse,
    rows: &[Vec<ExportCellValue>],
    format: ExportFormat,
) -> String {
    if format == ExportFormat::SqlInsert {
        let kept: Vec<usize> = table
            .columns
            .iter()
            .enumerate()
            .filter_map(|(idx, col)| (!col.is_generated).then_some(idx))
            .collect();
        let schema = table.schema.trim();
        let name = table.name.trim();
        let target = if !name.is_empty() {
            if !schema.is_empty() {
                format!("{}.{}", quote_sql_ident(schema), quote_sql_ident(name))
            } else {
                quote_sql_ident(name)
            }
        } else {
            quote_sql_ident("query_result")
        };

        if rows.is_empty() {
            return String::new();
        }
        if kept.is_empty() {
            let stmt = format!("INSERT INTO {target} DEFAULT VALUES;");
            return vec![stmt; rows.len()].join("\n");
        }

        let raw_cols: Vec<String> = kept
            .iter()
            .map(|&idx| table.columns[idx].name.clone())
            .collect();
        let safe_cols = disambiguate_columns(&raw_cols);
        let col_list = safe_cols
            .iter()
            .map(|c| quote_sql_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let overriding = if kept.iter().any(|&idx| table.columns[idx].is_identity) {
            " OVERRIDING SYSTEM VALUE"
        } else {
            ""
        };

        return rows
            .iter()
            .map(|row| {
                let values = kept
                    .iter()
                    .map(|&idx| {
                        let cell = row.get(idx).unwrap_or(&ExportCellValue::Null);
                        let col_type = table.columns.get(idx).map(|c| c.type_name.as_str());
                        format_sql_export_cell(cell, col_type)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("INSERT INTO {target} ({col_list}){overriding} VALUES ({values});")
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    let columns: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
    let opt_rows: Vec<Vec<Option<String>>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| match cell {
                    ExportCellValue::Value(v) => Some(v.clone()),
                    ExportCellValue::Null | ExportCellValue::Default => None,
                })
                .collect()
        })
        .collect();
    export_rows(&columns, &opt_rows, format, None)
}

/// Formats tri-state PostgreSQL table cells (including staged `DEFAULT` vs `NULL`) into
/// CSV / TSV / JSON / SQL INSERT / Markdown.
pub fn prepare_pg_table_cells_export(
    table: &PgTableDataResponse,
    rows: &[Vec<ExportCellValue>],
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

/// Formats a PostgreSQL table response (including any effective staged edits) into
/// CSV / TSV / JSON / SQL INSERT / Markdown.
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

/// Formats a loaded PostgreSQL table page into CSV / TSV / JSON / SQL INSERT / Markdown.
pub fn prepare_pg_table_export(data: &PgTableData, format: ExportFormat) -> ExportPayload {
    let core_resp = data.to_core_response();
    prepare_pg_table_response_export(&core_resp, format)
}

/// Formats a PostgreSQL SQL query result into CSV / TSV / JSON / SQL INSERT / Markdown.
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

/// Writes prepared UTF-8 export text directly to `path` (headless-testable without opening a dialog).
pub async fn write_export_to_path(path: PathBuf, content: String) -> BackendResult<String> {
    write_utf8_text_file(path, content).await
}

/// Opens a native OS save dialog via `rfd::AsyncFileDialog` and writes the formatted export file.
/// Returns `Ok(None)` when the user cancels the dialog.
pub async fn save_export_with_dialog(payload: ExportPayload) -> BackendResult<Option<String>> {
    let title = resolve_save_dialog_title(Some(&format!("{} 내보내기", payload.filter_label)));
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

/// Opens a native OS file picker via `rfd::AsyncFileDialog` (used for SSH private key and SSL certs).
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
    fn export_pg_table_cells_preserves_unquoted_default_vs_null_in_sql_insert() {
        let table = PgTableDataResponse {
            schema: "public".into(),
            name: "orders".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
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
            ExportCellValue::Default,
            ExportCellValue::Default,
            ExportCellValue::Value("55000".into()),
            ExportCellValue::Null,
            ExportCellValue::Default,
        ]];
        let sql = export_pg_table_cells(&table, &rows, ExportFormat::SqlInsert);
        assert_eq!(
            sql,
            r#"INSERT INTO "public"."orders" ("id", "status", "amount", "memo", "created_at") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, DEFAULT, 55000, NULL, DEFAULT);"#
        );
    }
}
