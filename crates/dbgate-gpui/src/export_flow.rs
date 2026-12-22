//! Pure-Rust export payload preparation (via `dbgate_core::export`) plus native
//! `rfd::AsyncFileDialog` save & file-picker integration.

use crate::backend::{
    BackendResult, ExportFormat, PgQueryResult, PgTableData, PgTableDataResponse,
};
use dbgate_core::{
    build_export_filename, export_pg_table_data, export_query_result, resolve_save_dialog_title,
    sanitize_export_file_name, write_utf8_text_file,
};
use std::path::PathBuf;

/// Prepared export text and suggested filename ready for headless disk writes or native save dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPayload {
    pub default_filename: String,
    pub extension: &'static str,
    pub filter_label: &'static str,
    pub content: String,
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
