use dbgate_core::{
    CommandError, ConnectResponse, ConnectionInfo, ErrorKind, ExportFormat, PgCellValue,
    PgColumnMeta, PgDataRow, PgIdentityMode, PgRowIdentity, PgSortDirection, PgTableChangesInput,
    PgTableDataResponse, PgTableSortInput, QueryResult, RedisCommandResult, RedisKeyMutationInput,
    RedisKeyPreview, RedisValueKind, TruncationReason, format_cell_display,
    validate_and_normalize_table_changes,
};
use dbgate_gpui::backend::live::CoreBackend;
use dbgate_gpui::backend::mock::{MockBackend, ORDERS_ROW_COUNT, REDIS_GENERATED_KEY_COUNT};
use dbgate_gpui::backend::{
    ConnectInput, DbGateBackend, EngineKind, PgTableQueryOptions, ProfileAppearance,
    RedisValuePayload, SavedConnectionFolder, SavedConnectionProfile, SavedProfile, SshAuthMode,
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
    stable_row_edit_key,
};
use dbgate_gpui::ui::sidebar::partition_profiles_by_folder;
use dbgate_gpui::ui::workbench::{
    pick_connection_for_engine, should_confirm_quit, total_pending_dirty_changes,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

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
                where_clause: None,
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
        &full.primary_key_columns,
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
                where_clause: None,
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
                expected_original_value: None,
            },
        )
        .await
        .expect("hset");
    match updated.payload {
        RedisValuePayload::Hash(pairs) => {
            assert!(
                pairs
                    .iter()
                    .any(|(f, v)| f == "theme" && v == "native-gpui")
            );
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

    let mut snapshots = HashMap::new();
    snapshots.insert(key0.clone(), rows[0].clone());
    snapshots.insert(key1.clone(), rows[1].clone());
    let raw_changes = build_pg_table_changes_input(
        "public",
        "orders",
        PgIdentityMode::PrimaryKey,
        &["id".to_string()],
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
        &["id".to_string()],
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

    let mut seq = 1usize;
    assert_eq!(next_staged_insert_id(&mut seq), "new-1");
    assert_eq!(next_staged_insert_id(&mut seq), "new-2");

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
    let tmp_dir =
        std::env::temp_dir().join(format!("dbgate_gpui_unit_{}_{nanos}", std::process::id()));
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

    let layout = backend.list_workspace_layout().await.unwrap();
    assert!(layout.folders.is_empty());
    assert!(layout.profiles.is_empty());

    let err = backend
        .execute("conn-missing", "SELECT 1")
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ConnectionClosed);
    assert!(err.disconnected);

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
    assert_eq!(
        std::fs::read_to_string(&out_file).unwrap(),
        csv_payload.content
    );

    let qr = mock
        .execute("conn-prof-shop-pg", "SELECT * FROM public.orders LIMIT 5")
        .await
        .unwrap();
    let json_payload = prepare_pg_query_export(&qr, "orders_query", ExportFormat::Json);
    assert!(json_payload.default_filename.ends_with(".json"));
    let parsed: serde_json::Value = serde_json::from_str(&json_payload.content).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 5);

    let _ = std::fs::remove_dir_all(&tmp_dir);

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
            serial_columns: vec![],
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
            row_is_binary: vec![],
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
            primary_key_columns: vec![],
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

    pg_form.save_secrets = false;
    pg_form.ssh_passphrase = "ssh-pass".into();
    pg_form.client_key_password = "mtls-key-pass".into();
    let secrets = build_connect_secrets_override(&pg_form).expect("secrets override present");
    assert_eq!(secrets.password.as_deref(), Some("secret"));
    assert_eq!(secrets.ssh_passphrase.as_deref(), Some("ssh-pass"));
    assert_eq!(
        secrets.client_key_password.as_deref(),
        Some("mtls-key-pass")
    );
    assert_eq!(secrets.ssh_password, None);

    let mut empty_secrets_form = pg_form.clone();
    empty_secrets_form.password.clear();
    empty_secrets_form.ssh_passphrase.clear();
    empty_secrets_form.client_key_password.clear();
    assert!(build_connect_secrets_override(&empty_secrets_form).is_none());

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

    pg_form.host = "   ".into();
    assert!(build_connect_input(&pg_form).is_err());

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
    assert_eq!(
        resolve_inline_text_commit(&PgCellValue::Null, "", ""),
        PgCellValue::Null
    );
    assert_eq!(
        resolve_inline_text_commit(&PgCellValue::Default, "", ""),
        PgCellValue::Default
    );
    assert_eq!(
        resolve_inline_text_commit(&PgCellValue::Null, "", "42"),
        PgCellValue::Value { value: "42".into() }
    );
    assert_eq!(
        resolve_inline_text_commit(
            &PgCellValue::Value {
                value: "abc".into()
            },
            "abc",
            ""
        ),
        PgCellValue::Value {
            value: String::new()
        }
    );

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
                pg_options: None,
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
        &["id".to_string()],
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

    let prev = vec![
        make_col("id"),
        make_col("status"),
        make_col("amount"),
        make_col("memo"),
    ];
    let custom_order = vec![2, 0, 3, 1];

    let same_next = prev.clone();
    assert_eq!(
        preserve_column_order(&prev, &custom_order, &same_next),
        vec![2, 0, 3, 1]
    );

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

#[test]
fn non_empty_secret_initial_database_and_resolve_execution_text_contracts() {
    use dbgate_gpui::ui::connect_modal::{initial_database_input_value, non_empty_secret};
    use dbgate_gpui::ui::pg_sql_editor::resolve_execution_text;

    assert_eq!(non_empty_secret(""), None);
    assert_eq!(non_empty_secret("  "), Some("  ".into()));
    assert_eq!(non_empty_secret("  p@ss  "), Some("  p@ss  ".into()));

    assert_eq!(initial_database_input_value(None), "postgres");
    let mut profile = SavedProfile::from_core(
        SavedConnectionProfile {
            id: "p1".into(),
            name: "NoDB".into(),
            engine: EngineKind::Postgres,
            host: "127.0.0.1".into(),
            port: 5432,
            database: None,
            user: Some("postgres".into()),
            ssl_mode: None,
            pg_options: None,
            ssh_tunnel: None,
            db: None,
            username: None,
            tls: None,
            tls_verify: None,
            ssl_certs: None,
            folder_id: None,
            sort_order: 0,
            save_secrets: false,
            has_saved_password: false,
            has_saved_ssh_password: false,
            has_saved_ssh_passphrase: false,
            has_saved_client_key_password: false,
            updated_at: 1,
        },
        None,
    );
    assert_eq!(initial_database_input_value(Some(&profile)), "");
    profile.profile.database = Some("analytics".into());
    assert_eq!(initial_database_input_value(Some(&profile)), "analytics");

    assert_eq!(
        resolve_execution_text("SELECT 1;\nSELECT 2;", "SELECT 2;"),
        "SELECT 2;"
    );
    assert_eq!(
        resolve_execution_text("SELECT 1;\nSELECT 2;", "   \n\t "),
        "SELECT 1;\nSELECT 2;"
    );
    assert_eq!(resolve_execution_text("SELECT 1;", ""), "SELECT 1;");
}
