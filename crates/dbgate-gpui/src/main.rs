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

fn main() {
    dbgate_core::init_crypto_provider();
    let launch = LaunchConfig::detect();
    let app = gpui_platform::application().with_assets(Assets);

    app.run(move |cx| {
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
        ConnectInput, DbGateBackend, EngineKind, PgTableQueryOptions, ProfileAppearance,
        RedisValuePayload, SavedConnectionFolder, SavedConnectionProfile,
        SavedProfile, SshAuthMode,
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
        compute_dirty_change_count, next_staged_insert_id, resolve_inline_text_commit,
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
        updates.insert("90421".to_string(), row_edits);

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

        let mut updates: BTreeMap<String, BTreeMap<String, PgCellValue>> = BTreeMap::new();
        updates.entry("90421".into()).or_default().insert(
            "amount".into(),
            PgCellValue::Value {
                value: "77000".into(),
            },
        );
        updates
            .entry("90421".into())
            .or_default()
            .insert("memo".into(), PgCellValue::Null);
        updates.entry("90420".into()).or_default().insert(
            "amount".into(),
            PgCellValue::Value {
                value: " 88000 ".into(),
            },
        );

        let mut deletes = HashSet::new();
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 4);

        // Deleting row 90421 excludes its 2 cell edits from count & payload
        deletes.insert("90421".to_string());
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 3);
        let eff = build_effective_updates(&updates, &deletes);
        assert!(!eff.contains_key("90421"));
        assert!(eff.contains_key("90420"));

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
        snapshots.insert(rows[0].row_id.clone(), rows[0].clone());
        snapshots.insert(rows[1].row_id.clone(), rows[1].clone());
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
        bad_updates.entry("90420".into()).or_default().insert(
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
}
