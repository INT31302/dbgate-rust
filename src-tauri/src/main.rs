#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod mac_shortcuts;
mod updater;

use dbgate_core::error::CommandError;
use dbgate_core::postgres::{
    PgApplyChangesResult, PgDdlResponse, PgTableChangesInput, PgTableDataQueryOptions,
    PgTableDataResponse, PgTableFilterInput, PgTableSortInput, QueryResult,
};
use dbgate_core::profiles::{
    ConnectSecretsOverride, ReorderConnectionsInput, SaveConnectionInput, SaveFolderInput,
    SavedConnectionFolder, SavedConnectionProfile, SavedWorkspaceLayout,
};
use dbgate_core::redis_db::{
    RedisCommandResult, RedisKeyMutationInput, RedisKeyPreview, RedisScanResponse,
};
use dbgate_core::service::{
    normalize_export_extension, resolve_save_dialog_title, sanitize_export_file_name,
    write_utf8_text_file, ConnectInput, ConnectResponse, DbGateService, RefreshResponse,
    SwitchDatabaseResponse, TestConnectionResponse,
};
use dbgate_core::{ssh, ssl};
use std::path::PathBuf;
use tauri::{Manager, State};

fn service_for_app(service: &State<'_, DbGateService>, app: &tauri::AppHandle) -> DbGateService {
    service.with_app_data_dir(app.path().app_data_dir().ok())
}

#[tauri::command]
async fn connect(
    input: ConnectInput,
    service: State<'_, DbGateService>,
) -> Result<ConnectResponse, CommandError> {
    service.connect(&input).await
}

