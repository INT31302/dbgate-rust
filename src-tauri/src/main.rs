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
    RedisCommandResult, RedisKeyMutationInput, RedisKeyPreview, RedisMutationOutcome,
    RedisScanResponse,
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

async fn redis_scan_command(
    service: &DbGateService,
    connection_id: String,
    pattern: Option<String>,
    cursor: Option<u64>,
    count: Option<usize>,
    expected_db: Option<i64>,
) -> Result<RedisScanResponse, CommandError> {
    service
        .redis_scan_in_db(&connection_id, expected_db, pattern, cursor, count)
        .await
}

async fn redis_get_command(
    service: &DbGateService,
    connection_id: String,
    key: String,
    expected_db: Option<i64>,
) -> Result<RedisKeyPreview, CommandError> {
    service
        .redis_get_in_db(&connection_id, expected_db, key)
        .await
}

async fn redis_execute_command(
    service: &DbGateService,
    connection_id: String,
    command: String,
    expected_db: Option<i64>,
) -> Result<RedisCommandResult, CommandError> {
    service
        .redis_execute_in_db(&connection_id, expected_db, command)
        .await
}

async fn redis_mutate_key_command(
    service: &DbGateService,
    connection_id: String,
    input: RedisKeyMutationInput,
    expected_db: Option<i64>,
) -> Result<RedisMutationOutcome, CommandError> {
    service
        .redis_mutate_key_outcome_in_db(&connection_id, expected_db, input)
        .await
}

async fn redis_current_db_command(
    service: &DbGateService,
    connection_id: String,
) -> Result<i64, CommandError> {
    service.redis_current_db(&connection_id).await
}

#[tauri::command]
async fn redis_scan(
    connection_id: String,
    pattern: Option<String>,
    cursor: Option<u64>,
    count: Option<usize>,
    expected_db: Option<i64>,
    service: State<'_, DbGateService>,
) -> Result<RedisScanResponse, CommandError> {
    redis_scan_command(&service, connection_id, pattern, cursor, count, expected_db).await
}

#[tauri::command]
async fn redis_get(
    connection_id: String,
    key: String,
    expected_db: Option<i64>,
    service: State<'_, DbGateService>,
) -> Result<RedisKeyPreview, CommandError> {
    redis_get_command(&service, connection_id, key, expected_db).await
}

#[tauri::command]
async fn redis_execute(
    connection_id: String,
    command: String,
    expected_db: Option<i64>,
    service: State<'_, DbGateService>,
) -> Result<RedisCommandResult, CommandError> {
    redis_execute_command(&service, connection_id, command, expected_db).await
}

