use dbgate_gpui::backend::DbGateBackend;
use dbgate_gpui::backend::live::CoreBackend;
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::tokio_bridge::TokioBridge;
use dbgate_gpui::ui::{DemoScene, WorkbenchApp};
use gpui::*;
use gpui_component::{Root, TitleBar};
use gpui_kit_assets::Assets;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LaunchConfig {
    use_mock: bool,
    demo_scene: DemoScene,
}

impl LaunchConfig {
    fn from_args_and_env<I, S>(args: I, mock_env: Option<&str>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let collected: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
        let has_mock_flag = collected.iter().any(|a| a == "--mock");
        let has_mock_env = mock_env.is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        });
        Self {
            use_mock: has_mock_flag || has_mock_env,
            demo_scene: DemoScene::from_args_iter(collected.iter().map(String::as_str)),
        }
    }

    fn detect() -> Self {
        let env_val = std::env::var("DBGATE_GPUI_MOCK").ok();
        Self::from_args_and_env(std::env::args().skip(1), env_val.as_deref())
    }
}

#[cfg(target_os = "macos")]
mod instance;

fn show_window(cx: &mut App) {
    cx.activate(true);
    if let Some(window) = cx.windows().first() {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

#[cfg(target_os = "macos")]
fn close_to_hide(window:&Window,cx:&App,hide:impl Fn(&mut App)+'static){
    window.on_window_should_close(cx, move |_, cx| {
        hide(cx);
        false
    });
}

fn main() {
    dbgate_core::init_crypto_provider();
    let launch = LaunchConfig::detect();
    #[cfg(target_os = "macos")]
    let instance = if launch.use_mock {
        None
    } else {
        let dir = dbgate_core::default_app_data_dir().expect("missing app data directory");
        let Some(owner) =
            instance::Instance::acquire(&dir).expect("cannot initialize app instance")
        else {
            return;
        };
        Some(owner)
    };
    let app = gpui_platform::application().with_assets(Assets);

    app.on_reopen(show_window);
    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        if let Some(owner) = instance {
            cx.spawn(async move |cx| owner.listen(cx).await).detach();
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        gpui_component::init(cx);
        TokioBridge::init(cx);
        cx.activate(true);

        let backend: Arc<dyn DbGateBackend> = if launch.use_mock {
            Arc::new(MockBackend::new())
        } else {
            Arc::new(CoreBackend::new_default())
        };
        let window_bounds = WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1440.), px(900.)),
            cx,
        ));
        let options = WindowOptions {
            window_bounds: Some(window_bounds),
            window_min_size: Some(size(px(960.), px(620.))),
            ..TitleBar::window_options()
        };

        let demo_scene = launch.demo_scene;
        cx.spawn(async move |cx| {
            cx.open_window(options, move |window, cx| {
                let workbench = cx.new(|cx| WorkbenchApp::new(backend, demo_scene, window, cx));
                // Match macOS close-to-hide. Reopening the Dock icon reuses this window,
                // including editor buffers, session state and any pending transaction.
                #[cfg(target_os = "macos")]
                close_to_hide(window,cx,|cx|cx.hide());
                cx.new(|cx| Root::new(workbench, window, cx))
            })
            .await?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::LaunchConfig;
    use dbgate_core::{
        CommandError, ConnectResponse, ConnectionInfo, ErrorKind, ExportFormat, PgCellValue,
        PgColumnMeta, PgDataRow, PgIdentityMode, PgRowIdentity, PgSortDirection,
        PgTableChangesInput, PgTableDataResponse, PgTableSortInput, QueryResult,
        RedisCommandResult, RedisKeyMutationInput, RedisKeyPreview, RedisValueKind,
        TruncationReason, format_cell_display, validate_and_normalize_table_changes,
    };
    use dbgate_gpui::backend::live::CoreBackend;
    use dbgate_gpui::backend::mock::{MockBackend, ORDERS_ROW_COUNT, REDIS_GENERATED_KEY_COUNT};
    use dbgate_gpui::backend::{
        ConnectInput, ConnectionEndpoint, DbGateBackend, EngineKind, PgTableQueryOptions,
        ProfileAppearance, RedisMutationResult, RedisValuePayload, SavedConnectionFolder,
        SavedConnectionProfile, SavedProfile, SshAuthMode,
    };
    use dbgate_gpui::export_flow::{
        prepare_pg_query_export, prepare_pg_table_export, write_export_to_path,
    };
    use dbgate_gpui::ui::connect_modal::{
        ConnectFormData, build_connect_input, build_connect_secrets_override,
        build_save_connection_input,
    };
    use dbgate_gpui::ui::pg_data_grid::{
        StagedInsertRow, build_effective_updates, build_pg_table_changes_input,
        compute_dirty_change_count, format_page_range_label, next_staged_insert_id,
        resolve_inline_text_commit, stable_row_edit_key,
    };
    use dbgate_gpui::ui::sidebar::partition_profiles_by_folder;
    use dbgate_gpui::ui::workbench::{
        DemoScene, WorkbenchApp, pick_connection_for_engine, should_confirm_quit,
        total_pending_dirty_changes,
    };
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    #[test]
    fn launch_config_defaults_to_live_and_opts_in_to_mock() {
        let default_cfg = LaunchConfig::from_args_and_env::<_, &str>([], None);
        assert!(!default_cfg.use_mock);
        assert_eq!(default_cfg.demo_scene, DemoScene::DefaultData);

        let flag_cfg = LaunchConfig::from_args_and_env(["--mock", "--demo-scene=sql"], None);
        assert!(flag_cfg.use_mock);
        assert_eq!(flag_cfg.demo_scene, DemoScene::SqlEditor);

        let env_cfg = LaunchConfig::from_args_and_env::<_, &str>([], Some("1"));
        assert!(env_cfg.use_mock);

        let env_true = LaunchConfig::from_args_and_env::<_, &str>([], Some("true"));
        assert!(env_true.use_mock);

        let env_zero = LaunchConfig::from_args_and_env::<_, &str>([], Some("0"));
        assert!(!env_zero.use_mock);
    }

    #[tokio::test]
    async fn mock_backend_serves_50k_rows_filter_sort_and_apply_changes() {
        let backend = MockBackend::new();
        let full = backend
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions::default(),
            )
            .await
            .expect("load 50k orders");
        assert_eq!(full.rows.len(), ORDERS_ROW_COUNT);
        assert_eq!(full.total_rows, Some(ORDERS_ROW_COUNT));

        let sorted = backend
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions {
                    limit: Some(50),
                    offset: 0,
                    quick_filter: None,
                    filters: vec![],
                    sort: vec![PgTableSortInput {
                        column: "amount_krw".into(),
                        direction: PgSortDirection::Asc,
                    }],
                },
            )
            .await
            .expect("sort 50k orders");
        assert!(sorted.has_more);
        let amounts: Vec<i64> = sorted
            .rows
            .iter()
            .map(|r| r.cells[4].as_deref().unwrap().parse::<i64>().unwrap())
            .collect();
        assert!(amounts.windows(2).all(|w| w[0] <= w[1]));

        // Apply inline cell edit via column-name changes + PgRowIdentity + expected_cells
        let mut updates = BTreeMap::new();
        let mut row_edits = BTreeMap::new();
        row_edits.insert(
            "status".to_string(),
            PgCellValue::Value {
                value: "delivered".into(),
            },
        );
        row_edits.insert(
            "memo".to_string(),
            PgCellValue::Value {
                value: "한글 메모 저장 확인".into(),
            },
        );
        updates.insert(stable_row_edit_key(&full.rows[0]), row_edits);

        let changes = build_pg_table_changes_input(
            "public",
            "orders",
            PgIdentityMode::PrimaryKey,
            &full.columns,
            &full.rows,
            &HashMap::new(),
            &updates,
            &HashSet::new(),
            &[],
        );
        let validated =
            validate_and_normalize_table_changes(&full.columns, &changes).expect("valid changes");

        let res = backend
            .pg_apply_table_changes("conn-prof-shop-pg", validated)
            .await
            .expect("apply changes");
        assert_eq!(res.updated, 1);

        let filtered = backend
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions {
                    limit: Some(10),
                    offset: 0,
                    quick_filter: Some("한글 메모 저장".into()),
                    filters: vec![],
                    sort: vec![],
                },
            )
            .await
            .expect("filter Korean edit");
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(filtered.rows[0].row_id, "90421");
        assert_eq!(filtered.rows[0].cells[3].as_deref(), Some("delivered"));
    }

    #[tokio::test]
    async fn mock_backend_handles_redis_cursor_pagination_and_mutations() {
        let backend = MockBackend::new();
        let page1 = backend
            .redis_scan("conn-prof-cache-redis", Some("*"), Some(0), Some(150))
            .await
            .expect("scan page 1");
        assert_eq!(page1.keys.len(), 150);
        assert!(page1.has_more);
        assert!(page1.cursor > 0);
        assert!(page1.total_db_keys as usize > REDIS_GENERATED_KEY_COUNT / 2);

        let page2 = backend
            .redis_scan(
                "conn-prof-cache-redis",
                Some("*"),
                Some(page1.cursor),
                Some(150),
            )
            .await
            .expect("scan page 2");
        assert_eq!(page2.keys.len(), 150);
        assert_ne!(page1.keys[0].key, page2.keys[0].key);

        let updated = backend
            .redis_mutate_key(
                "conn-prof-cache-redis",
                RedisKeyMutationInput::HashSet {
                    key: "session:user:1042".into(),
                    field: "theme".into(),
                    value: "native-gpui".into(),
                    original_field: None,
                },
            )
            .await
            .expect("hset");
        match updated.payload {
            RedisValuePayload::Hash(pairs) => {
                assert!(pairs.iter().any(|(f, v)| f == "theme" && v == "native-gpui"));
            }
            _ => panic!("expected Hash payload"),
        }
    }

    #[test]
    fn dirty_tracking_maps_row_identity_expected_cells_and_validates_types() {
        let cols = vec![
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
        ];
        let rows = vec![
            PgDataRow {
                row_id: "90421".into(),
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["90421".into()],
                },
                cells: vec![
                    Some("90421".into()),
                    Some("128000".into()),
                    Some("원본 메모".into()),
                ],
            },
            PgDataRow {
                row_id: "90420".into(),
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["90420".into()],
                },
                cells: vec![Some("90420".into()), Some("64500".into()), None],
            },
        ];

        let key0 = stable_row_edit_key(&rows[0]);
        let key1 = stable_row_edit_key(&rows[1]);
        let mut updates: BTreeMap<String, BTreeMap<String, PgCellValue>> = BTreeMap::new();
        updates.entry(key0.clone()).or_default().insert(
            "amount".into(),
            PgCellValue::Value {
                value: "77000".into(),
            },
        );
        updates
            .entry(key0.clone())
            .or_default()
            .insert("memo".into(), PgCellValue::Null);
        updates.entry(key1.clone()).or_default().insert(
            "amount".into(),
            PgCellValue::Value {
                value: " 88000 ".into(),
            },
        );

        let mut deletes = HashSet::new();
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 4);

        // Deleting row 90421 excludes its 2 cell edits from count & payload
        deletes.insert(key0.clone());
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 3);
        let eff = build_effective_updates(&updates, &deletes);
        assert!(!eff.contains_key(&key0));
        assert!(eff.contains_key(&key1));

        let mut ins_vals = BTreeMap::new();
        ins_vals.insert(
            "amount".into(),
            PgCellValue::Value {
                value: "50000".into(),
            },
        );
        ins_vals.insert("memo".into(), PgCellValue::Null);
        let staged_inserts = vec![StagedInsertRow {
            temp_id: "new-1".into(),
            values: ins_vals,
        }];

        // Verify snapshot fallback preserves PgRowIdentity & expected_cells even when current page rows differ
        let mut snapshots = HashMap::new();
        snapshots.insert(key0.clone(), rows[0].clone());
        snapshots.insert(key1.clone(), rows[1].clone());
        let raw_changes = build_pg_table_changes_input(
            "public",
            "orders",
            PgIdentityMode::PrimaryKey,
            &cols,
            &[],
            &snapshots,
            &updates,
            &deletes,
            &staged_inserts,
        );
        assert_eq!(raw_changes.updates.len(), 1);
        assert_eq!(
            raw_changes.updates[0].identity,
            PgRowIdentity::PrimaryKey {
                values: vec!["90420".into()]
            }
        );
        assert_eq!(
            raw_changes.updates[0].expected_cells.get("amount"),
            Some(&Some("64500".into()))
        );
        assert_eq!(raw_changes.deletes.len(), 1);
        assert_eq!(
            raw_changes.deletes[0].expected_cells.get("memo"),
            Some(&Some("원본 메모".into()))
        );

        let normalized =
            validate_and_normalize_table_changes(&cols, &raw_changes).expect("valid batch");
        assert_eq!(
            normalized.updates[0].changes.get("amount"),
            Some(&PgCellValue::Value {
                value: "88000".into()
            })
        );

        // Invalid integer fails pg_type_editor validation before submit
        let mut bad_updates: BTreeMap<String, BTreeMap<String, PgCellValue>> = BTreeMap::new();
        bad_updates.entry(key1).or_default().insert(
            "amount".into(),
            PgCellValue::Value {
                value: "not-a-number".into(),
            },
        );
        let bad_changes = build_pg_table_changes_input(
            "public",
            "orders",
            PgIdentityMode::PrimaryKey,
            &cols,
            &rows,
            &HashMap::new(),
            &bad_updates,
            &HashSet::new(),
            &[],
        );
        let errs = validate_and_normalize_table_changes(&cols, &bad_changes).unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].column.as_deref(), Some("amount"));

        // Monotonic temp IDs
        let mut seq = 1usize;
        assert_eq!(next_staged_insert_id(&mut seq), "new-1");
        assert_eq!(next_staged_insert_id(&mut seq), "new-2");

        // F-01 UTF-8 byte sizing check for Korean text
        let korean_500 = "한".repeat(500);
        let disp = format_cell_display(Some(&korean_500), 160);
        assert!(disp.truncated);
        assert_eq!(disp.size_label, "1.5 KB");
    }

    #[tokio::test]
    async fn core_backend_error_and_conversion_mapping() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!(
            "dbgate_gpui_unit_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        #[derive(Default)]
        struct MemSecrets;
        impl dbgate_core::SecretStore for MemSecrets {
            fn get(&self, _: &str) -> Result<Option<dbgate_core::SecretBundle>, CommandError> {
                Ok(None)
            }
            fn set(&self, _: &str, _: &dbgate_core::SecretBundle) -> Result<(), CommandError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), CommandError> {
                Ok(())
            }
        }

        let store = dbgate_core::ProfileStore::with_secret_store(Arc::new(MemSecrets));
        let svc = dbgate_core::DbGateService::with_profile_store(Some(tmp_dir.clone()), store);
        let backend = CoreBackend::from_service(svc);

        // Empty layout works cleanly
        let layout = backend.list_workspace_layout().await.unwrap();
        assert!(layout.folders.is_empty());
        assert!(layout.profiles.is_empty());

        // Calling execute on unknown connection preserves CommandError { kind: ConnectionClosed, disconnected: true }
        let err = backend.execute("conn-missing", "SELECT 1").await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionClosed);
        assert!(err.disconnected);

        // Export pure pipeline writes UTF-8 CSV/JSON/SQL cleanly without opening any dialog
        let mock = MockBackend::new();
        let table = mock
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions {
                    limit: Some(5),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let csv_payload = prepare_pg_table_export(&table, ExportFormat::Csv);
        assert!(csv_payload.default_filename.ends_with(".csv"));
        assert!(csv_payload.content.contains("문 앞 배송 요청"));

        let out_file = tmp_dir.join(&csv_payload.default_filename);
        let saved_path = write_export_to_path(out_file.clone(), csv_payload.content.clone())
            .await
            .unwrap();
        assert_eq!(saved_path, out_file.to_string_lossy());
        assert_eq!(std::fs::read_to_string(&out_file).unwrap(), csv_payload.content);

        let qr = mock
            .execute("conn-prof-shop-pg", "SELECT * FROM public.orders LIMIT 5")
            .await
            .unwrap();
        let json_payload = prepare_pg_query_export(&qr, "orders_query", ExportFormat::Json);
        assert!(json_payload.default_filename.ends_with(".json"));
        let parsed: serde_json::Value = serde_json::from_str(&json_payload.content).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 5);

        let _ = std::fs::remove_dir_all(&tmp_dir);

        // Keep imported core types used for sanity compile checks on conversion paths
        let _ = (
            ConnectResponse::Postgres {
                connection_id: "c1".into(),
                info: ConnectionInfo {
                    host: "h".into(),
                    port: 5432,
                    database: "db".into(),
                    user: "u".into(),
                    ssl_mode: "prefer".into(),
                    ssl_active: false,
                    server_version: "16".into(),
                    ssh_tunnel: None,
                    ssl_certs: None,
                },
                relations: vec![],
                databases: vec![],
            },
            PgTableDataResponse {
                schema: "s".into(),
                name: "t".into(),
                kind: "table".into(),
                editable: true,
                identity_mode: PgIdentityMode::PrimaryKey,
                primary_key_columns: vec!["id".into()],
                read_only_reason: None,
                columns: vec![],
                foreign_keys: vec![],
                limit: 100,
                rows: vec![],
                truncated: false,
                truncation_reason: Some(TruncationReason::Rows),
            },
            QueryResult::default(),
            RedisKeyPreview {
                key: "k".into(),
                exists: false,
                key_type: "none".into(),
                ttl_seconds: None,
                total_length: 0,
                truncated: false,
                truncation_reason: None,
                string_value: None,
                is_binary: false,
                columns: vec![],
                rows: vec![],
            },
            RedisCommandResult {
                kind: RedisValueKind::Simple,
                formatted: "PONG".into(),
                columns: vec![],
                rows: vec![],
                count: 0,
                truncated: false,
                truncation_reason: None,
                command_count: 1,
                current_db: 0,
            },
            PgTableChangesInput {
                schema: "s".into(),
                name: "t".into(),
                identity_mode: PgIdentityMode::PrimaryKey,
                inserts: vec![],
                updates: vec![],
                deletes: vec![],
            },
        );
    }

    #[test]
    fn connect_modal_form_builds_pg_and_redis_inputs_with_validation() {
        let mut pg_form = ConnectFormData {
            uri: None,
            editing_profile_id: None,
            name: "Prod PG".into(),
            engine: EngineKind::Postgres,
            host: "db.internal".into(),
            port: "5432".into(),
            database: "commerce".into(),
            pg_user: "admin".into(),
            redis_db: "0".into(),
            redis_username: String::new(),
            password: "secret".into(),
            folder_id: Some("f1".into()),
            is_production: true,
            accent_hex: 0xff8585,
            save_secrets: true,
            ssl_mode: "verify-full".into(),
            redis_tls: false,
            redis_tls_verify: true,
            ca_cert_path: "/tmp/ca.pem".into(),
            client_cert_path: String::new(),
            client_key_path: String::new(),
            client_key_password: String::new(),
            ssh_enabled: true,
            ssh_host: "bastion.internal".into(),
            ssh_port: "2222".into(),
            ssh_user: "ubuntu".into(),
            ssh_auth_mode: SshAuthMode::KeyFile,
            ssh_private_key_path: "~/.ssh/id_ed25519".into(),
            ssh_password: String::new(),
            ssh_passphrase: String::new(),
            ssh_strict_host_key: true,
        };
        let save_in = build_save_connection_input(&pg_form).expect("valid pg form");
        assert_eq!(save_in.name.as_deref(), Some("Prod PG"));
        assert_eq!(save_in.folder_id.as_deref(), Some("f1"));
        assert!(matches!(save_in.connect_input, ConnectInput::Postgres(_)));

        // Secrets override carries typed secrets even when `save_secrets == false`
        pg_form.save_secrets = false;
        pg_form.ssh_passphrase = "ssh-pass".into();
        pg_form.client_key_password = "mtls-key-pass".into();
        let secrets = build_connect_secrets_override(&pg_form).expect("secrets override present");
        assert_eq!(secrets.password.as_deref(), Some("secret"));
        assert_eq!(secrets.ssh_passphrase.as_deref(), Some("ssh-pass"));
        assert_eq!(secrets.client_key_password.as_deref(), Some("mtls-key-pass"));
        assert_eq!(secrets.ssh_password, None);

        // Empty secrets yield None
        let mut empty_secrets_form = pg_form.clone();
        empty_secrets_form.password.clear();
        empty_secrets_form.ssh_passphrase.clear();
        empty_secrets_form.client_key_password.clear();
        assert!(build_connect_secrets_override(&empty_secrets_form).is_none());

        // Saving a profile without Keychain must still use the URI credential
        // for this connection, decoded by the same parser as the actual backend.
        let mut uri_form = empty_secrets_form.clone();
        uri_form.ssh_enabled = false;
        uri_form.ca_cert_path.clear();
        uri_form.uri = Some("postgresql://tester:abc%40xyz@localhost/postgres".into());
        let pg = build_connect_input(&uri_form).unwrap();
        assert_eq!(pg.uri_password().unwrap().as_deref(), Some("abc@xyz"));
        uri_form.engine = EngineKind::Redis;
        uri_form.uri = Some("redis://:abc%40xyz@localhost/3".into());
        let redis = build_connect_input(&uri_form).unwrap();
        assert_eq!(redis.uri_password().unwrap().as_deref(), Some("abc@xyz"));
        uri_form.uri = Some(" ".into());
        assert!(build_connect_input(&uri_form).is_err());

        // Missing host fails validation
        pg_form.host = "   ".into();
        assert!(build_connect_input(&pg_form).is_err());

        // Redis form with invalid DB fails
        let mut rd_form = pg_form;
        rd_form.engine = EngineKind::Redis;
        rd_form.host = "127.0.0.1".into();
        rd_form.port = "6379".into();
        rd_form.ssh_enabled = false;
        rd_form.redis_db = "-1".into();
        assert!(build_connect_input(&rd_form).is_err());
        rd_form.redis_db = "2".into();
        assert!(matches!(
            build_connect_input(&rd_form).unwrap(),
            ConnectInput::Redis(_)
        ));
    }

    #[test]
    fn inline_edit_preserves_untouched_null_and_default_cells() {
        // Untouched NULL stays Null (never coerced to "" on Blur/Enter)
        assert_eq!(
            resolve_inline_text_commit(&PgCellValue::Null, "", ""),
            PgCellValue::Null
        );
        // Untouched DEFAULT stays Default
        assert_eq!(
            resolve_inline_text_commit(&PgCellValue::Default, "", ""),
            PgCellValue::Default
        );
        // Typing into a NULL cell produces a Value
        assert_eq!(
            resolve_inline_text_commit(&PgCellValue::Null, "", "42"),
            PgCellValue::Value { value: "42".into() }
        );
        // Clearing an existing Value cell produces empty string Value
        assert_eq!(
            resolve_inline_text_commit(&PgCellValue::Value { value: "abc".into() }, "abc", ""),
            PgCellValue::Value {
                value: String::new()
            }
        );

        // Untouched NULL on a nullable integer column validates cleanly without trapping editor
        let nullable_int = PgColumnMeta {
            name: "age".into(),
            type_name: "integer".into(),
            type_oid: 23,
            nullable: true,
            has_default: true,
            is_primary_key: false,
            is_foreign_key: false,
            is_generated: false,
            is_identity: false,
            editable: true,
        };
        let resolved_null = resolve_inline_text_commit(&PgCellValue::Null, "", "");
        assert_eq!(
            dbgate_core::validate_and_normalize_pg_cell(&nullable_int, &resolved_null).unwrap(),
            PgCellValue::Null
        );
        let resolved_def = resolve_inline_text_commit(&PgCellValue::Default, "", "");
        assert_eq!(
            dbgate_core::validate_and_normalize_pg_cell(&nullable_int, &resolved_def).unwrap(),
            PgCellValue::Default
        );
    }

    #[test]
    fn quit_guard_logic_blocks_when_dirty_and_allows_when_clean() {
        assert_eq!(total_pending_dirty_changes(&[]), 0);
        assert!(!should_confirm_quit(total_pending_dirty_changes(&[0, 0])));
        assert_eq!(total_pending_dirty_changes(&[0, 3, 2]), 5);
        assert!(should_confirm_quit(total_pending_dirty_changes(&[0, 3, 2])));
    }

    #[tokio::test]
    async fn pick_connection_prefers_active_then_falls_back_by_engine() {
        let backend = MockBackend::new();
        let pg_prod = backend
            .connect_saved_connection("prof-shop-pg", None, None)
            .await
            .unwrap();
        let pg_dev = backend
            .connect_saved_connection("prof-dev-pg", None, None)
            .await
            .unwrap();
        let redis_prod = backend
            .connect_saved_connection("prof-cache-redis", None, None)
            .await
            .unwrap();
        let sessions = vec![pg_prod, pg_dev, redis_prod];

        assert_eq!(
            pick_connection_for_engine(&sessions, Some("conn-prof-dev-pg"), EngineKind::Postgres)
                .as_deref(),
            Some("conn-prof-dev-pg")
        );
        assert_eq!(
            pick_connection_for_engine(
                &sessions,
                Some("conn-prof-cache-redis"),
                EngineKind::Postgres
            )
            .as_deref(),
            Some("conn-prof-shop-pg")
        );
        assert_eq!(
            pick_connection_for_engine(&sessions, Some("conn-prof-shop-pg"), EngineKind::Redis)
                .as_deref(),
            Some("conn-prof-cache-redis")
        );
        assert_eq!(
            pick_connection_for_engine(&[], None, EngineKind::Postgres),
            None
        );
        assert_eq!(
            pick_connection_for_engine(&[], None, EngineKind::Redis),
            None
        );
    }

    #[test]
    fn sidebar_partition_includes_root_and_orphan_profiles() {
        let folders = vec![SavedConnectionFolder {
            id: "folder-prod".into(),
            name: "운영".into(),
            collapsed: false,
            sort_order: 0,
            updated_at: 0,
        }];
        let make_profile = |id: &str, folder_id: Option<&str>| {
            SavedProfile::from_core(
                SavedConnectionProfile {
                    id: id.into(),
                    name: id.into(),
                    engine: EngineKind::Postgres,
                    host: "127.0.0.1".into(),
                    port: 5432,
                    database: Some("postgres".into()),
                    user: Some("postgres".into()),
                    ssl_mode: Some("prefer".into()),
                    ssh_tunnel: None,
                    db: None,
                    username: None,
                    tls: None,
                    tls_verify: None,
                    ssl_certs: None,
                    folder_id: folder_id.map(str::to_owned),
                    sort_order: 0,
                    save_secrets: false,
                    has_saved_password: false,
                    has_saved_ssh_password: false,
                    has_saved_ssh_passphrase: false,
                    has_saved_client_key_password: false,
                    updated_at: 0,
                },
                Some(ProfileAppearance {
                    is_production: false,
                    accent_hex: 0x52a8ff,
                }),
            )
        };
        let profiles = vec![
            make_profile("root-pg", None),
            make_profile("prod-pg", Some("folder-prod")),
            make_profile("orphan-pg", Some("deleted-folder")),
        ];

        let (root, grouped) = partition_profiles_by_folder(&folders, &profiles);
        let root_ids: Vec<&str> = root.iter().map(|p| p.id()).collect();
        assert_eq!(root_ids, vec!["root-pg", "orphan-pg"]);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].0.id, "folder-prod");
        let prod_ids: Vec<&str> = grouped[0].1.iter().map(|p| p.id()).collect();
        assert_eq!(prod_ids, vec!["prod-pg"]);
    }

    #[gpui::test]
    fn korean_ime_replace_and_mark_text_in_range_preserves_utf16_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::ui::pg_sql_editor::{DEFAULT_SQL_QUERY, run_korean_ime_sequence};
        use gpui::{AppContext as _, Render};
        use gpui_component::input::EditorState;

        struct ProbeHarness {
            editor: gpui::Entity<EditorState>,
        }
        impl Render for ProbeHarness {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::div()
            }
        }

        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("sql")
                    .line_number(true)
                    .soft_wrap(false)
                    .default_value(DEFAULT_SQL_QUERY)
            });
            ProbeHarness { editor }
        });

        let result = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.editor
                    .update(cx, |editor, cx| run_korean_ime_sequence(editor, window, cx))
            })
        });

        assert!(
            result.inserted_ok,
            "Korean IME commit must append exact Hangul text; summary={}",
            result.summary
        );
        assert!(!result.sel_overshoot_bug);
        assert_eq!(result.marked_1, result.sel_1);
        assert_eq!(result.marked_2, result.sel_2);
        assert!(result.marked_2.is_some());
        assert_eq!(result.final_marked, None);
    }

    #[gpui::test]
    fn pg_data_grid_uses_cell_selectable_data_table(cx: &mut gpui::TestAppContext) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut config = vcx.update(|_window, cx| grid.read(cx).table_selection_config(cx));
        while config.3 < ORDERS_ROW_COUNT && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            config = vcx.update(|_window, cx| grid.read(cx).table_selection_config(cx));
        }
        vcx.run_until_parked();

        let (cell_selectable, row_header, selected_cell, shown_rows) = config;
        assert!(cell_selectable, "DataTable must enable cell_selectable");
        assert!(!row_header);
        assert_eq!(shown_rows, ORDERS_ROW_COUNT);
        assert_eq!(selected_cell, Some((0, 1)));
    }

    #[gpui::test]
    fn native_shortcuts_follow_the_active_tab_and_protect_edits(cx: &mut gpui::TestAppContext) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            #[cfg(target_os = "macos")]
            super::close_to_hide(window, cx, |_| {});
            WorkbenchApp::new(
                Arc::new(MockBackend::new()),
                DemoScene::DefaultData,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(8);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_grid()
                .is_none_or(|v| v.read(cx).is_loading())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let (grid, id) = vcx.update(|_, cx| {
            let ids = wb.read(cx).open_tab_ids();
            let sql = ids.iter().find(|id| id.starts_with("pg-sql-")).unwrap();
            let data = ids.iter().find(|id| id.starts_with("pg-data-")).unwrap();
            wb.update(cx, |app, cx| {
                app.select_tab(sql, cx);
                app.select_tab(data, cx);
            });
            (wb.read(cx).first_pg_grid().unwrap(), data.clone())
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("cmd-backspace");
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
        #[cfg(target_os = "macos")]
        assert!(!vcx.simulate_close());
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
        vcx.simulate_keystrokes("cmd-q");
        assert!(!vcx.update(|_, cx| wb.read(cx).is_quit_confirm_open()));
        vcx.simulate_keystrokes("cmd-q");
        assert!(vcx.update(|_, cx| wb.read(cx).is_quit_confirm_open()));
        vcx.simulate_keystrokes("escape");
        vcx.simulate_keystrokes("cmd-w");
        assert!(
            vcx.update(|_, cx| wb.read(cx).pending_guard_action().is_some()
                && wb.read(cx).open_tab_ids().contains(&id))
        );
        vcx.simulate_keystrokes("escape");
        vcx.simulate_keystrokes("cmd-backspace");
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        vcx.simulate_keystrokes("ctrl-tab");
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .active_tab_id()
                .is_some_and(|t| t.starts_with("pg-sql-"))
        }));
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.select_tab(&id, cx));
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 6, window, cx);
                g.set_inline_edit_text("{", window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("cmd-enter");
        assert!(vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));
        vcx.simulate_keystrokes("escape");
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 8, window, cx);
            })
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("shortcut save", window, cx);
            })
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("cmd-enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            grid.read(cx).has_dirty_changes(cx)
                || grid.read(cx).is_loading()
                || grid.read(cx).is_applying()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        assert_eq!(
            vcx.update(|_, cx| grid
                .read(cx)
                .build_effective_export_table_data(cx)
                .unwrap()
                .rows[0]
                .cells[7]
                .clone()),
            Some("shortcut save".into())
        );
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 2, window, cx);
                g.commit_inline_edit(window, cx);
            })
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
            Some((0, 3))
        );
        vcx.simulate_keystrokes("cmd-down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| wb.read(cx).pg_grids().len()), 2);
        let related = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
        assert_ne!(related, id);
        // No click on the destination grid should be necessary before switching back.
        vcx.simulate_keystrokes("ctrl-tab");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(id.as_str())));
        vcx.simulate_keystrokes("ctrl-tab");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(related.as_str())));
        let ctrl = gpui::Modifiers { control: true, ..Default::default() };
        vcx.simulate_modifiers_change(ctrl);
        vcx.simulate_keystrokes("ctrl-tab ctrl-tab escape");
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(related.as_str())));
        vcx.simulate_keystrokes("ctrl-tab");
        vcx.simulate_modifiers_change(gpui::Modifiers::default());
        vcx.simulate_keystrokes("escape");
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(id.as_str())));
    }

    #[gpui::test]
    fn workbench_quit_guard_opens_modal_when_dirty_and_cleans_disconnected_session(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DataInlineEdit, window, cx)
        });

        // Wait until mock bootstrap loads the orders grid and stages demo dirty edits
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut dirty = 0usize;
        while dirty == 0 && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            dirty = vcx.update(|_window, cx| wb.read(cx).total_dirty_count(cx));
        }
        vcx.run_until_parked();
        assert!(dirty > 0, "expected staged dirty edits in DataInlineEdit scene");

        // Requesting Cmd+Q quit must NOT quit; it must open the confirmation modal
        let deferred = vcx.update(|_window, cx| wb.update(cx, |app, cx| app.request_quit(cx)));
        assert!(deferred);
        assert!(vcx.update(|_window, cx| wb.read(cx).is_quit_confirm_open()));

        // Cancelling dismisses the modal cleanly
        vcx.update(|_window, cx| wb.update(cx, |app, cx| app.cancel_quit_confirm(cx)));
        assert!(!vcx.update(|_window, cx| wb.read(cx).is_quit_confirm_open()));

        // Auto-clean dropped session when CommandError { disconnected: true } arrives
        let sessions_before = vcx.update(|_window, cx| wb.read(cx).session_count());
        assert_eq!(sessions_before, 2);
        vcx.update(|_window, cx| {
            wb.update(cx, |app, cx| {
                app.handle_backend_error(
                    Some("conn-prof-shop-pg"),
                    CommandError::connection_closed(None, "서버 연결이 끊어졌습니다."),
                    cx,
                );
            });
        });
        assert_eq!(vcx.update(|_window, cx| wb.read(cx).session_count()), 1);
        assert!(vcx.update(|_window, cx| wb.read(cx).has_error_banner()));
    }

    #[gpui::test]
    fn sidebar_renders_root_and_folder_profiles_headlessly(cx: &mut gpui::TestAppContext) {
        use dbgate_gpui::ui::sidebar::ConnectionSidebar;

        cx.update(gpui_component::init);
        let (sb, vcx) = cx.add_window_view(ConnectionSidebar::new);
        let mk = |id: &str, name: &str, engine: EngineKind, folder_id: Option<&str>, prod: bool| {
            SavedProfile::from_core(
                SavedConnectionProfile {
                    id: id.into(),
                    name: name.into(),
                    engine,
                    host: "localhost".into(),
                    port: if engine == EngineKind::Postgres {
                        5432
                    } else {
                        6379
                    },
                    database: if engine == EngineKind::Postgres {
                        Some("app".into())
                    } else {
                        None
                    },
                    user: if engine == EngineKind::Postgres {
                        Some("postgres".into())
                    } else {
                        None
                    },
                    ssl_mode: None,
                    ssh_tunnel: None,
                    db: if engine == EngineKind::Redis {
                        Some(0)
                    } else {
                        None
                    },
                    username: None,
                    tls: None,
                    tls_verify: None,
                    ssl_certs: None,
                    folder_id: folder_id.map(str::to_owned),
                    sort_order: 0,
                    save_secrets: false,
                    has_saved_password: false,
                    has_saved_ssh_password: false,
                    has_saved_ssh_passphrase: false,
                    has_saved_client_key_password: false,
                    updated_at: 0,
                },
                Some(ProfileAppearance {
                    is_production: prod,
                    accent_hex: 0x52a8ff,
                }),
            )
        };
        vcx.update(|_window, cx| {
            sb.update(cx, |sb, cx| {
                sb.set_layout(
                    vec![SavedConnectionFolder {
                        id: "f1".into(),
                        name: "운영".into(),
                        collapsed: false,
                        sort_order: 0,
                        updated_at: 0,
                    }],
                    vec![
                        mk("root-p", "Root Postgres", EngineKind::Postgres, None, false),
                        mk(
                            "folder-p",
                            "Prod Redis",
                            EngineKind::Redis,
                            Some("f1"),
                            true,
                        ),
                    ],
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        let _ = HashMap::<String, String>::new();
    }

    // --- Configurable mock backend wrapper for deterministic async UI regression tests ---

    struct GateCompletionGuard {
        completed_normally: Arc<std::sync::atomic::AtomicBool>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        finished: bool,
    }

    impl GateCompletionGuard {
        fn finish(&mut self) {
            self.finished = true;
        }
    }

    impl Drop for GateCompletionGuard {
        fn drop(&mut self) {
            if self.finished {
                self.completed_normally
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            } else {
                self.cancelled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    struct AsyncGate {
        entered: Arc<tokio::sync::Notify>,
        entered_flag: Arc<std::sync::atomic::AtomicBool>,
        release: Arc<tokio::sync::Notify>,
        completed_normally: Arc<std::sync::atomic::AtomicBool>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    }

    impl AsyncGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entered: Arc::new(tokio::sync::Notify::new()),
                entered_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                release: Arc::new(tokio::sync::Notify::new()),
                completed_normally: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            })
        }

        /// Blocks until released and returns a completion guard that distinguishes normal
        /// completion (`finish()` called after `wait()` wakes) from drop/abort cancellation
        /// while suspended at the gate.
        #[must_use]
        async fn wait(&self) -> GateCompletionGuard {
            let mut guard = GateCompletionGuard {
                completed_normally: self.completed_normally.clone(),
                cancelled: self.cancelled.clone(),
                finished: false,
            };
            self.entered_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.entered.notify_one();
            self.release.notified().await;
            guard.finish();
            guard
        }

        fn wait_until_entered(&self, vcx: &mut gpui::VisualTestContext) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self
                .entered_flag
                .load(std::sync::atomic::Ordering::SeqCst)
                && Instant::now() < deadline
            {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                self.entered_flag.load(std::sync::atomic::Ordering::SeqCst),
                "timed out waiting for async backend task to enter gate"
            );
        }

        fn wait_until_completed(&self, vcx: &mut gpui::VisualTestContext) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self
                .completed_normally
                .load(std::sync::atomic::Ordering::SeqCst)
                && Instant::now() < deadline
            {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                self.completed_normally
                    .load(std::sync::atomic::Ordering::SeqCst),
                "timed out waiting for async backend task to finish normally"
            );
            assert!(
                !self.cancelled.load(std::sync::atomic::Ordering::SeqCst),
                "expected normal completion, not cancellation"
            );
        }

        fn wait_until_cancelled(&self, vcx: &mut gpui::VisualTestContext) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
                && Instant::now() < deadline
            {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                self.cancelled.load(std::sync::atomic::Ordering::SeqCst),
                "timed out waiting for suspended async backend task to abort/drop"
            );
            assert!(
                !self
                    .completed_normally
                    .load(std::sync::atomic::Ordering::SeqCst),
                "cancelled task must not report normal completion"
            );
        }

        fn release(&self) {
            self.release.notify_one();
        }
    }

    struct SlowRedisGetGate {
        key: String,
        gate: Arc<AsyncGate>,
    }

    enum RedisScanOutcome {
        Page(dbgate_gpui::backend::RedisScanPage),
        Err(CommandError),
        PassThrough,
    }

    struct RedisScanBehavior {
        gate: Option<Arc<AsyncGate>>,
        outcome: RedisScanOutcome,
    }

    struct TestBackendHarness {
        inner: MockBackend,
        executed_sql: std::sync::Mutex<Vec<String>>,
        executed_redis: std::sync::Mutex<Vec<String>>,
        apply_calls: std::sync::atomic::AtomicUsize,
        ddl_calls: std::sync::atomic::AtomicUsize,
        pg_load_calls: std::sync::atomic::AtomicUsize,
        refresh_calls: std::sync::atomic::AtomicUsize,
        redis_scan_calls: std::sync::atomic::AtomicUsize,
        redis_get_calls: std::sync::atomic::AtomicUsize,
        redis_mutate_calls: std::sync::atomic::AtomicUsize,
        apply_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
        apply_fail_once: std::sync::atomic::AtomicBool,
        pg_load_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
        pg_load_error_next: std::sync::Mutex<Option<CommandError>>,
        switch_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
        switch_fail_once: std::sync::atomic::AtomicBool,
        switch_error_next: std::sync::Mutex<Option<CommandError>>,
        redis_switch_partial_fail_to_db: std::sync::Mutex<Option<i64>>,
        sql_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
        sql_fail_next: std::sync::atomic::AtomicBool,
        redis_execute_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
        redis_partial_fail_to_db: std::sync::Mutex<Option<i64>>,
        redis_get_slow_key: std::sync::Mutex<Option<SlowRedisGetGate>>,
        redis_get_fail_once_key: std::sync::Mutex<Option<String>>,
        redis_scan_queue: std::sync::Mutex<std::collections::VecDeque<RedisScanBehavior>>,
        redis_mutate_gate: std::sync::Mutex<Option<Arc<AsyncGate>>>,
        redis_mutate_error_next: std::sync::Mutex<Option<CommandError>>,
        redis_mutate_reload_error_next: std::sync::Mutex<Option<CommandError>>,
        redis_mutate_missing_preview_next: std::sync::atomic::AtomicBool,
        redis_mutate_preview_override_next:
            std::sync::Mutex<Option<dbgate_gpui::backend::RedisKeyDetail>>,
        redis_truncated_key: std::sync::Mutex<Option<String>>,
        appearance_fail_once: std::sync::atomic::AtomicBool,
        delete_partial_fail_once: std::sync::atomic::AtomicBool,
        positional_row_ids: std::sync::atomic::AtomicBool,
        non_pk_mode: std::sync::atomic::AtomicBool,
        zero_row_bytes_truncated: std::sync::atomic::AtomicBool,
        fake_live_mode: std::sync::atomic::AtomicBool,
    }

    impl TestBackendHarness {
        fn new() -> Self {
            Self {
                inner: MockBackend::new(),
                executed_sql: std::sync::Mutex::new(Vec::new()),
                executed_redis: std::sync::Mutex::new(Vec::new()),
                apply_calls: std::sync::atomic::AtomicUsize::new(0),
                ddl_calls: std::sync::atomic::AtomicUsize::new(0),
                pg_load_calls: std::sync::atomic::AtomicUsize::new(0),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                redis_scan_calls: std::sync::atomic::AtomicUsize::new(0),
                redis_get_calls: std::sync::atomic::AtomicUsize::new(0),
                redis_mutate_calls: std::sync::atomic::AtomicUsize::new(0),
                apply_gate: std::sync::Mutex::new(None),
                apply_fail_once: std::sync::atomic::AtomicBool::new(false),
                pg_load_gate: std::sync::Mutex::new(None),
                pg_load_error_next: std::sync::Mutex::new(None),
                switch_gate: std::sync::Mutex::new(None),
                switch_fail_once: std::sync::atomic::AtomicBool::new(false),
                switch_error_next: std::sync::Mutex::new(None),
                redis_switch_partial_fail_to_db: std::sync::Mutex::new(None),
                sql_gate: std::sync::Mutex::new(None),
                sql_fail_next: std::sync::atomic::AtomicBool::new(false),
                redis_execute_gate: std::sync::Mutex::new(None),
                redis_partial_fail_to_db: std::sync::Mutex::new(None),
                redis_get_slow_key: std::sync::Mutex::new(None),
                redis_get_fail_once_key: std::sync::Mutex::new(None),
                redis_scan_queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
                redis_mutate_gate: std::sync::Mutex::new(None),
                redis_mutate_error_next: std::sync::Mutex::new(None),
                redis_mutate_reload_error_next: std::sync::Mutex::new(None),
                redis_mutate_missing_preview_next: std::sync::atomic::AtomicBool::new(false),
                redis_mutate_preview_override_next: std::sync::Mutex::new(None),
                redis_truncated_key: std::sync::Mutex::new(None),
                appearance_fail_once: std::sync::atomic::AtomicBool::new(false),
                delete_partial_fail_once: std::sync::atomic::AtomicBool::new(false),
                positional_row_ids: std::sync::atomic::AtomicBool::new(false),
                non_pk_mode: std::sync::atomic::AtomicBool::new(false),
                zero_row_bytes_truncated: std::sync::atomic::AtomicBool::new(false),
                fake_live_mode: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    #[async_trait::async_trait]
    impl DbGateBackend for TestBackendHarness {
        fn is_mock(&self) -> bool {
            !self
                .fake_live_mode
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn default_table_limit(&self) -> Option<usize> {
            Some(10)
        }

        async fn list_workspace_layout(
            &self,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::WorkspaceLayout> {
            self.inner.list_workspace_layout().await
        }

        async fn save_connection(
            &self,
            input: dbgate_gpui::backend::SaveConnectionInput,
        ) -> dbgate_gpui::backend::BackendResult<SavedProfile> {
            self.inner.save_connection(input).await
        }

        async fn delete_saved_connection(
            &self,
            profile_id: &str,
        ) -> dbgate_gpui::backend::BackendResult<()> {
            self.inner.delete_saved_connection(profile_id).await?;
            if self
                .delete_partial_fail_once
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CommandError::validation(
                    "연결 프로필과 자격 증명은 삭제되었지만 표시 설정(appearance.json) 정리에 실패했습니다.",
                    false,
                ));
            }
            Ok(())
        }

        async fn save_connection_folder(
            &self,
            input: dbgate_gpui::backend::SaveFolderInput,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::SavedFolder> {
            self.inner.save_connection_folder(input).await
        }

        async fn delete_connection_folder(
            &self,
            folder_id: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::WorkspaceLayout> {
            self.inner.delete_connection_folder(folder_id).await
        }

        async fn reorder_connections(
            &self,
            input: dbgate_gpui::backend::ReorderConnectionsInput,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::WorkspaceLayout> {
            self.inner.reorder_connections(input).await
        }

        async fn set_profile_appearance(
            &self,
            profile_id: &str,
            appearance: ProfileAppearance,
        ) -> dbgate_gpui::backend::BackendResult<()> {
            if self
                .appearance_fail_once
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CommandError::validation(
                    "표시 설정(appearance.json) 저장에 실패했습니다.",
                    false,
                ));
            }
            self.inner
                .set_profile_appearance(profile_id, appearance)
                .await
        }

        async fn connect(
            &self,
            input: ConnectInput,
            label: Option<String>,
            appearance: Option<ProfileAppearance>,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::ConnectSession> {
            self.inner.connect(input, label, appearance).await
        }

        async fn test_connection(
            &self,
            input: ConnectInput,
            profile_id: Option<&str>,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::TestConnectionResponse> {
            self.inner.test_connection(input, profile_id).await
        }

        async fn connect_saved_connection(
            &self,
            profile_id: &str,
            secrets: Option<dbgate_gpui::backend::ConnectSecretsOverride>,
            database_override: Option<&str>,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::ConnectSession> {
            self.inner
                .connect_saved_connection(profile_id, secrets, database_override)
                .await
        }

        async fn disconnect(&self, connection_id: &str) -> dbgate_gpui::backend::BackendResult<()> {
            self.inner.disconnect(connection_id).await
        }

        async fn disconnect_all(&self) -> dbgate_gpui::backend::BackendResult<()> {
            self.inner.disconnect_all().await
        }

        async fn refresh(
            &self,
            connection_id: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RefreshResponse> {
            self.refresh_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.refresh(connection_id).await
        }

        async fn switch_database(
            &self,
            connection_id: &str,
            database: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::ConnectSession> {
            let gate = self.switch_gate.lock().unwrap().take();
            let _gate_done = if let Some(gate) = gate {
                Some(gate.wait().await)
            } else {
                None
            };
            let partial_db = self.redis_switch_partial_fail_to_db.lock().unwrap().take();
            if let Some(next_db) = partial_db {
                let _ = self
                    .inner
                    .redis_execute(connection_id, &format!("SELECT {next_db}"))
                    .await;
                return Err(CommandError::redis_command(
                    Some("NOPERM".into()),
                    "NOPERM this user has no permissions to run the 'scan' command",
                ));
            }
            if let Some(err) = self.switch_error_next.lock().unwrap().take() {
                return Err(err);
            }
            if self
                .switch_fail_once
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CommandError::connection(
                    None,
                    "대상 데이터베이스 전환에 실패했습니다.",
                ));
            }
            self.inner.switch_database(connection_id, database).await
        }

        async fn execute(
            &self,
            connection_id: &str,
            sql: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgQueryResult> {
            self.executed_sql.lock().unwrap().push(sql.to_owned());
            let gate = self.sql_gate.lock().unwrap().take();
            let _gate_done = if let Some(gate) = gate {
                Some(gate.wait().await)
            } else {
                None
            };
            if self
                .sql_fail_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CommandError::sql(Some("42601".into()), "syntax error"));
            }
            self.inner.execute(connection_id, sql).await
        }

        async fn pg_get_ddl(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgDdl> {
            let n = self
                .ddl_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let mut ddl = self.inner.pg_get_ddl(connection_id, schema, table).await?;
            ddl.ddl = format!("-- revision {n}\n{}", ddl.ddl);
            Ok(ddl)
        }

        async fn pg_load_table_data(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
            options: PgTableQueryOptions,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgTableData> {
            self.pg_load_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let gate = self.pg_load_gate.lock().unwrap().take();
            let _gate_done = if let Some(gate) = gate {
                Some(gate.wait().await)
            } else {
                None
            };
            if let Some(err) = self.pg_load_error_next.lock().unwrap().take() {
                return Err(err);
            }
            let mut data = self
                .inner
                .pg_load_table_data(connection_id, schema, table, options)
                .await?;
            if self
                .zero_row_bytes_truncated
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                data.rows.clear();
                data.total_rows = None;
                data.has_more = false;
                data.truncated = true;
                data.truncation_reason = Some(TruncationReason::Bytes);
                return Ok(data);
            }
            if self
                .non_pk_mode
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                data.identity_mode = PgIdentityMode::Ctid;
                for (ix, row) in data.rows.iter_mut().enumerate() {
                    row.row_id = ix.to_string();
                    row.identity = PgRowIdentity::Ctid {
                        ctid: format!("(0,{})", ix + 1),
                    };
                }
            } else if self
                .positional_row_ids
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                // Reassign positional 0..N row_ids on every load/re-sort to verify stable PK keying.
                for (ix, row) in data.rows.iter_mut().enumerate() {
                    row.row_id = ix.to_string();
                }
            }
            Ok(data)
        }

        async fn pg_apply_table_changes(
            &self,
            connection_id: &str,
            changes: PgTableChangesInput,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::PgApplyResult> {
            self.apply_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let gate = self.apply_gate.lock().unwrap().take();
            let _gate_done = if let Some(gate) = gate {
                Some(gate.wait().await)
            } else {
                None
            };
            if self
                .apply_fail_once
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CommandError::sql(
                    Some("40001".into()),
                    "serialization failure",
                ));
            }
            self.inner
                .pg_apply_table_changes(connection_id, changes)
                .await
        }

        async fn redis_scan(
            &self,
            connection_id: &str,
            pattern: Option<&str>,
            cursor: Option<u64>,
            count: Option<usize>,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisScanPage> {
            self.redis_scan_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let queued = self.redis_scan_queue.lock().unwrap().pop_front();
            if let Some(behavior) = queued {
                let _gate_done = if let Some(gate) = behavior.gate {
                    Some(gate.wait().await)
                } else {
                    None
                };
                return match behavior.outcome {
                    RedisScanOutcome::Page(page) => Ok(page),
                    RedisScanOutcome::Err(err) => Err(err),
                    RedisScanOutcome::PassThrough => {
                        self.inner
                            .redis_scan(connection_id, pattern, cursor, count)
                            .await
                    }
                };
            }
            self.inner
                .redis_scan(connection_id, pattern, cursor, count)
                .await
        }

        async fn redis_get(
            &self,
            connection_id: &str,
            key: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisKeyDetail> {
            self.redis_get_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let slow_gate = {
                let mut guard = self.redis_get_slow_key.lock().unwrap();
                if guard.as_ref().is_some_and(|g| g.key == key) {
                    guard.take()
                } else {
                    None
                }
            };
            let _gate_done = if let Some(slow) = slow_gate {
                Some(slow.gate.wait().await)
            } else {
                None
            };
            let fail_this_key = {
                let mut guard = self.redis_get_fail_once_key.lock().unwrap();
                if guard.as_deref() == Some(key) {
                    guard.take();
                    true
                } else {
                    false
                }
            };
            if fail_this_key {
                return Err(CommandError::redis_command(
                    Some("ERR".into()),
                    format!("ERR simulated key load failure for {key}"),
                ));
            }
            let mut detail = self.inner.redis_get(connection_id, key).await?;
            if self
                .redis_truncated_key
                .lock()
                .unwrap()
                .as_deref()
                == Some(key)
            {
                detail.truncated = true;
                detail.truncation_reason = Some(TruncationReason::Bytes);
            }
            Ok(detail)
        }

        async fn redis_mutate_key(
            &self,
            connection_id: &str,
            mutation: RedisKeyMutationInput,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisKeyDetail> {
            self.redis_mutate_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let gate = self.redis_mutate_gate.lock().unwrap().take();
            let _gate_done = if let Some(gate) = gate {
                Some(gate.wait().await)
            } else {
                None
            };
            if let Some(err) = self.redis_mutate_error_next.lock().unwrap().take() {
                return Err(err);
            }
            self.inner.redis_mutate_key(connection_id, mutation).await
        }

        async fn redis_mutate_key_outcome_in_db(
            &self,
            connection_id: &str,
            _expected_db: Option<i64>,
            mutation: RedisKeyMutationInput,
        ) -> dbgate_gpui::backend::BackendResult<RedisMutationResult> {
            let detail = self.redis_mutate_key(connection_id, mutation).await?;
            if let Some(reload_err) = self.redis_mutate_reload_error_next.lock().unwrap().take() {
                return Ok(RedisMutationResult {
                    preview: None,
                    reload_error: Some(reload_err),
                });
            }
            if self
                .redis_mutate_missing_preview_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(RedisMutationResult {
                    preview: None,
                    reload_error: None,
                });
            }
            if let Some(override_detail) = self
                .redis_mutate_preview_override_next
                .lock()
                .unwrap()
                .take()
            {
                return Ok(RedisMutationResult {
                    preview: Some(override_detail),
                    reload_error: None,
                });
            }
            Ok(RedisMutationResult {
                preview: Some(detail),
                reload_error: None,
            })
        }

        async fn redis_execute(
            &self,
            connection_id: &str,
            command: &str,
        ) -> dbgate_gpui::backend::BackendResult<dbgate_gpui::backend::RedisCommandOutput> {
            self.executed_redis
                .lock()
                .unwrap()
                .push(command.to_owned());
            let gate = self.redis_execute_gate.lock().unwrap().take();
            let _gate_done = if let Some(gate) = gate {
                Some(gate.wait().await)
            } else {
                None
            };
            let partial_db = self.redis_partial_fail_to_db.lock().unwrap().take();
            if let Some(next_db) = partial_db {
                // Simulate a multi-line script whose earlier SELECT succeeded on Redis
                // before a subsequent command returned a Redis command error.
                let _ = self
                    .inner
                    .redis_execute(connection_id, &format!("SELECT {next_db}"))
                    .await;
                return Err(CommandError::redis_command(
                    Some("ERR".into()),
                    "ERR unknown command 'BADCMD'",
                ));
            }
            self.inner.redis_execute(connection_id, command).await
        }

        async fn redis_current_db(
            &self,
            connection_id: &str,
        ) -> dbgate_gpui::backend::BackendResult<i64> {
            self.inner.redis_current_db(connection_id).await
        }
    }

    #[test]
    fn stable_row_edit_key_avoids_composite_pk_and_positional_row_id_collisions() {
        let comp_a = PgDataRow {
            row_id: "0".into(),
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["a;b".into(), "c".into()],
            },
            cells: vec![Some("a;b".into()), Some("c".into())],
        };
        let comp_b = PgDataRow {
            row_id: "0".into(),
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["a".into(), "b;c".into()],
            },
            cells: vec![Some("a".into()), Some("b;c".into())],
        };
        assert_ne!(stable_row_edit_key(&comp_a), stable_row_edit_key(&comp_b));

        // Simulate edit row A -> reverse sort (positional row_id "0" reused for B!) -> delete B
        let cols = vec![
            PgColumnMeta {
                name: "id".into(),
                type_name: "integer".into(),
                type_oid: 23,
                nullable: false,
                has_default: false,
                is_primary_key: true,
                is_foreign_key: false,
                is_generated: false,
                is_identity: false,
                editable: false,
            },
            PgColumnMeta {
                name: "label".into(),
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
        ];
        let row_a = PgDataRow {
            row_id: "0".into(),
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["101".into()],
            },
            cells: vec![Some("101".into()), Some("alpha".into())],
        };
        let row_b_after_reverse_sort = PgDataRow {
            row_id: "0".into(),
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["202".into()],
            },
            cells: vec![Some("202".into()), Some("beta".into())],
        };
        let row_a_after_reverse_sort = PgDataRow {
            row_id: "1".into(),
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["101".into()],
            },
            cells: vec![Some("101".into()), Some("alpha".into())],
        };

        let key_a = stable_row_edit_key(&row_a);
        let key_b = stable_row_edit_key(&row_b_after_reverse_sort);
        assert_ne!(key_a, key_b);

        let mut snapshots = HashMap::new();
        snapshots.insert(key_a.clone(), row_a);
        let mut updates: BTreeMap<String, BTreeMap<String, PgCellValue>> = BTreeMap::new();
        updates.entry(key_a).or_default().insert(
            "label".into(),
            PgCellValue::Value {
                value: "alpha-edited".into(),
            },
        );

        snapshots.insert(key_b.clone(), row_b_after_reverse_sort.clone());
        let mut deletes = HashSet::new();
        deletes.insert(key_b);

        let changes = build_pg_table_changes_input(
            "public",
            "items",
            PgIdentityMode::PrimaryKey,
            &cols,
            &[row_b_after_reverse_sort, row_a_after_reverse_sort],
            &snapshots,
            &updates,
            &deletes,
            &[],
        );
        assert_eq!(changes.updates.len(), 1);
        assert_eq!(
            changes.updates[0].identity,
            PgRowIdentity::PrimaryKey {
                values: vec!["101".into()]
            }
        );
        assert_eq!(changes.deletes.len(), 1);
        assert_eq!(
            changes.deletes[0].identity,
            PgRowIdentity::PrimaryKey {
                values: vec!["202".into()]
            }
        );
    }

    #[gpui::test]
    fn pg_data_grid_preserves_distinct_pk_edits_across_reverse_sort_and_blocks_non_pk_resort(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        harness
            .positional_row_ids
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3 == 0)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Row 0 in default order is PK 90421 (with positional row_id "0"). Edit its memo cell.
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("edited-90421", window, cx);
                g.commit_inline_edit(window, cx);
            });
        });

        // Reverse sort by id ascending: row 0 now has a completely different PK (lowest id)
        // while reusing positional row_id "0"!
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.apply_column_sort("id".into(), Some(PgSortDirection::Asc), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Mark new row 0 (different PK) for delete and verify updates/deletes target distinct PKs.
        let preview = vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.toggle_row_delete_at(0, window, cx);
                g.build_pending_changes_preview(cx)
            })
        });
        assert_eq!(preview.updates.len(), 1);
        assert_eq!(
            preview.updates[0].identity,
            PgRowIdentity::PrimaryKey {
                values: vec!["90421".into()]
            }
        );
        assert_eq!(preview.deletes.len(), 1);
        assert_ne!(preview.deletes[0].identity, preview.updates[0].identity);

        // Verify non-PK (Ctid) table blocks re-sort when unsaved changes exist.
        let harness_ctid = Arc::new(TestBackendHarness::new());
        harness_ctid
            .non_pk_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend_ctid: Arc<dyn DbGateBackend> = harness_ctid;
        let (ctid_grid, vcx2) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend_ctid,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx2.update(|_, cx| ctid_grid.read(cx).table_selection_config(cx).3 == 0)
            && Instant::now() < deadline
        {
            vcx2.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx2.update(|window, cx| {
            ctid_grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("ctid-unsaved", window, cx);
                g.commit_inline_edit(window, cx);
                g.apply_column_sort("id".into(), Some(PgSortDirection::Asc), window, cx);
            });
        });
        let err_msg = vcx2.update(|_, cx| ctid_grid.read(cx).error_message().map(str::to_owned));
        assert!(
            err_msg.as_deref().is_some_and(|m| m.contains("기본 키(PK)")),
            "expected non-PK dirty sort guard error, got {err_msg:?}"
        );
    }

    #[gpui::test]
    fn sql_editor_and_redis_console_execute_selected_text_first_with_korean_and_emoji(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_sql_editor::PgSqlEditorView;
        use dbgate_gpui::ui::redis_browser::{RedisBrowserView, RedisViewMode};
        use gpui::EntityInputHandler as _;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        harness
            .fake_live_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        // 1. SQL editor: select safe statement containing Korean & 4-byte emoji surrounded by destructive SQL
        let (sql_view, vcx) = cx.add_window_view(|window, cx| {
            PgSqlEditorView::new(
                backend.clone(),
                "conn-prof-shop-pg".into(),
                "Shop / commerce".into(),
                false,
                window,
                cx,
            )
        });

        let doc = "DELETE FROM public.orders;\n-- 한글 🚀 주석\nSELECT '한글 🎉 결과' AS note;\nDROP TABLE public.orders;";
        let target_stmt = "SELECT '한글 🎉 결과' AS note;";
        let start_byte = doc.find(target_stmt).unwrap();
        let end_byte = start_byte + target_stmt.len();

        // Test UTF-8 selection range
        vcx.update(|window, cx| {
            let ed = sql_view.read(cx).sql_editor_state();
            ed.update(cx, |s, cx| {
                s.set_value(doc, window, cx);
                s.set_selected_range(start_byte..end_byte, cx);
            });
            sql_view.update(cx, |v, cx| v.execute_sql(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while harness.executed_sql.lock().unwrap().is_empty() && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(harness.executed_sql.lock().unwrap().as_slice(), &[target_stmt]);

        // Test UTF-16 selection range (matching macOS NSTextInputClient with 4-byte emoji surrogate pairs before selection)
        let start_utf16 = doc[..start_byte].encode_utf16().count();
        let end_utf16 = doc[..end_byte].encode_utf16().count();
        vcx.update(|window, cx| {
            let ed = sql_view.read(cx).sql_editor_state();
            ed.update(cx, |s, cx| {
                s.set_selected_text_range(start_utf16..end_utf16, window, cx);
            });
            assert_eq!(sql_view.read(cx).active_sql_to_execute(cx), target_stmt);
        });

        // Whitespace-only selection falls back to full buffer
        let ws_doc = "   \nSELECT 1;";
        vcx.update(|window, cx| {
            let ed = sql_view.read(cx).sql_editor_state();
            ed.update(cx, |s, cx| {
                s.set_value(ws_doc, window, cx);
                s.set_selected_range(0..4, cx);
            });
            assert_eq!(sql_view.read(cx).active_sql_to_execute(cx), ws_doc);
        });

        // 2. Redis console: select safe command with Korean & emoji surrounded by FLUSHALL / DEL
        let (rd_view, vcx_rd) = cx.add_window_view(|window, cx| {
            RedisBrowserView::new(
                backend,
                "conn-prof-cache-redis".into(),
                0,
                (0..16).collect(),
                RedisViewMode::Console,
                None,
                window,
                cx,
            )
        });
        let rd_doc = "FLUSHALL\n# 한글 🔥 메모\nGET key:한글:🚀\nDEL critical:key";
        let rd_target = "GET key:한글:🚀";
        let r_start = rd_doc.find(rd_target).unwrap();
        let r_end = r_start + rd_target.len();
        vcx_rd.update(|window, cx| {
            let ta = rd_view.read(cx).console_input_state();
            ta.update(cx, |s, cx| {
                s.set_value(rd_doc, window, cx);
                s.set_selected_range(r_start..r_end, cx);
            });
            rd_view.update(cx, |v, cx| v.execute_console(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while harness.executed_redis.lock().unwrap().is_empty() && Instant::now() < deadline {
            vcx_rd.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx_rd.run_until_parked();
        assert_eq!(
            harness.executed_redis.lock().unwrap().as_slice(),
            &[rd_target]
        );
    }

    #[gpui::test]
    fn redis_cross_tab_db_switch_and_console_select_synchronize_sibling_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Open a second Redis console tab on the same connection
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
            });
        });
        vcx.run_until_parked();
        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        assert_eq!(views.len(), 2);
        let browser_tab = views[0].clone();
        let console_tab = views[1].clone();

        // 1. Direct switch_db on browser tab to DB 12 (>= 8) must sync sibling console tab via SessionUpdated
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| v.switch_db(12, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| console_tab.read(cx).current_db() != 12)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 12);
        assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 12);
        assert!(vcx.update(|_, cx| browser_tab.read(cx).databases().contains(&15)));

        // 2. Running SELECT 14 in Console tab must synchronize sibling Key Browser tab to DB 14
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 14", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).current_db() != 14)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 14);
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 14);
    }

    #[gpui::test]
    fn database_switch_locks_connection_immediately_clears_sql_results_and_drops_stale_responses(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::SqlEditor, window, cx)
        });

        // Wait for initial mock bootstrap & SQL execution to complete
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_sql_editor()
                .is_none_or(|ed| !ed.read(cx).has_result())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let sql_ed = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());
        assert!(vcx.update(|_, cx| sql_ed.read(cx).has_result()));

        // Gate the next SQL execution and DB switch
        let sql_gate = AsyncGate::new();
        let switch_gate = AsyncGate::new();
        *harness.sql_gate.lock().unwrap() = Some(sql_gate.clone());
        *harness.switch_gate.lock().unwrap() = Some(switch_gate.clone());

        // Start slow query Q1 -> previous result must be cleared immediately on start
        vcx.update(|window, cx| {
            sql_ed.update(cx, |ed, cx| ed.set_sql_and_run("SELECT 1", window, cx));
        });
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));
        sql_gate.wait_until_entered(vcx);

        // Initiate DB switch BEFORE Q1 settles -> switching lock engages synchronously!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                let deferred = app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "warehouse".into(),
                    window,
                    cx,
                );
                assert!(!deferred);
            });
        });
        assert!(vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
        assert!(vcx.update(|_, cx| sql_ed.read(cx).is_db_switching()));
        switch_gate.wait_until_entered(vcx);

        // Attempting to execute SQL while switching must be ignored
        let count_before_blocked = harness.executed_sql.lock().unwrap().len();
        vcx.update(|window, cx| {
            sql_ed.update(cx, |ed, cx| ed.execute_sql(window, cx));
        });
        assert_eq!(
            harness.executed_sql.lock().unwrap().len(),
            count_before_blocked
        );

        // Release stale Q1 while DB switch is in flight -> wait until backend completes AND
        // GPUI processes the settled response, confirming it was discarded!
        let settled_before = vcx.update(|_, cx| sql_ed.read(cx).settled_response_count());
        sql_gate.release();
        sql_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sql_ed.read(cx).settled_response_count()) <= settled_before
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            vcx.update(|_, cx| sql_ed.read(cx).settled_response_count()) > settled_before,
            "stale Q1 response must actually settle in PgSqlEditorView before asserting discard"
        );
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));

        // Release DB switch -> connection unlocks and stale results remain cleared
        switch_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).is_db_switching()));
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));

        // Run a valid query then a failing query -> failing query must clear previous result
        vcx.update(|window, cx| {
            sql_ed.update(cx, |ed, cx| ed.set_sql_and_run("SELECT 2", window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !sql_ed.read(cx).has_result()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| sql_ed.read(cx).has_result()));

        harness
            .sql_fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            sql_ed.update(cx, |ed, cx| ed.set_sql_and_run("SELECT BAD", window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !wb.read(cx).has_error_banner()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));
    }

    #[gpui::test]
    fn pg_data_grid_rejects_duplicate_apply_and_resets_applying_on_error_and_success(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3 == 0)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Stage one edit
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("apply-guard-memo", window, cx);
                g.commit_inline_edit(window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

        // Gate first apply and force it to return Err
        let gate1 = AsyncGate::new();
        *harness.apply_gate.lock().unwrap() = Some(gate1.clone());
        harness
            .apply_fail_once
            .store(true, std::sync::atomic::Ordering::SeqCst);

        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.apply_changes(window, cx);
                // Second invocation while in flight must be ignored
                g.apply_changes(window, cx);
                // Discard while applying must also be ignored
                g.discard_changes(cx);
            });
        });
        assert!(vcx.update(|_, cx| grid.read(cx).is_applying()));
        gate1.wait_until_entered(vcx);
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Release first apply -> Err resets applying=false and preserves dirty edit for retry
        gate1.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_applying()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| grid.read(cx).is_applying()));
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

        // Retry apply -> Ok resets applying=false and clears submitted change
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_applying() || grid.read(cx).dirty_count(cx) > 0)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| grid.read(cx).is_applying()));
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            2
        );
    }

    #[gpui::test]
    fn unified_unsaved_guard_detects_active_inline_cell_and_redis_drafts_across_all_transitions(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_grid()
                .is_none_or(|g| g.read(cx).table_selection_config(cx).3 == 0)
                || wb.read(cx).redis_views().is_empty()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
        let pg_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

        // Start inline editing a cell and type a new value WITHOUT committing via Enter
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("uncommitted-cell-draft", window, cx);
            });
        });
        assert!(vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

        // Guard blocks CloseTab, Disconnect, SwitchDatabase, and Quit
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&pg_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: pg_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);

                assert!(app.request_disconnect_session("conn-prof-shop-pg", cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::Disconnect {
                        connection_id: "conn-prof-shop-pg".into()
                    })
                );
                app.cancel_pending_guard(cx);

                assert!(app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "warehouse".into(),
                    window,
                    cx,
                ));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::SwitchDatabase {
                        connection_id: "conn-prof-shop-pg".into(),
                        database: "warehouse".into(),
                    })
                );
                app.cancel_pending_guard(cx);

                assert!(app.request_quit(cx));
                assert_eq!(app.pending_guard_action(), Some(&PendingGuardAction::Quit));
                app.cancel_pending_guard(cx);
            });
        });

        // Clear PG inline edit so only Redis drafts are tested next
        vcx.update(|_, cx| {
            grid.update(cx, |g, cx| g.discard_changes(cx));
        });
        assert_eq!(vcx.update(|_, cx| wb.read(cx).total_dirty_count(cx)), 0);

        // Test Redis String draft dirty detection and guards
        let redis_view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            redis_view
                .read(cx)
                .key_detail()
                .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.set_string_editor_text("unsaved-redis-string", window, cx);
            });
        });
        assert!(vcx.update(|_, cx| redis_view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).total_dirty_count(cx)), 1);

        let redis_tab_id = vcx.update(|_, cx| {
            wb.read(cx)
                .open_tab_ids()
                .into_iter()
                .find(|id| id.starts_with("redis-"))
                .unwrap()
        });
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert!(matches!(
                    app.pending_guard_action(),
                    Some(PendingGuardAction::CloseTab { .. })
                ));
                app.cancel_pending_guard(cx);

                assert!(app.request_disconnect_session("conn-prof-cache-redis", cx));
                assert!(matches!(
                    app.pending_guard_action(),
                    Some(PendingGuardAction::Disconnect { .. })
                ));
                app.cancel_pending_guard(cx);

                assert!(app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "3".into(),
                    window,
                    cx,
                ));
                assert!(matches!(
                    app.pending_guard_action(),
                    Some(PendingGuardAction::SwitchDatabase { .. })
                ));
                app.cancel_pending_guard(cx);

                assert!(app.request_quit(cx));
                assert_eq!(app.pending_guard_action(), Some(&PendingGuardAction::Quit));
                app.cancel_pending_guard(cx);
            });
        });

        // Also test Hash collection draft dirty detection (confirming the local key-switch guard)
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
                assert_eq!(
                    v.pending_local_action(),
                    Some(&dbgate_gpui::ui::redis_browser::PendingRedisLocalAction::SelectKey(
                        "session:user:1042".into()
                    ))
                );
                v.confirm_pending_local_action(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            redis_view
                .read(cx)
                .key_detail()
                .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| redis_view.read(cx).has_unsaved_draft(cx)));
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("draft_field"), Some("draft_val"), window, cx);
            });
        });
        assert!(vcx.update(|_, cx| redis_view.read(cx).has_unsaved_draft(cx)));
    }

    #[gpui::test]
    fn sql_editor_tab_preserved_on_disconnect_and_rebinds_without_auto_run(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::SqlEditor, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().is_none())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let sql_ed = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());
        let custom_sql = "SELECT '보존되어야 하는 사용자 SQL' AS preserved;";
        vcx.update(|window, cx| {
            let state = sql_ed.read(cx).sql_editor_state();
            state.update(cx, |s, cx| s.set_value(custom_sql, window, cx));
        });

        // Simulate backend disconnect error
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                app.handle_backend_error(
                    Some("conn-prof-shop-pg"),
                    CommandError::connection_closed(None, "connection lost"),
                    cx,
                );
            });
        });

        // Dead session removed, PG data grid closed, but SQL editor tab & text are preserved and marked disconnected!
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 1);
        assert!(vcx.update(|_, cx| wb.read(cx).first_pg_grid().is_none()));
        let preserved = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());
        assert!(vcx.update(|_, cx| preserved.read(cx).is_disconnected()));
        assert_eq!(vcx.update(|_, cx| preserved.read(cx).sql_text(cx)), custom_sql);

        // Executing while disconnected must do nothing
        let count_before = harness.executed_sql.lock().unwrap().len();
        vcx.update(|window, cx| {
            preserved.update(cx, |ed, cx| ed.execute_sql(window, cx));
        });
        assert_eq!(harness.executed_sql.lock().unwrap().len(), count_before);

        // Reconnect session -> preserved SQL tab rebinds without auto-running!
        let reconnected_info = ConnectionInfo {
            host: "shop-db.prod.internal".into(),
            port: 5432,
            database: "commerce".into(),
            user: "commerce_admin".into(),
            ssl_mode: "verify-full".into(),
            ssl_active: true,
            server_version: "16.4".into(),
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let reconnected_endpoint = ConnectionEndpoint::from_pg_info(&reconnected_info);
        let reconnected = dbgate_gpui::backend::ConnectSession::Postgres {
            connection_id: "conn-prof-shop-pg-reconnected".into(),
            profile_id: Some("prof-shop-pg".into()),
            profile_name: "Shop".into(),
            is_production: true,
            accent_hex: 0x52a8ff,
            endpoint: reconnected_endpoint,
            reconnect_required: false,
            info: reconnected_info,
            relations: vec![],
            databases: vec!["commerce".into()],
        };
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(reconnected, window, cx);
            });
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| preserved.read(cx).is_disconnected()));
        assert_eq!(vcx.update(|_, cx| preserved.read(cx).sql_text(cx)), custom_sql);
        assert_eq!(
            harness.executed_sql.lock().unwrap().len(),
            count_before,
            "reconnecting must never auto-execute preserved SQL"
        );
    }

    #[gpui::test]
    fn redis_ttl_and_persist_preserve_string_draft_and_drop_stale_key_responses(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::{RedisBrowserView, RedisViewMode};

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        let (view, vcx) = cx.add_window_view(|window, cx| {
            RedisBrowserView::new(
                backend,
                "conn-prof-cache-redis".into(),
                0,
                (0..16).collect(),
                RedisViewMode::KeyBrowser,
                Some("rate:api:checkout".into()),
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx)
                .key_detail()
                .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // User edits String value without clicking Save
        let unsaved_draft = "9999-unsaved-한글-draft";
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_string_editor_text(unsaved_draft, window, cx));
        });
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

        // Applying TTL updates ttl_seconds without overwriting unsaved String draft
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 321, window, cx)
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).key_detail().and_then(|d| d.ttl_seconds) != Some(321))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| view.read(cx).string_editor_text(cx)), unsaved_draft);
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

        // Applying PERSIST (-1) clears ttl_seconds without overwriting unsaved String draft
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), -1, window, cx)
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).key_detail().and_then(|d| d.ttl_seconds).is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| view.read(cx).string_editor_text(cx)), unsaved_draft);

        // Discard string draft cleanly so we can test genuine in-flight key A -> unloaded key B switch
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });

        // Stale redis_get guard: keep key A genuinely in flight while switching to a DIFFERENT
        // unloaded key B, then release key A and assert loading_detail settles to false on key B.
        let slow_gate = AsyncGate::new();
        *harness.redis_get_slow_key.lock().unwrap() = Some(SlowRedisGetGate {
            key: "session:user:1042".into(),
            gate: slow_gate.clone(),
        });

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).is_loading_detail()));

        // Wait until key A's request has actually entered the backend gate
        slow_gate.wait_until_entered(vcx);

        // Now switch to a completely different, previously unloaded key B while key A is in flight
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("leaderboard:daily".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "leaderboard:daily")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !vcx.update(|_, cx| view.read(cx).is_loading_detail()),
            "key B load must clear loading_detail cleanly"
        );

        // Release slow key A response -> wait until backend completes AND GPUI processes the
        // settled response so we genuinely verify it was discarded without clobbering key B!
        let settled_before = vcx.update(|_, cx| view.read(cx).settled_key_load_count());
        slow_gate.release();
        slow_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).settled_key_load_count()) <= settled_before
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            vcx.update(|_, cx| view.read(cx).settled_key_load_count()) > settled_before,
            "stale key A load must settle in RedisBrowserView before asserting discard"
        );
        assert!(
            !vcx.update(|_, cx| view.read(cx).is_loading_detail()),
            "discarding stale key A response must never leave loading_detail stuck true"
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).selected_key().map(str::to_owned)),
            Some("leaderboard:daily".into())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).key_detail().map(|d| d.key.clone())),
            Some("leaderboard:daily".into())
        );
    }

    #[gpui::test]
    fn profile_deletion_requires_explicit_confirmation_modal(cx: &mut gpui::TestAppContext) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).profiles().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let initial_count = vcx.update(|_, cx| wb.read(cx).profiles().len());
        let target = vcx.update(|_, cx| wb.read(cx).profiles()[0].clone());
        assert!(target.is_production);

        // Requesting deletion opens confirmation modal without deleting yet
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| app.request_delete_profile(target.clone(), cx));
        });
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).pending_delete_profile().map(|p| p.id().to_owned())),
            Some(target.id().to_owned())
        );
        assert_eq!(vcx.update(|_, cx| wb.read(cx).profiles().len()), initial_count);

        // Cancelling keeps the profile intact
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| app.cancel_delete_profile(cx));
        });
        assert!(vcx.update(|_, cx| wb.read(cx).pending_delete_profile().is_none()));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).profiles().len()), initial_count);

        // Confirming actually deletes the profile
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.request_delete_profile(target.clone(), cx);
                app.confirm_delete_profile(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).profiles().len() == initial_count)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).profiles().len()),
            initial_count - 1
        );
    }

    #[gpui::test]
    fn connect_modal_preserves_none_database_on_edit_and_whitespace_secrets(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::PostgresConnectInput;
        use dbgate_gpui::ui::connect_modal::{
            ConnectModal, initial_database_input_value, non_empty_secret,
        };

        // Pure helper checks
        assert_eq!(initial_database_input_value(None), "postgres");
        assert_eq!(non_empty_secret(""), None);
        assert_eq!(non_empty_secret("  "), Some("  ".into()));
        assert_eq!(non_empty_secret(" lead trail "), Some(" lead trail ".into()));

        // Whitespace-padded secrets preserved verbatim across all secret fields
        let secret_form = ConnectFormData {
            uri: None,
            editing_profile_id: None,
            name: "Whitespace Secret PG".into(),
            engine: EngineKind::Postgres,
            host: "127.0.0.1".into(),
            port: "5432".into(),
            database: String::new(),
            pg_user: "postgres".into(),
            redis_db: "0".into(),
            redis_username: String::new(),
            password: "  pw with spaces  ".into(),
            folder_id: None,
            is_production: false,
            accent_hex: 0x74baff,
            save_secrets: false,
            ssl_mode: "require".into(),
            redis_tls: false,
            redis_tls_verify: true,
            ca_cert_path: "/tmp/ca.pem".into(),
            client_cert_path: "/tmp/cert.pem".into(),
            client_key_path: "/tmp/key.pem".into(),
            client_key_password: "  key-pass\t".into(),
            ssh_enabled: true,
            ssh_host: "bastion.local".into(),
            ssh_port: "22".into(),
            ssh_user: "ubuntu".into(),
            ssh_auth_mode: SshAuthMode::Password,
            ssh_private_key_path: "~/.ssh/id_ed25519".into(),
            ssh_password: " ssh-pass ".into(),
            ssh_passphrase: "   ".into(),
            ssh_strict_host_key: true,
        };

        match build_connect_input(&secret_form).expect("valid form") {
            ConnectInput::Postgres(PostgresConnectInput::Params {
                database,
                password,
                ssh_tunnel,
                ssl_certs,
                ..
            }) => {
                assert_eq!(database, None);
                assert_eq!(password.as_deref(), Some("  pw with spaces  "));
                let ssh = ssh_tunnel.expect("ssh tunnel");
                assert_eq!(ssh.password.as_deref(), Some(" ssh-pass "));
                assert_eq!(ssh.passphrase.as_deref(), Some("   "));
                let certs = ssl_certs.expect("ssl certs");
                assert_eq!(certs.client_key_password.as_deref(), Some("  key-pass\t"));
            }
            _ => panic!("expected Postgres Params"),
        }

        let ov = build_connect_secrets_override(&secret_form).expect("secrets override");
        assert_eq!(ov.password.as_deref(), Some("  pw with spaces  "));
        assert_eq!(ov.ssh_password.as_deref(), Some(" ssh-pass "));
        assert_eq!(ov.ssh_passphrase.as_deref(), Some("   "));
        assert_eq!(ov.client_key_password.as_deref(), Some("  key-pass\t"));

        // Editing an existing PG profile with database: None must NOT default to "postgres"
        let profile_none_db = SavedProfile::from_core(
            SavedConnectionProfile {
                id: "prof-none-db".into(),
                name: "Default Server DB".into(),
                engine: EngineKind::Postgres,
                host: "db.local".into(),
                port: 5432,
                database: None,
                user: Some("alice".into()),
                ssl_mode: Some("prefer".into()),
                ssh_tunnel: None,
                db: None,
                username: None,
                tls: None,
                tls_verify: None,
                ssl_certs: None,
                folder_id: None,
                sort_order: 0,
                save_secrets: true,
                has_saved_password: true,
                has_saved_ssh_password: false,
                has_saved_ssh_passphrase: false,
                has_saved_client_key_password: false,
                updated_at: 0,
            },
            None,
        );
        assert_eq!(initial_database_input_value(Some(&profile_none_db)), "");

        cx.update(gpui_component::init);
        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (edit_modal, vcx) = cx.add_window_view(|window, cx| {
            ConnectModal::new(
                backend.clone(),
                vec![],
                Some(profile_none_db),
                window,
                cx,
            )
        });
        let edit_form = vcx.update(|_, cx| edit_modal.read(cx).current_form_data(cx));
        assert_eq!(edit_form.database, "");
        let save_in = build_save_connection_input(&edit_form).expect("valid edit save");
        match save_in.connect_input {
            ConnectInput::Postgres(PostgresConnectInput::Params { database, .. }) => {
                assert_eq!(database, None, "editing database: None profile must preserve None");
            }
            _ => panic!("expected Postgres Params"),
        }

        let (new_modal, vcx_new) = cx.add_window_view(|window, cx| {
            ConnectModal::new(backend, vec![], None, window, cx)
        });
        let new_form = vcx_new.update(|_, cx| new_modal.read(cx).current_form_data(cx));
        assert_eq!(new_form.database, "postgres");
    }

    #[gpui::test]
    fn pg_data_grid_ddl_refresh_reloads_and_distinguishes_bytes_vs_rows_truncation(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

        // Unit checks on truncation label formatting
        let zero_bytes =
            format_page_range_label(0, 0, None, false, true, Some(TruncationReason::Bytes));
        assert!(zero_bytes.contains("4 MiB 미리보기 용량 한도"));
        assert_ne!(zero_bytes, "0행");

        let partial_bytes =
            format_page_range_label(3, 0, None, false, true, Some(TruncationReason::Bytes));
        assert!(partial_bytes.contains("4 MiB 미리보기 용량 한도"));

        let row_cap =
            format_page_range_label(5000, 0, None, false, true, Some(TruncationReason::Rows));
        assert!(row_cap.contains("5,000행 미리보기 한도"));

        let clean_empty = format_page_range_label(0, 0, None, false, false, None);
        assert_eq!(clean_empty, "0행");

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        harness
            .zero_row_bytes_truncated
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).truncation_reason().is_none())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).truncation_reason()),
            Some(TruncationReason::Bytes)
        );

        // Switch to DDL view -> loads revision 1
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.switch_to_ddl_view(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !grid.read(cx).ddl_text(cx).contains("revision 1"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(harness.ddl_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Refresh in DDL view -> invalidates cache and reloads revision 2!
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.refresh_current_view(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !grid.read(cx).ddl_text(cx).contains("revision 2"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(harness.ddl_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[gpui::test]
    fn redis_console_history_redacts_auth_and_hello_auth_credentials(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::{RedisBrowserView, RedisViewMode};

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (view, vcx) = cx.add_window_view(|window, cx| {
            RedisBrowserView::new(
                backend,
                "conn-prof-cache-redis".into(),
                0,
                (0..16).collect(),
                RedisViewMode::Console,
                None,
                window,
                cx,
            )
        });

        let script = "AUTH default supersecret123\nHELLO 3 AUTH \"admin user\" \"top secret\" SETNAME cli";
        vcx.update(|window, cx| {
            let ta = view.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value(script, window, cx));
            view.update(cx, |v, cx| v.execute_console(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).console_history().is_empty())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let entry = vcx.update(|_, cx| view.read(cx).console_history()[0].clone());
        assert!(!entry.command.contains("supersecret123"));
        assert!(!entry.command.contains("admin user"));
        assert!(!entry.command.contains("top secret"));
        assert!(!entry.text.contains("supersecret123"));
        assert!(!entry.text.contains("top secret"));
        assert_eq!(
            entry.command,
            "AUTH *** ***\nHELLO 3 AUTH *** *** SETNAME cli"
        );
    }

    #[gpui::test]
    fn newly_opened_pg_and_redis_tabs_complete_loading_after_session_generation_advances(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        // Run in live-like bootstrap mode (no auto-opened mock sessions) so sessions are
        // added via on_session_connected, advancing session_generation >= 1 before tabs open.
        harness
            .fake_live_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });
        vcx.run_until_parked();

        // Connect PG + Redis sessions via on_session_connected -> bumps session_generation to >= 1
        let pg_info = ConnectionInfo {
            host: "localhost".into(),
            port: 5432,
            database: "commerce".into(),
            user: "postgres".into(),
            ssl_mode: "prefer".into(),
            ssl_active: false,
            server_version: "16.4".into(),
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let pg_endpoint = ConnectionEndpoint::from_pg_info(&pg_info);
        let pg_sess = dbgate_gpui::backend::ConnectSession::Postgres {
            connection_id: "conn-prof-shop-pg".into(),
            profile_id: Some("prof-shop-pg".into()),
            profile_name: "Shop".into(),
            is_production: true,
            accent_hex: 0x52a8ff,
            endpoint: pg_endpoint,
            reconnect_required: false,
            info: pg_info,
            relations: vec![],
            databases: vec!["commerce".into(), "warehouse".into()],
        };
        let redis_info = dbgate_gpui::backend::RedisConnectionInfo {
            host: "localhost".into(),
            port: 6379,
            db: 0,
            username: None,
            tls_active: false,
            tls_verified: false,
            server_version: "7.4.1".into(),
            db_size: 100,
            db_size_known: true,
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let redis_endpoint = ConnectionEndpoint::from_redis_info(&redis_info);
        let redis_sess = dbgate_gpui::backend::ConnectSession::Redis {
            connection_id: "conn-prof-cache-redis".into(),
            profile_id: Some("prof-cache-redis".into()),
            profile_name: "Cache".into(),
            is_production: true,
            accent_hex: 0xff846e,
            endpoint: redis_endpoint,
            reconnect_required: false,
            keys_stale: false,
            info: redis_info,
            keys: vec![],
            cursor: 0,
            has_more: false,
            databases: (0..16).collect(),
        };

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(pg_sess, window, cx);
                app.on_session_connected(redis_sess, window, cx);
                app.open_pg_table_tab_for_connection(
                    "conn-prof-shop-pg",
                    "public",
                    "orders",
                    "table",
                    window,
                    cx,
                );
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                );
            });
        });

        let pg_grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
        let redis_view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            pg_grid.read(cx).is_loading()
                || pg_grid.read(cx).table_selection_config(cx).3 == 0
                || redis_view.read(cx).is_loading()
                || redis_view.read(cx).keys().is_empty()
                || redis_view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(
            !vcx.update(|_, cx| pg_grid.read(cx).is_loading()),
            "newly opened PG table tab must finish loading when session_generation >= 1"
        );
        assert!(vcx.update(|_, cx| pg_grid.read(cx).table_selection_config(cx).3 > 0));
        assert!(
            !vcx.update(|_, cx| redis_view.read(cx).is_loading()),
            "newly opened Redis browser tab must finish loading when session_generation >= 1"
        );
        assert!(!vcx.update(|_, cx| redis_view.read(cx).keys().is_empty()));
        assert_eq!(
            vcx.update(|_, cx| redis_view.read(cx).key_detail().map(|d| d.key.clone())),
            Some("rate:api:checkout".into())
        );
    }

    #[gpui::test]
    fn table_delegate_perform_sort_defers_without_reentrant_entity_lease_panic(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
        use gpui_component::table::{ColumnSort, TableDelegate as _};

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        // 1. Clean PK table: invoke perform_sort while TableState holds its mutable lease
        let harness_pk = Arc::new(TestBackendHarness::new());
        let backend_pk: Arc<dyn DbGateBackend> = harness_pk;
        let (pk_grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend_pk,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| pk_grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let pk_table = vcx.update(|_, cx| pk_grid.read(cx).table_state());
        vcx.update(|window, cx| {
            pk_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .perform_sort(1, ColumnSort::Ascending, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            let settled = vcx.update(|_, cx| {
                !pk_grid.read(cx).is_loading()
                    && pk_table.read(cx).delegate().column(1, cx).sort
                        == Some(ColumnSort::Ascending)
            });
            if settled {
                break;
            }
        }
        assert_eq!(
            vcx.update(|_, cx| pk_table.read(cx).delegate().column(1, cx).sort),
            Some(ColumnSort::Ascending)
        );

        // 2. Dirty non-PK (Ctid) table: perform_sort must NOT panic and must block + reset header sort
        let harness_ctid = Arc::new(TestBackendHarness::new());
        harness_ctid
            .non_pk_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend_ctid: Arc<dyn DbGateBackend> = harness_ctid;
        let (ctid_grid, vcx2) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend_ctid,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx2.update(|_, cx| ctid_grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx2.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx2.update(|window, cx| {
            ctid_grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("dirty-ctid-header-sort", window, cx);
                g.commit_inline_edit(window, cx);
            });
        });

        let ctid_table = vcx2.update(|_, cx| ctid_grid.read(cx).table_state());
        vcx2.update(|window, cx| {
            ctid_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .perform_sort(1, ColumnSort::Ascending, window, cx);
            });
        });
        vcx2.run_until_parked();

        let err = vcx2.update(|_, cx| ctid_grid.read(cx).error_message().map(str::to_owned));
        assert!(
            err.as_deref().is_some_and(|m| m.contains("기본 키(PK)")),
            "expected non-PK dirty sort guard warning after deferred perform_sort, got {err:?}"
        );
        assert_eq!(
            vcx2.update(|_, cx| ctid_table.read(cx).delegate().column(1, cx).sort),
            Some(ColumnSort::Default)
        );
    }

    #[gpui::test]
    fn pg_apply_in_flight_blocks_db_switch_disconnect_and_tab_close_without_double_insert(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_grid()
                .is_none_or(|g| g.read(cx).is_loading() || g.read(cx).table_selection_config(cx).3 == 0)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
        let pg_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

        // Stage a brand-new insert row with valid values for required columns
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.add_staged_insert(window, cx);
                g.set_inline_edit_text("ORD-20261222-9999", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 2, window, cx);
                g.set_inline_edit_text("1042", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 4, window, cx);
                g.set_inline_edit_text("55000", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 5, window, cx);
                g.set_inline_edit_text("card", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

        // Open a guard prompt BEFORE apply starts to also prove confirm_pending_guard blocks
        // if an apply transaction is in flight.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "warehouse".into(),
                    window,
                    cx,
                ));
            });
        });

        let apply_gate = AsyncGate::new();
        *harness.apply_gate.lock().unwrap() = Some(apply_gate.clone());
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        assert!(vcx.update(|_, cx| grid.read(cx).is_applying()));
        apply_gate.wait_until_entered(vcx);

        // Confirming an existing guard modal while Apply is in flight must be refused!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.confirm_pending_guard(window, cx);
            });
        });
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .banner_message()
                .is_some_and(|m| m.contains("변경 사항 적용이 완료된 뒤 다시 시도해 주세요."))
        }));

        // Fresh SwitchDatabase, DisconnectSession, and CloseTab attempts must ALL be refused!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "warehouse".into(),
                    window,
                    cx,
                ));
                assert!(!app.request_disconnect_session("conn-prof-shop-pg", cx));
                assert!(!app.request_close_tab(&pg_tab_id, cx));
            });
        });
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);
        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&pg_tab_id)));

        // Release Apply -> committed insert must be cleared (never dropped by a bumped generation)
        apply_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_applying() || grid.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).dirty_count(cx)),
            0,
            "committed insert must be cleared cleanly after Apply completes"
        );
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Even if a subsequent DB switch fails, the committed insert stays cleared (no double insert)
        harness
            .switch_fail_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "warehouse".into(),
                    window,
                    cx,
                ));
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1,
            "committed insert must never be re-submitted after a failed DB switch"
        );
    }

    #[gpui::test]
    fn redis_console_db_changing_command_and_db_button_guard_cross_tab_unsaved_drafts(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
            });
        });
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let browser_tab = views[0].clone();
        let console_tab = views[1].clone();

        // Load a String key in Tab 1 and create an unsaved draft
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).is_loading_detail()
                || browser_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let draft = "tab1-unsaved-string-draft";
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| v.set_string_editor_text(draft, window, cx));
        });
        assert!(vcx.update(|_, cx| browser_tab.read(cx).has_unsaved_draft(cx)));

        // Executing SELECT 1 in Tab 2 must NOT transmit yet and must open ExecuteRedisConsole guard
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();
        assert!(
            harness.executed_redis.lock().unwrap().is_empty(),
            "SELECT 1 must not be transmitted before confirmation"
        );
        assert!(vcx.update(|_, cx| matches!(
            wb.read(cx).pending_guard_action(),
            Some(PendingGuardAction::ExecuteRedisConsole { script, .. }) if script == "SELECT 1"
        )));

        // Cancelling preserves Tab 1's unsaved draft and leaves DB unchanged
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| app.cancel_pending_guard(cx));
        });
        assert!(harness.executed_redis.lock().unwrap().is_empty());
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)), draft);
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 0);

        // Multi-line script containing RESET must also trigger confirmation before transmitting
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("PING\nRESET", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();
        assert!(harness.executed_redis.lock().unwrap().is_empty());
        assert!(vcx.update(|_, cx| matches!(
            wb.read(cx).pending_guard_action(),
            Some(PendingGuardAction::ExecuteRedisConsole { .. })
        )));
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| app.cancel_pending_guard(cx));
        });
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)), draft);

        // Firing the real RequestSwitchDatabase button event from Tab 2 also guards Tab 1's draft
        vcx.update(|_, cx| {
            console_tab.update(cx, |v, cx| v.request_switch_db(3, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).pending_guard_action().cloned()),
            Some(PendingGuardAction::SwitchDatabase {
                connection_id: "conn-prof-cache-redis".into(),
                database: "3".into(),
            })
        );
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| app.cancel_pending_guard(cx));
        });
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)), draft);

        // Confirming SELECT 1 executes the command and synchronizes both tabs to DB 1
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.confirm_pending_guard(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).current_db() != 1 || console_tab.read(cx).current_db() != 1
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 1);
        assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 1);
    }

    #[gpui::test]
    fn redis_console_serializes_execution_resyncs_db_on_partial_error_and_clears_sidebar_keys_on_switch(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
            });
        });
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let browser_tab = views[0].clone();
        let console_tab = views[1].clone();

        // 1. Overlapping console execution is serialized by console_running
        let exec_gate = AsyncGate::new();
        *harness.redis_execute_gate.lock().unwrap() = Some(exec_gate.clone());
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 2", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        exec_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| console_tab.read(cx).is_console_running()));

        // A second click while SELECT 2 is in flight must be ignored (never drops SELECT 2)
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("PING", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(harness.executed_redis.lock().unwrap().as_slice(), &["SELECT 2"]);

        exec_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            console_tab.read(cx).is_console_running() || browser_tab.read(cx).current_db() != 2
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 2);
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 2);

        // 2. Partial-failure script (SELECT 5 succeeded before BADCMD errored) must resync DB via redis_current_db
        *harness.redis_partial_fail_to_db.lock().unwrap() = Some(5);
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 5\nBADCMD", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            console_tab.read(cx).is_console_running() || browser_tab.read(cx).current_db() != 5
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
        assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 5);
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 5);

        // Wait for sidebar keys to repopulate on DB 5 before testing switch-start key invalidation
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).sessions().iter().all(|s| match s {
                ConnectSession::Redis { keys, .. } => keys.is_empty(),
                _ => true,
            })
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 3. Starting a DB switch clears cached sidebar Redis keys immediately
        let switch_gate = AsyncGate::new();
        *harness.switch_gate.lock().unwrap() = Some(switch_gate.clone());
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "7".into(),
                    window,
                    cx,
                ));
            });
        });
        let sidebar_keys_cleared = vcx.update(|_, cx| {
            wb.read(cx).sessions().iter().any(|s| match s {
                ConnectSession::Redis {
                    connection_id,
                    keys,
                    ..
                } if connection_id == "conn-prof-cache-redis" => keys.is_empty(),
                _ => false,
            })
        });
        assert!(
            sidebar_keys_cleared,
            "sidebar Redis keys must be cleared immediately when DB switch starts"
        );

        switch_gate.wait_until_entered(vcx);
        switch_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 7);
    }

    #[gpui::test]
    fn redis_key_switch_guards_drafts_blocks_in_flight_mutations_and_locks_truncated_string(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::{
            PendingRedisLocalAction, RedisBrowserView, RedisViewMode,
        };

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        *harness.redis_truncated_key.lock().unwrap() = Some("cache:product:kr:0100".into());
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        let (view, vcx) = cx.add_window_view(|window, cx| {
            RedisBrowserView::new(
                backend,
                "conn-prof-cache-redis".into(),
                0,
                (0..16).collect(),
                RedisViewMode::KeyBrowser,
                Some("rate:api:checkout".into()),
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Key-switch and refresh draft guards protect unsaved string draft
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("local-unsaved-draft", window, cx);
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "session:user:1042".into()
            ))
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).selected_key().map(str::to_owned)),
            Some("rate:api:checkout".into())
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.cancel_pending_local_action(cx);
                v.request_refresh(window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::Refresh)
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            "local-unsaved-draft"
        );

        // Confirming refresh reloads the key and clears the draft
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.confirm_pending_local_action(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).has_unsaved_draft(cx)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // 2. While switching to slow key B, mutations on old key A or unloaded key B are blocked
        // and never interfere with key B's key_load_seq.
        let gate_b = AsyncGate::new();
        *harness.redis_get_slow_key.lock().unwrap() = Some(SlowRedisGetGate {
            key: "queue:webhook:retry".into(),
            gate: gate_b.clone(),
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("queue:webhook:retry".into(), window, cx);
                assert!(v.mutations_disabled());
                assert!(v.is_string_editor_readonly());
                assert!(v.key_detail().is_none());
                v.apply_ttl("rate:api:checkout".into(), 60, window, cx);
                v.apply_ttl("queue:webhook:retry".into(), 60, window, cx);
            });
        });
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(!vcx.update(|_, cx| view.read(cx).is_mutating()));

        gate_b.wait_until_entered(vcx);
        gate_b.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:webhook:retry")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| view.read(cx).is_loading_detail()));

        // 3. Truncated String key renders readonly and rejects text edits
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("cache:product:kr:0100".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "cache:product:kr:0100")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let before_text = vcx.update(|_, cx| view.read(cx).string_editor_text(cx));
        assert!(vcx.update(|_, cx| view.read(cx).is_string_editor_readonly()));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("mutated-truncated-value", window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            before_text
        );
    }

    #[gpui::test]
    fn pg_data_grid_gates_inline_edits_during_post_apply_reload(cx: &mut gpui::TestAppContext) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Stage one update and gate the post-Apply reload_data call
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("before-reload-gate", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });
        let reload_gate = AsyncGate::new();
        *harness.pg_load_gate.lock().unwrap() = Some(reload_gate.clone());

        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        reload_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| !grid.read(cx).is_applying() && grid.read(cx).is_loading()));

        // Attempting to start editing, inserting, or deleting during post-Apply reload is blocked
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.add_staged_insert(window, cx);
                g.toggle_row_delete_at(0, window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        assert!(!vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));

        // Once reload settles, editing is re-enabled on fresh rows
        reload_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("after-reload-settled", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
    }

    #[gpui::test]
    fn unexpected_disconnect_preserves_dirty_pg_grid_and_dirty_redis_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_grid()
                .is_none_or(|g| g.read(cx).is_loading())
                || wb.read(cx).redis_views().is_empty()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Open an extra clean PG table tab and clean Redis console tab to confirm clean tabs close
        // while dirty tabs survive.
        let (clean_pg_id, clean_redis_id) = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                let pg_id = app.open_pg_table_tab_for_connection(
                    "conn-prof-shop-pg",
                    "public",
                    "customers",
                    "table",
                    window,
                    cx,
                );
                let rd_id = app.open_redis_console_tab_for_connection(
                    "conn-prof-cache-redis",
                    window,
                    cx,
                );
                (pg_id, rd_id)
            })
        });

        let dirty_grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
        vcx.update(|window, cx| {
            dirty_grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("dirty-pg-before-drop", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });

        let dirty_redis = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            dirty_redis.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            dirty_redis.read(cx).is_loading_detail()
                || dirty_redis
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            dirty_redis.update(cx, |v, cx| {
                v.set_string_editor_text("dirty-redis-before-drop", window, cx);
            });
        });

        // Simulate unexpected disconnected errors for both PostgreSQL and Redis sessions
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                app.handle_backend_error(
                    Some("conn-prof-shop-pg"),
                    CommandError::connection_closed(None, "pg lost"),
                    cx,
                );
                app.handle_backend_error(
                    Some("conn-prof-cache-redis"),
                    CommandError::connection_closed(None, "redis lost"),
                    cx,
                );
            });
        });

        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 0);
        let open_ids = vcx.update(|_, cx| wb.read(cx).open_tab_ids());
        assert!(!open_ids.contains(&clean_pg_id));
        assert!(!open_ids.contains(&clean_redis_id));

        // Dirty PG grid and dirty Redis tab both survived and are marked disconnected
        let surviving_pg = vcx
            .update(|_, cx| wb.read(cx).first_pg_grid())
            .expect("dirty PG grid must survive disconnect");
        assert!(vcx.update(|_, cx| surviving_pg.read(cx).is_disconnected()));
        assert_eq!(vcx.update(|_, cx| surviving_pg.read(cx).dirty_count(cx)), 1);

        let surviving_redis = vcx.update(|_, cx| wb.read(cx).redis_views());
        assert_eq!(surviving_redis.len(), 1);
        assert!(vcx.update(|_, cx| surviving_redis[0].read(cx).is_disconnected()));
        assert_eq!(
            vcx.update(|_, cx| surviving_redis[0].read(cx).string_editor_text(cx)),
            "dirty-redis-before-drop"
        );

        // Server actions are disabled while disconnected, but local discard still works
        vcx.update(|window, cx| {
            surviving_pg.update(cx, |g, cx| g.apply_changes(window, cx));
            surviving_redis[0].update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 60, window, cx)
            });
        });
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        vcx.update(|window, cx| {
            surviving_pg.update(cx, |g, cx| g.discard_changes(cx));
            surviving_redis[0].update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(vcx.update(|_, cx| surviving_pg.read(cx).dirty_count(cx)), 0);
        assert!(!vcx.update(|_, cx| surviving_redis[0].read(cx).has_unsaved_draft(cx)));
    }

    #[gpui::test]
    fn unsaved_connection_sql_tab_clears_results_on_disconnect_and_rebinds_explicitly_without_auto_run(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        harness
            .fake_live_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });
        vcx.run_until_parked();

        let make_adhoc_pg = |cid: &str, db: &str| {
            let info = ConnectionInfo {
                host: "127.0.0.1".into(),
                port: 5432,
                database: db.into(),
                user: "postgres".into(),
                ssl_mode: "prefer".into(),
                ssl_active: false,
                server_version: "16.4".into(),
                ssh_tunnel: None,
                ssl_certs: None,
            };
            let endpoint = ConnectionEndpoint::from_pg_info(&info);
            ConnectSession::Postgres {
                connection_id: cid.into(),
                profile_id: None,
                profile_name: format!("AdHoc-{cid}"),
                is_production: false,
                accent_hex: 0x74baff,
                endpoint,
                reconnect_required: false,
                info,
                relations: vec![],
                databases: vec![db.into()],
            }
        };

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(make_adhoc_pg("conn-adhoc-1", "commerce"), window, cx);
            });
        });
        let sql_ed = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());

        // Execute a query so results are populated
        vcx.update(|window, cx| {
            sql_ed.update(cx, |ed, cx| ed.set_sql_and_run("SELECT 1;", window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !sql_ed.read(cx).has_result()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| sql_ed.read(cx).has_result()));

        let preserved_sql = "SELECT 'unsaved-session-sql-preserved' AS note;";
        vcx.update(|window, cx| {
            let state = sql_ed.read(cx).sql_editor_state();
            state.update(cx, |s, cx| s.set_value(preserved_sql, window, cx));
        });

        // Unexpected disconnect clears stale query results while preserving SQL text
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                app.handle_backend_error(
                    Some("conn-adhoc-1"),
                    CommandError::connection_closed(None, "socket dropped"),
                    cx,
                );
            });
        });
        assert!(vcx.update(|_, cx| sql_ed.read(cx).is_disconnected()));
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));
        assert!(vcx.update(|_, cx| sql_ed.read(cx).last_summary().is_none()));
        assert_eq!(vcx.update(|_, cx| sql_ed.read(cx).sql_text(cx)), preserved_sql);

        // Connecting a new unsaved PG session makes it selectable in available_pg_targets
        // without blindly auto-rebinding.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(make_adhoc_pg("conn-adhoc-2", "warehouse"), window, cx);
            });
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| sql_ed.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| {
            sql_ed
                .read(cx)
                .available_pg_targets()
                .iter()
                .any(|t| t.connection_id == "conn-adhoc-2")
        }));

        // Explicit user rebind connects the SQL tab to conn-adhoc-2 WITHOUT auto-executing
        let exec_count_before = harness.executed_sql.lock().unwrap().len();
        vcx.update(|_, cx| {
            sql_ed.update(cx, |ed, cx| {
                ed.request_rebind_session("conn-adhoc-2".into(), cx);
            });
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| sql_ed.read(cx).is_disconnected()));
        assert_eq!(
            vcx.update(|_, cx| sql_ed.read(cx).connection_id().to_owned()),
            "conn-adhoc-2"
        );
        assert_eq!(vcx.update(|_, cx| sql_ed.read(cx).sql_text(cx)), preserved_sql);
        assert_eq!(
            harness.executed_sql.lock().unwrap().len(),
            exec_count_before,
            "explicit rebind must never auto-execute preserved SQL"
        );

        // Manual execution after rebind runs cleanly
        vcx.update(|window, cx| {
            sql_ed.update(cx, |ed, cx| ed.execute_sql(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !sql_ed.read(cx).has_result()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| sql_ed.read(cx).has_result()));
    }

    #[gpui::test]
    fn connect_modal_save_appearance_failure_and_delete_partial_failure_avoid_stale_or_duplicate_profiles(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::connect_modal::ConnectModal;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        // 1. Save succeeds + appearance fails -> editing_profile_id is updated so retry updates
        //    the same profile instead of creating duplicates.
        let harness = Arc::new(TestBackendHarness::new());
        harness
            .appearance_fail_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();

        let (modal, vcx) = cx.add_window_view(|window, cx| {
            ConnectModal::new(backend.clone(), vec![], None, window, cx)
        });
        let rt_handle = vcx.update(|_, cx| TokioBridge::global(cx).handle());
        let initial_profiles = rt_handle
            .block_on(backend.list_workspace_layout())
            .unwrap()
            .profiles
            .len();

        vcx.update(|window, cx| {
            modal.update(cx, |m, cx| m.submit_save(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| modal.read(cx).is_busy()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let persisted_id = vcx
            .update(|_, cx| modal.read(cx).editing_profile_id().map(str::to_owned))
            .expect("editing_profile_id must be set after profile persisted");
        assert!(vcx.update(|_, cx| {
            modal
                .read(cx)
                .error_message()
                .is_some_and(|m| m.contains("표시 설정"))
        }));
        let count_after_first = rt_handle
            .block_on(backend.list_workspace_layout())
            .unwrap()
            .profiles
            .len();
        assert_eq!(count_after_first, initial_profiles + 1);

        // Retry save: updates the existing profile instead of creating a duplicate
        vcx.update(|window, cx| {
            modal.update(cx, |m, cx| m.submit_save(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| modal.read(cx).is_busy()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let layout_after_retry = rt_handle
            .block_on(backend.list_workspace_layout())
            .unwrap();
        assert_eq!(
            layout_after_retry.profiles.len(),
            initial_profiles + 1,
            "retrying save after appearance failure must not create a duplicate profile"
        );
        assert!(
            layout_after_retry
                .profiles
                .iter()
                .any(|p| p.id() == persisted_id)
        );

        // 2. Delete partial failure still reloads workspace layout in WorkbenchApp
        let harness2 = Arc::new(TestBackendHarness::new());
        harness2
            .delete_partial_fail_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend2: Arc<dyn DbGateBackend> = harness2;
        let (wb, vcx2) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend2, DemoScene::DefaultData, window, cx)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx2.update(|_, cx| wb.read(cx).profiles().is_empty()) && Instant::now() < deadline {
            vcx2.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let before_del = vcx2.update(|_, cx| wb.read(cx).profiles().len());
        let target = vcx2.update(|_, cx| wb.read(cx).profiles()[0].clone());
        vcx2.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.request_delete_profile(target, cx);
                app.confirm_delete_profile(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx2.update(|_, cx| wb.read(cx).profiles().len() == before_del)
            && Instant::now() < deadline
        {
            vcx2.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx2.update(|_, cx| wb.read(cx).profiles().len()),
            before_del - 1,
            "sidebar layout must reload even when delete returns a partial-failure error"
        );
        assert!(vcx2.update(|_, cx| wb.read(cx).has_error_banner()));
    }

    #[gpui::test]
    fn cmd_r_shortcut_refreshes_pg_data_ddl_redis_and_sql_without_interfering_with_modals(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_grid()
                .is_none_or(|g| g.read(cx).is_loading())
                || wb.read(cx).redis_views().is_empty()
                || wb.read(cx).first_pg_sql_editor().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
        let redis_view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        let tab_ids = vcx.update(|_, cx| wb.read(cx).open_tab_ids());
        let sql_tab_id = tab_ids
            .iter()
            .find(|id| id.starts_with("pg-sql-"))
            .unwrap()
            .clone();
        let data_tab_id = tab_ids
            .iter()
            .find(|id| id.starts_with("pg-data-"))
            .unwrap()
            .clone();
        let redis_tab_id = tab_ids
            .iter()
            .find(|id| id.starts_with("redis-"))
            .unwrap()
            .clone();

        // 1. Active PG Data view -> Cmd+R reloads table data
        vcx.update(|_, cx| wb.update(cx, |app, cx| app.select_tab(&data_tab_id, cx)));
        let loads_before = harness
            .pg_load_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while (harness
            .pg_load_calls
            .load(std::sync::atomic::Ordering::SeqCst)
            <= loads_before
            || vcx.update(|_, cx| grid.read(cx).is_loading()))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            harness
                .pg_load_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                > loads_before
        );

        // 2. Active PG DDL view -> Cmd+R invalidates and reloads DDL
        vcx.update(|window, cx| grid.update(cx, |g, cx| g.switch_to_ddl_view(window, cx)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !grid.read(cx).ddl_text(cx).contains("revision 1"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !grid.read(cx).ddl_text(cx).contains("revision 2"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            harness.ddl_calls.load(std::sync::atomic::Ordering::SeqCst),
            2
        );

        // 3. Active Redis view -> Cmd+R refreshes clean key browser and honors draft guard when dirty
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.select_tab(&redis_tab_id, cx));
            redis_view.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            redis_view.read(cx).is_loading()
                || redis_view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let scans_before = harness
            .redis_scan_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        let gets_before = harness
            .redis_get_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while (harness
            .redis_scan_calls
            .load(std::sync::atomic::Ordering::SeqCst)
            <= scans_before
            || harness
                .redis_get_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                <= gets_before
            || vcx.update(|_, cx| redis_view.read(cx).is_loading()))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            harness
                .redis_scan_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                > scans_before
        );
        assert!(
            harness
                .redis_get_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                > gets_before
        );

        // With an unsaved Redis draft, Cmd+R pauses on the local Refresh guard instead of wiping it
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.set_string_editor_text("cmd-r-protected-draft", window, cx);
            });
        });
        vcx.simulate_keystrokes("cmd-r");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| redis_view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::Refresh)
        );
        assert_eq!(
            vcx.update(|_, cx| redis_view.read(cx).string_editor_text(cx)),
            "cmd-r-protected-draft"
        );
        vcx.update(|_, cx| {
            redis_view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });

        // 4. Active PG SQL view -> Cmd+R refreshes schema/relations for that connection
        vcx.update(|_, cx| wb.update(cx, |app, cx| app.select_tab(&sql_tab_id, cx)));
        let refreshes_before = harness
            .refresh_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while harness
            .refresh_calls
            .load(std::sync::atomic::Ordering::SeqCst)
            <= refreshes_before
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            harness
                .refresh_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            refreshes_before + 1
        );

        // 5. While a modal is open, Cmd+R does not fire background refresh
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                let target = app.profiles()[0].clone();
                app.request_delete_profile(target, cx);
            });
        });
        let refreshes_modal = harness
            .refresh_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.simulate_keystrokes("cmd-r");
        vcx.run_until_parked();
        assert_eq!(
            harness
                .refresh_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            refreshes_modal
        );
    }

    #[gpui::test]
    fn redis_console_db_change_locks_sibling_tabs_and_blocks_close_and_disconnect_until_settled(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let console_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let browser_tab = views[0].clone();
        let console_tab = views[1].clone();

        // Load a String key on the sibling browser tab and record its loaded value.
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).is_loading_detail()
                || browser_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let original_text = vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx));

        // Start a delayed SELECT 1 script in the console tab.
        let exec_gate = AsyncGate::new();
        *harness.redis_execute_gate.lock().unwrap() = Some(exec_gate.clone());
        vcx.update(|window, cx| {
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        exec_gate.wait_until_entered(vcx);

        // Entire connection is locked: sibling browser tab cannot edit or mutate while in flight.
        assert!(vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));
        assert!(vcx.update(|_, cx| console_tab.read(cx).is_console_running()));
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_db_switching()));
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_string_editor_readonly()));
        assert!(vcx.update(|_, cx| browser_tab.read(cx).mutations_disabled()));

        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.set_string_editor_text("blocked-sibling-edit", window, cx);
                v.set_collection_draft_inputs(Some("blocked"), Some("val"), window, cx);
                v.apply_ttl("rate:api:checkout".into(), 60, window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)),
            original_text
        );
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        // Closing the executing console tab or disconnecting the connection is blocked until settled.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_close_tab(&console_tab_id, cx));
                assert!(!app.request_disconnect_session("conn-prof-cache-redis", cx));
            });
        });
        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&console_tab_id)));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);

        // Release SELECT 1 -> both tabs settle on DB 1 and connection unlocks cleanly.
        exec_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-cache-redis")
                || console_tab.read(cx).is_console_running()
                || browser_tab.read(cx).current_db() != 1
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));
        assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 1);
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 1);
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_db_switching()));
        assert!(!vcx.update(|_, cx| console_tab.read(cx).console_history().is_empty()));
    }

    #[gpui::test]
    fn redis_collection_inputs_preserved_on_mutation_failure_and_unexpected_disconnect(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::RedisListPushPosition;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let wait_key = |vcx: &mut gpui::VisualTestContext, key: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while vcx.update(|_, cx| {
                view.read(cx).is_loading_detail()
                    || view.read(cx).key_detail().is_none_or(|d| d.key != key)
            }) && Instant::now() < deadline
            {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                vcx.update(|_, cx| view.read(cx).key_detail().map(|d| d.key.clone())),
                Some(key.to_owned())
            );
        };

        // 1. Hash edit failure preserves both inputs and editing_hash_field.
        wait_key(vcx, "session:user:1042");
        *harness.redis_mutate_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("ERR".into()),
            "WRONGTYPE simulated hash error",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_hash_field("role".into(), "super_admin".into(), window, cx);
                v.submit_hash_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            ("role".into(), "super_admin".into())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some("role".into())
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Retrying without injected error succeeds and clears inputs + editing_hash_field.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.submit_hash_save(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).has_unsaved_draft(cx))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert!(vcx.update(|_, cx| view.read(cx).editing_hash_field().is_none()));

        // 2. List LSET and LPUSH failures preserve value input and editing_list_index.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.select_key("queue:webhook:retry".into(), window, cx));
        });
        wait_key(vcx, "queue:webhook:retry");
        *harness.redis_mutate_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("ERR".into()),
            "ERR index out of range",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "retry-payload-edited".into(), window, cx);
                v.submit_list_edit(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "retry-payload-edited"
        );
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        *harness.redis_mutate_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("ERR".into()),
            "OOM command not allowed",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.set_collection_draft_inputs(None, Some("new-list-item"), window, cx);
                v.submit_list_push(RedisListPushPosition::Tail, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "new-list-item"
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // A successful LPUSH shifts list indices and must clear any active editing_list_index
        // so a subsequent LSET cannot overwrite the newly prepended item at index 0.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "prepended-item".into(), window, cx);
                v.submit_list_push(RedisListPushPosition::Head, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            String::new()
        );

        // 3. Set SADD failure preserves member input.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.select_key("feature:flags:v2".into(), window, cx);
            });
        });
        wait_key(vcx, "feature:flags:v2");
        *harness.redis_mutate_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("ERR".into()),
            "READONLY replica",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some("new-feature-flag"), window, cx);
                v.submit_set_add(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "new-feature-flag"
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // 4. ZSet ZADD failure preserves score + member, and unexpected disconnect during save
        //    keeps the typed draft intact so the tab survives disconnect!
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.select_key("leaderboard:daily".into(), window, cx);
            });
        });
        wait_key(vcx, "leaderboard:daily");

        let mutate_gate = AsyncGate::new();
        *harness.redis_mutate_gate.lock().unwrap() = Some(mutate_gate.clone());
        *harness.redis_mutate_error_next.lock().unwrap() = Some(CommandError::connection_closed(
            None,
            "redis connection dropped mid-ZADD",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("99.5"), Some("vip-member"), window, cx);
                v.submit_zset_add(window, cx);
            });
        });
        mutate_gate.wait_until_entered(vcx);
        // Inputs remain intact while mutation is in flight.
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            ("99.5".into(), "vip-member".into())
        );

        mutate_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !view.read(cx).is_disconnected()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Tab must survive unexpected disconnect with both ZSet inputs preserved!
        let surviving = vcx.update(|_, cx| wb.read(cx).redis_views());
        assert_eq!(surviving.len(), 1);
        assert!(vcx.update(|_, cx| surviving[0].read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| surviving[0].read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| surviving[0].read(cx).collection_draft_inputs(cx)),
            ("99.5".into(), "vip-member".into())
        );
    }

    #[gpui::test]
    fn redis_switch_database_partial_failure_after_select_moves_workbench_to_actual_db_with_empty_keys(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).keys().is_empty()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let browser_tab = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 0);
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).keys().is_empty()));

        // Simulate SELECT 1 succeeding on Redis while subsequent SCAN fails (disconnected: false).
        *harness.redis_switch_partial_fail_to_db.lock().unwrap() = Some(1);
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "1".into(),
                    window,
                    cx,
                ));
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);
        let (session_db, session_keys_empty, session_cursor, session_has_more, session_keys_stale) =
            vcx.update(|_, cx| {
                wb.read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            keys_stale,
                            info,
                            keys,
                            cursor,
                            has_more,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => {
                            Some((info.db, keys.is_empty(), *cursor, *has_more, *keys_stale))
                        }
                        _ => None,
                    })
                    .unwrap()
            });
        assert_eq!(session_db, 1);
        assert!(
            session_keys_empty,
            "stale DB 0 keys must not be restored when SELECT 1 already succeeded"
        );
        assert_eq!(session_cursor, 0);
        assert!(!session_has_more);
        assert!(
            session_keys_stale,
            "partial switch failure must mark Redis keys_stale = true so Sidebar shows retry copy"
        );

        let sidebar_stale_before = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find(|s| s.connection_id() == "conn-prof-cache-redis")
                .map(|s| s.keys_stale())
        });
        assert_eq!(sidebar_stale_before, Some(true));
        let finder_redis_before = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("")
                .into_iter()
                .filter(|item| item.connection_id == "conn-prof-cache-redis")
                .count()
        });
        assert_eq!(finder_redis_before, 0);

        assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 1);
        assert!(vcx.update(|_, cx| browser_tab.read(cx).keys().is_empty()));
        assert!(vcx.update(|_, cx| browser_tab.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| browser_tab.read(cx).selected_key().is_none()));
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_db_switching()));

        // Trigger Cmd+R recovery scan and verify Browser, Workbench/Sidebar, AND Object Finder
        // all synchronize to DB 1's keys with keys_stale == false.
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).is_loading()
                || browser_tab.read(cx).keys().is_empty()
                || wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find(|s| s.connection_id() == "conn-prof-cache-redis")
                    .is_none_or(|s| s.keys_stale())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let browser_keys_count = vcx.update(|_, cx| browser_tab.read(cx).keys().len());
        assert!(browser_keys_count > 0);
        let (wb_db, wb_keys_len, wb_stale) = vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        keys_stale,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        Some((info.db, keys.len(), *keys_stale))
                    }
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(wb_db, 1);
        assert_eq!(wb_keys_len, browser_keys_count);
        assert!(!wb_stale);

        let (sb_db, sb_keys_len, sb_stale) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        keys_stale,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        Some((info.db, keys.len(), keys_stale))
                    }
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db, 1);
        assert_eq!(sb_keys_len, browser_keys_count);
        assert!(!sb_stale);

        let finder_redis_after: Vec<_> = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:")
                .into_iter()
                .filter(|item| item.connection_id == "conn-prof-cache-redis")
                .collect()
        });
        assert!(
            !finder_redis_after.is_empty(),
            "Object Finder must include recovered DB 1 Redis keys after Cmd+R"
        );
        assert!(
            finder_redis_after
                .iter()
                .all(|item| item.subtitle.contains("/ db1") && item.is_production)
        );
    }

    #[gpui::test]
    fn redis_key_detail_locks_all_inputs_and_clears_stale_detail_during_slow_load_and_error(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::{RedisBrowserView, RedisViewMode};

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            RedisBrowserView::new(
                backend,
                "conn-prof-cache-redis".into(),
                0,
                (0..16).collect(),
                RedisViewMode::KeyBrowser,
                Some("rate:api:checkout".into()),
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| view.read(cx).is_string_editor_readonly()));
        assert!(!vcx.update(|_, cx| view.read(cx).mutations_disabled()));

        // Switch from key A to slow key B: stale key A detail & inputs must clear and lock immediately.
        let gate_b = AsyncGate::new();
        *harness.redis_get_slow_key.lock().unwrap() = Some(SlowRedisGetGate {
            key: "session:user:1042".into(),
            gate: gate_b.clone(),
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        gate_b.wait_until_entered(vcx);

        assert!(vcx.update(|_, cx| view.read(cx).is_loading_detail()));
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).is_string_editor_readonly()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(vcx.update(|_, cx| view.read(cx).string_editor_text(cx).is_empty()));

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("should-not-edit-during-load", window, cx);
                v.set_collection_draft_inputs(Some("f"), Some("v"), window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).string_editor_text(cx).is_empty()));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );

        gate_b.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| view.read(cx).mutations_disabled()));

        // Selecting key C whose load returns Err must keep key_detail == None (no stale key B detail).
        *harness.redis_get_fail_once_key.lock().unwrap() = Some("leaderboard:daily".into());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("leaderboard:daily".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading_detail()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).selected_key().map(str::to_owned)),
            Some("leaderboard:daily".into())
        );
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(vcx.update(|_, cx| view.read(cx).is_string_editor_readonly()));
    }

    #[gpui::test]
    fn pg_data_grid_blocks_switch_during_post_apply_reload_and_recovers_interrupted_reload_on_non_disconnecting_switch_error(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).first_pg_grid().is_none_or(|g| {
                g.read(cx).is_loading() || g.read(cx).table_selection_config(cx).3 == 0
            })
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
        let pg_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

        // Stage a valid insert row.
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.add_staged_insert(window, cx);
                g.set_inline_edit_text("ORD-20261222-8888", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 2, window, cx);
                g.set_inline_edit_text("1042", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 4, window, cx);
                g.set_inline_edit_text("44000", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 5, window, cx);
                g.set_inline_edit_text("card", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });

        // Gate both Apply and post-Apply reload.
        let apply_gate = AsyncGate::new();
        let post_apply_reload_gate = AsyncGate::new();
        *harness.apply_gate.lock().unwrap() = Some(apply_gate.clone());
        *harness.pg_load_gate.lock().unwrap() = Some(post_apply_reload_gate.clone());

        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        apply_gate.wait_until_entered(vcx);

        // Prepare a non-disconnecting DB switch error (SQLSTATE 3D000).
        *harness.switch_error_next.lock().unwrap() = Some(CommandError::sql(
            Some("3D000".into()),
            "database \"nonexistent_db\" does not exist",
        ));

        // 1. DB switch during Apply is blocked.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "nonexistent_db".into(),
                    window,
                    cx,
                ));
            });
        });
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));

        // 2. Release Apply -> enters post-Apply reload (`pending_post_apply_reload == true`).
        apply_gate.release();
        post_apply_reload_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| {
            !grid.read(cx).is_applying()
                && grid.read(cx).is_pending_post_apply_reload()
                && grid.read(cx).is_loading()
        }));

        // DB switch, disconnect, and tab close MUST stay blocked during post-Apply reload!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "nonexistent_db".into(),
                    window,
                    cx,
                ));
                assert!(!app.request_disconnect_session("conn-prof-shop-pg", cx));
                assert!(!app.request_close_tab(&pg_tab_id, cx));
            });
        });
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
        assert!(vcx.update(|_, cx| wb.read(cx).first_pg_grid().is_some()));

        // Release post-Apply reload -> grid settles cleanly with committed insert cleared.
        post_apply_reload_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            grid.read(cx).is_loading() || grid.read(cx).is_pending_post_apply_reload()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // 3. When an in-flight reload is cancelled by a non-disconnecting (3D000) DB switch failure,
        //    the grid stays in WorkbenchApp and set_db_switching(false) immediately re-triggers
        //    reload_data while keeping edits locked until fresh rows arrive.
        let cancelled_load_gate = AsyncGate::new();
        *harness.pg_load_gate.lock().unwrap() = Some(cancelled_load_gate.clone());
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.reload_data(window, cx));
        });
        cancelled_load_gate.wait_until_entered(vcx);

        let switch_gate = AsyncGate::new();
        let recovery_load_gate = AsyncGate::new();
        *harness.switch_gate.lock().unwrap() = Some(switch_gate.clone());
        *harness.pg_load_gate.lock().unwrap() = Some(recovery_load_gate.clone());

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "nonexistent_db".into(),
                    window,
                    cx,
                ));
            });
        });
        switch_gate.wait_until_entered(vcx);
        // `set_db_switching(true)` drops `_load_task` (aborting the Tokio task while still
        // suspended at the gate), so confirm cancellation WITHOUT releasing `cancelled_load_gate`.
        cancelled_load_gate.wait_until_cancelled(vcx);
        vcx.run_until_parked();

        // Release DB switch -> returns 3D000 (disconnected: false) -> automatically triggers recovery reload!
        switch_gate.release();
        recovery_load_gate.wait_until_entered(vcx);

        // Grid stayed in WorkbenchApp, session remained connected, and edits stay locked during recovery!
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);
        assert!(vcx.update(|_, cx| wb.read(cx).first_pg_grid().is_some()));
        assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
        assert!(vcx.update(|_, cx| grid.read(cx).is_loading()));
        assert!(!vcx.update(|_, cx| grid.read(cx).is_disconnected()));

        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.add_staged_insert(window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);

        recovery_load_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        assert_eq!(
            harness
                .apply_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // 4. If post-Apply reload fails with a non-disconnecting error (e.g. 42P01 table dropped),
        //    stale pre-Apply rows stay strictly edit-locked (`is_pending_post_apply_reload == true`)
        //    while closing the tab / quitting is NOT deadlocked.
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("edit-before-failed-post-apply-reload", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });
        *harness.pg_load_error_next.lock().unwrap() = Some(CommandError::sql(
            Some("42P01".into()),
            "relation \"public.orders\" does not exist",
        ));
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            grid.read(cx).is_applying()
                || grid.read(cx).is_loading()
                || !grid.read(cx).is_pending_post_apply_reload()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Stale rows remain edit-locked because reload never returned Ok.
        assert!(vcx.update(|_, cx| grid.read(cx).is_pending_post_apply_reload()));
        assert!(!vcx.update(|_, cx| grid.read(cx).is_loading()));
        assert!(!vcx.update(|_, cx| grid.read(cx).is_disconnected()));
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.add_staged_insert(window, cx);
                g.toggle_row_delete_at(0, window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);

        // Tab close and quit guard must NOT deadlock once post-Apply reload has finished with Err.
        // Verify request_quit is not blocked by APPLY_IN_FLIGHT_MESSAGE (stage a draft on Redis so
        // request_quit opens the quit-confirm modal instead of invoking cx.quit()).
        let redis_view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            redis_view.read(cx).is_loading_detail() || redis_view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("f"), Some("v"), window, cx);
            });
            wb.update(cx, |app, cx| {
                assert!(app.request_quit(cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&dbgate_gpui::ui::workbench::PendingGuardAction::Quit)
                );
                app.cancel_pending_guard(cx);
                assert!(!app.request_close_tab(&pg_tab_id, cx));
            });
        });
        assert!(!vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&pg_tab_id)));
    }

    #[gpui::test]
    fn pg_data_grid_recovery_export_includes_staged_updates_inserts_deletes_and_active_inline_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ExportFormat;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).first_pg_grid().is_none_or(|g| {
                g.read(cx).is_loading() || g.read(cx).table_selection_config(cx).3 < 3
            })
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());

        // Capture row 1's order_no before staging a delete on it so we can assert exclusion.
        let clean_snapshot = vcx
            .update(|_, cx| grid.read(cx).build_effective_export_table_data(cx))
            .expect("clean snapshot must be available");
        let deleted_row_order_no = clean_snapshot.rows[1].cells[1]
            .clone()
            .expect("row 1 order_no");

        // Stage: update on row 0 (including explicit NULL on nullable metadata col 6),
        // delete on row 1, insert row (visual row 0),
        // and an uncommitted inline edit on loaded row 2 (visual row 3 after insert).
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("staged-update-memo-recovery", window, cx);
                assert!(g.commit_inline_edit(window, cx));

                g.begin_edit_cell(0, 6, window, cx);
                g.commit_inline_edit_special(PgCellValue::Null, window, cx);

                g.toggle_row_delete_at(1, window, cx);

                g.add_staged_insert(window, cx);
                g.set_inline_edit_text("ORD-EXPORT-INSERT-777", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 2, window, cx);
                g.set_inline_edit_text("1042", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 4, window, cx);
                g.set_inline_edit_text("88000", window, cx);
                assert!(g.commit_inline_edit(window, cx));
                g.begin_edit_cell(0, 5, window, cx);
                g.set_inline_edit_text("card", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });
        vcx.run_until_parked();

        // Open an active uncommitted inline edit on loaded row 2 (visual row index 3 after insert).
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(3, 7, window, cx);
                g.set_inline_edit_text("in-progress-inline-edit-memo", window, cx);
            });
        });
        assert!(vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));

        // Disconnect unexpectedly: dirty grid survives and recovery export includes all changes.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                app.handle_backend_error(
                    Some("conn-prof-shop-pg"),
                    CommandError::connection_closed(None, "network lost"),
                    cx,
                );
            });
        });
        assert!(vcx.update(|_, cx| grid.read(cx).is_disconnected()));

        for fmt in [
            ExportFormat::Csv,
            ExportFormat::Json,
            ExportFormat::SqlInsert,
        ] {
            let payload = vcx
                .update(|_, cx| grid.read(cx).prepare_export_payload(fmt, cx))
                .expect("recovery export payload must be generated while disconnected");
            assert!(
                payload.content.contains("staged-update-memo-recovery"),
                "{fmt:?} export must contain staged update"
            );
            assert!(
                payload.content.contains("ORD-EXPORT-INSERT-777"),
                "{fmt:?} export must contain staged insert"
            );
            assert!(
                payload.content.contains("in-progress-inline-edit-memo"),
                "{fmt:?} export must contain active uncommitted inline cell edit"
            );
            assert!(
                !payload.content.contains(&deleted_row_order_no),
                "{fmt:?} export must exclude staged deleted row {deleted_row_order_no}"
            );
            if fmt == ExportFormat::SqlInsert {
                let insert_line = payload
                    .content
                    .lines()
                    .find(|l| l.contains("ORD-EXPORT-INSERT-777"))
                    .expect("SQL INSERT line for staged insert row");
                assert!(
                    insert_line.ends_with(
                        "VALUES (DEFAULT, 'ORD-EXPORT-INSERT-777', 1042, DEFAULT, 88000, 'card', NULL, NULL, DEFAULT);"
                    ),
                    "orders staged insert must emit DEFAULT for id/status/created_at and NULL for nullable metadata/memo; got: {insert_line}"
                );

                let updated_row_line = payload
                    .content
                    .lines()
                    .find(|l| l.contains("staged-update-memo-recovery"))
                    .expect("SQL INSERT line for row 0 with explicit NULL metadata edit");
                assert!(
                    updated_row_line.contains(", NULL, 'staged-update-memo-recovery',"),
                    "explicit NULL edit on nullable metadata column must stay NULL; got: {updated_row_line}"
                );
            }
        }
    }

    #[gpui::test]
    fn profile_edit_propagates_production_badge_and_accent_to_active_sessions_tabs_and_rebind_targets(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).profiles().is_empty()
                || wb.read(cx).first_pg_sql_editor().is_none()
                || wb.read(cx).first_pg_grid().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Connect the non-production saved PG profile ("prof-dev-pg") and open a SQL tab + Data tab.
        let dev_session = vcx.update(|_, cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(harness.connect_saved_connection("prof-dev-pg", None, None))
                .unwrap()
        });
        let dev_cid = dev_session.connection_id().to_owned();
        assert!(!dev_session.is_production());

        // Also connect and disconnect an ad-hoc PG session so we have a disconnected SQL tab
        // listing available_pg_targets() including conn-prof-dev-pg.
        let adhoc_info = ConnectionInfo {
            host: "127.0.0.1".into(),
            port: 5432,
            database: "postgres".into(),
            user: "postgres".into(),
            ssl_mode: "prefer".into(),
            ssl_active: false,
            server_version: "16.4".into(),
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let adhoc_endpoint = ConnectionEndpoint::from_pg_info(&adhoc_info);
        let adhoc_session = ConnectSession::Postgres {
            connection_id: "conn-adhoc-disc".into(),
            profile_id: None,
            profile_name: "AdHoc-Temp".into(),
            is_production: false,
            accent_hex: 0x74baff,
            endpoint: adhoc_endpoint,
            reconnect_required: false,
            info: adhoc_info,
            relations: vec![],
            databases: vec!["postgres".into()],
        };

        let (dev_sql_id, dev_grid_id, _disc_sql_id) = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(dev_session, window, cx);
                let dev_sql_id = app.open_pg_sql_tab_for_connection(&dev_cid, window, cx);
                let dev_grid_id = app.open_pg_table_tab_for_connection(
                    &dev_cid, "public", "orders", "table", window, cx,
                );
                app.on_session_connected(adhoc_session, window, cx);
                let disc_sql_id = app.open_pg_sql_tab_for_connection("conn-adhoc-disc", window, cx);
                app.handle_backend_error(
                    Some("conn-adhoc-disc"),
                    CommandError::connection_closed(None, "disconnected"),
                    cx,
                );
                (dev_sql_id, dev_grid_id, disc_sql_id)
            })
        });
        vcx.run_until_parked();

        // Find the exact open SQL editor for dev_cid, open PG grid for dev_cid, and disconnected SQL tab.
        let (dev_sql, disc_sql, dev_grid) = vcx.update(|_, cx| {
            let sqls = wb.read(cx).pg_sql_editors();
            let dev_sql = sqls
                .iter()
                .find(|ed| ed.read(cx).connection_id() == dev_cid && !ed.read(cx).is_disconnected())
                .cloned()
                .expect("connected dev SQL tab");
            let disc_sql = sqls
                .iter()
                .find(|ed| ed.read(cx).is_disconnected())
                .cloned()
                .expect("disconnected SQL tab");
            let grids = wb.read(cx).pg_grids();
            let dev_grid = grids.last().cloned().expect("dev PG data grid");
            (dev_sql, disc_sql, dev_grid)
        });

        // Wait for dev_sql's initial query result so we also verify metadata propagation does not clear results.
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| !dev_sql.read(cx).has_result()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| !dev_sql.read(cx).is_production()));
        assert!(vcx.update(|_, cx| !dev_grid.read(cx).is_production()));
        assert!(vcx.update(|_, cx| {
            disc_sql
                .read(cx)
                .available_pg_targets()
                .iter()
                .any(|t| t.connection_id == dev_cid && !t.is_production)
        }));

        // Locate prof-dev-pg and toggle is_production = true in ConnectModal, then save.
        let dev_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-dev-pg")
                .cloned()
                .expect("prof-dev-pg profile")
        });
        assert!(!dev_profile.is_production);

        let modal = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(dev_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal.update(cx, |m, cx| {
                m.set_is_production(true, cx);
                m.set_accent_hex(0xbf9cff, cx);
                m.set_name("Analytics Prod", window, cx);
                m.submit_save(window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // 1. Active Workbench session immediately reflects updated name, is_production, and custom accent_hex.
        let (sess_name, sess_prod, sess_accent) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == dev_cid)
                .expect("active dev session");
            (s.profile_name().to_owned(), s.is_production(), s.accent_hex())
        });
        assert_eq!(sess_name, "Analytics Prod");
        assert!(sess_prod);
        assert_eq!(sess_accent, 0xbf9cff);

        // 2. Open SQL tab on dev_cid immediately shows is_production == true and updated target label
        //    WITHOUT clearing its existing query results!
        assert!(vcx.update(|_, cx| dev_sql.read(cx).is_production()));
        assert!(vcx.update(|_, cx| dev_sql.read(cx).target_label().starts_with("Analytics Prod /")));
        assert!(vcx.update(|_, cx| dev_sql.read(cx).has_result()));

        // 3. Open PG Data Grid tab on dev_cid immediately shows is_production == true & updated custom accent,
        //    and work tabs reflect the session's custom accent_hex.
        assert!(vcx.update(|_, cx| dev_grid.read(cx).is_production()));
        assert_eq!(vcx.update(|_, cx| dev_grid.read(cx).accent_hex()), 0xbf9cff);
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).resolved_tab_accent_hex(&dev_sql_id, cx)),
            Some(0xbf9cff)
        );
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).resolved_tab_accent_hex(&dev_grid_id, cx)),
            Some(0xbf9cff)
        );

        // 3b. Object Finder items for dev_cid carry is_production == true and custom accent_hex.
        let finder_dev_items: Vec<_> = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("orders")
                .into_iter()
                .filter(|item| item.connection_id == dev_cid)
                .collect()
        });
        assert!(!finder_dev_items.is_empty());
        assert!(
            finder_dev_items
                .iter()
                .all(|item| item.is_production && item.accent_hex == Some(0xbf9cff))
        );

        // 4. Disconnected SQL tab's available_pg_targets() immediately reflects PROD badge & new label!
        let rebind_target = vcx.update(|_, cx| {
            disc_sql
                .read(cx)
                .available_pg_targets()
                .iter()
                .find(|t| t.connection_id == dev_cid)
                .cloned()
                .expect("rebind target for dev_cid")
        });
        assert!(rebind_target.is_production);
        assert!(rebind_target.label.starts_with("Analytics Prod /"));

        // 5. Also verify Redis profile appearance propagation to active Redis session & open Redis tab.
        let dev_redis_session = vcx.update(|_, cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(harness.connect_saved_connection("prof-dev-redis", None, None))
                .unwrap()
        });
        let dev_redis_cid = dev_redis_session.connection_id().to_owned();
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(dev_redis_session, window, cx);
            });
        });
        vcx.run_until_parked();
        let dev_redis_view = vcx.update(|_, cx| wb.read(cx).redis_views().last().cloned().unwrap());
        assert!(!vcx.update(|_, cx| dev_redis_view.read(cx).is_production()));

        let dev_redis_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-dev-redis")
                .cloned()
                .expect("prof-dev-redis profile")
        });
        let modal_rd = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(dev_redis_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_rd.update(cx, |m, cx| {
                m.set_is_production(true, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == dev_redis_cid)
                .is_some_and(|s| s.is_production() && s.accent_hex() == 0xff8585)
        }));
        assert!(vcx.update(|_, cx| dev_redis_view.read(cx).is_production()));
        assert_eq!(
            vcx.update(|_, cx| dev_redis_view.read(cx).accent_hex()),
            0xff8585
        );
    }

    #[gpui::test]
    fn redis_key_selection_syncs_tab_title_and_sidebar_target_after_draft_discard(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Open key A ("rate:api:checkout") in the Redis browser tab.
        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                )
            })
        });
        let redis_view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            redis_view.read(cx).is_loading_detail()
                || redis_view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).tab_title(&redis_tab_id).map(str::to_owned)),
            Some("키 rate:api:checkout".into())
        );

        // Edit a draft on key A, then select key B ("session:user:1042") from the sidebar path.
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| {
                v.set_string_editor_text("unsaved-draft-on-key-a", window, cx);
            });
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("session:user:1042".into()),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();

        // Before confirming discard, tab title and sidebar target must still point to key A.
        assert_eq!(
            vcx.update(|_, cx| redis_view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "session:user:1042".into()
            ))
        );
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).tab_title(&redis_tab_id).map(str::to_owned)),
            Some("키 rate:api:checkout".into())
        );
        assert_eq!(
            vcx.update(|_, cx| wb
                .read(cx)
                .tab_sidebar_target(&redis_tab_id)
                .map(str::to_owned)),
            Some("redis:conn-prof-cache-redis:rate:api:checkout".into())
        );

        // Confirm draft discard -> tab title, tab sidebar_target, and sidebar active_target
        // must all update to key B!
        vcx.update(|window, cx| {
            redis_view.update(cx, |v, cx| v.confirm_pending_local_action(window, cx));
        });
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).tab_title(&redis_tab_id).map(str::to_owned)),
            Some("키 session:user:1042".into())
        );
        assert_eq!(
            vcx.update(|_, cx| wb
                .read(cx)
                .tab_sidebar_target(&redis_tab_id)
                .map(str::to_owned)),
            Some("redis:conn-prof-cache-redis:session:user:1042".into())
        );
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).sidebar_active_target(cx)),
            Some("redis:conn-prof-cache-redis:session:user:1042".into())
        );
    }

    #[gpui::test]
    fn profile_endpoint_change_keeps_live_prod_warning_and_marks_reconnect_required(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).profiles().is_empty()
                || wb.read(cx).first_pg_sql_editor().is_none()
                || wb.read(cx).first_pg_grid().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Create a disconnected ad-hoc SQL tab so we can inspect available_pg_targets() for
        // the connected PROD session (`conn-prof-shop-pg`).
        let adhoc_info = ConnectionInfo {
            host: "127.0.0.1".into(),
            port: 5432,
            database: "postgres".into(),
            user: "postgres".into(),
            ssl_mode: "prefer".into(),
            ssl_active: false,
            server_version: "16.4".into(),
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let adhoc_session = ConnectSession::Postgres {
            connection_id: "conn-adhoc-rebind-check".into(),
            profile_id: None,
            profile_name: "AdHoc".into(),
            is_production: false,
            accent_hex: 0x74baff,
            endpoint: ConnectionEndpoint::from_pg_info(&adhoc_info),
            reconnect_required: false,
            info: adhoc_info,
            relations: vec![],
            databases: vec!["postgres".into()],
        };
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(adhoc_session, window, cx);
                app.open_pg_sql_tab_for_connection("conn-adhoc-rebind-check", window, cx);
                app.handle_backend_error(
                    Some("conn-adhoc-rebind-check"),
                    CommandError::connection_closed(None, "disconnected"),
                    cx,
                );
            });
        });
        vcx.run_until_parked();

        let (prod_sql, disc_sql, prod_grid) = vcx.update(|_, cx| {
            let sqls = wb.read(cx).pg_sql_editors();
            let prod_sql = sqls
                .iter()
                .find(|ed| {
                    ed.read(cx).connection_id() == "conn-prof-shop-pg"
                        && !ed.read(cx).is_disconnected()
                })
                .cloned()
                .expect("connected PROD SQL tab");
            let disc_sql = sqls
                .iter()
                .find(|ed| ed.read(cx).is_disconnected())
                .cloned()
                .expect("disconnected SQL tab");
            let prod_grid = wb.read(cx).first_pg_grid().expect("connected PROD grid");
            (prod_sql, disc_sql, prod_grid)
        });

        let prod_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-shop-pg")
                .cloned()
                .expect("prof-shop-pg profile")
        });
        assert!(prod_profile.is_production);
        let original_accent = prod_profile.accent_hex;

        // Edit the connected PROD profile: switch host from prod to dev AND uncheck PROD.
        let modal = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(prod_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal.update(cx, |m, cx| {
                m.set_name("Shop Dev", window, cx);
                m.set_host("shop-db.dev.local", window, cx);
                m.set_is_production(false, cx);
                m.set_accent_hex(0x60d6b0, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Saved profile reflects the new dev settings, while the LIVE session keeps PROD!
        let saved_after = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-shop-pg")
                .cloned()
                .unwrap()
        });
        assert_eq!(saved_after.profile.host, "shop-db.dev.local");
        assert!(!saved_after.is_production);

        let (live_name, live_prod, live_accent, live_reconnect) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-shop-pg")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.accent_hex(),
                s.reconnect_required(),
            )
        });
        assert_eq!(live_name, "Shop");
        assert!(live_prod, "live session must retain PROD warning after host change");
        assert_eq!(live_accent, original_accent);
        assert!(live_reconnect);

        // Sidebar session keeps PROD and reconnect_required.
        let sb_session = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find(|s| s.connection_id() == "conn-prof-shop-pg")
                .unwrap()
        });
        assert!(sb_session.is_production());
        assert!(sb_session.reconnect_required());

        // Open SQL tab and PG Data Grid keep PROD warning and show reconnect_required.
        assert!(vcx.update(|_, cx| prod_sql.read(cx).is_production()));
        assert!(vcx.update(|_, cx| prod_sql.read(cx).reconnect_required()));
        assert!(vcx.update(|_, cx| prod_sql.read(cx).target_label().starts_with("Shop /")));
        assert!(vcx.update(|_, cx| prod_grid.read(cx).is_production()));
        assert!(vcx.update(|_, cx| prod_grid.read(cx).reconnect_required()));

        // Object Finder keeps is_production == true for the live PROD connection.
        let finder_prod_items: Vec<_> = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("orders")
                .into_iter()
                .filter(|item| item.connection_id == "conn-prof-shop-pg")
                .collect()
        });
        assert!(!finder_prod_items.is_empty());
        assert!(finder_prod_items.iter().all(|item| item.is_production));

        // Disconnected SQL tab's rebind target keeps is_production == true and reconnect_required == true.
        let rebind_target = vcx.update(|_, cx| {
            disc_sql
                .read(cx)
                .available_pg_targets()
                .iter()
                .find(|t| t.connection_id == "conn-prof-shop-pg")
                .cloned()
                .unwrap()
        });
        assert!(rebind_target.is_production);
        assert!(rebind_target.reconnect_required);

        // Clear warning banner prompts user to reconnect.
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .banner_message()
                .is_some_and(|m| m.contains("프로필 접속 대상이 변경되었습니다"))
        }));

        // Newly opened PG table tab and PG SQL tab on the already-drifted PROD session must inherit
        // BOTH is_production == true AND reconnect_required == true!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_pg_table_tab_for_connection(
                    "conn-prof-shop-pg",
                    "public",
                    "customers",
                    "table",
                    window,
                    cx,
                );
                app.open_pg_sql_tab_for_connection("conn-prof-shop-pg", window, cx);
            });
        });
        vcx.run_until_parked();
        let new_grid = vcx.update(|_, cx| wb.read(cx).pg_grids().last().cloned().unwrap());
        let new_sql = vcx.update(|_, cx| wb.read(cx).pg_sql_editors().last().cloned().unwrap());
        assert!(vcx.update(|_, cx| new_grid.read(cx).is_production()));
        assert!(vcx.update(|_, cx| new_grid.read(cx).reconnect_required()));
        assert!(vcx.update(|_, cx| new_sql.read(cx).is_production()));
        assert!(vcx.update(|_, cx| new_sql.read(cx).reconnect_required()));

        // Rebinding the disconnected SQL tab onto the drifted PROD session must preserve
        // is_production == true AND reconnect_required == true!
        vcx.update(|_, cx| {
            disc_sql.update(cx, |ed, cx| {
                ed.request_rebind_session("conn-prof-shop-pg".into(), cx);
            });
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| disc_sql.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| disc_sql.read(cx).is_production()));
        assert!(vcx.update(|_, cx| disc_sql.read(cx).reconnect_required()));

        // Also edit the connected PROD Redis profile's host -> dev + uncheck PROD, then open a
        // brand-new Redis console tab on that drifted session and verify reconnect_required propagates.
        let prod_redis_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-cache-redis")
                .cloned()
                .expect("prof-cache-redis profile")
        });
        let modal_rd = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(prod_redis_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_rd.update(cx, |m, cx| {
                m.set_host("cache.dev.local", window, cx);
                m.set_is_production(false, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
            });
        });
        vcx.run_until_parked();
        let new_redis = vcx.update(|_, cx| wb.read(cx).redis_views().last().cloned().unwrap());
        assert!(vcx.update(|_, cx| new_redis.read(cx).is_production()));
        assert!(vcx.update(|_, cx| new_redis.read(cx).reconnect_required()));
    }

    #[gpui::test]
    fn redis_in_flight_console_or_mutation_blocks_sibling_db_switch_and_preserves_result(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::RedisListPushPosition;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
            });
        });
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        assert_eq!(views.len(), 3);
        let browser_tab = views[0].clone();
        let console_a = views[1].clone();
        let console_b = views[2].clone();

        // 1. Start a delayed `BLPOP jobs 2` in Console A.
        let blpop_gate = AsyncGate::new();
        *harness.redis_execute_gate.lock().unwrap() = Some(blpop_gate.clone());
        vcx.update(|window, cx| {
            let ta = console_a.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("BLPOP jobs 2", window, cx));
            console_a.update(cx, |v, cx| v.execute_console(window, cx));
        });
        blpop_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| console_a.read(cx).is_console_running()));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .has_in_flight_redis_ops_for_connection("conn-prof-cache-redis", cx)
        }));

        // Console B attempting `SELECT 0` (same-DB DB-changing script) AND DB switch MUST be blocked!
        vcx.update(|window, cx| {
            let ta_b = console_b.read(cx).console_input_state();
            ta_b.update(cx, |s, cx| s.set_value("SELECT 0", window, cx));
            console_b.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            harness.executed_redis.lock().unwrap().as_slice(),
            &["BLPOP jobs 2"],
            "Console B SELECT 0 must be blocked while Console A BLPOP is in flight"
        );
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .banner_message()
                .is_some_and(|m| m.contains("진행 중인 Redis 명령 또는 변경 작업이 완료된 뒤"))
        }));

        // Direct DB switch request via Workbench or button event is also blocked!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "1".into(),
                    window,
                    cx,
                ));
            });
            console_b.update(cx, |v, cx| v.request_switch_db(2, cx));
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));

        // Release BLPOP -> Console A's result is preserved intact!
        blpop_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            console_a.read(cx).is_console_running() || console_a.read(cx).console_history().is_empty()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| console_a.read(cx).console_history().len()), 1);
        assert_eq!(
            vcx.update(|_, cx| console_a.read(cx).console_history()[0].command.clone()),
            "BLPOP jobs 2"
        );

        // 2. While Browser tab has an in-flight key mutation, Console B SELECT / DB switch is also blocked.
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.select_key("queue:webhook:retry".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).is_loading_detail()
                || browser_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:webhook:retry")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut_gate = AsyncGate::new();
        *harness.redis_mutate_gate.lock().unwrap() = Some(mut_gate.clone());
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some("in-flight-job"), window, cx);
                v.submit_list_push(RedisListPushPosition::Head, window, cx);
            });
        });
        mut_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));

        vcx.update(|window, cx| {
            let ta_b = console_b.read(cx).console_input_state();
            ta_b.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
            console_b.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(harness.executed_redis.lock().unwrap().as_slice(), &["BLPOP jobs 2"]);
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));

        mut_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| {
            wb.read(cx)
                .has_in_flight_redis_ops_for_connection("conn-prof-cache-redis", cx)
        }));
    }

    #[gpui::test]
    fn redis_mutation_write_success_with_reload_failure_clears_inputs_and_locks_stale_detail(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::RedisListPushPosition;
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::{RedisBrowserView, RedisViewMode};

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            RedisBrowserView::new(
                backend,
                "conn-prof-cache-redis".into(),
                0,
                (0..16).collect(),
                RedisViewMode::KeyBrowser,
                Some("queue:webhook:retry".into()),
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:webhook:retry")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // User edits index 0 then triggers LPUSH where write succeeds on server but detail reload
        // fails with NOPERM.
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM this user has no permissions to run the 'lrange' command",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "prepended-under-noperm".into(), window, cx);
                v.submit_list_push(RedisListPushPosition::Head, window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Submitted input and shifted editing_list_index are cleared; stale key_detail is cleared
        // so positional edits are locked until refresh; warning copy surfaces the reload error.
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(vcx.update(|_, cx| {
            view.read(cx).error_message().is_some_and(|m| {
                m.contains("변경은 서버에 적용되었으나 상세 재조회에 실패했습니다")
                    && m.contains("NOPERM")
            })
        }));

        // Confirm the LPUSH actually committed on the server backend.
        let server_detail = vcx.update(|_, cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(harness.inner.redis_get("conn-prof-cache-redis", "queue:webhook:retry"))
                .unwrap()
        });
        match server_detail.payload {
            RedisValuePayload::List(items) => {
                assert_eq!(items.first().map(String::as_str), Some("prepended-under-noperm"));
            }
            _ => panic!("expected List payload"),
        }
    }

    #[gpui::test]
    fn pg_data_grid_blocks_export_during_apply_and_pending_or_failed_post_apply_reload(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| grid.read(cx).export_disabled()));

        // Stage a cell update.
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("fresh-after-apply-export", window, cx);
                assert!(g.commit_inline_edit(window, cx));
            });
        });

        // Gate both Apply and the follow-up reload, and inject a failure on the follow-up reload.
        let apply_gate = AsyncGate::new();
        let reload_gate = AsyncGate::new();
        *harness.apply_gate.lock().unwrap() = Some(apply_gate.clone());
        *harness.pg_load_gate.lock().unwrap() = Some(reload_gate.clone());
        *harness.pg_load_error_next.lock().unwrap() = Some(CommandError::sql(
            Some("40001".into()),
            "transient post-apply reload failure",
        ));

        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.apply_changes(window, cx));
        });
        apply_gate.wait_until_entered(vcx);

        // 1. Blocked during Apply.
        assert!(vcx.update(|_, cx| grid.read(cx).is_applying()));
        assert!(vcx.update(|_, cx| grid.read(cx).export_disabled()));
        assert!(vcx.update(|_, cx| grid.read(cx).prepare_export_payload(ExportFormat::Csv, cx).is_none()));

        // 2. Release Apply -> blocked during delayed post-Apply reload.
        apply_gate.release();
        reload_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| {
            !grid.read(cx).is_applying()
                && grid.read(cx).is_loading()
                && grid.read(cx).is_pending_post_apply_reload()
        }));
        assert!(vcx.update(|_, cx| grid.read(cx).export_disabled()));
        assert!(vcx.update(|_, cx| grid.read(cx).prepare_export_payload(ExportFormat::Json, cx).is_none()));

        // 3. Release reload -> fails -> remains export_disabled with clear recovery copy!
        reload_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| grid.read(cx).is_pending_post_apply_reload()));
        assert!(vcx.update(|_, cx| grid.read(cx).export_disabled()));
        assert!(vcx.update(|_, cx| grid.read(cx).prepare_export_payload(ExportFormat::SqlInsert, cx).is_none()));
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.export_data(ExportFormat::Csv, window, cx));
        });
        assert!(vcx.update(|_, cx| {
            grid.read(cx).error_message().is_some_and(|m| {
                m.contains("적용 후 최신 데이터를 다시 불러온 뒤 내보낼 수 있습니다.")
            })
        }));

        // 4. Reload succeeds -> export re-enables with the freshly committed server data!
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| g.reload_data(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            grid.read(cx).is_loading() || grid.read(cx).is_pending_post_apply_reload()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| grid.read(cx).export_disabled()));
        let fresh_payload = vcx
            .update(|_, cx| grid.read(cx).prepare_export_payload(ExportFormat::Csv, cx))
            .expect("export must re-enable after successful post-apply reload");
        assert!(fresh_payload.content.contains("fresh-after-apply-export"));
    }

    #[gpui::test]
    fn redis_deleted_last_hash_field_preserves_collection_draft_and_unsaved_guards(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        // Seed a 1-field Hash key so deleting its single field drops the key (`exists = false`).
        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(
                harness
                    .inner
                    .seed_redis_hash("ephemeral:single:hash", vec![("only_field".into(), "only_value".into())]),
            );
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("ephemeral:single:hash".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "ephemeral:single:hash")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Enter a new Hash field draft, then delete the only existing field so the key disappears.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(
                    Some("new_draft_field"),
                    Some("new_draft_value"),
                    window,
                    cx,
                );
                v.submit_hash_delete("only_field".into(), window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_mutating()
                || view.read(cx).key_detail().is_none_or(|d| d.exists)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Key no longer exists: the unsaved new Hash draft is detached cleanly and remains protected!
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_some_and(|d| !d.exists)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit::CollectionDraft {
                    key_type: dbgate_gpui::backend::RedisKeyType::Hash,
                    field: "new_draft_field".into(),
                    value: "new_draft_value".into(),
                }
            ]
        );

        // Switching key triggers the local unsaved draft guard.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "rate:api:checkout".into()
            ))
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });

        // Closing the Redis tab triggers WorkbenchApp's unsaved guard.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Explicit discard clears the preserved draft cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
    }

    #[gpui::test]
    fn redis_string_draft_preserved_on_ttl_write_success_with_non_disconnecting_reload_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let original_text = vcx.update(|_, cx| view.read(cx).string_editor_text(cx));
        assert!(!original_text.is_empty());

        // 1. Edit string draft, then apply TTL where write commits but detail reload fails
        //    with a non-disconnecting error.
        let draft_text = "unsaved-string-draft-before-ttl-reload-err";
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text(draft_text, window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM this user has no permissions to run the 'get' command",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 120, window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // TTL write committed on backend; UI clears key_detail (blocking server writes) while
        // preserving string draft tracking and text.
        let server_detail = vcx.update(|_, cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(harness.inner.redis_get("conn-prof-cache-redis", "rate:api:checkout"))
                .unwrap()
        });
        assert_eq!(server_detail.ttl_seconds, Some(120));
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(!vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            draft_text
        );

        // Server writes remain blocked until refresh, while local recovery editing works.
        let mutate_calls_before = harness
            .redis_mutate_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(!vcx.update(|_, cx| view.read(cx).is_string_editor_readonly()));
        assert!(vcx.update(|_, cx| view.read(cx).string_draft_recovery_notice().is_some()));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_string_save(window, cx);
                v.apply_ttl("rate:api:checkout".into(), 240, window, cx);
            });
        });
        assert!(!vcx.update(|_, cx| view.read(cx).is_mutating()));
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| view.read(cx).is_mutating()));
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            mutate_calls_before
        );

        // Cmd+R prompts confirmation instead of silently wiping the draft.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.refresh_active_tab(window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::Refresh)
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            draft_text
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });

        // Selecting another key or closing the tab also protects the draft.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "session:user:1042".into()
            ))
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Discarding the draft restores the loaded baseline and clears dirty tracking cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            original_text
        );
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Subsequent Cmd+R refreshes immediately without prompting and restores fresh detail.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.refresh_active_tab(window, cx));
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()), None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).key_detail().and_then(|d| d.ttl_seconds)),
            Some(120)
        );

        // 2. Same protection when write succeeds and backend returns `(preview: None, reload_error: None)`.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("draft-before-missing-preview", window, cx);
            });
        });
        harness
            .redis_mutate_missing_preview_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 180, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            "draft-before-missing-preview"
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

        // Reload cleanly, then verify StringSet commit + reload failure updates the baseline
        // so the committed value is not falsely dirty while further typing IS tracked as dirty.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.refresh_active_tab(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let committed_value = "committed-string-before-reload-err";
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM get denied after set",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text(committed_value, window, cx);
                v.submit_string_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(
            !vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)),
            "committed StringSet value must not be falsely flagged dirty"
        );

        // Further local typing after StringSet + reload failure IS tracked as dirty.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("further-edit-after-string-set", window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            committed_value
        );
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
    }

    #[gpui::test]
    fn redis_string_draft_retained_and_tab_kept_on_ttl_write_success_with_disconnecting_reload_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let original_text = vcx.update(|_, cx| view.read(cx).string_editor_text(cx));

        let draft_text = "unsaved-string-draft-surviving-disconnect-on-ttl-reload";
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text(draft_text, window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

        // TTL write commits, then detail reload fails with a disconnecting network error.
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(
            CommandError::connection_closed(None, "connection reset during detail reload"),
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 90, window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || !view.read(cx).is_disconnected())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Redis session was cleaned up, yet the dirty Redis tab is RETAINED and marked disconnected!
        assert!(vcx.update(|_, cx| {
            !wb.read(cx)
                .sessions()
                .iter()
                .any(|s| s.connection_id() == "conn-prof-cache-redis")
        }));
        assert!(vcx.update(|_, cx| !wb.read(cx).redis_views().is_empty()));
        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
        assert!(vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            draft_text
        );

        // Closing the retained disconnected tab still triggers the unsaved guard until discarded.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Discarding the draft restores the baseline and allows closing cleanly without prompt.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            original_text
        );
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_close_tab(&redis_tab_id, cx));
            });
        });
        assert!(vcx.update(|_, cx| !wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
    }

    #[gpui::test]
    fn redis_string_draft_preserved_when_ttl_reload_returns_incompatible_detail(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{
            RedisKeyDetail, RedisKeyType, RedisValuePayload, TruncationReason,
        };
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let original_text = vcx.update(|_, cx| view.read(cx).string_editor_text(cx));
        assert!(!original_text.is_empty());

        let cases: Vec<(&str, RedisKeyDetail, &str)> = vec![
            (
                "binary string",
                RedisKeyDetail {
                    key: "rate:api:checkout".into(),
                    exists: true,
                    key_type: RedisKeyType::String,
                    ttl_seconds: Some(120),
                    total_length: 16,
                    truncated: false,
                    truncation_reason: None,
                    payload: RedisValuePayload::String {
                        value: "<binary 16 bytes>".into(),
                        is_binary: true,
                    },
                    elapsed_ms: 1,
                },
                "바이너리",
            ),
            (
                "truncated string",
                RedisKeyDetail {
                    key: "rate:api:checkout".into(),
                    exists: true,
                    key_type: RedisKeyType::String,
                    ttl_seconds: Some(121),
                    total_length: 2_000_000,
                    truncated: true,
                    truncation_reason: Some(TruncationReason::Bytes),
                    payload: RedisValuePayload::String {
                        value: "truncated-preview-only...".into(),
                        is_binary: false,
                    },
                    elapsed_ms: 1,
                },
                "크기 제한을 초과",
            ),
            (
                "expired or missing key",
                RedisKeyDetail {
                    key: "rate:api:checkout".into(),
                    exists: false,
                    key_type: RedisKeyType::Other("none".into()),
                    ttl_seconds: None,
                    total_length: 0,
                    truncated: false,
                    truncation_reason: None,
                    payload: RedisValuePayload::String {
                        value: String::new(),
                        is_binary: false,
                    },
                    elapsed_ms: 1,
                },
                "만료되었거나 존재하지 않습니다",
            ),
            (
                "changed key type",
                RedisKeyDetail {
                    key: "rate:api:checkout".into(),
                    exists: true,
                    key_type: RedisKeyType::Hash,
                    ttl_seconds: Some(123),
                    total_length: 1,
                    truncated: false,
                    truncation_reason: None,
                    payload: RedisValuePayload::Hash(vec![("field".into(), "value".into())]),
                    elapsed_ms: 1,
                },
                "hash",
            ),
        ];

        for (label, incompatible_detail, expected_notice_fragment) in cases {
            // Ensure editable string detail is cleanly loaded before each scenario.
            let deadline = Instant::now() + Duration::from_secs(5);
            while vcx.update(|_, cx| {
                view.read(cx).is_loading()
                    || view
                        .read(cx)
                        .key_detail()
                        .is_none_or(|d| d.key != "rate:api:checkout")
            }) && Instant::now() < deadline
            {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                !vcx.update(|_, cx| view.read(cx).mutations_disabled()),
                "{label}: mutations should start enabled"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).string_draft_recovery_notice().is_none()),
                "{label}: recovery notice should be clear before scenario"
            );

            let draft_text = format!("unsaved-string-draft-{label}");
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.set_string_editor_text(draft_text.clone(), window, cx);
                });
            });
            assert!(
                vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)),
                "{label}: draft should be tracked as dirty before SetTtl"
            );

            *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(incompatible_detail);
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.apply_ttl("rate:api:checkout".into(), 180, window, cx);
                });
            });

            // Wait for both SetTtl AND the automatic follow-up scan_keys_now(true) to complete
            // so we also verify SCAN Ok(page) never clobbers the recovery banner or error message.
            let deadline = Instant::now() + Duration::from_secs(5);
            while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
                && Instant::now() < deadline
            {
                vcx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            vcx.run_until_parked();

            // Draft text & dirty state survive; key_detail is cleared and writes are disabled.
            assert_eq!(
                vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
                draft_text,
                "{label}: unsaved string draft must not be overwritten"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)),
                "{label}: unsaved string draft tracking must remain active"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)),
                "{label}: overall unsaved draft tracking must remain active"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).key_detail().is_none()),
                "{label}: key_detail must be cleared in recovery mode"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).mutations_disabled()),
                "{label}: mutations must be disabled in recovery mode"
            );
            assert!(
                !vcx.update(|_, cx| view.read(cx).is_string_editor_readonly()),
                "{label}: recovery editor must remain locally editable"
            );
            assert!(
                vcx.update(|_, cx| {
                    view.read(cx)
                        .string_draft_recovery_notice()
                        .is_some_and(|n| n.contains(expected_notice_fragment))
                }),
                "{label}: string_draft_recovery_notice must explain recovery reason"
            );
            assert!(
                vcx.update(|_, cx| {
                    view.read(cx)
                        .error_message()
                        .is_some_and(|m| m.contains(expected_notice_fragment))
                }),
                "{label}: error_message must survive follow-up scan_keys_now completion"
            );

            // Server writes remain strictly blocked and spawn no async mutation task.
            let mutate_calls_before = harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst);
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.submit_string_save(window, cx);
                    v.apply_ttl("rate:api:checkout".into(), 300, window, cx);
                });
            });
            assert!(
                !vcx.update(|_, cx| view.read(cx).is_mutating()),
                "{label}: blocked writes must not enter mutating state"
            );
            vcx.run_until_parked();
            assert!(
                !vcx.update(|_, cx| view.read(cx).is_mutating()),
                "{label}: blocked writes must remain non-mutating after parking"
            );
            assert_eq!(
                harness
                    .redis_mutate_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                mutate_calls_before,
                "{label}: blocked writes must not invoke backend mutation"
            );

            // Refresh triggers the local unsaved confirmation guard without losing the draft.
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| v.request_refresh(window, cx));
            });
            assert_eq!(
                vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
                Some(PendingRedisLocalAction::Refresh),
                "{label}: request_refresh must prompt confirmation while draft is dirty"
            );
            assert_eq!(
                vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
                draft_text,
                "{label}: request_refresh guard must keep draft intact"
            );
            vcx.update(|_, cx| {
                view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
            });

            // Closing the tab triggers WorkbenchApp's unsaved confirmation guard.
            vcx.update(|_, cx| {
                wb.update(cx, |app, cx| {
                    assert!(
                        app.request_close_tab(&redis_tab_id, cx),
                        "{label}: request_close_tab must guard dirty recovery draft"
                    );
                    assert_eq!(
                        app.pending_guard_action(),
                        Some(&PendingGuardAction::CloseTab {
                            tab_id: redis_tab_id.clone()
                        })
                    );
                    app.cancel_pending_guard(cx);
                });
            });

            // Discarding the draft cleanly clears dirty state and recovery notice.
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| v.discard_draft(window, cx));
            });
            assert_eq!(
                vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
                original_text,
                "{label}: discard_draft must restore baseline string value"
            );
            assert!(
                !vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)),
                "{label}: discard_draft must clear string dirty flag"
            );
            assert!(
                !vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)),
                "{label}: discard_draft must clear overall dirty flag"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).string_draft_recovery_notice().is_none()),
                "{label}: discard_draft must clear recovery notice"
            );
            assert!(
                vcx.update(|_, cx| view.read(cx).error_message().is_none()),
                "{label}: discard_draft must clear matching recovery error_message"
            );

            // Refresh now proceeds immediately without prompting and restores normal detail.
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| v.request_refresh(window, cx));
            });
            assert_eq!(
                vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
                None,
                "{label}: refresh after discard must not prompt"
            );
        }

        // Also verify discard_draft preserves an UNRELATED error_message while clearing recovery notice.
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("draft-with-unrelated-scan-err", window, cx);
            });
        });
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "rate:api:checkout".into(),
            exists: false,
            key_type: RedisKeyType::Other("none".into()),
            ttl_seconds: None,
            total_length: 0,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: String::new(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Err(CommandError::redis_command(
                    Some("NOPERM".into()),
                    "NOPERM unrelated scan error",
                )),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 180, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            view.read(cx)
                .error_message()
                .is_some_and(|m| m.contains("NOPERM unrelated scan error"))
        }));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert!(vcx.update(|_, cx| view.read(cx).string_draft_recovery_notice().is_none()));
        assert!(
            vcx.update(|_, cx| {
                view.read(cx)
                    .error_message()
                    .is_some_and(|m| m.contains("NOPERM unrelated scan error"))
            }),
            "discard_draft must preserve unrelated error messages"
        );
    }

    #[gpui::test]
    fn same_host_saved_profile_default_db_drift_marks_reconnect_required_while_runtime_switch_does_not(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).profiles().is_empty()
                || wb.read(cx).sessions().len() < 2
                || wb.read(cx).first_pg_sql_editor().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Runtime switch_database on PG ("commerce" -> "warehouse") and Redis (db0 -> db2)
        //    keeps each session's initial endpoint immutable, so renaming/recoloring the profile
        //    without changing its saved default DB does NOT trigger reconnect_required!
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-shop-pg".into(),
                    "warehouse".into(),
                    window,
                    cx,
                ));
                assert!(!app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "2".into(),
                    window,
                    cx,
                ));
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-shop-pg")
                || wb.read(cx).is_connection_switching("conn-prof-cache-redis")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Rename & recolor Shop PG without changing its saved default database ("commerce").
        let shop_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-shop-pg")
                .cloned()
                .unwrap()
        });
        let modal = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(shop_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal.update(cx, |m, cx| {
                m.set_name("Shop Prod Renamed", window, cx);
                m.set_accent_hex(0xbf9cff, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (pg_name, pg_prod, pg_accent, pg_reconnect, pg_db) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-shop-pg")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.accent_hex(),
                s.reconnect_required(),
                s.db_label(),
            )
        });
        assert_eq!(pg_db, "warehouse");
        assert_eq!(pg_name, "Shop Prod Renamed");
        assert!(pg_prod);
        assert_eq!(pg_accent, 0xbf9cff);
        assert!(
            !pg_reconnect,
            "runtime switch_database must not cause false drift when editing profile name/accent"
        );

        // Rename & recolor Cache Redis without changing its saved default DB (0).
        let cache_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-cache-redis")
                .cloned()
                .unwrap()
        });
        let modal_rd = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(cache_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_rd.update(cx, |m, cx| {
                m.set_name("Cache Prod Renamed", window, cx);
                m.set_accent_hex(0xf5c163, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (rd_name, rd_prod, rd_accent, rd_reconnect, rd_db) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-cache-redis")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.accent_hex(),
                s.reconnect_required(),
                s.db_label(),
            )
        });
        assert_eq!(rd_db, "db2");
        assert_eq!(rd_name, "Cache Prod Renamed");
        assert!(rd_prod);
        assert_eq!(rd_accent, 0xf5c163);
        assert!(
            !rd_reconnect,
            "runtime Redis DB switch must not cause false drift when editing profile name/accent"
        );

        // 2. Now change ONLY the saved default database on the SAME host/port/user
        //    (PG: commerce -> dev_db, Redis: db 0 -> db 1) AND uncheck PROD ->
        //    both live sessions MUST flip reconnect_required = true and retain PROD + old name!
        let shop_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-shop-pg")
                .cloned()
                .unwrap()
        });
        let modal_pg_drift = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(shop_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_pg_drift.update(cx, |m, cx| {
                m.set_name("Shop Dev Same Host", window, cx);
                m.set_database("dev_db", window, cx);
                m.set_is_production(false, cx);
                m.set_accent_hex(0x60d6b0, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (pg_name_d, pg_prod_d, pg_accent_d, pg_reconnect_d) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-shop-pg")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.accent_hex(),
                s.reconnect_required(),
            )
        });
        assert_eq!(pg_name_d, "Shop Prod Renamed");
        assert!(pg_prod_d, "PG live session must keep PROD warning on default DB drift");
        assert_eq!(pg_accent_d, 0xbf9cff);
        assert!(pg_reconnect_d);

        let cache_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-cache-redis")
                .cloned()
                .unwrap()
        });
        let modal_rd_drift = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(cache_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_rd_drift.update(cx, |m, cx| {
                m.set_name("Cache Dev Same Host", window, cx);
                m.set_redis_db("1", window, cx);
                m.set_is_production(false, cx);
                m.set_accent_hex(0x60d6b0, cx);
                m.submit_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (rd_name_d, rd_prod_d, rd_accent_d, rd_reconnect_d) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-cache-redis")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.accent_hex(),
                s.reconnect_required(),
            )
        });
        assert_eq!(rd_name_d, "Cache Prod Renamed");
        assert!(rd_prod_d, "Redis live session must keep PROD warning on default DB drift");
        assert_eq!(rd_accent_d, 0xf5c163);
        assert!(rd_reconnect_d);
    }

    #[gpui::test]
    fn redis_in_flight_mutation_blocks_refresh_key_select_close_disconnect_quit_and_sibling_switch_and_delivers_ok_and_err(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading_detail()
                || wb.read(cx).redis_views()[0].read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
        let console_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                let id =
                    app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
                app.select_tab(&redis_tab_id, cx);
                id
            })
        });
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let browser_tab = views[0].clone();
        let console_tab = views[1].clone();
        assert_eq!(
            vcx.update(|_, cx| browser_tab.read(cx).selected_key().map(str::to_owned)),
            Some("session:user:1042".into())
        );
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).has_unsaved_draft(cx)));

        // 1. Delay HDEL with NO draft behind an AsyncGate -> test Ok delivery.
        let ok_gate = AsyncGate::new();
        *harness.redis_mutate_gate.lock().unwrap() = Some(ok_gate.clone());
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.submit_hash_delete("locale".into(), window, cx);
            });
        });
        ok_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .has_in_flight_redis_ops_for_connection("conn-prof-cache-redis", cx)
        }));
        assert!(vcx.update(|_, cx| wb.read(cx).has_any_in_flight_redis_ops(cx)));

        let get_calls_before = harness
            .redis_get_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        let scan_calls_before = harness
            .redis_scan_calls
            .load(std::sync::atomic::Ordering::SeqCst);

        // Attempt Cmd+R, key selection (direct + sidebar path), scan_keys, discard_draft,
        // tab close, disconnect, quit, sibling SELECT, and DB switch while HDEL is suspended.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.refresh_active_tab(window, cx);
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                );
                assert!(!app.request_close_tab(&redis_tab_id, cx));
                assert!(!app.request_close_tab(&console_tab_id, cx));
                assert!(!app.request_disconnect_session("conn-prof-cache-redis", cx));
                assert!(!app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "1".into(),
                    window,
                    cx,
                ));
                assert!(!app.request_quit(cx));
            });
            browser_tab.update(cx, |v, cx| {
                v.request_refresh(window, cx);
                v.scan_keys(true, window, cx);
                v.select_key("cart:user:1042".into(), window, cx);
                v.discard_draft(window, cx);
                v.switch_db(2, window, cx);
            });
            let ta = console_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
            console_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        vcx.run_until_parked();

        // ALL actions were blocked, mutating stays true, key selection & tabs stayed intact!
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));
        assert_eq!(
            vcx.update(|_, cx| browser_tab.read(cx).selected_key().map(str::to_owned)),
            Some("session:user:1042".into())
        );
        assert_eq!(
            vcx.update(|_, cx| wb.read(cx).tab_title(&redis_tab_id).map(str::to_owned)),
            Some("키 session:user:1042".into())
        );
        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&console_tab_id)));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);
        assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis")));
        assert!(harness.executed_redis.lock().unwrap().is_empty());
        assert_eq!(
            harness
                .redis_get_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            get_calls_before
        );
        assert_eq!(
            harness
                .redis_scan_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            scan_calls_before
        );
        assert!(vcx.update(|_, cx| {
            browser_tab
                .read(cx)
                .status_notice()
                .is_some_and(|m| m.contains("진행 중인 Redis 변경 작업이 완료된 뒤"))
        }));

        // Release HDEL gate -> Ok result IS delivered and processed (field "locale" deleted)!
        ok_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).is_mutating() || browser_tab.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));
        let has_locale_after = vcx.update(|_, cx| {
            match browser_tab.read(cx).key_detail().map(|d| &d.payload) {
                Some(RedisValuePayload::Hash(pairs)) => pairs.iter().any(|(f, _)| f == "locale"),
                _ => true,
            }
        });
        assert!(
            !has_locale_after,
            "original HDEL Ok result must be delivered and reflected in key_detail"
        );

        // 2. Delay SetTtl returning Err behind an AsyncGate -> attempt Cmd+R, select_key, AND
        //    confirm_pending_guard (CloseTab / Disconnect / Quit) while suspended -> release gate
        //    -> verify the Err is actually delivered and surfaced!
        // First stage a dirty collection draft so we can also open a PendingGuardAction before
        // starting a SetTtl mutation and verify confirm_pending_guard rejects mid-mutation.
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("pending_field"), Some("pending_val"), window, cx);
            });
            wb.update(cx, |app, cx| {
                assert!(app.request_quit(cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&dbgate_gpui::ui::workbench::PendingGuardAction::Quit)
                );
            });
        });

        let err_gate = AsyncGate::new();
        *harness.redis_mutate_gate.lock().unwrap() = Some(err_gate.clone());
        *harness.redis_mutate_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("READONLY".into()),
            "READONLY You can't write against a read only replica",
        ));
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 60, window, cx);
            });
        });
        err_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.confirm_pending_guard(window, cx);
                app.refresh_active_tab(window, cx);
            });
            browser_tab.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .banner_message()
                .is_some_and(|m| m.contains("진행 중인 Redis 명령 또는 변경 작업이 완료된 뒤"))
        }));
        assert_eq!(
            vcx.update(|_, cx| browser_tab.read(cx).selected_key().map(str::to_owned)),
            Some("session:user:1042".into())
        );
        assert!(vcx.update(|_, cx| {
            browser_tab
                .read(cx)
                .status_notice()
                .is_some_and(|m| m.contains("진행 중인 Redis 변경 작업이 완료된 뒤"))
        }));

        err_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));
        assert!(
            vcx.update(|_, cx| browser_tab.read(cx).status_notice().is_none()),
            "mutation failure must clear the in-flight block status notice"
        );
        assert!(vcx.update(|_, cx| {
            browser_tab
                .read(cx)
                .error_message()
                .is_some_and(|m| m.contains("READONLY"))
        }));
        assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
    }

    #[gpui::test]
    fn redis_filtered_cmd_r_recovers_shared_sidebar_and_finder_keys_after_partial_db_switch_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).keys().is_empty()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let browser_tab = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        // Apply a narrow key pattern ("session:*") on the active Redis browser tab.
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| {
            let keys = browser_tab.read(cx).keys();
            !keys.is_empty() && keys.iter().all(|k| k.key.starts_with("session:"))
        }));

        // Simulate partial DB switch failure (SELECT 1 succeeds, SCAN fails) -> keys_stale == true.
        *harness.redis_switch_partial_fail_to_db.lock().unwrap() = Some(1);
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    "conn-prof-cache-redis".into(),
                    "1".into(),
                    window,
                    cx,
                ));
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-cache-redis"))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find(|s| s.connection_id() == "conn-prof-cache-redis")
                .is_some_and(|s| s.keys_stale())
        }));
        assert_eq!(
            vcx.update(|_, cx| {
                wb.read(cx)
                    .collect_finder_items("rate:api:checkout")
                    .into_iter()
                    .filter(|item| item.connection_id == "conn-prof-cache-redis")
                    .count()
            }),
            0
        );

        // Press Cmd+R while pattern is still "session:*" -> filtered scan succeeds AND triggers
        // unfiltered shared refresh so Sidebar & Object Finder recover the FULL DB 1 key list!
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).is_loading()
                || wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find(|s| s.connection_id() == "conn-prof-cache-redis")
                    .is_none_or(|s| s.keys_stale())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Browser tab retains its filtered "session:*" view...
        assert!(vcx.update(|_, cx| {
            let keys = browser_tab.read(cx).keys();
            !keys.is_empty() && keys.iter().all(|k| k.key.starts_with("session:"))
        }));
        // ...while Sidebar & Object Finder recover FULL unfiltered DB 1 keys with keys_stale == false!
        let (sb_stale, sb_has_non_session_key) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        keys_stale,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        keys_stale,
                        keys.iter().any(|k| k.key == "rate:api:checkout"),
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert!(!sb_stale);
        assert!(
            sb_has_non_session_key,
            "Sidebar must recover full unfiltered keys, not stay stuck or narrowed to session:*"
        );
        let finder_non_session: Vec<_> = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("rate:api:checkout")
                .into_iter()
                .filter(|item| item.connection_id == "conn-prof-cache-redis")
                .collect()
        });
        assert_eq!(finder_non_session.len(), 1);
        assert!(finder_non_session[0].subtitle.contains("/ db1"));
    }

    #[gpui::test]
    fn redis_concurrent_shared_key_refreshes_ignore_out_of_order_errors_and_stale_successes(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Open a second unfiltered Redis console tab so we can issue two concurrent unfiltered
        // scans sharing the same connection-level issued sequence counter.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let tab_a = views[0].clone();
        let tab_b = views[1].clone();

        let mk_page = |key_name: &str| RedisScanPage {
            keys: vec![RedisKeyEntry {
                key: key_name.into(),
                key_type: RedisKeyType::String,
                ttl_seconds: None,
            }],
            cursor: 0,
            has_more: false,
            total_db_keys: 1,
            total_db_keys_known: true,
            elapsed_ms: 1,
        };

        let read_shared_state = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                wb.read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            keys,
                            keys_stale,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some((
                            keys.into_iter().map(|k| k.key).collect::<Vec<_>>(),
                            keys_stale,
                        )),
                        _ => None,
                    })
                    .unwrap()
            })
        };

        // Case 1: Older scan error arrives AFTER newer scan success -> newer keys & keys_stale=false win.
        let gate_old_err = AsyncGate::new();
        let gate_new_ok = AsyncGate::new();
        {
            let mut q = harness.redis_scan_queue.lock().unwrap();
            q.push_back(RedisScanBehavior {
                gate: Some(gate_old_err.clone()),
                outcome: RedisScanOutcome::Err(CommandError::redis_command(
                    Some("ERR".into()),
                    "late stale scan error",
                )),
            });
            q.push_back(RedisScanBehavior {
                gate: Some(gate_new_ok.clone()),
                outcome: RedisScanOutcome::Page(mk_page("newest:after:old-err")),
            });
        }
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        gate_old_err.wait_until_entered(vcx);
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        gate_new_ok.wait_until_entered(vcx);

        gate_new_ok.release();
        gate_new_ok.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            read_shared_state(vcx),
            (vec!["newest:after:old-err".to_string()], false)
        );

        gate_old_err.release();
        gate_old_err.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(
            read_shared_state(vcx),
            (vec!["newest:after:old-err".to_string()], false),
            "late older scan error must not mark newer success stale"
        );
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("newest:after:old-err")
                .iter()
                .any(|item| item.connection_id == "conn-prof-cache-redis")
        }));

        // Case 2: Older scan success arrives AFTER newer scan success -> newer keys win.
        let gate_old_ok = AsyncGate::new();
        let gate_newer_ok = AsyncGate::new();
        {
            let mut q = harness.redis_scan_queue.lock().unwrap();
            q.push_back(RedisScanBehavior {
                gate: Some(gate_old_ok.clone()),
                outcome: RedisScanOutcome::Page(mk_page("stale:older:keys")),
            });
            q.push_back(RedisScanBehavior {
                gate: Some(gate_newer_ok.clone()),
                outcome: RedisScanOutcome::Page(mk_page("fresh:newer:keys")),
            });
        }
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        gate_old_ok.wait_until_entered(vcx);
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        gate_newer_ok.wait_until_entered(vcx);

        gate_newer_ok.release();
        gate_newer_ok.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        gate_old_ok.release();
        gate_old_ok.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(
            read_shared_state(vcx),
            (vec!["fresh:newer:keys".to_string()], false),
            "late older scan success must not overwrite newer scan success"
        );
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("stale:older:keys")
                .is_empty()
                && wb
                    .read(cx)
                    .collect_finder_items("fresh:newer:keys")
                    .len()
                    == 1
        }));

        // Case 3: Older scan success arrives AFTER newer scan failure -> keys_stale=true wins.
        let gate_old_ok2 = AsyncGate::new();
        let gate_newer_err = AsyncGate::new();
        {
            let mut q = harness.redis_scan_queue.lock().unwrap();
            q.push_back(RedisScanBehavior {
                gate: Some(gate_old_ok2.clone()),
                outcome: RedisScanOutcome::Page(mk_page("stale:should:not:clear:error")),
            });
            q.push_back(RedisScanBehavior {
                gate: Some(gate_newer_err.clone()),
                outcome: RedisScanOutcome::Err(CommandError::redis_command(
                    Some("NOPERM".into()),
                    "newer scan denied",
                )),
            });
        }
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        gate_old_ok2.wait_until_entered(vcx);
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        gate_newer_err.wait_until_entered(vcx);

        gate_newer_err.release();
        gate_newer_err.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(read_shared_state(vcx).1, "newer scan error must set keys_stale = true");

        gate_old_ok2.release();
        gate_old_ok2.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        let (keys_after, stale_after) = read_shared_state(vcx);
        assert!(
            stale_after,
            "late older scan success must not clear keys_stale set by newer failure"
        );
        assert!(
            !keys_after
                .iter()
                .any(|k| k == "stale:should:not:clear:error"),
            "late older scan success must not overwrite keys after newer failure"
        );
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("stale:should:not:clear:error")
                .is_empty()
        }));

        // Case 4: Console SELECT with open unfiltered tab avoids redundant duplicate sidebar scan.
        let scans_before_select = harness
            .redis_scan_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            let ta = tab_b.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 3", window, cx));
            tab_b.update(cx, |v, cx| v.execute_console(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-cache-redis")
                || tab_a.read(cx).is_loading()
                || tab_b.read(cx).is_loading()
                || read_shared_state_stale(wb.read(cx), cx)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        let scans_after_select = harness
            .redis_scan_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            scans_after_select - scans_before_select,
            2,
            "reconcile_redis_db_after_console must not spawn a 3rd redundant sidebar scan when open tabs already started unfiltered scans"
        );
        assert!(!read_shared_state(vcx).1);
    }

    fn read_shared_state_stale(app: &WorkbenchApp, cx: &gpui::App) -> bool {
        app.sidebar_sessions(cx)
            .into_iter()
            .find(|s| s.connection_id() == "conn-prof-cache-redis")
            .is_none_or(|s| s.keys_stale())
    }

    #[gpui::test]
    fn sidebar_displays_multiple_sessions_per_profile_and_routes_primary_to_newest_matching_session(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).profiles().is_empty() || wb.read(cx).sessions().len() < 2
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Edit live Prod PG profile -> change host to Dev + uncheck PROD + click Connect!
        let shop_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-shop-pg")
                .cloned()
                .unwrap()
        });
        let modal_pg = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(shop_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_pg.update(cx, |m, cx| {
                m.set_name("Shop Dev", window, cx);
                m.set_host("shop-db.dev.local", window, cx);
                m.set_is_production(false, cx);
                m.set_accent_hex(0x60d6b0, cx);
                m.submit_connect(window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).connect_modal().is_some()
                || wb.read(cx).sessions().len() < 3
                || wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find(|s| s.connection_id() == "conn-prof-shop-pg")
                    .is_none_or(|s| !s.reconnect_required())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let new_dev_pg_cid = vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find(|s| {
                    s.profile_id() == Some("prof-shop-pg")
                        && s.connection_id() != "conn-prof-shop-pg"
                })
                .map(|s| s.connection_id().to_owned())
                .expect("fresh connection_id must be issued alongside existing Prod session")
        });

        let (old_pg_name, old_pg_prod, old_pg_reconnect) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-shop-pg")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.reconnect_required(),
            )
        });
        assert_eq!(old_pg_name, "Shop");
        assert!(old_pg_prod);
        assert!(old_pg_reconnect);

        let (new_pg_name, new_pg_prod, new_pg_reconnect) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == new_dev_pg_cid)
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.reconnect_required(),
            )
        });
        assert_eq!(new_pg_name, "Shop Dev");
        assert!(!new_pg_prod);
        assert!(!new_pg_reconnect);

        // Sidebar primary session for prof-shop-pg routes to NEW Dev session, and BOTH sessions
        // are visible in Sidebar!
        assert_eq!(
            vcx.update(|_, cx| {
                wb.read(cx)
                    .sidebar_primary_session_id_for_profile("prof-shop-pg", cx)
            }),
            Some(new_dev_pg_cid.clone())
        );
        let visible_pg = vcx.update(|_, cx| wb.read(cx).sidebar_visible_session_ids(cx));
        assert!(visible_pg.contains(&"conn-prof-shop-pg".to_string()));
        assert!(visible_pg.contains(&new_dev_pg_cid));

        // 2. Edit live Prod Redis profile -> SAME host, default DB 0 -> 1 + uncheck PROD + Connect!
        let cache_profile = vcx.update(|_, cx| {
            wb.read(cx)
                .profiles()
                .iter()
                .find(|p| p.id() == "prof-cache-redis")
                .cloned()
                .unwrap()
        });
        let modal_rd = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_edit_profile_modal(cache_profile, window, cx)
            })
        });
        vcx.update(|window, cx| {
            modal_rd.update(cx, |m, cx| {
                m.set_name("Cache Dev", window, cx);
                m.set_redis_db("1", window, cx);
                m.set_is_production(false, cx);
                m.set_accent_hex(0x60d6b0, cx);
                m.submit_connect(window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).connect_modal().is_some()
                || wb.read(cx).sessions().len() < 4
                || wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find(|s| s.connection_id() == "conn-prof-cache-redis")
                    .is_none_or(|s| !s.reconnect_required())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let new_dev_redis_cid = vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find(|s| {
                    s.profile_id() == Some("prof-cache-redis")
                        && s.connection_id() != "conn-prof-cache-redis"
                })
                .map(|s| s.connection_id().to_owned())
                .expect("fresh Redis connection_id must be issued alongside existing Prod session")
        });

        let (old_rd_name, old_rd_prod, old_rd_reconnect, old_rd_db) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == "conn-prof-cache-redis")
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.reconnect_required(),
                s.db_label(),
            )
        });
        assert_eq!(old_rd_name, "Cache");
        assert!(old_rd_prod);
        assert!(old_rd_reconnect);
        assert_eq!(old_rd_db, "db0");

        let (new_rd_name, new_rd_prod, new_rd_reconnect, new_rd_db) = vcx.update(|_, cx| {
            let s = wb
                .read(cx)
                .sessions()
                .iter()
                .find(|s| s.connection_id() == new_dev_redis_cid)
                .unwrap();
            (
                s.profile_name().to_owned(),
                s.is_production(),
                s.reconnect_required(),
                s.db_label(),
            )
        });
        assert_eq!(new_rd_name, "Cache Dev");
        assert!(!new_rd_prod);
        assert!(!new_rd_reconnect);
        assert_eq!(new_rd_db, "db1");

        assert_eq!(
            vcx.update(|_, cx| {
                wb.read(cx)
                    .sidebar_primary_session_id_for_profile("prof-cache-redis", cx)
            }),
            Some(new_dev_redis_cid.clone())
        );

        let visible_all = vcx.update(|_, cx| wb.read(cx).sidebar_visible_session_ids(cx));
        assert_eq!(visible_all.len(), 4);
        assert!(visible_all.contains(&"conn-prof-shop-pg".to_string()));
        assert!(visible_all.contains(&new_dev_pg_cid));
        assert!(visible_all.contains(&"conn-prof-cache-redis".to_string()));
        assert!(visible_all.contains(&new_dev_redis_cid));

        // Switching DB on the newly issued multi-session ID updates that session in place
        // without minting a duplicate session or disturbing the old Prod session.
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_switch_database(
                    new_dev_pg_cid.clone(),
                    "billing".into(),
                    window,
                    cx,
                ));
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).is_connection_switching(&new_dev_pg_cid))
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 4);
        assert_eq!(
            vcx.update(|_, cx| {
                wb.read(cx)
                    .sessions()
                    .iter()
                    .find(|s| s.connection_id() == new_dev_pg_cid)
                    .map(|s| s.db_label())
            }),
            Some("billing".into())
        );
    }

    #[gpui::test]
    fn redis_deleted_last_set_and_zset_members_preserve_collection_drafts_and_unsaved_guards(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_set("ephemeral:single:set", vec!["only_member".into()])
                    .await;
                harness
                    .inner
                    .seed_redis_zset(
                        "ephemeral:single:zset",
                        vec![("only_zmember".into(), "42".into())],
                    )
                    .await;
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. SREM deleting the last Set member -> exists == false while collection draft survives!
        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("ephemeral:single:set".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "ephemeral:single:set")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some("new_set_member_draft"), window, cx);
                v.submit_set_remove("only_member".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_mutating()
                || view.read(cx).key_detail().is_none_or(|d| d.exists)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_some_and(|d| !d.exists)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit::CollectionDraft {
                    key_type: dbgate_gpui::backend::RedisKeyType::Set,
                    field: String::new(),
                    value: "new_set_member_draft".into(),
                }
            ]
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "rate:api:checkout".into()
            ))
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // 2. ZREM deleting the last ZSet member -> exists == false while score/member draft survives!
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("ephemeral:single:zset".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "ephemeral:single:zset")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(
                    Some("99.5"),
                    Some("new_zset_member_draft"),
                    window,
                    cx,
                );
                v.submit_zset_remove("only_zmember".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_mutating()
                || view.read(cx).key_detail().is_none_or(|d| d.exists)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_some_and(|d| !d.exists)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit::CollectionDraft {
                    key_type: dbgate_gpui::backend::RedisKeyType::ZSet,
                    field: "99.5".into(),
                    value: "new_zset_member_draft".into(),
                }
            ]
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "rate:api:checkout".into()
            ))
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
    }

    #[gpui::test]
    fn redis_shared_keys_recover_when_initial_unfiltered_scan_is_superseded_by_filter_or_tab_close(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::ConnectSession;
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let browser_tab = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        // 1. Delay the initial unfiltered SCAN triggered by console `SELECT 1` behind an AsyncGate.
        let initial_scan_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(initial_scan_gate.clone()),
                outcome: RedisScanOutcome::PassThrough,
            });

        vcx.update(|window, cx| {
            let ta = browser_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
            browser_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        initial_scan_gate.wait_until_entered(vcx);

        // During the healthy in-flight scan, Sidebar must NOT flash keys_stale=true while keys are empty.
        let (db_while_pending, stale_while_pending, keys_empty_while_pending) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys_stale,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        Some((info.db, keys_stale, keys.is_empty()))
                    }
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(db_while_pending, 1);
        assert!(!stale_while_pending);
        assert!(keys_empty_while_pending);

        // Supersede the suspended unfiltered SCAN with a narrow filter ("session:*") before it settles.
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });

        // Release the superseded initial unfiltered SCAN and wait for recovery settlement.
        initial_scan_gate.release();
        initial_scan_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            browser_tab.read(cx).is_loading()
                || wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            keys,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some(keys.is_empty()),
                        _ => None,
                    })
                    .unwrap_or(true)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Browser tab displays its filtered "session:*" list...
        assert!(vcx.update(|_, cx| {
            let keys = browser_tab.read(cx).keys();
            !keys.is_empty() && keys.iter().all(|k| k.key.starts_with("session:"))
        }));
        // ...while Sidebar & Object Finder recovered the FULL unfiltered DB 1 key list!
        let (sb_db, sb_stale, sb_has_non_session) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys_stale,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db,
                        keys_stale,
                        keys.iter().any(|k| k.key == "rate:api:checkout"),
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db, 1);
        assert!(!sb_stale);
        assert!(
            sb_has_non_session,
            "Sidebar must recover full unfiltered DB 1 keys after initial scan is superseded by filter"
        );
        let finder_items_db1: Vec<_> = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("rate:api:checkout")
                .into_iter()
                .filter(|item| item.connection_id == "conn-prof-cache-redis")
                .collect()
        });
        assert_eq!(finder_items_db1.len(), 1);
        assert!(finder_items_db1[0].subtitle.contains("/ db1"));

        // Filtered Cmd+R keeps Sidebar & Object Finder populated with ONLY 1 filtered scan (no duplicate sidebar scan).
        let scans_before_cmd_r = harness
            .redis_scan_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.simulate_keystrokes("cmd-r");
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(
            harness
                .redis_scan_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                - scans_before_cmd_r,
            1,
            "filtered Cmd+R must not trigger duplicate sidebar scans once shared keys are synced"
        );
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("rate:api:checkout")
                .iter()
                .any(|item| item.connection_id == "conn-prof-cache-redis")
        }));

        // 2. Closing the only Redis tab while its post-SELECT unfiltered scan is suspended must
        //    also trigger sidebar recovery so Sidebar & Object Finder populate full DB 2 keys.
        vcx.update(|window, cx| {
            browser_tab.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| browser_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let close_tab_scan_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(close_tab_scan_gate.clone()),
                outcome: RedisScanOutcome::PassThrough,
            });
        let redis_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
        vcx.update(|window, cx| {
            let ta = browser_tab.read(cx).console_input_state();
            ta.update(cx, |s, cx| s.set_value("SELECT 2", window, cx));
            browser_tab.update(cx, |v, cx| v.execute_console(window, cx));
        });
        close_tab_scan_gate.wait_until_entered(vcx);

        // Close the tab owning the suspended unfiltered scan and drop our local entity handle.
        drop(browser_tab);
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_close_tab(&redis_tab_id, cx));
            });
        });
        assert!(vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()));

        close_tab_scan_gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        Some(info.db != 2 || keys.is_empty())
                    }
                    _ => None,
                })
                .unwrap_or(true)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (sb_db2, sb_stale2, sb_has_non_session2) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys_stale,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db,
                        keys_stale,
                        keys.iter().any(|k| k.key == "rate:api:checkout"),
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db2, 2);
        assert!(!sb_stale2);
        assert!(
            sb_has_non_session2,
            "Sidebar must recover full unfiltered DB 2 keys when the scanning tab closes mid-flight"
        );
        let finder_items_db2: Vec<_> = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("rate:api:checkout")
                .into_iter()
                .filter(|item| item.connection_id == "conn-prof-cache-redis")
                .collect()
        });
        assert_eq!(finder_items_db2.len(), 1);
        assert!(finder_items_db2[0].subtitle.contains("/ db2"));
    }

    #[gpui::test]
    fn sidebar_redis_recovery_scan_disconnect_removes_session_and_retains_dirty_tab_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let filtered_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
        let dirty_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let filtered_tab = views[0].clone();
        let dirty_tab = views[1].clone();

        // Mark shared keys stale via a non-disconnecting unfiltered scan failure on filtered_tab.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Err(CommandError::redis_command(
                    Some("NOPERM".into()),
                    "temporary scan denial",
                )),
            });
        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            filtered_tab.read(cx).is_loading() || !read_shared_state_stale(wb.read(cx), cx)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| read_shared_state_stale(wb.read(cx), cx)));

        // Load a String key in dirty_tab and create an unsaved draft + an existing status notice.
        vcx.update(|window, cx| {
            dirty_tab.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            dirty_tab.read(cx).is_loading_detail()
                || dirty_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let unsaved_draft = "draft-preserved-across-sidebar-scan-disconnect";
        vcx.update(|window, cx| {
            dirty_tab.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.set_string_editor_text(unsaved_draft, window, cx);
            });
        });
        assert!(vcx.update(|_, cx| dirty_tab.read(cx).has_unsaved_draft(cx)));
        assert!(vcx.update(|_, cx| dirty_tab.read(cx).status_notice().is_some()));

        // Queue: (1) filtered_tab's filtered "session:*" scan succeeds -> emits FilteredScanSucceeded
        //        (2) sidebar recovery unfiltered scan fails with disconnected=true!
        {
            let mut q = harness.redis_scan_queue.lock().unwrap();
            q.push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 1,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
            q.push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Err(CommandError::connection_closed(
                    Some("ECONNRESET".into()),
                    "Redis 서버 연결이 끊어졌습니다.",
                )),
            });
        }

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.select_tab(&filtered_tab_id, cx));
            filtered_tab.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .any(|s| s.connection_id() == "conn-prof-cache-redis")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Dead Redis session is removed from WorkbenchApp::sessions and Sidebar, while PG remains.
        assert!(vcx.update(|_, cx| {
            !wb.read(cx)
                .sessions()
                .iter()
                .any(|s| s.connection_id() == "conn-prof-cache-redis")
        }));
        assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 1);
        assert!(vcx.update(|_, cx| {
            !wb.read(cx)
                .sidebar_sessions(cx)
                .iter()
                .any(|s| s.connection_id() == "conn-prof-cache-redis")
        }));
        assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));

        // Clean filtered tab is dropped, while dirty_tab is retained, disconnected, notice cleared, and draft preserved!
        let open_tabs = vcx.update(|_, cx| wb.read(cx).open_tab_ids());
        assert!(!open_tabs.contains(&filtered_tab_id));
        assert!(open_tabs.contains(&dirty_tab_id));
        assert!(vcx.update(|_, cx| dirty_tab.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| dirty_tab.read(cx).status_notice().is_none()));
        assert!(vcx.update(|_, cx| dirty_tab.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| dirty_tab.read(cx).string_editor_text(cx)),
            unsaved_draft
        );
    }

    #[gpui::test]
    fn sidebar_redis_recovery_scan_disconnect_retains_ttl_only_modified_tab(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let filtered_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
        let ttl_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let filtered_tab = views[0].clone();
        let ttl_tab = views[1].clone();

        // Mark shared keys stale via a non-disconnecting unfiltered scan failure on filtered_tab.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Err(CommandError::redis_command(
                    Some("NOPERM".into()),
                    "temporary scan denial",
                )),
            });
        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            filtered_tab.read(cx).is_loading() || !read_shared_state_stale(wb.read(cx), cx)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| read_shared_state_stale(wb.read(cx), cx)));

        // Load a key in ttl_tab and edit ONLY ttl_input (no string or collection edits).
        vcx.update(|window, cx| {
            ttl_tab.update(cx, |v, cx| {
                v.select_key("rate:api:checkout".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            ttl_tab.read(cx).is_loading_detail()
                || ttl_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let original_ttl = vcx.update(|_, cx| ttl_tab.read(cx).ttl_input_text(cx));
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));

        // Whitespace padding around the loaded TTL does not falsely trigger dirty state.
        vcx.update(|window, cx| {
            ttl_tab.update(cx, |v, cx| {
                v.set_ttl_input_text(format!(" {original_ttl} "), window, cx);
            });
        });
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));

        // Typing a different TTL value flags ONLY the TTL draft as unsaved.
        let edited_ttl = if original_ttl == "777" { "888" } else { "777" };
        vcx.update(|window, cx| {
            ttl_tab.update(cx, |v, cx| {
                v.set_ttl_input_text(edited_ttl, window, cx);
            });
        });
        assert!(vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_string_draft(cx)));
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));
        assert_eq!(vcx.update(|_, cx| ttl_tab.read(cx).dirty_count(cx)), 1);

        // Local key switching is guarded while a TTL-only draft is unsaved.
        vcx.update(|window, cx| {
            ttl_tab.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| ttl_tab.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::SelectKey(
                "session:user:1042".into()
            ))
        );
        vcx.update(|_, cx| {
            ttl_tab.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });

        // Queue: (1) filtered_tab's filtered "session:*" scan succeeds -> emits FilteredScanSucceeded
        //        (2) sidebar recovery unfiltered scan fails with disconnected=true!
        {
            let mut q = harness.redis_scan_queue.lock().unwrap();
            q.push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 1,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
            q.push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Err(CommandError::connection_closed(
                    Some("ECONNRESET".into()),
                    "Redis 서버 연결이 끊어졌습니다.",
                )),
            });
        }

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.select_tab(&filtered_tab_id, cx));
            filtered_tab.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .any(|s| s.connection_id() == "conn-prof-cache-redis")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Dead Redis session is removed, clean filtered tab is closed, and TTL-only dirty tab survives!
        assert!(vcx.update(|_, cx| {
            !wb.read(cx)
                .sessions()
                .iter()
                .any(|s| s.connection_id() == "conn-prof-cache-redis")
        }));
        let open_tabs = vcx.update(|_, cx| wb.read(cx).open_tab_ids());
        assert!(!open_tabs.is_empty());
        assert!(!open_tabs.contains(&filtered_tab_id));
        assert!(open_tabs.contains(&ttl_tab_id));
        assert!(vcx.update(|_, cx| ttl_tab.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| ttl_tab.read(cx).ttl_input_text(cx)),
            edited_ttl
        );

        // Closing the retained disconnected tab triggers the unsaved guard until discarded.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&ttl_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: ttl_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Discarding the draft restores the loaded TTL and clears dirty state cleanly.
        vcx.update(|window, cx| {
            ttl_tab.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| ttl_tab.read(cx).ttl_input_text(cx)),
            original_ttl
        );
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));

        // Closing the tab now succeeds immediately without confirmation.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_close_tab(&ttl_tab_id, cx));
            });
        });
        assert!(vcx.update(|_, cx| !wb.read(cx).open_tab_ids().contains(&ttl_tab_id)));
    }

    #[gpui::test]
    fn redis_ttl_draft_tracking_across_mutation_reload_failures_and_non_ttl_writes(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyDetail, RedisKeyType, RedisValuePayload};
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("rate:api:checkout".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "rate:api:checkout")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Committed TTL-only mutation with reload failure must NOT stay falsely dirty.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_ttl_input_text("420", window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM get denied after expire",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), 420, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "420");
        assert!(
            !vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)),
            "already-committed TTL must not be falsely flagged unsaved on reload failure"
        );
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Refresh cleanly to restore key_detail (TTL 420).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "420");

        // 2. PERSIST (-1) with missing preview reload failure clears ttl_input and stays clean.
        harness
            .redis_mutate_missing_preview_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("rate:api:checkout".into(), -1, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "");
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Refresh cleanly to restore key_detail (persistent key, ttl_input == "").
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "");

        // 3. Unsubmitted TTL edit survives a successful non-TTL mutation (StringSet).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_ttl_input_text("888", window, cx);
                v.set_string_editor_text("updated-string-keeping-ttl-draft", window, cx);
                v.submit_string_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "888");

        // 4. StringSet returning `exists == false` with a residual TTL draft enters TTL recovery
        //    mode instead of silently wiping the TTL draft, blocking writes until discard/refresh.
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "rate:api:checkout".into(),
            exists: false,
            key_type: RedisKeyType::Other("none".into()),
            ttl_seconds: None,
            total_length: 0,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: String::new(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("string-saved-before-key-expired", window, cx);
                v.submit_string_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "888");
        assert!(vcx.update(|_, cx| {
            view.read(cx)
                .string_draft_recovery_notice()
                .is_some_and(|n| n.contains("만료되었거나 존재하지 않습니다"))
        }));
        assert!(vcx.update(|_, cx| {
            view.read(cx)
                .error_message()
                .is_some_and(|m| m.contains("만료되었거나 존재하지 않습니다"))
        }));

        // Server writes remain blocked while TTL draft recovery mode is active.
        let mutate_calls_before = harness
            .redis_mutate_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_string_save(window, cx);
                v.apply_ttl("rate:api:checkout".into(), 888, window, cx);
            });
        });
        assert!(!vcx.update(|_, cx| view.read(cx).is_mutating()));
        vcx.run_until_parked();
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            mutate_calls_before
        );

        // Refresh and close-tab guards protect the preserved TTL draft until discarded.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::Refresh)
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Discarding clears the TTL draft, recovery notice, and error banner, allowing refresh.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "");
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).string_draft_recovery_notice().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).error_message().is_none()));

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 5. Unsubmitted TTL edit ALSO survives a non-TTL mutation whose detail reload disconnects!
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(
            CommandError::connection_closed(None, "connection dropped after StringSet"),
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_ttl_input_text("999", window, cx);
                v.set_string_editor_text("committed-before-disconnect-reload", window, cx);
                v.submit_string_save(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || !view.read(cx).is_disconnected())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // String write committed, key_detail is cleared, yet the unsubmitted TTL draft keeps the tab open!
        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
        assert!(vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "999");

        // Close guard protects the disconnected TTL-only draft until discarded.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "");
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
    }

    #[gpui::test]
    fn redis_mutation_while_search_filter_active_updates_sidebar_and_object_finder_immediately(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{
            ConnectSession, RedisKeyDetail, RedisKeyType, RedisValuePayload,
        };
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Seed a single-member Set matching "session:*" and sync healthy unfiltered Sidebar keys.
        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_set("session:ephemeral:set", vec!["only_member".into()])
                    .await;
            });
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading()
                || !wb
                    .read(cx)
                    .collect_finder_items("session:ephemeral:set")
                    .iter()
                    .any(|item| item.connection_id == "conn-prof-cache-redis")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (db_size_before, sidebar_has_set_before, sidebar_stale_before) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        keys_stale,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db_size,
                        keys.iter().any(|k| k.key == "session:ephemeral:set"),
                        keys_stale,
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert!(sidebar_has_set_before);
        assert!(!sidebar_stale_before);
        assert!(db_size_before > 1);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).total_db_keys()),
            db_size_before
        );

        // Activate a narrow search filter ("session:*") while shared Sidebar/Object Finder keys stay healthy.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            let keys = view.read(cx).keys();
            !keys.is_empty() && keys.iter().all(|k| k.key.starts_with("session:"))
        }));

        // Select "session:ephemeral:set" and delete its last member (SREM -> exists == false).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:ephemeral:set".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:ephemeral:set")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_set_remove("only_member".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_some_and(|d| !d.exists)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).total_db_keys()),
            db_size_before - 1
        );
        // Browser tab stays filtered to "session:*".
        assert!(vcx.update(|_, cx| {
            let keys = view.read(cx).keys();
            !keys.is_empty()
                && keys.iter().all(|k| k.key.starts_with("session:"))
                && keys.iter().all(|k| k.key != "session:ephemeral:set")
        }));

        // Sidebar and Workbench session IMMEDIATELY drop the deleted key and decrement db_size,
        // while preserving all other unfiltered keys (such as "rate:api:checkout").
        let (wb_db_size, wb_has_deleted, wb_has_other, wb_stale) = vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        keys_stale,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db_size,
                        keys.iter().any(|k| k.key == "session:ephemeral:set"),
                        keys.iter().any(|k| k.key == "rate:api:checkout"),
                        *keys_stale,
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(wb_db_size, db_size_before - 1);
        assert!(!wb_has_deleted);
        assert!(wb_has_other);
        assert!(!wb_stale);

        let (sb_db_size, sb_has_deleted, sb_has_other, sb_stale) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        keys_stale,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db_size,
                        keys.iter().any(|k| k.key == "session:ephemeral:set"),
                        keys.iter().any(|k| k.key == "rate:api:checkout"),
                        keys_stale,
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db_size, db_size_before - 1);
        assert!(!sb_has_deleted);
        assert!(sb_has_other);
        assert!(!sb_stale);

        // Object Finder immediately excludes the deleted key while keeping other keys.
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:ephemeral:set")
                .is_empty()
        }));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("rate:api:checkout")
                .iter()
                .any(|item| item.connection_id == "conn-prof-cache-redis")
        }));

        // In-place TTL and key_type updates on an existing key also sync to Sidebar & Object Finder
        // while the search filter stays active.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "session:user:1042".into(),
            exists: true,
            key_type: RedisKeyType::Set,
            ttl_seconds: Some(777),
            total_length: 1,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::Set(vec!["updated_member".into()]),
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 777, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let sb_entry = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        keys.into_iter().find(|k| k.key == "session:user:1042")
                    }
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_entry.key_type, RedisKeyType::Set);
        assert_eq!(sb_entry.ttl_seconds, Some(777));

        let finder_entry = vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:user:1042")
                .into_iter()
                .find(|item| item.connection_id == "conn-prof-cache-redis")
                .unwrap()
        });
        assert_eq!(finder_entry.badge, "SET");
    }

    #[gpui::test]
    fn redis_collection_only_draft_recovery_renders_headlessly_and_discards_cleanly(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::RedisValuePayload;
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::PendingRedisLocalAction;
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("session:user:1042".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let first_hash_field = vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
            RedisValuePayload::Hash(entries) => entries[0].0.clone(),
            other => panic!("expected Hash key detail, got {other:?}"),
        });

        // 1. Non-disconnecting reload failure with ONLY collection inputs present (no TTL/string draft).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("draft_field"), Some("draft_value"), window, cx);
            });
        });
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM hgetall denied after hdel",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_hash_delete(first_hash_field, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(!vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));
        assert!(vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            ("draft_field".into(), "draft_value".into())
        );

        // Refresh and close guards protect the collection-only recovery draft until discarded.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::Refresh)
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Discarding clears the collection draft and exits recovery cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
            window.refresh();
        });
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

        // Refresh now restores the Hash key detail cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 2. Disconnecting reload failure with ONLY collection inputs present keeps the tab open,
        //    renders the collection-only recovery UI headlessly, and discards cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(
                    Some("offline_field"),
                    Some("offline_value"),
                    window,
                    cx,
                );
            });
        });
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(
            CommandError::connection_closed(None, "connection dropped during detail reload"),
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || !view.read(cx).is_disconnected())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
        assert!(vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            ("offline_field".into(), "offline_value".into())
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
            window.refresh();
        });
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

        // Closing the disconnected tab now succeeds immediately without confirmation.
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_close_tab(&redis_tab_id, cx));
            });
        });
        assert!(vcx.update(|_, cx| !wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
    }

    #[gpui::test]
    fn redis_list_and_hash_inline_edits_detach_on_concurrent_change_and_block_stale_save(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyDetail, RedisKeyType, RedisValuePayload};
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("queue:webhook:retry".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:webhook:retry")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let (item_a, item_b) = vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
            RedisValuePayload::List(items) => (items[0].clone(), items[1].clone()),
            other => panic!("expected List key detail, got {other:?}"),
        });

        // 1. Editing List row 0 stays attached when TTL save reloads the same value at index 0.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, item_a.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("A_edited"), window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));

        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "queue:webhook:retry".into(),
            exists: true,
            key_type: RedisKeyType::List,
            ttl_seconds: Some(300),
            total_length: 2,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::List(vec![item_a.clone(), item_b.clone()]),
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "A_edited"
        );

        // 2. Concurrent LPOP shifts index 0 from item_a to item_b; TTL save reloads [0: item_b]
        //    and MUST detach the active List edit instead of letting LSET 0 overwrite item_b!
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "queue:webhook:retry".into(),
            exists: true,
            key_type: RedisKeyType::List,
            ttl_seconds: Some(600),
            total_length: 1,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::List(vec![item_b.clone()]),
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 600, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: "A_edited".into(),
            }]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Submitting List edit is now a complete no-op (must NOT invoke LSET 0 on item_b).
        let mutate_calls_before = harness
            .redis_mutate_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.submit_list_edit(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            mutate_calls_before
        );

        // 3. Key type change while editing List row 0 also detaches and accumulates safely.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, item_b.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("B_edited"), window, cx);
            });
        });
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "queue:webhook:retry".into(),
            exists: true,
            key_type: RedisKeyType::String,
            ttl_seconds: Some(600),
            total_length: 11,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: "now-string!".into(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 600, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                DetachedRedisCollectionEdit::List {
                    value: "A_edited".into(),
                },
                DetachedRedisCollectionEdit::List {
                    value: "B_edited".into(),
                },
            ]
        );

        // Discarding clears all detached edits cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // 4. Hash inline edit detaches when the target field disappears concurrently or via HDEL.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let (field_1, val_1, field_2, val_2) =
            vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
                RedisValuePayload::Hash(entries) => (
                    entries[0].0.clone(),
                    entries[0].1.clone(),
                    entries[1].0.clone(),
                    entries[1].1.clone(),
                ),
                other => panic!("expected Hash key detail, got {other:?}"),
            });

        // Concurrent HDEL removes field_1 while the user is editing it to an empty string "".
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some(""), window, cx);
            });
        });
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "session:user:1042".into(),
            exists: true,
            key_type: RedisKeyType::Hash,
            ttl_seconds: Some(300),
            total_length: 1,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::Hash(vec![(field_2.clone(), val_2.clone())]),
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).editing_hash_field().is_none()));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::Hash {
                field: field_1.clone(),
                value: String::new(),
            }]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Local HDEL on an actively edited Hash field also detaches and preserves the draft.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_hash_field(field_2.clone(), val_2.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("local_hdel_draft"), window, cx);
                v.submit_hash_delete(field_2.clone(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).editing_hash_field().is_none()));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                DetachedRedisCollectionEdit::Hash {
                    field: field_1,
                    value: String::new(),
                },
                DetachedRedisCollectionEdit::Hash {
                    field: field_2,
                    value: "local_hdel_draft".into(),
                },
            ]
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
    }

    #[gpui::test]
    fn redis_empty_string_inline_edit_survives_reload_failure_and_disconnect(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::RedisValuePayload;
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::{
            DetachedRedisCollectionEdit, PendingRedisLocalAction,
        };
        use dbgate_gpui::ui::workbench::PendingGuardAction;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).redis_views().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let redis_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_browser_tab_for_connection(
                    "conn-prof-cache-redis",
                    Some("queue:webhook:retry".into()),
                    window,
                    cx,
                )
            })
        });
        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:webhook:retry")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let first_item = vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
            RedisValuePayload::List(items) => items[0].clone(),
            other => panic!("expected List key detail, got {other:?}"),
        });

        // 1. Edit List row 0 to an intentional empty string "" and hit a non-disconnecting
        //    reload failure after SetTtl succeeds.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, first_item.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some(""), window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));

        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM lrange denied after expire",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 180, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert!(!vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: String::new(),
            }]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).mutations_disabled()));

        // Refresh and close-tab guards protect the detached empty-string draft until discarded.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            Some(PendingRedisLocalAction::Refresh)
        );
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.cancel_pending_local_action(cx));
        });
        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        // Discarding clears the detached empty-string edit and exits recovery UI cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

        // Reload the List key cleanly.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 2. Verify a JUST-submitted empty-string LSET is NOT spuriously detached on reload failure.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, first_item.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some(""), window, cx);
            });
        });
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM lrange denied after lset",
        ));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.submit_list_edit(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

        // Reload the List key again before testing the disconnecting reload failure.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 3. Disconnecting reload failure after SetTtl preserves the intentional empty-string
        //    List inline edit, retains the tab on disconnect, and renders the recovery UI!
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, String::new(), window, cx);
                v.set_collection_draft_inputs(None, Some(""), window, cx);
            });
        });
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(
            CommandError::connection_closed(None, "connection dropped after SetTtl"),
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 240, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || !view.read(cx).is_disconnected())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
        assert!(vcx.update(|_, cx| view.read(cx).is_disconnected()));
        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: String::new(),
            }]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(app.request_close_tab(&redis_tab_id, cx));
                assert_eq!(
                    app.pending_guard_action(),
                    Some(&PendingGuardAction::CloseTab {
                        tab_id: redis_tab_id.clone()
                    })
                );
                app.cancel_pending_guard(cx);
            });
        });

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_draft(window, cx));
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
        assert!(!vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

        vcx.update(|_, cx| {
            wb.update(cx, |app, cx| {
                assert!(!app.request_close_tab(&redis_tab_id, cx));
            });
        });
        assert!(vcx.update(|_, cx| !wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
    }

    #[gpui::test]
    fn redis_filtered_scan_syncs_sidebar_db_size_after_off_page_key_deletion(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Seed an off-page single-member Set that is NOT present in page 1 of session.keys.
        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_set("offpage:ephemeral:set", vec!["only_member".into()])
                    .await;
            });
        });

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        let page_1_keys = vec![
            RedisKeyEntry {
                key: "session:user:1042".into(),
                key_type: RedisKeyType::Hash,
                ttl_seconds: Some(300),
            },
            RedisKeyEntry {
                key: "rate:api:checkout".into(),
                key_type: RedisKeyType::String,
                ttl_seconds: Some(60),
            },
        ];
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: page_1_keys.clone(),
                    cursor: 2,
                    has_more: true,
                    total_db_keys: 50,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (sb_db_size_before, sb_has_offpage) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db_size,
                        keys.iter().any(|k| k.key == "offpage:ephemeral:set"),
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db_size_before, 50);
        assert!(!sb_has_offpage);

        // Locate the off-page key via search filter "offpage:*".
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "offpage:ephemeral:set".into(),
                        key_type: RedisKeyType::Set,
                        ttl_seconds: None,
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 50,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("offpage:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("offpage:ephemeral:set".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "offpage:ephemeral:set")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Delete the off-page key's last member; KeyMutated sees removed == 0, then the
        // post-mutation filtered scan returns total_db_keys == 49 via FilteredScanSucceeded!
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: Vec::new(),
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 49,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_set_remove("only_member".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_db_size, wb_keys, wb_stale) = vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        keys_stale,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        Some((info.db_size, keys.clone(), *keys_stale))
                    }
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(wb_db_size, 49);
        assert_eq!(wb_keys.len(), page_1_keys.len());
        assert!(!wb_stale);

        let sb_db_size_after = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some(info.db_size),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db_size_after, 49);
    }

    #[gpui::test]
    fn redis_key_mutation_invalidates_stale_concurrent_sibling_scan(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_set("session:ephemeral:set", vec!["only_member".into()])
                    .await;
            });
        });

        // Open a second unfiltered sibling Redis tab.
        let _sibling_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let filtered_tab = views[0].clone();
        let sibling_tab = views[1].clone();

        // Capture the pre-deletion snapshot of Sidebar keys and db_size.
        let (stale_keys_snapshot, db_size_before) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((keys, info.db_size)),
                    _ => None,
                })
                .unwrap()
        });
        assert!(
            stale_keys_snapshot
                .iter()
                .any(|k| k.key == "session:ephemeral:set")
        );

        // Filter filtered_tab to "session:*" and select "session:ephemeral:set".
        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| filtered_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| {
                v.select_key("session:ephemeral:set".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            filtered_tab.read(cx).is_loading_detail()
                || filtered_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:ephemeral:set")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Sibling tab starts an unfiltered SCAN BEFORE filtered_tab deletes the key.
        let stale_scan_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(stale_scan_gate.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: stale_keys_snapshot.clone(),
                    cursor: 0,
                    has_more: false,
                    total_db_keys: db_size_before,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        stale_scan_gate.wait_until_entered(vcx);

        // 2. While sibling_tab's unfiltered SCAN is in flight, filtered_tab deletes
        //    "session:ephemeral:set" (SREM -> KeyMutated -> filtered scan).
        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| {
                v.submit_set_remove("only_member".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            filtered_tab.read(cx).is_mutating() || filtered_tab.read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Confirm deletion landed immediately in Sidebar & Object Finder.
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:ephemeral:set")
                .is_empty()
        }));

        // 3. Release sibling_tab's OLDER unfiltered SCAN containing the deleted key.
        stale_scan_gate.release();
        stale_scan_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Stale sibling SCAN MUST be ignored: deleted key stays removed and db_size stays decremented!
        let (sb_db_size, sb_has_deleted, sb_has_other) = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some((
                        info.db_size,
                        keys.iter().any(|k| k.key == "session:ephemeral:set"),
                        keys.iter().any(|k| k.key == "rate:api:checkout"),
                    )),
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(sb_db_size, db_size_before - 1);
        assert!(!sb_has_deleted);
        assert!(sb_has_other);
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:ephemeral:set")
                .is_empty()
        }));

        // 4. Stale sibling SCAN also cannot revert a newer TTL mutation on an existing key,
        //    while a fresh post-mutation sibling SCAN IS accepted normally.
        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            filtered_tab.read(cx).is_loading_detail()
                || filtered_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let stale_ttl_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(stale_ttl_gate.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(111),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: db_size_before - 1,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        stale_ttl_gate.wait_until_entered(vcx);

        vcx.update(|window, cx| {
            filtered_tab.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 777, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            filtered_tab.read(cx).is_mutating() || filtered_tab.read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        stale_ttl_gate.release();
        stale_ttl_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let sb_ttl = vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => keys
                        .into_iter()
                        .find(|k| k.key == "session:user:1042")
                        .and_then(|k| k.ttl_seconds),
                    _ => None,
                })
        });
        assert_eq!(sb_ttl, Some(777));

        // A brand-new unfiltered scan started AFTER the mutation IS accepted cleanly.
        vcx.update(|window, cx| {
            sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .any(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        info.db_size == db_size_before - 1
                            && keys.iter().all(|k| k.key != "session:ephemeral:set")
                            && keys
                                .iter()
                                .any(|k| k.key == "session:user:1042" && k.ttl_seconds == Some(777))
                    }
                    _ => false,
                })
        }));
    }

    #[gpui::test]
    fn redis_list_save_after_post_reload_external_lpop_aborts_atomically_and_detaches_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::RedisValuePayload;
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_list("queue:cas:orders", vec!["job-A".into(), "job-B".into()])
                    .await;
                harness
                    .inner
                    .seed_redis_list(
                        "queue:cas:empty_edit",
                        vec!["first".into(), "second".into()],
                    )
                    .await;
            });
        });

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("queue:cas:orders".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:cas:orders")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. User begins editing index 0 ("job-A") to "job-A-edited".
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "job-A".into(), window, cx);
                v.set_collection_draft_inputs(None, Some("job-A-edited"), window, cx);
            });
        });

        // External client performs LPOP after the last UI reload; index 0 is now "job-B".
        let popped = vcx.update(|_, cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(async { harness.inner.redis_list_lpop("queue:cas:orders").await })
        });
        assert_eq!(popped.as_deref(), Some("job-A"));

        // Submitting LSET must atomically abort on expected_value mismatch and detach the draft.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.submit_list_edit(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        // Server state must be untouched: index 0 is still "job-B".
        let server_items = vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                match harness
                    .inner
                    .redis_get("conn-prof-cache-redis", "queue:cas:orders")
                    .await
                    .unwrap()
                    .payload
                {
                    RedisValuePayload::List(items) => items,
                    other => panic!("expected List payload, got {other:?}"),
                }
            })
        });
        assert_eq!(server_items, vec!["job-B".to_string()]);

        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: "job-A-edited".into(),
            }]
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).error_message().map(str::to_owned)),
            Some(
                "편집 중이던 List 항목의 원본 값이 변경되었거나 이동되어 저장을 취소했습니다. 최신 목록을 확인한 뒤 다시 반영하세요."
                    .to_string()
            )
        );
        assert!(vcx.update(|_, cx| view.read(cx).status_notice().is_none()));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));

        // Re-submitting List edit is now blocked (no-op).
        let calls_before = harness
            .redis_mutate_calls
            .load(std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.submit_list_edit(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            harness
                .redis_mutate_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            calls_before
        );

        // 2. Empty-string edited value ("") is also detached cleanly on external LPOP conflict.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.select_key("queue:cas:empty_edit".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:cas:empty_edit")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "first".into(), window, cx);
                v.set_collection_draft_inputs(None, Some(""), window, cx);
            });
        });
        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                assert_eq!(
                    harness.inner.redis_list_lpop("queue:cas:empty_edit").await,
                    Some("first".into())
                );
            });
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.submit_list_edit(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), None);
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: String::new(),
            }]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));

        // 3. After refreshing to the latest list, a matching CAS LSET succeeds normally.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.request_refresh(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view.read(cx).key_detail().is_none()
                || view.read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "second".into(), window, cx);
                v.set_collection_draft_inputs(None, Some("second-updated"), window, cx);
                v.submit_list_edit(window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| view.read(cx).error_message().is_none()));
        let updated_items = vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                match harness
                    .inner
                    .redis_get("conn-prof-cache-redis", "queue:cas:empty_edit")
                    .await
                    .unwrap()
                    .payload
                {
                    RedisValuePayload::List(items) => items,
                    other => panic!("expected List payload, got {other:?}"),
                }
            })
        });
        assert_eq!(updated_items, vec!["second-updated".to_string()]);
    }

    #[gpui::test]
    fn redis_detached_banner_discard_only_clears_detached_edits_preserving_active_and_ttl_drafts(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyDetail, RedisKeyType, RedisValuePayload};
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("queue:webhook:retry".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:webhook:retry")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let (item_a, item_b) =
            vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
                RedisValuePayload::List(items) => (items[0].clone(), items[1].clone()),
                other => panic!("expected List key detail, got {other:?}"),
            });

        // Produce a detached List edit via concurrent shift during TTL reload.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, item_a.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("detached_list_draft"), window, cx);
            });
        });
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "queue:webhook:retry".into(),
            exists: true,
            key_type: RedisKeyType::List,
            ttl_seconds: Some(300),
            total_length: 1,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::List(vec![item_b.clone()]),
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Start a NEW active List edit AND edit TTL input while the detached banner is visible.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, item_b.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("active_list_edit"), window, cx);
                v.set_ttl_input_text("999", window, cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: "detached_list_draft".into(),
            }]
        );

        // Scoped discard MUST clear ONLY detached edits and preserve active List edit + TTL draft!
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.discard_detached_collection_edits(cx));
            window.refresh();
        });
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), "active_list_edit".to_string())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)),
            "999"
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));

        // Type change to String detaches the active List edit onto a live String view;
        // scoped discard MUST preserve both string_editor and ttl_input drafts!
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "queue:webhook:retry".into(),
            exists: true,
            key_type: RedisKeyType::String,
            ttl_seconds: Some(600),
            total_length: 13,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: "server-string".into(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 600, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_string_editor_text("unsaved-string-draft", window, cx);
                v.set_ttl_input_text("1234", window, cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: "active_list_edit".into(),
            }]
        );

        // Also verify discard_detached_collection_edits is a no-op while a mutation is in flight.
        let mutate_gate = AsyncGate::new();
        *harness.redis_mutate_gate.lock().unwrap() = Some(mutate_gate.clone());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("queue:webhook:retry".into(), 1234, window, cx);
            });
        });
        mutate_gate.wait_until_entered(vcx);
        assert!(vcx.update(|_, cx| view.read(cx).is_mutating()));
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| v.discard_detached_collection_edits(cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().len()),
            1
        );
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "queue:webhook:retry".into(),
            exists: true,
            key_type: RedisKeyType::String,
            ttl_seconds: Some(1234),
            total_length: 13,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: "server-string".into(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        mutate_gate.release();
        mutate_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Re-edit TTL so both string_editor and ttl_input have unsaved changes, then discard detached.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_ttl_input_text("2345", window, cx);
                v.discard_detached_collection_edits(cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
            "unsaved-string-draft"
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)),
            "2345"
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));

        // Also check Hash active edit preservation on scoped discard.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let (field_1, val_1, field_2, val_2) =
            vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
                RedisValuePayload::Hash(entries) => (
                    entries[0].0.clone(),
                    entries[0].1.clone(),
                    entries[1].0.clone(),
                    entries[1].1.clone(),
                ),
                other => panic!("expected Hash payload, got {other:?}"),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("detached_hash_val"), window, cx);
                v.submit_hash_delete(field_1.clone(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_hash_field(field_2.clone(), val_2.clone(), window, cx);
                v.set_collection_draft_inputs(None, Some("active_hash_edit"), window, cx);
                v.set_ttl_input_text("555", window, cx);
                v.discard_detached_collection_edits(cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_2.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (field_2, "active_hash_edit".to_string())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)),
            "555"
        );
    }

    #[gpui::test]
    fn redis_new_collection_draft_detaches_when_key_type_changes_to_string_or_zset(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyDetail, RedisKeyType, RedisValuePayload};
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Unsubmitted new Hash inputs (editing_hash_field == None) detach when TTL reload
        //    returns a String key, preserving the draft in the amber banner on the String screen.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("new_hash_field"), Some("new_hash_val"), window, cx);
            });
        });
        assert!(vcx.update(|_, cx| view.read(cx).editing_hash_field().is_none()));

        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "session:user:1042".into(),
            exists: true,
            key_type: RedisKeyType::String,
            ttl_seconds: Some(300),
            total_length: 10,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: "now-string".into(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| view.read(cx).key_detail().unwrap().key_type.clone()),
            RedisKeyType::String
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::CollectionDraft {
                key_type: RedisKeyType::Hash,
                field: "new_hash_field".into(),
                value: "new_hash_val".into(),
            }]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));

        // 2. Reload Hash, type new Hash inputs, then TTL reload returns ZSet:
        //    Hash field/value MUST detach and clear ZSet score/member inputs!
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key_type != RedisKeyType::Hash)
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("user_role"), Some("admin"), window, cx);
            });
        });
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "session:user:1042".into(),
            exists: true,
            key_type: RedisKeyType::ZSet,
            ttl_seconds: Some(300),
            total_length: 1,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::ZSet(vec![("alice".into(), "10".into())]),
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert_eq!(
            vcx.update(|_, cx| view.read(cx).key_detail().unwrap().key_type.clone()),
            RedisKeyType::ZSet
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::CollectionDraft {
                key_type: RedisKeyType::Hash,
                field: "user_role".into(),
                value: "admin".into(),
            }]
        );

        // 3. Typing new ZSet score/member and reloading a disappeared key (!exists)
        //    detaches the ZSet draft too and displays it in the deleted-key recovery card!
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("42.5"), Some("bob"), window, cx);
            });
        });
        *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
            key: "session:user:1042".into(),
            exists: false,
            key_type: RedisKeyType::String,
            ttl_seconds: None,
            total_length: 0,
            truncated: false,
            truncation_reason: None,
            payload: RedisValuePayload::String {
                value: String::new(),
                is_binary: false,
            },
            elapsed_ms: 1,
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 300, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_some_and(|d| !d.exists)));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (String::new(), String::new())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                DetachedRedisCollectionEdit::CollectionDraft {
                    key_type: RedisKeyType::Hash,
                    field: "user_role".into(),
                    value: "admin".into(),
                },
                DetachedRedisCollectionEdit::CollectionDraft {
                    key_type: RedisKeyType::ZSet,
                    field: "42.5".into(),
                    value: "bob".into(),
                },
            ]
        );
        assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
    }

    #[gpui::test]
    fn redis_sibling_filtered_scans_ignore_out_of_order_stale_db_size(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let _tab_b_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let tab_a = views[0].clone();
        let tab_b = views[1].clone();

        let read_db_sizes = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let wb_size = wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some(info.db_size),
                        _ => None,
                    })
                    .unwrap();
                let sb_size = wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some(info.db_size),
                        _ => None,
                    })
                    .unwrap();
                (wb_size, sb_size)
            })
        };

        // 1. Tab A starts an OLDER filtered scan (db_size = 100) gated in flight.
        let gate_old = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(gate_old.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 100,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        gate_old.wait_until_entered(vcx);

        // 2. While Tab A is in flight, Tab B starts a NEWER filtered scan (db_size = 88) and finishes first.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "rate:api:checkout".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: Some(60),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 88,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| {
                v.set_pattern("rate:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (88, 88));

        // 3. Release Tab A's OLDER filtered scan (db_size = 100): MUST be ignored!
        gate_old.release();
        gate_old.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (88, 88));

        // 4. An older UNFILTERED scan finishing after a newer FILTERED scan updates keys
        //    without regressing info.db_size!
        let gate_old_unfiltered = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(gate_old_unfiltered.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "unfiltered:fresh:key".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: None,
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 95,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        gate_old_unfiltered.wait_until_entered(vcx);

        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "rate:api:checkout".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: Some(60),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 85,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (85, 85));

        gate_old_unfiltered.release();
        gate_old_unfiltered.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert_eq!(read_db_sizes(vcx), (85, 85));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .sidebar_sessions(cx)
                .into_iter()
                .any(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        keys,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => {
                        keys.iter().any(|k| k.key == "unfiltered:fresh:key")
                    }
                    _ => false,
                })
        }));
    }

    #[gpui::test]
    fn redis_mutation_with_reload_failure_invalidates_stale_sibling_scan_and_marks_keys_stale(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_set("session:reloadfail:set", vec!["only_member".into()])
                    .await;
            });
        });

        let _sibling_tab_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let mut_tab = views[0].clone();
        let sibling_tab = views[1].clone();

        let read_shared_snapshot = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let wb_snap = wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            keys,
                            keys_stale,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => {
                            Some((info.db_size, keys.clone(), *keys_stale))
                        }
                        _ => None,
                    })
                    .unwrap();
                let sb_stale = wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            keys_stale,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some(keys_stale),
                        _ => None,
                    })
                    .unwrap();
                (wb_snap.0, wb_snap.1, wb_snap.2, sb_stale)
            })
        };

        let (db_size_before, stale_keys_snapshot, wb_stale_before, sb_stale_before) =
            read_shared_snapshot(vcx);
        assert!(!wb_stale_before);
        assert!(!sb_stale_before);
        assert!(
            stale_keys_snapshot
                .iter()
                .any(|k| k.key == "session:reloadfail:set")
        );
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:reloadfail:set")
                .iter()
                .any(|item| {
                    item.connection_id == "conn-prof-cache-redis"
                        && item.name == "session:reloadfail:set"
                })
        }));

        vcx.update(|window, cx| {
            mut_tab.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| mut_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|window, cx| {
            mut_tab.update(cx, |v, cx| {
                v.select_key("session:reloadfail:set".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            mut_tab.read(cx).is_loading_detail()
                || mut_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:reloadfail:set")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Sibling tab starts an unfiltered scan BEFORE the mutation; gate it in flight.
        let stale_scan_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(stale_scan_gate.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: stale_keys_snapshot.clone(),
                    cursor: 0,
                    has_more: false,
                    total_db_keys: db_size_before,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        stale_scan_gate.wait_until_entered(vcx);

        // 2. Mutation commits on Redis (deletes the Set key) but detail reload fails!
        *harness.redis_mutate_reload_error_next.lock().unwrap() = Some(CommandError::redis_command(
            Some("NOPERM".into()),
            "NOPERM smembers denied after srem",
        ));
        vcx.update(|window, cx| {
            mut_tab.update(cx, |v, cx| {
                v.submit_set_remove("only_member".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| mut_tab.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // Shared session & Sidebar MUST immediately be marked keys_stale = true,
        // and Object Finder MUST immediately exclude stale keys for this Redis session.
        let (_, _, wb_stale_after_fail, sb_stale_after_fail) = read_shared_snapshot(vcx);
        assert!(wb_stale_after_fail);
        assert!(sb_stale_after_fail);
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("")
                .iter()
                .all(|item| item.connection_id != "conn-prof-cache-redis")
                && wb
                    .read(cx)
                    .collect_finder_items("session:reloadfail:set")
                    .is_empty()
        }));

        // 3. Releasing sibling_tab's OLDER unfiltered scan MUST be ignored and MUST NOT clear keys_stale!
        stale_scan_gate.release();
        stale_scan_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (_, _, wb_stale_after_old_scan, sb_stale_after_old_scan) = read_shared_snapshot(vcx);
        assert!(wb_stale_after_old_scan);
        assert!(sb_stale_after_old_scan);
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("")
                .iter()
                .all(|item| item.connection_id != "conn-prof-cache-redis")
        }));

        // 4. A fresh unfiltered scan started AFTER the mutation clears keys_stale, syncs deletion,
        //    and restores surviving keys to Object Finder without reintroducing the deleted key.
        vcx.update(|window, cx| {
            sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (db_size_fresh, keys_fresh, wb_stale_fresh, sb_stale_fresh) =
            read_shared_snapshot(vcx);
        assert!(!wb_stale_fresh);
        assert!(!sb_stale_fresh);
        assert_eq!(db_size_fresh, db_size_before - 1);
        assert!(keys_fresh.iter().all(|k| k.key != "session:reloadfail:set"));
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("session:user:1042")
                .iter()
                .any(|item| {
                    item.connection_id == "conn-prof-cache-redis"
                        && item.name == "session:user:1042"
                })
                && wb
                    .read(cx)
                    .collect_finder_items("session:reloadfail:set")
                    .is_empty()
        }));

        // 5. Missing-preview outcome (preview: None, reload_error: None) also invalidates stale
        //    sibling scans and marks keys_stale = true.
        vcx.update(|window, cx| {
            mut_tab.update(cx, |v, cx| {
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            mut_tab.read(cx).is_loading_detail()
                || mut_tab
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let stale_missing_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(stale_missing_gate.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: keys_fresh.clone(),
                    cursor: 0,
                    has_more: false,
                    total_db_keys: db_size_fresh,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        stale_missing_gate.wait_until_entered(vcx);

        harness
            .redis_mutate_missing_preview_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        vcx.update(|window, cx| {
            mut_tab.update(cx, |v, cx| {
                v.apply_ttl("session:user:1042".into(), 600, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| mut_tab.read(cx).is_mutating()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        stale_missing_gate.release();
        stale_missing_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (_, _, wb_stale_missing, sb_stale_missing) = read_shared_snapshot(vcx);
        assert!(wb_stale_missing);
        assert!(sb_stale_missing);
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .collect_finder_items("")
                .iter()
                .all(|item| item.connection_id != "conn-prof-cache-redis")
        }));
    }

    #[gpui::test]
    fn redis_filtered_scan_with_unknown_db_size_preserves_existing_session_total(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        let read_db_sizes = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let wb_size = wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some(info.db_size),
                        _ => None,
                    })
                    .unwrap();
                let sb_size = wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => Some(info.db_size),
                        _ => None,
                    })
                    .unwrap();
                (wb_size, sb_size, view.read(cx).total_db_keys())
            })
        };

        // Establish a known session total of 50 keys via an unfiltered scan.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![
                        RedisKeyEntry {
                            key: "session:user:1042".into(),
                            key_type: RedisKeyType::Hash,
                            ttl_seconds: Some(300),
                        },
                        RedisKeyEntry {
                            key: "rate:api:checkout".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: Some(60),
                        },
                    ],
                    cursor: 2,
                    has_more: true,
                    total_db_keys: 50,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (50, 50, 50));

        // 1. Filtered scan with DBSIZE denied (total_db_keys_known = false via MockBackend helper)
        //    MUST preserve the existing session total of 50!
        harness.inner.set_next_redis_scan_db_size_known(false);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (50, 50, 50));

        // 2. Empty filtered scan with DBSIZE denied (total_db_keys = 0, known = false)
        //    MUST also preserve the existing session total of 50!
        harness.inner.set_next_redis_scan_db_size_known(false);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("no_such_prefix:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (50, 50, 50));

        // 3. Partial unfiltered scan (has_more = true, total_db_keys_known = false)
        //    MUST NOT overwrite the session total with the page size.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 1,
                    has_more: true,
                    total_db_keys: 1,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (50, 50, 50));

        // 4. Complete single-page unfiltered scan (has_more = false, total_db_keys_known = false)
        //    DOES know the exact DB size (3 keys) and updates session total cleanly.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![
                        RedisKeyEntry {
                            key: "k1".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "k2".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "k3".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                    ],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 3,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (3, 3, 3));

        // 5. Subsequent filtered scan with a known DBSIZE updates session total cleanly.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 42,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(read_db_sizes(vcx), (42, 42, 42));
    }

    #[gpui::test]
    fn redis_single_page_unfiltered_scan_without_dbsize_blocks_older_filtered_scan_db_size(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let _tab_b_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let views = vcx.update(|_, cx| wb.read(cx).redis_views());
        let tab_a = views[0].clone();
        let tab_b = views[1].clone();

        let read_db_state = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let wb_state = wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => {
                            Some((info.db_size, info.db_size_known))
                        }
                        _ => None,
                    })
                    .unwrap();
                let sb_state = wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => {
                            Some((info.db_size, info.db_size_known))
                        }
                        _ => None,
                    })
                    .unwrap();
                (wb_state, sb_state)
            })
        };

        // 1. Tab A starts an OLDER filtered scan (DBSIZE Ok = 100), gated in flight.
        let gate_older_filtered = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(gate_older_filtered.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 100,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        gate_older_filtered.wait_until_entered(vcx);

        // 2. Tab B starts a NEWER complete single-page unfiltered scan with DBSIZE denied
        //    (has_more = false, total_db_keys_known = false) and finishes FIRST.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![
                        RedisKeyEntry {
                            key: "k1".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "k2".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "k3".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                    ],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 3,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert_eq!(read_db_state(vcx), ((3, true), (3, true)));
        assert_eq!(
            vcx.update(|_, cx| {
                let b = tab_b.read(cx);
                (b.total_db_keys(), b.total_db_keys_known())
            }),
            (3, true)
        );

        // 3. Release Tab A's OLDER filtered scan (DBSIZE = 100, known = true):
        //    MUST be ignored because Tab B already advanced redis_shared_db_size_applied_seq!
        gate_older_filtered.release();
        gate_older_filtered.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        assert_eq!(read_db_state(vcx), ((3, true), (3, true)));
        assert_eq!(
            vcx.update(|_, cx| {
                wb.read(cx)
                    .sidebar_redis_summary_label("conn-prof-cache-redis", cx)
            }),
            Some("db0 · 3 keys".to_string())
        );
    }

    #[gpui::test]
    fn redis_initial_connect_with_unknown_db_size_shows_unknown_until_resolved(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        harness
            .fake_live_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| wb.read(cx).profiles().is_empty()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Seed a deletable Set key so we can verify KeyMutated while db_size_known == false.
        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_set("session:unknown:set", vec!["only_member".into()])
                    .await;
            });
        });

        // 1. Connect a Redis session where DBSIZE is denied and has_more == true.
        harness.inner.set_next_redis_connect_db_size_known(false);
        let initial_session = vcx.update(|_, cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(harness.connect_saved_connection("prof-dev-redis", None, None))
                .expect("connect_saved_connection must succeed")
        });
        match &initial_session {
            ConnectSession::Redis {
                info,
                keys,
                has_more,
                ..
            } => {
                assert_eq!(info.db, 1);
                assert_eq!(info.db_size, 0);
                assert!(!info.db_size_known);
                assert!(!keys.is_empty());
                assert!(*has_more);
            }
            _ => panic!("expected Redis session"),
        }

        let initial_scan_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(initial_scan_gate.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![
                        RedisKeyEntry {
                            key: "session:unknown:set".into(),
                            key_type: RedisKeyType::Set,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "session:user:1042".into(),
                            key_type: RedisKeyType::Hash,
                            ttl_seconds: Some(300),
                        },
                    ],
                    cursor: 2,
                    has_more: true,
                    total_db_keys: 0,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });

        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.on_session_connected(initial_session, window, cx);
            });
        });
        initial_scan_gate.wait_until_entered(vcx);

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        let read_state = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let wb_info = wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-dev-redis" => {
                            Some((info.db, info.db_size, info.db_size_known))
                        }
                        _ => None,
                    })
                    .unwrap();
                let sb_info = wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-dev-redis" => {
                            Some((info.db, info.db_size, info.db_size_known))
                        }
                        _ => None,
                    })
                    .unwrap();
                let sb_label = wb
                    .read(cx)
                    .sidebar_redis_summary_label("conn-prof-dev-redis", cx)
                    .unwrap();
                let v = view.read(cx);
                let visible_count = v.keys().len();
                (
                    wb_info,
                    sb_info,
                    sb_label,
                    v.total_db_keys(),
                    v.total_db_keys_known(),
                    v.key_browser_header_label(),
                    v.key_list_subtitle(visible_count),
                )
            })
        };

        // Even before the initial scan finishes, session, sidebar, and browser all reflect unknown total.
        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (1, 0, false));
        assert_eq!(sb_info, (1, 0, false));
        assert_eq!(sb_label, "db1 · ? keys");
        assert_eq!(br_total, 0);
        assert!(!br_known);
        assert_eq!(br_header, "키 브라우저 (?)");
        assert!(br_sub.starts_with("DB ?개 중 "));

        // Release initial partial scan (has_more = true, total_db_keys_known = false):
        // must stay unknown and never report known 0!
        initial_scan_gate.release();
        initial_scan_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (1, 0, false));
        assert_eq!(sb_info, (1, 0, false));
        assert_eq!(sb_label, "db1 · ? keys");
        assert_eq!(br_total, 0);
        assert!(!br_known);
        assert_eq!(br_header, "키 브라우저 (?)");
        assert!(br_sub.starts_with("DB ?개 중 2개 로드"));

        // 2. Deleting a key while db_size_known == false keeps db_size_known == false.
        let post_mut_scan_gate = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(post_mut_scan_gate.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 1,
                    has_more: true,
                    total_db_keys: 0,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_set_remove("only_member".into(), window, cx);
            });
        });
        post_mut_scan_gate.wait_until_entered(vcx);

        let (wb_info, sb_info, sb_label, _, br_known, _, _) = read_state(vcx);
        assert_eq!(wb_info, (1, 0, false));
        assert_eq!(sb_info, (1, 0, false));
        assert_eq!(sb_label, "db1 · ? keys");
        assert!(!br_known);

        post_mut_scan_gate.release();
        post_mut_scan_gate.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        // 3. Filtered scan with DBSIZE Ok (even total_db_keys == 0) flips db_size_known to true
        //    and re-renders Sidebar + Browser cleanly!
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: Vec::new(),
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 0,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("empty:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (1, 0, true));
        assert_eq!(sb_info, (1, 0, true));
        assert_eq!(sb_label, "db1 · 0 keys");
        assert_eq!(br_total, 0);
        assert!(br_known);
        assert_eq!(br_header, "키 브라우저 (0)");
        assert!(br_sub.starts_with("DB 0개 중 0개 로드"));

        // 4. Switching DB with DBSIZE denied resets db_size_known to false, then a complete
        //    single-page unfiltered scan resolves db_size_known to true with exact live key count.
        harness.inner.set_next_redis_connect_db_size_known(false);
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "db2:partial".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: None,
                    }],
                    cursor: 1,
                    has_more: true,
                    total_db_keys: 0,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.request_switch_db(2, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-dev-redis")
                || view.read(cx).current_db() != 2
                || view.read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, _, br_known, br_header, _) = read_state(vcx);
        assert_eq!(wb_info, (2, 0, false));
        assert_eq!(sb_info, (2, 0, false));
        assert_eq!(sb_label, "db2 · ? keys");
        assert!(!br_known);
        assert_eq!(br_header, "키 브라우저 (?)");

        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![
                        RedisKeyEntry {
                            key: "a".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "b".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                        RedisKeyEntry {
                            key: "c".into(),
                            key_type: RedisKeyType::String,
                            ttl_seconds: None,
                        },
                    ],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 0,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.scan_keys(true, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (2, 3, true));
        assert_eq!(sb_info, (2, 3, true));
        assert_eq!(sb_label, "db2 · 3 keys");
        assert_eq!(br_total, 3);
        assert!(br_known);
        assert_eq!(br_header, "키 브라우저 (3)");
        assert!(br_sub.starts_with("DB 3개 중 3개 로드"));
    }

    #[gpui::test]
    fn redis_inline_edit_row_switch_detaches_modified_and_new_drafts_without_clobbering(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{RedisKeyType, RedisValuePayload};
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::redis_browser::DetachedRedisCollectionEdit;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

        // Seed a deterministic 2-item List key for List inline-edit row switching checks.
        vcx.update(|_, cx| {
            TokioBridge::global(cx).handle().block_on(async {
                harness
                    .inner
                    .seed_redis_list("queue:row_switch:test", vec!["A".into(), "B".into()])
                    .await;
            });
        });

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_key("queue:row_switch:test".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "queue:row_switch:test")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. List: unmodified row 0 -> switch to row 1 MUST NOT detach.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_list_index(0, "A".into(), window, cx);
                v.begin_edit_list_index(1, "B".into(), window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(1));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "B"
        );
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));

        // 2. List: modified row 1 ("B" -> "B-edited") -> switch to row 0 detaches "B-edited".
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some("B-edited"), window, cx);
                v.begin_edit_list_index(0, "A".into(), window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "A"
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::List {
                value: "B-edited".into(),
            }]
        );

        // 3. List: modified row 0 ("A" -> "") -> switch to row 1 detaches empty-string edit.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some(""), window, cx);
                v.begin_edit_list_index(1, "B".into(), window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(1));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "B"
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                DetachedRedisCollectionEdit::List {
                    value: "B-edited".into(),
                },
                DetachedRedisCollectionEdit::List {
                    value: String::new(),
                },
            ]
        );

        // 4. List: re-clicking edit on the same row 1 preserves in-progress value without detaching.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some("B-in-progress"), window, cx);
                v.begin_edit_list_index(1, "B".into(), window, cx);
            });
        });
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(1));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "B-in-progress"
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().len()),
            2
        );

        // 5. List: unsubmitted new List item (editing_list_index == None) detaches on row edit click.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.set_collection_draft_inputs(None, Some("new-list-draft"), window, cx);
                v.begin_edit_list_index(0, "A".into(), window, cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| view.read(cx).editing_list_index()), Some(0));
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
            "A"
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::CollectionDraft {
                key_type: RedisKeyType::List,
                field: String::new(),
                value: "new-list-draft".into(),
            }]
        );

        // Switch to a Hash key for Hash inline-edit row switching checks.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.select_key("session:user:1042".into(), window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            view.read(cx).is_loading_detail()
                || view
                    .read(cx)
                    .key_detail()
                    .is_none_or(|d| d.key != "session:user:1042")
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let (field_1, val_1, field_2, val_2) =
            vcx.update(|_, cx| match &view.read(cx).key_detail().unwrap().payload {
                RedisValuePayload::Hash(entries) => (
                    entries[0].0.clone(),
                    entries[0].1.clone(),
                    entries[1].0.clone(),
                    entries[1].1.clone(),
                ),
                other => panic!("expected Hash payload, got {other:?}"),
            });
        assert_ne!(field_1, field_2);

        // 6. Hash: unmodified field switch MUST NOT detach.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
                v.begin_edit_hash_field(field_2.clone(), val_2.clone(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_2.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (field_2.clone(), val_2.clone())
        );
        assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));

        // 7. Hash: modified field value detaches Hash { field, value }.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some("val2-edited"), window, cx);
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_1.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            (field_1.clone(), val_1.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::Hash {
                field: field_2.clone(),
                value: "val2-edited".into(),
            }]
        );

        // 8. Hash: modified field value to "" detaches Hash { field, value: "" }.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(None, Some(""), window, cx);
                v.begin_edit_hash_field(field_2.clone(), val_2.clone(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_2.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                DetachedRedisCollectionEdit::Hash {
                    field: field_2.clone(),
                    value: "val2-edited".into(),
                },
                DetachedRedisCollectionEdit::Hash {
                    field: field_1.clone(),
                    value: String::new(),
                },
            ]
        );

        // 9. Hash: renamed field (even with original value) detaches Hash { field: renamed, value }.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("renamed_hash_field"), None, window, cx);
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_1.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![
                DetachedRedisCollectionEdit::Hash {
                    field: field_2.clone(),
                    value: "val2-edited".into(),
                },
                DetachedRedisCollectionEdit::Hash {
                    field: field_1.clone(),
                    value: String::new(),
                },
                DetachedRedisCollectionEdit::Hash {
                    field: "renamed_hash_field".into(),
                    value: val_2.clone(),
                },
            ]
        );

        // 10. Hash: re-clicking edit on the same field preserves both field and value inputs.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_collection_draft_inputs(Some("f1_wip"), Some("v1_wip"), window, cx);
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_1.clone())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
            ("f1_wip".to_string(), "v1_wip".to_string())
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().len()),
            3
        );

        // 11. Hash: unsubmitted new Hash field/value detaches as CollectionDraft on edit click.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.set_collection_draft_inputs(
                    Some("new_hash_field"),
                    Some("new_hash_val"),
                    window,
                    cx,
                );
                v.begin_edit_hash_field(field_1.clone(), val_1.clone(), window, cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_1)
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::CollectionDraft {
                key_type: RedisKeyType::Hash,
                field: "new_hash_field".into(),
                value: "new_hash_val".into(),
            }]
        );

        // Value-only unsubmitted new Hash draft also detaches on edit click.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.discard_draft(window, cx);
                v.set_collection_draft_inputs(None, Some("value_only_hash_draft"), window, cx);
                v.begin_edit_hash_field(field_2.clone(), val_2.clone(), window, cx);
            });
            window.refresh();
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).editing_hash_field().map(str::to_owned)),
            Some(field_2)
        );
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).detached_collection_edits().to_vec()),
            vec![DetachedRedisCollectionEdit::CollectionDraft {
                key_type: RedisKeyType::Hash,
                field: String::new(),
                value: "value_only_hash_draft".into(),
            }]
        );
    }

    #[gpui::test]
    fn redis_filtered_db_switch_retains_known_total_and_load_more_propagates_observed_db_size(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::backend::{ConnectSession, RedisKeyEntry, RedisKeyType, RedisScanPage};
        use dbgate_gpui::tokio_bridge::TokioBridge;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let harness = Arc::new(TestBackendHarness::new());
        let backend: Arc<dyn DbGateBackend> = harness.clone();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            WorkbenchApp::new(backend, DemoScene::RedisBrowser, window, cx)
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().is_empty()
                || wb.read(cx).redis_views()[0].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let tab_a = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
        let expected_small_db_total = vcx.update(|_, cx| {
            wb.read(cx)
                .sessions()
                .iter()
                .find_map(|s| match s {
                    ConnectSession::Redis {
                        connection_id,
                        info,
                        ..
                    } if connection_id == "conn-prof-cache-redis" => Some(info.db_size),
                    _ => None,
                })
                .unwrap()
        });
        assert!(expected_small_db_total > 0);

        let read_state = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let wb_info = wb
                    .read(cx)
                    .sessions()
                    .iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => {
                            Some((info.db, info.db_size, info.db_size_known))
                        }
                        _ => None,
                    })
                    .unwrap();
                let sb_info = wb
                    .read(cx)
                    .sidebar_sessions(cx)
                    .into_iter()
                    .find_map(|s| match s {
                        ConnectSession::Redis {
                            connection_id,
                            info,
                            ..
                        } if connection_id == "conn-prof-cache-redis" => {
                            Some((info.db, info.db_size, info.db_size_known))
                        }
                        _ => None,
                    })
                    .unwrap();
                let sb_label = wb
                    .read(cx)
                    .sidebar_redis_summary_label("conn-prof-cache-redis", cx)
                    .unwrap();
                let a = tab_a.read(cx);
                let visible_count = a.keys().len();
                (
                    wb_info,
                    sb_info,
                    sb_label,
                    a.total_db_keys(),
                    a.total_db_keys_known(),
                    a.key_browser_header_label(),
                    a.key_list_subtitle(visible_count),
                )
            })
        };

        // Establish a distinct db0 count (999) and an active search filter on tab_a before switching.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 999,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| {
                v.set_pattern("session:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| tab_a.read(cx).total_db_keys()), 999);

        // 1. Filtered DB switch to a small DB where switch_database knows exact db_size
        //    (db_size_known = true), while the follow-up filtered scan has DBSIZE denied
        //    (total_db_keys_known = false): BOTH sidebar and filtered browser retain exact count!
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "session:user:1042".into(),
                        key_type: RedisKeyType::Hash,
                        ttl_seconds: Some(300),
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 0,
                    total_db_keys_known: false,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|_, cx| {
            tab_a.update(cx, |v, cx| v.request_switch_db(2, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-cache-redis")
                || tab_a.read(cx).current_db() != 2
                || tab_a.read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (2, expected_small_db_total, true));
        assert_eq!(sb_info, (2, expected_small_db_total, true));
        assert_eq!(sb_label, format!("db2 · {expected_small_db_total} keys"));
        assert_eq!(br_total, expected_small_db_total);
        assert!(br_known);
        assert_eq!(br_header, format!("키 브라우저 ({expected_small_db_total})"));
        assert!(br_sub.starts_with(&format!("DB {expected_small_db_total}개 중 1개 로드")));

        // 2. Open a sibling Redis tab and switch to db3 with db_size_known = false, has_more = true.
        let _tab_b_id = vcx.update(|window, cx| {
            wb.update(cx, |app, cx| {
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).redis_views().len() < 2
                || wb.read(cx).redis_views()[1].read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        let tab_b = vcx.update(|_, cx| wb.read(cx).redis_views()[1].clone());

        harness.inner.set_next_redis_connect_db_size_known(false);
        let initial_partial_page = RedisScanPage {
            keys: vec![RedisKeyEntry {
                key: "db3:page1".into(),
                key_type: RedisKeyType::String,
                ttl_seconds: None,
            }],
            cursor: 10,
            has_more: true,
            total_db_keys: 0,
            total_db_keys_known: false,
            elapsed_ms: 1,
        };
        {
            let mut q = harness.redis_scan_queue.lock().unwrap();
            q.push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(initial_partial_page.clone()),
            });
            q.push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(initial_partial_page),
            });
        }
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.request_switch_db(3, cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            wb.read(cx).is_connection_switching("conn-prof-cache-redis")
                || tab_a.read(cx).current_db() != 3
                || tab_b.read(cx).current_db() != 3
                || tab_a.read(cx).is_loading()
                || tab_b.read(cx).is_loading()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, _) = read_state(vcx);
        assert_eq!(wb_info, (3, 0, false));
        assert_eq!(sb_info, (3, 0, false));
        assert_eq!(sb_label, "db3 · ? keys");
        assert_eq!(br_total, 0);
        assert!(!br_known);
        assert_eq!(br_header, "키 브라우저 (?)");

        // Start an OLDER slower unfiltered scan on tab_b returning total_db_keys = 50, gated in flight.
        let gate_older_unfiltered = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(gate_older_unfiltered.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "db3:stale".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: None,
                    }],
                    cursor: 1,
                    has_more: true,
                    total_db_keys: 50,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| {
                v.set_pattern("*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        gate_older_unfiltered.wait_until_entered(vcx);

        // Trigger load-more (scan_keys(false)) on tab_a returning total_db_keys = 77, known = true.
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "db3:page2".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: None,
                    }],
                    cursor: 20,
                    has_more: true,
                    total_db_keys: 77,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| v.scan_keys(false, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (3, 77, true));
        assert_eq!(sb_info, (3, 77, true));
        assert_eq!(sb_label, "db3 · 77 keys");
        assert_eq!(br_total, 77);
        assert!(br_known);
        assert_eq!(br_header, "키 브라우저 (77)");
        assert!(br_sub.starts_with("DB 77개 중 2개 로드"));

        // Release tab_b's OLDER slower unfiltered scan (total_db_keys = 50):
        // MUST NOT overwrite 77 in WorkbenchApp / Sidebar!
        gate_older_unfiltered.release();
        gate_older_unfiltered.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, _, _, _, _) = read_state(vcx);
        assert_eq!(wb_info, (3, 77, true));
        assert_eq!(sb_info, (3, 77, true));
        assert_eq!(sb_label, "db3 · 77 keys");

        // Also verify an older slower filtered scan (total_db_keys = 44) cannot overwrite
        // a newer load-more scan (total_db_keys = 88).
        let gate_older_filtered = AsyncGate::new();
        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: Some(gate_older_filtered.clone()),
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "db3:filtered".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: None,
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 44,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_b.update(cx, |v, cx| {
                v.set_pattern("db3:*", window, cx);
                v.scan_keys(true, window, cx);
            });
        });
        gate_older_filtered.wait_until_entered(vcx);

        harness
            .redis_scan_queue
            .lock()
            .unwrap()
            .push_back(RedisScanBehavior {
                gate: None,
                outcome: RedisScanOutcome::Page(RedisScanPage {
                    keys: vec![RedisKeyEntry {
                        key: "db3:page3".into(),
                        key_type: RedisKeyType::String,
                        ttl_seconds: None,
                    }],
                    cursor: 0,
                    has_more: false,
                    total_db_keys: 88,
                    total_db_keys_known: true,
                    elapsed_ms: 1,
                }),
            });
        vcx.update(|window, cx| {
            tab_a.update(cx, |v, cx| v.scan_keys(false, window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
        assert_eq!(wb_info, (3, 88, true));
        assert_eq!(sb_info, (3, 88, true));
        assert_eq!(sb_label, "db3 · 88 keys");
        assert_eq!(br_total, 88);
        assert!(br_known);
        assert_eq!(br_header, "키 브라우저 (88)");
        assert!(br_sub.starts_with("DB 88개 중 3개 로드"));

        gate_older_filtered.release();
        gate_older_filtered.wait_until_completed(vcx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| tab_b.read(cx).is_loading()) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let (wb_info, sb_info, sb_label, _, _, _, _) = read_state(vcx);
        assert_eq!(wb_info, (3, 88, true));
        assert_eq!(sb_info, (3, 88, true));
        assert_eq!(sb_label, "db3 · 88 keys");
    }

    #[test]
    fn preserve_column_order_keeps_custom_order_across_reloads() {
        use dbgate_gpui::ui::pg_data_grid::preserve_column_order;

        let make_col = |name: &str| PgColumnMeta {
            name: name.to_string(),
            type_name: "text".to_string(),
            type_oid: 25,
            is_primary_key: false,
            is_foreign_key: false,
            nullable: true,
            has_default: false,
            is_identity: false,
            is_generated: false,
            editable: true,
        };

        let prev = vec![make_col("id"), make_col("status"), make_col("amount"), make_col("memo")];
        let custom_order = vec![2, 0, 3, 1]; // amount, id, memo, status

        // Same columns on reload -> exact custom order preserved
        let same_next = prev.clone();
        assert_eq!(
            preserve_column_order(&prev, &custom_order, &same_next),
            vec![2, 0, 3, 1]
        );

        // One column removed ("memo") and one added ("created_at") -> preserved relative order + new at end
        let evolved_next = vec![
            make_col("id"),
            make_col("status"),
            make_col("amount"),
            make_col("created_at"),
        ];
        assert_eq!(
            preserve_column_order(&prev, &custom_order, &evolved_next),
            vec![2, 0, 1, 3]
        );
    }

    #[gpui::test]
    fn pg_data_grid_supports_column_reordering_preserves_order_and_edits_canonical_column(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
        use gpui_component::table::TableDelegate as _;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (grid, vcx) = cx.add_window_view(|window, cx| {
            PgDataGridView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "public".into(),
                "orders".into(),
                "table".into(),
                false,
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).is_loading() || grid.read(cx).settled_load_count() == 0)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let original_order = vcx.update(|_, cx| grid.read(cx).column_order_names(cx));
        assert!(original_order.len() >= 4, "expected >=4 columns, got {original_order:?}");
        let moved_col_name = original_order[3].clone();

        // TableState must allow moving data columns while keeping column 0 (#) pinned & immovable.
        let (col_movable, col0_movable, col1_movable) = vcx.update(|_, cx| {
            let ts = grid.read(cx).table_state();
            let tbl = ts.read(cx);
            (
                tbl.col_movable,
                tbl.delegate().column(0, cx).movable,
                tbl.delegate().column(1, cx).movable,
            )
        });
        assert!(col_movable, "PgDataGrid TableState must enable col_movable");
        assert!(!col0_movable, "row action column 0 (#) must stay immovable");
        assert!(col1_movable, "data columns must be movable");

        // Attempting to move column 0 or move a data column into slot 0 must be ignored.
        vcx.update(|window, cx| {
            let ts = grid.read(cx).table_state();
            ts.update(cx, |tbl, cx| {
                tbl.delegate_mut().move_column(0, 2, window, cx);
                tbl.delegate_mut().move_column(2, 0, window, cx);
            });
        });
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).column_order_names(cx)),
            original_order,
            "pinned row action column 0 must not move"
        );

        // Move visual column 4 (data index 3 = `moved_col_name`) to visual column 1 (first data slot).
        vcx.update(|window, cx| {
            let ts = grid.read(cx).table_state();
            ts.update(cx, |tbl, cx| {
                let expected = tbl.delegate_mut().fit_column(4, window, cx).unwrap();
                tbl.delegate_mut().move_column(4, 1, window, cx);
                tbl.refresh(cx);
                assert_eq!(tbl.delegate_mut().fit_column(1, window, cx), Some(expected));
                assert!(tbl.fit_col(1, window, cx));
                assert!(tbl.col_width(1).unwrap() >= expected);
            });
        });
        let reordered = vcx.update(|_, cx| grid.read(cx).column_order_names(cx));
        assert_eq!(reordered[0], moved_col_name);
        assert_eq!(reordered[1], original_order[0]);

        // Reloading data must preserve the user's custom column order.
        let prev_loads = vcx.update(|_, cx| grid.read(cx).settled_load_count());
        vcx.update(|window, cx| {
            grid.update(cx, |v, cx| v.reload_data(window, cx));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).settled_load_count() <= prev_loads)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).column_order_names(cx)),
            reordered,
            "reload_data must preserve reordered columns"
        );

        // Selecting visual column 1 must resolve to moved canonical column 3, and editing it
        // must keep TableState's visual selection at (0, 1) and update `moved_col_name`.
        vcx.update(|_, cx| {
            let ts = grid.read(cx).table_state();
            ts.update(cx, |tbl, cx| {
                tbl.set_selected_cell(0, 1, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
            Some((0, 1)),
            "visual selection must remain at (0, 1) on the moved column"
        );
        vcx.update(|window, cx| {
            grid.update(cx, |v, cx| {
                v.begin_edit_cell(0, 3, window, cx);
                v.set_inline_edit_text("refunded", window, cx);
                assert!(v.commit_inline_edit(window, cx));
            });
        });
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
            Some((0, 1)),
            "begin_edit_cell on canonical col 3 must select its reordered visual col 1"
        );
        let preview = vcx.update(|_, cx| grid.read(cx).build_pending_changes_preview(cx));
        assert_eq!(preview.updates.len(), 1);
        assert!(
            preview.updates[0].changes.contains_key(&moved_col_name),
            "edit after column reorder must target canonical column '{moved_col_name}', got {:?}",
            preview.updates[0].changes
        );

        // Reset restores canonical column order and re-syncs visual selection to (0, 4).
        vcx.update(|_, cx| {
            grid.update(cx, |v, cx| v.reset_column_order(cx));
        });
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).column_order_names(cx)),
            original_order,
            "reset_column_order must restore canonical column order"
        );
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
            Some((0, 4)),
            "reset_column_order must re-sync visual selection to canonical col 3 -> visual col 4"
        );
    }

    #[gpui::test]
    fn pg_sql_editor_supports_result_column_reordering_and_reset(
        cx: &mut gpui::TestAppContext,
    ) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        use dbgate_gpui::ui::pg_sql_editor::PgSqlEditorView;
        use gpui_component::table::TableDelegate as _;

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (editor, vcx) = cx.add_window_view(|window, cx| {
            PgSqlEditorView::new(
                backend,
                "conn-prof-shop-pg".into(),
                "Shop PG · commerce".into(),
                false,
                window,
                cx,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| editor.read(cx).result_column_names(cx).is_empty())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

        let original_cols = vcx.update(|_, cx| editor.read(cx).result_column_names(cx));
        assert!(original_cols.len() >= 3, "expected >=3 SQL result columns, got {original_cols:?}");
        assert!(
            vcx.update(|_, cx| editor.read(cx).result_table_state().read(cx).col_movable),
            "SQL result table must enable col_movable"
        );

        vcx.update(|window, cx| {
            let ts = editor.read(cx).result_table_state();
            ts.update(cx, |tbl, cx| {
                let expected = tbl.delegate_mut().fit_column(2, window, cx).unwrap();
                tbl.delegate_mut().move_column(2, 0, window, cx);
                tbl.refresh(cx);
                assert_eq!(tbl.delegate_mut().fit_column(0, window, cx), Some(expected));
                assert!(tbl.fit_col(0, window, cx));
                assert!(tbl.col_width(0).unwrap() >= expected);
            });
        });
        let moved_cols = vcx.update(|_, cx| editor.read(cx).result_column_names(cx));
        assert_eq!(moved_cols[0], original_cols[2]);
        assert_eq!(moved_cols[1], original_cols[0]);

        vcx.update(|_, cx| {
            editor.update(cx, |v, cx| v.reset_result_column_order(cx));
        });
        assert_eq!(
            vcx.update(|_, cx| editor.read(cx).result_column_names(cx)),
            original_cols,
            "reset_result_column_order must restore original SQL result column order"
        );
    }
}