#[tauri::command]
async fn test_connection(
    input: ConnectInput,
    profile_id: Option<String>,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<TestConnectionResponse, CommandError> {
    service_for_app(&service, &app)
        .test_connection(input, profile_id.as_deref())
        .await
}

#[tauri::command]
async fn list_saved_connections(
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<Vec<SavedConnectionProfile>, CommandError> {
    service_for_app(&service, &app).list_saved_connections().await
}

#[tauri::command]
async fn save_connection(
    input: SaveConnectionInput,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<SavedConnectionProfile, CommandError> {
    service_for_app(&service, &app).save_connection(input).await
}

#[tauri::command]
async fn delete_saved_connection(
    profile_id: String,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<(), CommandError> {
    service_for_app(&service, &app)
        .delete_saved_connection(&profile_id)
        .await
}

#[tauri::command]
async fn list_workspace_layout(
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<SavedWorkspaceLayout, CommandError> {
    service_for_app(&service, &app).list_workspace_layout().await
}

#[tauri::command]
async fn save_connection_folder(
    input: SaveFolderInput,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<SavedConnectionFolder, CommandError> {
    service_for_app(&service, &app)
        .save_connection_folder(input)
        .await
}

#[tauri::command]
async fn delete_connection_folder(
    folder_id: String,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<SavedWorkspaceLayout, CommandError> {
    service_for_app(&service, &app)
        .delete_connection_folder(&folder_id)
        .await
}

#[tauri::command]
async fn reorder_connections(
    input: ReorderConnectionsInput,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<SavedWorkspaceLayout, CommandError> {
    service_for_app(&service, &app)
        .reorder_connections(input)
        .await
}

#[tauri::command]
async fn connect_saved_connection(
    profile_id: String,
    secrets: Option<ConnectSecretsOverride>,
    database_override: Option<String>,
    app: tauri::AppHandle,
    service: State<'_, DbGateService>,
) -> Result<ConnectResponse, CommandError> {
    service_for_app(&service, &app)
        .connect_saved_connection(&profile_id, secrets, database_override.as_deref())
        .await
}

#[tauri::command]
async fn disconnect(
    connection_id: String,
    service: State<'_, DbGateService>,
) -> Result<(), CommandError> {
    service.disconnect(&connection_id).await
}

#[tauri::command]
async fn refresh(
    connection_id: String,
    service: State<'_, DbGateService>,
) -> Result<RefreshResponse, CommandError> {
    service.refresh(&connection_id).await
}

#[tauri::command]
async fn switch_database(
    connection_id: String,
    database: String,
    service: State<'_, DbGateService>,
) -> Result<SwitchDatabaseResponse, CommandError> {
    service.switch_database(&connection_id, &database).await
}

#[tauri::command]
async fn execute(
    connection_id: String,
    sql: String,
    service: State<'_, DbGateService>,
) -> Result<QueryResult, CommandError> {
    service.execute(&connection_id, &sql).await
}

#[tauri::command]
async fn redis_scan(
    connection_id: String,
    pattern: Option<String>,
    cursor: Option<u64>,
    count: Option<usize>,
    service: State<'_, DbGateService>,
) -> Result<RedisScanResponse, CommandError> {
    service
        .redis_scan(&connection_id, pattern.as_deref(), cursor, count)
        .await
}

#[tauri::command]
async fn redis_get(
    connection_id: String,
    key: String,
    service: State<'_, DbGateService>,
) -> Result<RedisKeyPreview, CommandError> {
    service.redis_get(&connection_id, &key).await
}

#[tauri::command]
async fn redis_execute(
    connection_id: String,
    command: String,
    service: State<'_, DbGateService>,
) -> Result<RedisCommandResult, CommandError> {
    service.redis_execute(&connection_id, &command).await
}

#[tauri::command]
async fn pg_get_ddl(
    connection_id: String,
    schema: String,
    name: String,
    service: State<'_, DbGateService>,
) -> Result<PgDdlResponse, CommandError> {
    service.pg_get_ddl(&connection_id, &schema, &name).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn pg_load_table_data(
    connection_id: String,
    schema: String,
    name: String,
    limit: Option<usize>,
    quick_filter: Option<String>,
    filters: Option<Vec<PgTableFilterInput>>,
    sort: Option<Vec<PgTableSortInput>>,
    service: State<'_, DbGateService>,
) -> Result<PgTableDataResponse, CommandError> {
    let options = PgTableDataQueryOptions {
        limit,
        quick_filter,
        filters: filters.unwrap_or_default(),
        sort: sort.unwrap_or_default(),
    };
    service
        .pg_load_table_data(&connection_id, &schema, &name, &options)
        .await
}

#[tauri::command]
async fn pg_apply_table_changes(
    connection_id: String,
    input: PgTableChangesInput,
    service: State<'_, DbGateService>,
) -> Result<PgApplyChangesResult, CommandError> {
    service.pg_apply_table_changes(&connection_id, &input).await
}

#[tauri::command]
async fn redis_mutate_key(
    connection_id: String,
    input: RedisKeyMutationInput,
    service: State<'_, DbGateService>,
) -> Result<RedisKeyPreview, CommandError> {
    service.redis_mutate_key(&connection_id, &input).await
}

#[tauri::command]
async fn pick_ssh_private_key(
    title: Option<String>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, CommandError> {
    let dialog_title = title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("SSH 개인키 파일 선택")
        .to_owned();
    let start_dir = ssh::default_ssh_key_dir();

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.run_on_main_thread(move || {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(&dialog_title)
            .set_show_hidden_files(true)
            .set_can_create_directories(false)
            .set_parent(&window);
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let fut = dialog.pick_file();
        tauri::async_runtime::spawn(async move {
            let selected = fut
                .await
                .map(|handle| handle.path().to_string_lossy().into_owned());
            let _ = tx.send(selected);
        });
    })
    .map_err(|_| CommandError::validation("파일 선택 대화상자를 열지 못했습니다.", false))?;

    match rx.await {
        Ok(path) => Ok(path),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
async fn pick_ssl_file(
    kind: Option<String>,
    current_path: Option<String>,
    title: Option<String>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, CommandError> {
    let dialog_title = ssl::resolve_ssl_file_dialog_title(kind.as_deref(), title.as_deref());
    let start_dir = ssl::default_ssl_file_start_dir(current_path.as_deref());

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.run_on_main_thread(move || {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(&dialog_title)
            .set_show_hidden_files(true)
            .set_can_create_directories(false)
            .set_parent(&window);
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let fut = dialog.pick_file();
        tauri::async_runtime::spawn(async move {
            let selected = fut
                .await
                .map(|handle| handle.path().to_string_lossy().into_owned());
            let _ = tx.send(selected);
        });
    })
    .map_err(|_| CommandError::validation("파일 선택 대화상자를 열지 못했습니다.", false))?;

    match rx.await {
        Ok(path) => Ok(path),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
async fn save_text_file(
    content: String,
    default_name: String,
    extension: Option<String>,
    title: Option<String>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, CommandError> {
    let dialog_title = resolve_save_dialog_title(title.as_deref());
    let file_name = sanitize_export_file_name(&default_name);
    let safe_ext = normalize_export_extension(extension.as_deref());

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<PathBuf>>();
    app.run_on_main_thread(move || {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(&dialog_title)
            .set_file_name(&file_name)
            .set_can_create_directories(true)
            .set_parent(&window);
        if let Some(ext) = safe_ext {
            dialog = dialog.add_filter(ext.to_ascii_uppercase(), &[ext]);
        }
        let fut = dialog.save_file();
        tauri::async_runtime::spawn(async move {
            let selected = fut.await.map(|handle| handle.path().to_path_buf());
            let _ = tx.send(selected);
        });
    })
    .map_err(|_| CommandError::validation("파일 저장 대화상자를 열지 못했습니다.", false))?;

    let selected_path = match rx.await {
        Ok(Some(path)) => path,
        Ok(None) | Err(_) => return Ok(None),
    };

    let saved_path = write_utf8_text_file(selected_path, content).await?;
    Ok(Some(saved_path))
}

fn main() {
    dbgate_core::init_crypto_provider();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build());
    #[cfg(target_os = "macos")]
    let builder = mac_shortcuts::configure(builder);
    let app = builder
        .manage(DbGateService::new(None))
        .manage(updater::PendingUpdateState::default())
        .invoke_handler(tauri::generate_handler![
            connect,
            test_connection,
            disconnect,
            refresh,
            execute,
            redis_scan,
            redis_get,
            redis_execute,
            pick_ssh_private_key,
            pick_ssl_file,
            save_text_file,
            switch_database,
            list_saved_connections,
            save_connection,
            delete_saved_connection,
            connect_saved_connection,
            list_workspace_layout,
            save_connection_folder,
            delete_connection_folder,
            reorder_connections,
            pg_get_ddl,
            pg_load_table_data,
            pg_apply_table_changes,
            redis_mutate_key,
            updater::get_app_version,
            updater::check_for_update,
            updater::install_update,
            updater::restart_app,
            #[cfg(target_os = "macos")]
            mac_shortcuts::set_escape_target,
            #[cfg(target_os = "macos")]
            mac_shortcuts::finish_quit,
        ])
        .build(tauri::generate_context!())
        .expect("Could not start DbGate.rs");
    #[cfg(target_os = "macos")]
    app.run(mac_shortcuts::on_event);
    #[cfg(not(target_os = "macos"))]
    app.run(|_, _| {});
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbgate_core::error::ErrorKind;
    use dbgate_core::profiles::DEFAULT_KEYCHAIN_SERVICE;

    #[test]
    fn tauri_adapter_preserves_keychain_service_and_core_ipc_contract() {
        assert_eq!(DEFAULT_KEYCHAIN_SERVICE, "org.dbgate.tauri");

        let parsed: ConnectInput = serde_json::from_value(serde_json::json!({
            "engine": "postgres",
            "mode": "params",
            "host": "localhost",
            "port": 5432,
            "user": "postgres"
        }))
        .unwrap();
        assert!(matches!(parsed, ConnectInput::Postgres(_)));

        let err = tauri::async_runtime::block_on(async {
            DbGateService::new(None)
                .execute("conn-999", "SELECT 1")
                .await
                .unwrap_err()
        });
        assert_eq!(err.kind, ErrorKind::ConnectionClosed);
        assert!(err.disconnected);
    }
}