#[tauri::command]
async fn redis_current_db(
    connection_id: String,
    service: State<'_, DbGateService>,
) -> Result<i64, CommandError> {
    redis_current_db_command(&service, connection_id).await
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
    expected_db: Option<i64>,
    service: State<'_, DbGateService>,
) -> Result<RedisMutationOutcome, CommandError> {
    redis_mutate_key_command(&service, connection_id, input, expected_db).await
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
            redis_current_db,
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

    #[test]
    fn tauri_redis_commands_forward_expected_db_and_expose_current_db() {
        use dbgate_core::redis_db::RedisConnectInput;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            if reader.read_line(&mut header).ok()? == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "SELECT" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "PING" => {
                        let _ = writer.write_all(b"+PONG\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+string\r\n");
                    }
                    "TTL" => {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                    "STRLEN" => {
                        let _ = writer.write_all(b":2\r\n");
                    }
                    "GET" | "GETRANGE" => {
                        let _ = writer.write_all(b"$2\r\nok\r\n");
                    }
                    "SET" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        tauri::async_runtime::block_on(async {
            let service = DbGateService::new(None);
            let connected = service
                .connect(&ConnectInput::Redis(RedisConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(false),
                    tls_verify: None,
                    ssl_certs: None,
                    ssh_tunnel: None,
                }))
                .await
                .unwrap();
            let conn_id = match connected {
                ConnectResponse::Redis { connection_id, .. } => connection_id,
                ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
            };

            assert_eq!(
                redis_current_db_command(&service, conn_id.clone())
                    .await
                    .unwrap(),
                0
            );

            // Execute SELECT 1 with matching expected_db = Some(0) updates server DB to 1
            let switched = redis_execute_command(
                &service,
                conn_id.clone(),
                "SELECT 1\nPING".into(),
                Some(0),
            )
            .await
            .unwrap();
            assert_eq!(switched.current_db, 1);
            assert_eq!(
                redis_current_db_command(&service, conn_id.clone())
                    .await
                    .unwrap(),
                1
            );

            // Stale expected_db = Some(0) is rejected across scan, get, mutate, and execute
            let stale_scan = redis_scan_command(
                &service,
                conn_id.clone(),
                Some("*".into()),
                Some(0),
                Some(50),
                Some(0),
            )
            .await
            .unwrap_err();
            assert_eq!(stale_scan.kind, ErrorKind::Validation);
            assert!(!stale_scan.disconnected);

            let stale_get =
                redis_get_command(&service, conn_id.clone(), "k".into(), Some(0))
                    .await
                    .unwrap_err();
            assert_eq!(stale_get.kind, ErrorKind::Validation);
            assert!(!stale_get.disconnected);

            let stale_mutate = redis_mutate_key_command(
                &service,
                conn_id.clone(),
                RedisKeyMutationInput::StringSet {
                    key: "k".into(),
                    value: "v".into(),
                    ttl_seconds: None,
                },
                Some(0),
            )
            .await
            .unwrap_err();
            assert_eq!(stale_mutate.kind, ErrorKind::Validation);
            assert!(!stale_mutate.disconnected);

            let stale_exec =
                redis_execute_command(&service, conn_id.clone(), "PING".into(), Some(0))
                    .await
                    .unwrap_err();
            assert_eq!(stale_exec.kind, ErrorKind::Validation);
            assert!(!stale_exec.disconnected);

            // Backward-compatible omitted expected_db (None) and matching Some(1) both succeed
            let scan_compat =
                redis_scan_command(&service, conn_id.clone(), None, Some(0), Some(50), None)
                    .await
                    .unwrap();
            assert!(!scan_compat.has_more);

            let get_ok =
                redis_get_command(&service, conn_id.clone(), "k".into(), Some(1))
                    .await
                    .unwrap();
            assert_eq!(get_ok.string_value.as_deref(), Some("ok"));

            let mutate_ok = redis_mutate_key_command(
                &service,
                conn_id.clone(),
                RedisKeyMutationInput::StringSet {
                    key: "k".into(),
                    value: "v2".into(),
                    ttl_seconds: None,
                },
                Some(1),
            )
            .await
            .unwrap();
            assert!(mutate_ok.reload_error.is_none());
            assert_eq!(
                mutate_ok
                    .preview
                    .as_ref()
                    .and_then(|p| p.string_value.as_deref()),
                Some("v2")
            );
            let serialized_ok = serde_json::to_value(&mutate_ok).unwrap();
            assert_eq!(serialized_ok["preview"]["stringValue"], "v2");
            assert!(serialized_ok["reloadError"].is_null());

            let exec_compat =
                redis_execute_command(&service, conn_id.clone(), "PING".into(), None)
                    .await
                    .unwrap();
            assert_eq!(exec_compat.formatted, "PONG");
            assert_eq!(exec_compat.current_db, 1);

            service.disconnect(&conn_id).await.unwrap();
        });

        let _ = server.join();
    }

    #[test]
    fn tauri_redis_mutate_key_returns_outcome_preserving_write_success_on_reload_error() {
        use dbgate_core::redis_db::{RedisConnectInput, RedisListPushPosition};
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            if reader.read_line(&mut header).ok()? == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "LPUSH" => {
                        if key == "write_fail_list" {
                            let _ = writer.write_all(
                                b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n",
                            );
                        } else {
                            let _ = writer.write_all(b":2\r\n");
                        }
                    }
                    "TYPE" => {
                        if key == "reload_fail_list" {
                            let _ = writer.write_all(
                                b"-NOPERM User has no permissions to run the 'type' command\r\n",
                            );
                        } else {
                            let _ = writer.write_all(b"+list\r\n");
                        }
                    }
                    "TTL" => {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                    "LLEN" => {
                        let _ = writer.write_all(b":2\r\n");
                    }
                    "LRANGE" => {
                        let _ = writer.write_all(b"*2\r\n$3\r\nnew\r\n$3\r\nold\r\n");
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        tauri::async_runtime::block_on(async {
            let service = DbGateService::new(None);
            let connected = service
                .connect(&ConnectInput::Redis(RedisConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(false),
                    tls_verify: None,
                    ssl_certs: None,
                    ssh_tunnel: None,
                }))
                .await
                .unwrap();
            let conn_id = match connected {
                ConnectResponse::Redis { connection_id, .. } => connection_id,
                ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
            };

            // 1. Write succeeds (LPUSH :2) + follow-up reload fails (-NOPERM) -> Ok(RedisMutationOutcome)
            let reload_failed = redis_mutate_key_command(
                &service,
                conn_id.clone(),
                RedisKeyMutationInput::ListPush {
                    key: "reload_fail_list".into(),
                    value: "new".into(),
                    position: Some(RedisListPushPosition::Head),
                },
                Some(0),
            )
            .await
            .unwrap();
            assert!(reload_failed.preview.is_none());
            let reload_err = reload_failed
                .reload_error
                .as_ref()
                .expect("reload_error should be set when follow-up get_key fails");
            assert_eq!(reload_err.kind, ErrorKind::RedisCommand);
            assert_eq!(reload_err.code.as_deref(), Some("NOPERM"));
            assert!(!reload_err.disconnected);
            let serialized_reload_err = serde_json::to_value(&reload_failed).unwrap();
            assert!(serialized_reload_err["preview"].is_null());
            assert_eq!(serialized_reload_err["reloadError"]["kind"], "redis_command");
            assert_eq!(serialized_reload_err["reloadError"]["code"], "NOPERM");
            assert_eq!(serialized_reload_err["reloadError"]["disconnected"], false);

            // 2. Write itself fails (-WRONGTYPE) -> Err(CommandError)
            let write_failed = redis_mutate_key_command(
                &service,
                conn_id.clone(),
                RedisKeyMutationInput::ListPush {
                    key: "write_fail_list".into(),
                    value: "new".into(),
                    position: Some(RedisListPushPosition::Head),
                },
                Some(0),
            )
            .await
            .unwrap_err();
            assert_eq!(write_failed.kind, ErrorKind::RedisCommand);
            assert_eq!(write_failed.code.as_deref(), Some("WRONGTYPE"));

            // 3. Write + reload both succeed -> Ok(RedisMutationOutcome { preview: Some(..), reload_error: None })
            let ok_outcome = redis_mutate_key_command(
                &service,
                conn_id.clone(),
                RedisKeyMutationInput::ListPush {
                    key: "ok_list".into(),
                    value: "new".into(),
                    position: Some(RedisListPushPosition::Head),
                },
                Some(0),
            )
            .await
            .unwrap();
            assert!(ok_outcome.reload_error.is_none());
            let preview = ok_outcome.preview.expect("preview should be present");
            assert_eq!(preview.key_type, "list");
            assert_eq!(preview.rows, vec![vec!["0", "new"], vec!["1", "old"]]);

            service.disconnect(&conn_id).await.unwrap();
        });

        let _ = server.join();
    }
}
