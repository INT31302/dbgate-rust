//! End-to-end live integration tests exercising `dbgate_gpui::backend::live::CoreBackend`
//! (and `TokioBridge`) directly against real PostgreSQL (`DBGATE_TEST_URL`) and Redis
//! (`DBGATE_REDIS_TEST_URL`) instances.
//!
//! All tests use an isolated temporary config directory and an in-memory `SecretStore` so real
//! user config files and macOS Keychain entries are never touched.

use dbgate_core::{
    CommandError, DbGateService, ErrorKind, ProfileStore, SecretBundle, SecretStore,
    format_cell_display, validate_and_normalize_table_changes,
};
use dbgate_gpui::backend::live::CoreBackend;
use dbgate_gpui::backend::{
    ConnectInput, ConnectSession, DbGateBackend, ExportFormat, PgCellValue, PgDeleteRowInput,
    PgFilterOperator, PgIdentityMode, PgInsertRowInput, PgRowIdentity, PgSortDirection,
    PgTableChangesInput, PgTableFilterInput, PgTableQueryOptions, PgTableSortInput,
    PgUpdateRowInput, PostgresConnectInput, ProfileAppearance, ProfilePlacementInput,
    RedisConnectInput, RedisKeyMutationInput, RedisKeyType, RedisListPushPosition,
    RedisValuePayload, ReorderConnectionsInput, SaveConnectionInput, SaveFolderInput,
};
use dbgate_gpui::export_flow::{
    prepare_pg_query_export, prepare_pg_table_export, write_export_to_path,
};
use dbgate_gpui::tokio_bridge::TokioBridge;
use dbgate_gpui::ui::pg_data_grid::{
    StagedInsertRow, build_pg_table_changes_input, stable_row_edit_key,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

#[derive(Default)]
struct InMemorySecretStore {
    entries: Mutex<HashMap<String, SecretBundle>>,
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, profile_id: &str) -> Result<Option<SecretBundle>, CommandError> {
        Ok(self.entries.lock().unwrap().get(profile_id).cloned())
    }

    fn set(&self, profile_id: &str, bundle: &SecretBundle) -> Result<(), CommandError> {
        self.entries
            .lock()
            .unwrap()
            .insert(profile_id.to_owned(), bundle.clone());
        Ok(())
    }

    fn delete(&self, profile_id: &str) -> Result<(), CommandError> {
        self.entries.lock().unwrap().remove(profile_id);
        Ok(())
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "dbgate_gpui_live_{label}_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("failed to create isolated temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct IsolatedBackendEnv {
    temp_dir: TempDirGuard,
    backend: Arc<CoreBackend>,
    profiles_file: PathBuf,
}

impl IsolatedBackendEnv {
    fn new(label: &str) -> Self {
        let temp_dir = TempDirGuard::new(label);
        let dir_path = temp_dir.path().to_path_buf();
        let store = ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default()));
        let service = DbGateService::with_profile_store(Some(dir_path.clone()), store);
        let profiles_file = service
            .resolve_profiles_path()
            .expect("resolve_profiles_path should succeed");
        assert!(
            profiles_file.starts_with(&dir_path),
            "DBGATE_TAURI_CONFIG_DIR must not override isolated test temp dir (got {})",
            profiles_file.display()
        );
        let backend = Arc::new(CoreBackend::from_service(service));
        Self {
            temp_dir,
            backend,
            profiles_file,
        }
    }
}

struct ParsedPgUrl {
    host: String,
    port: u16,
    database: String,
    user: String,
    password: Option<String>,
}

fn parse_pg_url(raw: &str) -> ParsedPgUrl {
    let parsed = Url::parse(raw).expect("DBGATE_TEST_URL must be a valid PostgreSQL URI");
    ParsedPgUrl {
        host: parsed.host_str().unwrap_or("localhost").to_owned(),
        port: parsed.port().unwrap_or(5432),
        database: parsed.path().trim_start_matches('/').to_owned(),
        user: parsed.username().to_owned(),
        password: parsed.password().map(str::to_owned),
    }
}

struct ParsedRedisUrl {
    host: String,
    port: u16,
    db: i64,
    username: Option<String>,
    password: Option<String>,
}

fn parse_redis_url(raw: &str) -> ParsedRedisUrl {
    let parsed = Url::parse(raw).expect("DBGATE_REDIS_TEST_URL must be a valid Redis URI");
    let username = if parsed.username().is_empty() {
        None
    } else {
        Some(parsed.username().to_owned())
    };
    let db = parsed
        .path()
        .trim_start_matches('/')
        .parse::<i64>()
        .unwrap_or(0);
    ParsedRedisUrl {
        host: parsed.host_str().unwrap_or("127.0.0.1").to_owned(),
        port: parsed.port().unwrap_or(6379),
        db,
        username,
        password: parsed.password().map(str::to_owned),
    }
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_core_backend_postgres_end_to_end() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");
    let pg = parse_pg_url(&pg_url);

    let env = IsolatedBackendEnv::new("pg");
    let backend = &env.backend;

    // 1. Empty workspace layout -> Folder + Profile CRUD + Appearance + Reorder
    let empty = backend.list_workspace_layout().await.unwrap();
    assert!(empty.folders.is_empty());
    assert!(empty.profiles.is_empty());

    let folder_prod = backend
        .save_connection_folder(SaveFolderInput {
            id: None,
            name: "운영 DB".into(),
            collapsed: Some(false),
        })
        .await
        .unwrap();
    let folder_dev = backend
        .save_connection_folder(SaveFolderInput {
            id: None,
            name: "개발 DB".into(),
            collapsed: Some(false),
        })
        .await
        .unwrap();

    let saved = backend
        .save_connection(SaveConnectionInput {
            id: None,
            name: Some("Live GPUI PG".into()),
            connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                host: pg.host.clone(),
                port: Some(pg.port),
                database: Some(pg.database.clone()),
                user: pg.user.clone(),
                password: pg.password.clone(),
                ssl_mode: Some("prefer".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            }),
            folder_id: Some(folder_prod.id.clone()),
            save_secrets: true,
            keep_existing_secrets: false,
        })
        .await
        .unwrap();

    backend
        .set_profile_appearance(
            saved.id(),
            ProfileAppearance {
                is_production: true,
                accent_hex: 0xff8585,
            },
        )
        .await
        .unwrap();

    // Ensure connections.json never persists plaintext passwords
    if let Some(ref pw) = pg.password {
        let on_disk = std::fs::read_to_string(&env.profiles_file).unwrap();
        assert!(!on_disk.contains(pw));
    }

    let reordered = backend
        .reorder_connections(ReorderConnectionsInput {
            folder_order: Some(vec![folder_dev.id.clone(), folder_prod.id.clone()]),
            profile_placements: Some(vec![ProfilePlacementInput {
                id: saved.id().to_string(),
                folder_id: Some(folder_dev.id.clone()),
                sort_order: 0,
            }]),
        })
        .await
        .unwrap();
    assert_eq!(reordered.folders[0].id, folder_dev.id);
    assert!(reordered.profiles[0].is_production);
    assert_eq!(reordered.profiles[0].accent_hex, 0xff8585);

    // Deleting folder moves profile safely to root
    let after_del_folder = backend
        .delete_connection_folder(&folder_dev.id)
        .await
        .unwrap();
    assert_eq!(after_del_folder.profiles[0].folder_id(), None);

    // 2. test_connection (direct + saved secret merge)
    let probe = backend
        .test_connection(
            ConnectInput::Postgres(PostgresConnectInput::Params {
                host: pg.host.clone(),
                port: Some(pg.port),
                database: Some(pg.database.clone()),
                user: pg.user.clone(),
                password: None,
                ssl_mode: Some("prefer".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            }),
            Some(saved.id()),
        )
        .await
        .unwrap();
    assert_eq!(probe.database.as_deref(), Some(pg.database.as_str()));
    assert!(!probe.server_version.is_empty());

    // 3. connect_saved_connection & direct connect + disconnect + switch_database
    let session = backend
        .connect_saved_connection(saved.id(), None, None)
        .await
        .unwrap();
    let (conn_id, initial_dbs) = match session {
        ConnectSession::Postgres {
            connection_id,
            profile_name,
            is_production,
            info,
            databases,
            ..
        } => {
            assert_eq!(profile_name, "Live GPUI PG");
            assert!(is_production);
            assert_eq!(info.database, pg.database);
            (connection_id, databases)
        }
        ConnectSession::Redis { .. } => panic!("expected Postgres session"),
    };

    let direct_sess = backend
        .connect(
            ConnectInput::Postgres(PostgresConnectInput::Uri {
                uri: pg_url.clone(),
                ssh_tunnel: None,
                ssl_certs: None,
            }),
            Some("AdHoc PG".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(direct_sess.profile_name(), "AdHoc PG");
    backend.disconnect(direct_sess.connection_id()).await.unwrap();

    if initial_dbs.iter().any(|d| d == "mvp_secondary") {
        let switched = backend
            .switch_database(&conn_id, "mvp_secondary")
            .await
            .unwrap();
        assert_eq!(switched.db_label(), "mvp_secondary");
        assert_eq!(switched.profile_name(), "Live GPUI PG");
        let switched_back = backend
            .switch_database(&conn_id, &pg.database)
            .await
            .unwrap();
        assert_eq!(switched_back.db_label(), pg.database);
    }

    // 4. Create isolated schema, refresh, execute, pg_get_ddl
    let schema = format!("dbgate_gpui_live_{}", std::process::id());
    let setup_sql = format!(
        r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
           CREATE SCHEMA "{schema}";
           CREATE TABLE "{schema}"."orders live" (
             id integer PRIMARY KEY,
             code text NOT NULL,
             memo text DEFAULT '기본 메모',
             amount integer NOT NULL,
             active boolean NOT NULL DEFAULT true,
             payload jsonb
           );
           INSERT INTO "{schema}"."orders live" (id, code, memo, amount, active, payload) VALUES
             (1, 'ORD-01', '문 앞 배송', 15000, true, '{{"tier":"vip"}}'::jsonb),
             (2, 'ORD-02', NULL, 25000, false, NULL),
             (3, 'ORD-03', '경비실 보관', 35000, true, '{{"tier":"std"}}'::jsonb),
             (4, 'ORD-04', repeat('한', 500), 45000, true, '{{"long":true}}'::jsonb);
           CREATE TABLE "{schema}".no_pk_events (
             seq integer,
             note text
           );
           INSERT INTO "{schema}".no_pk_events (seq, note) VALUES
             (1, '초기 이벤트'),
             (2, '두번째 이벤트');"#
    );
    backend.execute(&conn_id, &setup_sql).await.unwrap();

    let refreshed = backend.refresh(&conn_id).await.unwrap();
    assert!(
        refreshed
            .relations
            .iter()
            .any(|r| r.schema == schema && r.name == "orders live")
    );

    let qr = backend
        .execute(
            &conn_id,
            &format!("SELECT id, code, memo, amount FROM \"{schema}\".\"orders live\" ORDER BY id"),
        )
        .await
        .unwrap();
    assert_eq!(qr.result.rows.len(), 4);
    assert_eq!(qr.result.rows[0][2].as_deref(), Some("문 앞 배송"));

    // SQL division error must not disconnect session
    let sql_err = backend.execute(&conn_id, "SELECT 1 / 0").await.unwrap_err();
    assert_eq!(sql_err.kind, ErrorKind::Sql);
    assert!(!sql_err.disconnected);

    let ddl = backend
        .pg_get_ddl(&conn_id, &schema, "orders live")
        .await
        .unwrap();
    assert!(ddl.ddl.contains("CREATE TABLE"));
    assert!(ddl.ddl.contains("\"orders live\""));

    // 5. pg_load_table_data: server-side pagination (limit + offset), sort, structured filter + quick_filter
    let page1 = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(2),
                offset: 0,
                quick_filter: None,
                filters: vec![PgTableFilterInput {
                    column: "active".into(),
                    operator: PgFilterOperator::Equals,
                    value: Some("true".into()),
                }],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Desc,
                }],
            },
        )
        .await
        .unwrap();
    assert!(page1.editable);
    assert_eq!(page1.identity_mode, PgIdentityMode::PrimaryKey);
    assert_eq!(page1.rows.len(), 2);
    assert!(page1.has_more);
    assert_eq!(
        page1.rows[0].identity,
        PgRowIdentity::PrimaryKey {
            values: vec!["4".into()]
        }
    );
    assert_eq!(
        page1.rows[1].identity,
        PgRowIdentity::PrimaryKey {
            values: vec!["3".into()]
        }
    );

    // Check F-01 UTF-8 byte sizing on live 500-char Korean text
    let disp = format_cell_display(page1.rows[0].cells[2].as_deref(), 80);
    assert!(disp.truncated);
    assert_eq!(disp.size_label, "1.5 KB");

    let page2 = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(2),
                offset: 2,
                quick_filter: None,
                filters: vec![PgTableFilterInput {
                    column: "active".into(),
                    operator: PgFilterOperator::Equals,
                    value: Some("true".into()),
                }],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Desc,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(page2.rows.len(), 1);
    assert!(!page2.has_more);
    assert_eq!(
        page2.rows[0].identity,
        PgRowIdentity::PrimaryKey {
            values: vec!["1".into()]
        }
    );

    // quick_filter Korean search
    let quick = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(10),
                offset: 0,
                quick_filter: Some("경비실".into()),
                filters: vec![],
                sort: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(quick.rows.len(), 1);
    assert_eq!(quick.rows[0].cells[1].as_deref(), Some("ORD-03"));

    // 6. Export CSV / JSON / SQL INSERT to isolated temp dir
    for fmt in [ExportFormat::Csv, ExportFormat::Json, ExportFormat::SqlInsert] {
        let payload = prepare_pg_table_export(&page1, fmt);
        let out_path = env.temp_dir.path().join(&payload.default_filename);
        write_export_to_path(out_path.clone(), payload.content.clone())
            .await
            .unwrap();
        let written = std::fs::read_to_string(&out_path).unwrap();
        assert_eq!(written, payload.content);
        assert!(!written.is_empty());
    }
    let qr_csv = prepare_pg_query_export(&qr, "live_query", ExportFormat::Csv);
    assert!(qr_csv.content.contains("문 앞 배송"));

    // 7. pg_apply_table_changes using UI helper + pg_type_editor validation
    let full = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(20),
                offset: 0,
                quick_filter: None,
                filters: vec![],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
            },
        )
        .await
        .unwrap();

    let mut staged_updates: BTreeMap<String, BTreeMap<String, PgCellValue>> = BTreeMap::new();
    let row0_key = stable_row_edit_key(&full.rows[0]);
    staged_updates
        .entry(row0_key.clone())
        .or_default()
        .insert(
            "memo".into(),
            PgCellValue::Value {
                value: "GPUI 라이브 수정 완료".into(),
            },
        );
    staged_updates
        .entry(row0_key)
        .or_default()
        .insert(
            "active".into(),
            PgCellValue::Value { value: "0".into() },
        );

    let mut staged_deletes = HashSet::new();
    staged_deletes.insert(stable_row_edit_key(&full.rows[1]));

    let mut ins_vals = BTreeMap::new();
    ins_vals.insert("id".into(), PgCellValue::Value { value: "5".into() });
    ins_vals.insert("code".into(), PgCellValue::Value { value: "ORD-05".into() });
    ins_vals.insert("memo".into(), PgCellValue::Default);
    ins_vals.insert("amount".into(), PgCellValue::Value { value: "55000".into() });
    ins_vals.insert("active".into(), PgCellValue::Value { value: "yes".into() });
    let staged_inserts = vec![StagedInsertRow {
        temp_id: "new-1".into(),
        values: ins_vals,
    }];

    let raw_changes = build_pg_table_changes_input(
        &schema,
        "orders live",
        full.identity_mode,
        &full.columns,
        &full.rows,
        &HashMap::new(),
        &staged_updates,
        &staged_deletes,
        &staged_inserts,
    );
    let normalized = validate_and_normalize_table_changes(&full.columns, &raw_changes).unwrap();
    let applied = backend
        .pg_apply_table_changes(&conn_id, normalized)
        .await
        .unwrap();
    assert_eq!(applied.updated, 1);
    assert_eq!(applied.deleted, 1);
    assert_eq!(applied.inserted, 1);

    let reloaded = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(20),
                offset: 0,
                quick_filter: None,
                filters: vec![],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(reloaded.rows.len(), 4);
    assert_eq!(reloaded.rows[0].cells[2].as_deref(), Some("GPUI 라이브 수정 완료"));
    assert_eq!(reloaded.rows[0].cells[4].as_deref(), Some("false"));
    assert_eq!(reloaded.rows[3].cells[0].as_deref(), Some("5"));
    assert_eq!(reloaded.rows[3].cells[2].as_deref(), Some("기본 메모"));
    assert_eq!(reloaded.rows[3].cells[4].as_deref(), Some("true"));

    // 7b. Stable PK edit key across reverse sort: edit row A -> reverse sort -> delete row B
    // must update A's PK and delete B's PK (never colliding on positional index).
    let asc_view = backend
        .pg_load_table_data_in_database(
            &conn_id,
            Some(&pg.database),
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(20),
                offset: 0,
                quick_filter: None,
                filters: vec![],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
            },
        )
        .await
        .unwrap();
    let row_a = asc_view.rows[0].clone(); // PK id=1
    let row_a_key = stable_row_edit_key(&row_a);
    assert_eq!(row_a.row_id, "pk:1:1");

    let mut rev_snapshots = HashMap::new();
    rev_snapshots.insert(row_a_key.clone(), row_a.clone());
    let mut rev_updates: BTreeMap<String, BTreeMap<String, PgCellValue>> = BTreeMap::new();
    rev_updates.entry(row_a_key.clone()).or_default().insert(
        "memo".into(),
        PgCellValue::Value {
            value: "역정렬 후 PK A 보존 수정".into(),
        },
    );

    let desc_view = backend
        .pg_load_table_data_in_database(
            &conn_id,
            Some(&pg.database),
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(20),
                offset: 0,
                quick_filter: None,
                filters: vec![],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Desc,
                }],
            },
        )
        .await
        .unwrap();
    let row_b = desc_view.rows[0].clone(); // PK id=5 at index 0 after reverse sort
    let row_b_key = stable_row_edit_key(&row_b);
    assert_ne!(row_a_key, row_b_key);
    assert_eq!(row_b.row_id, "pk:1:5");

    rev_snapshots.insert(row_b_key.clone(), row_b.clone());
    let mut rev_deletes = HashSet::new();
    rev_deletes.insert(row_b_key);

    let rev_raw = build_pg_table_changes_input(
        &schema,
        "orders live",
        desc_view.identity_mode,
        &desc_view.columns,
        &desc_view.rows,
        &rev_snapshots,
        &rev_updates,
        &rev_deletes,
        &[],
    );
    let rev_norm = validate_and_normalize_table_changes(&desc_view.columns, &rev_raw).unwrap();
    let rev_applied = backend
        .pg_apply_table_changes_in_database(&conn_id, Some(&pg.database), rev_norm)
        .await
        .unwrap();
    assert_eq!(rev_applied.updated, 1);
    assert_eq!(rev_applied.deleted, 1);

    let after_rev = backend
        .pg_load_table_data_in_database(
            &conn_id,
            Some(&pg.database),
            &schema,
            "orders live",
            PgTableQueryOptions {
                limit: Some(20),
                offset: 0,
                quick_filter: None,
                filters: vec![],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
            },
        )
        .await
        .unwrap();
    let remaining_ids: Vec<&str> = after_rev
        .rows
        .iter()
        .filter_map(|r| r.cells[0].as_deref())
        .collect();
    assert_eq!(remaining_ids, vec!["1", "3", "4"]);
    assert_eq!(
        after_rev.rows[0].cells[2].as_deref(),
        Some("역정렬 후 PK A 보존 수정")
    );

    // 7c. Server-side stale expected_database guards reject mismatched PG calls without disconnecting
    let stale_db = "__stale_other_database__";
    let stale_exec = backend
        .execute_in_database(&conn_id, Some(stale_db), "SELECT 1")
        .await
        .unwrap_err();
    assert_eq!(stale_exec.kind, ErrorKind::Validation);
    assert!(!stale_exec.disconnected);

    let stale_ddl = backend
        .pg_get_ddl_in_database(&conn_id, Some(stale_db), &schema, "orders live")
        .await
        .unwrap_err();
    assert_eq!(stale_ddl.kind, ErrorKind::Validation);
    assert!(!stale_ddl.disconnected);

    let stale_load = backend
        .pg_load_table_data_in_database(
            &conn_id,
            Some(stale_db),
            &schema,
            "orders live",
            PgTableQueryOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(stale_load.kind, ErrorKind::Validation);
    assert!(!stale_load.disconnected);

    let stale_apply = backend
        .pg_apply_table_changes_in_database(
            &conn_id,
            Some(stale_db),
            PgTableChangesInput {
                schema: schema.clone(),
                name: "orders live".into(),
                identity_mode: PgIdentityMode::PrimaryKey,
                inserts: vec![],
                updates: vec![],
                deletes: vec![PgDeleteRowInput {
                    identity: after_rev.rows[0].identity.clone(),
                    expected_cells: HashMap::new(),
                }],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(stale_apply.kind, ErrorKind::Validation);
    assert!(!stale_apply.disconnected);

    // Confirm session is still healthy and row id=1 was NOT deleted by the rejected stale apply
    let verify_still_intact = backend
        .execute_in_database(
            &conn_id,
            Some(&pg.database),
            &format!("SELECT COUNT(*) FROM \"{schema}\".\"orders live\""),
        )
        .await
        .unwrap();
    assert_eq!(verify_still_intact.result.rows[0][0].as_deref(), Some("3"));

    // 8. Optimistic concurrency conflict rejection on ctid table
    let no_pk = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "no_pk_events",
            PgTableQueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(no_pk.identity_mode, PgIdentityMode::Ctid);
    assert!(matches!(no_pk.rows[0].identity, PgRowIdentity::Ctid { .. }));

    let mut stale_expected = HashMap::new();
    stale_expected.insert("seq".into(), Some("1".into()));
    stale_expected.insert("note".into(), Some("STALE_MISMATCH".into()));
    let mut stale_changes = HashMap::new();
    stale_changes.insert(
        "note".into(),
        PgCellValue::Value {
            value: "should_not_commit".into(),
        },
    );
    let mut sentinel_ins = HashMap::new();
    sentinel_ins.insert("seq".into(), PgCellValue::Value { value: "99".into() });
    sentinel_ins.insert(
        "note".into(),
        PgCellValue::Value {
            value: "must_rollback".into(),
        },
    );

    let conflict = backend
        .pg_apply_table_changes(
            &conn_id,
            PgTableChangesInput {
                schema: schema.clone(),
                name: "no_pk_events".into(),
                identity_mode: PgIdentityMode::Ctid,
                inserts: vec![PgInsertRowInput {
                    values: sentinel_ins,
                }],
                updates: vec![PgUpdateRowInput {
                    identity: no_pk.rows[0].identity.clone(),
                    expected_cells: stale_expected,
                    changes: stale_changes,
                }],
                deletes: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(conflict.kind, ErrorKind::Sql);
    assert!(!conflict.disconnected);

    // Confirm atomic rollback, then apply with matching expected_cells
    let after_conflict = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "no_pk_events",
            PgTableQueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(after_conflict.rows.len(), 2);
    assert_eq!(after_conflict.rows[0].cells[1].as_deref(), Some("초기 이벤트"));

    let row0_expected: HashMap<String, Option<String>> = after_conflict
        .columns
        .iter()
        .zip(after_conflict.rows[0].cells.iter())
        .map(|(c, v)| (c.name.clone(), v.clone()))
        .collect();
    let row1_expected: HashMap<String, Option<String>> = after_conflict
        .columns
        .iter()
        .zip(after_conflict.rows[1].cells.iter())
        .map(|(c, v)| (c.name.clone(), v.clone()))
        .collect();
    let mut ok_changes = HashMap::new();
    ok_changes.insert(
        "note".into(),
        PgCellValue::Value {
            value: "동시성 확인 통과".into(),
        },
    );
    let ok_res = backend
        .pg_apply_table_changes(
            &conn_id,
            PgTableChangesInput {
                schema: schema.clone(),
                name: "no_pk_events".into(),
                identity_mode: PgIdentityMode::Ctid,
                inserts: vec![],
                updates: vec![PgUpdateRowInput {
                    identity: after_conflict.rows[0].identity.clone(),
                    expected_cells: row0_expected,
                    changes: ok_changes,
                }],
                deletes: vec![PgDeleteRowInput {
                    identity: after_conflict.rows[1].identity.clone(),
                    expected_cells: row1_expected,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(ok_res.updated, 1);
    assert_eq!(ok_res.deleted, 1);

    // 8b. PK-less INHERITS parent table loads as read-only and rejects apply_table_changes
    let inherits_sql = format!(
        r#"CREATE TABLE "{schema}".parent_no_pk (
             tag text NOT NULL,
             val integer NOT NULL
           );
           CREATE TABLE "{schema}".child_no_pk () INHERITS ("{schema}".parent_no_pk);
           INSERT INTO "{schema}".parent_no_pk (tag, val) VALUES ('p1', 10);
           INSERT INTO "{schema}".child_no_pk (tag, val) VALUES ('c1', 20);"#
    );
    backend.execute(&conn_id, &inherits_sql).await.unwrap();
    let parent_data = backend
        .pg_load_table_data(
            &conn_id,
            &schema,
            "parent_no_pk",
            PgTableQueryOptions::default(),
        )
        .await
        .unwrap();
    assert!(!parent_data.editable);
    assert_eq!(parent_data.identity_mode, PgIdentityMode::None);
    assert!(parent_data.read_only_reason.is_some());
    assert_eq!(parent_data.rows.len(), 2);
    let unique_row_ids: HashSet<&str> = parent_data
        .rows
        .iter()
        .map(|r| r.row_id.as_str())
        .collect();
    assert_eq!(unique_row_ids.len(), parent_data.rows.len());

    let mut blocked_ins = HashMap::new();
    blocked_ins.insert("tag".into(), PgCellValue::Value { value: "blocked".into() });
    blocked_ins.insert("val".into(), PgCellValue::Value { value: "99".into() });
    let inherits_apply_err = backend
        .pg_apply_table_changes(
            &conn_id,
            PgTableChangesInput {
                schema: schema.clone(),
                name: "parent_no_pk".into(),
                identity_mode: PgIdentityMode::None,
                inserts: vec![PgInsertRowInput {
                    values: blocked_ins,
                }],
                updates: vec![],
                deletes: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(inherits_apply_err.kind, ErrorKind::Validation);
    assert!(!inherits_apply_err.disconnected);

    // 9. Cleanup schema, saved profiles, and disconnect_all
    backend
        .execute(&conn_id, &format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await
        .unwrap();
    backend.delete_saved_connection(saved.id()).await.unwrap();
    backend
        .delete_connection_folder(&folder_prod.id)
        .await
        .unwrap();
    backend.disconnect_all().await.unwrap();

    let post_disc = backend.execute(&conn_id, "SELECT 1").await.unwrap_err();
    assert_eq!(post_disc.kind, ErrorKind::ConnectionClosed);
    assert!(post_disc.disconnected);
}

#[tokio::test]
#[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
async fn live_core_backend_redis_end_to_end() {
    let redis_url = std::env::var("DBGATE_REDIS_TEST_URL")
        .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");
    let rd = parse_redis_url(&redis_url);

    let env = IsolatedBackendEnv::new("redis");
    let backend = &env.backend;

    // 1. Save Redis profile + test_connection + connect_saved_connection
    let saved = backend
        .save_connection(SaveConnectionInput {
            id: None,
            name: Some("Live GPUI Redis".into()),
            connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                host: rd.host.clone(),
                port: Some(rd.port),
                db: Some(rd.db),
                username: rd.username.clone(),
                password: rd.password.clone(),
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            }),
            folder_id: None,
            save_secrets: true,
            keep_existing_secrets: false,
        })
        .await
        .unwrap();

    let probe = backend
        .test_connection(
            ConnectInput::Redis(RedisConnectInput::Params {
                host: rd.host.clone(),
                port: Some(rd.port),
                db: Some(rd.db),
                username: rd.username.clone(),
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            }),
            Some(saved.id()),
        )
        .await
        .unwrap();
    assert_eq!(probe.db, Some(rd.db));

    let session = backend
        .connect_saved_connection(saved.id(), None, None)
        .await
        .unwrap();
    let conn_id = match session {
        ConnectSession::Redis {
            connection_id,
            info,
            databases,
            ..
        } => {
            assert_eq!(info.db, rd.db);
            assert!(databases.contains(&0));
            connection_id
        }
        ConnectSession::Postgres { .. } => panic!("expected Redis session"),
    };

    let prefix = format!("__dbgate_gpui_live_{}", std::process::id());
    let k_str = format!("{prefix}:str");
    let k_hash = format!("{prefix}:hash");
    let k_list = format!("{prefix}:list");
    let k_set = format!("{prefix}:set");
    let k_zset = format!("{prefix}:zset");
    let page_prefix = format!("{prefix}:page");

    // 2. redis_execute + seed 220 keys for multi-page SCAN cursor test
    let ping = backend.redis_execute(&conn_id, "PING").await.unwrap();
    assert_eq!(ping.text, "PONG");

    let total_page_keys = 220usize;
    for chunk_start in (0..total_page_keys).step_by(55) {
        let mut cmd = String::from("MSET");
        for i in chunk_start..(chunk_start + 55).min(total_page_keys) {
            cmd.push_str(&format!(" {page_prefix}:{i:03} \"값-{i:03}\""));
        }
        backend.redis_execute(&conn_id, &cmd).await.unwrap();
    }

    // 3. redis_scan multi-page cursor pagination
    let pat = format!("{page_prefix}:*");
    let mut cursor = Some(0u64);
    let mut pages = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    loop {
        let page = backend
            .redis_scan(&conn_id, Some(&pat), cursor, Some(50))
            .await
            .unwrap();
        pages += 1;
        for entry in &page.keys {
            assert_eq!(entry.key_type, RedisKeyType::String);
            seen.insert(entry.key.clone());
        }
        if !page.has_more || page.cursor == 0 {
            break;
        }
        assert!(pages < 50, "redis_scan pagination did not terminate");
        cursor = Some(page.cursor);
    }
    assert!(pages >= 2, "expected >= 2 SCAN pages, got {pages}");
    assert_eq!(seen.len(), total_page_keys);

    // 4. redis_mutate_key (String, TTL/PERSIST, Hash, List, Set, ZSet) + redis_get
    let s1 = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::StringSet {
                key: k_str.clone(),
                value: "한글 GPUI Redis".into(),
                ttl_seconds: Some(120),
            },
        )
        .await
        .unwrap();
    assert!(s1.ttl_seconds.is_some_and(|t| t > 0 && t <= 120));
    match s1.payload {
        RedisValuePayload::String { value, is_binary } => {
            assert_eq!(value, "한글 GPUI Redis");
            assert!(!is_binary);
        }
        _ => panic!("expected String payload"),
    }

    let s2 = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::SetTtl {
                key: k_str.clone(),
                ttl_seconds: -1,
            },
        )
        .await
        .unwrap();
    assert_eq!(s2.ttl_seconds, None);

    // WRONGTYPE recovery leaves session healthy
    let wt = backend
        .redis_execute(&conn_id, &format!("HGETALL {k_str}"))
        .await
        .unwrap_err();
    assert_eq!(wt.kind, ErrorKind::RedisCommand);
    assert!(!wt.disconnected);

    // Hash
    backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f1".into(),
                value: "v1".into(),
                original_field: None,
            },
        )
        .await
        .unwrap();
    let h_renamed = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f2".into(),
                value: "v2".into(),
                original_field: Some("f1".into()),
            },
        )
        .await
        .unwrap();
    match h_renamed.payload {
        RedisValuePayload::Hash(pairs) => {
            assert_eq!(pairs, vec![("f2".into(), "v2".into())]);
        }
        _ => panic!("expected Hash payload"),
    }
    backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::HashDelete {
                key: k_hash.clone(),
                field: "f2".into(),
            },
        )
        .await
        .unwrap();

    // List (Push Head/Tail + Set)
    backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::ListPush {
                key: k_list.clone(),
                value: "second".into(),
                position: Some(RedisListPushPosition::Tail),
            },
        )
        .await
        .unwrap();
    backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::ListPush {
                key: k_list.clone(),
                value: "first".into(),
                position: Some(RedisListPushPosition::Head),
            },
        )
        .await
        .unwrap();
    let l_set = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::ListSet {
                key: k_list.clone(),
                index: 1,
                value: "두번째".into(),
                expected_value: Some("second".into()),
            },
        )
        .await
        .unwrap();
    match l_set.payload {
        RedisValuePayload::List(items) => assert_eq!(items, vec!["first", "두번째"]),
        _ => panic!("expected List payload"),
    }

    // Set
    let set_add = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::SetAdd {
                key: k_set.clone(),
                member: "태그1".into(),
            },
        )
        .await
        .unwrap();
    match set_add.payload {
        RedisValuePayload::Set(m) => assert!(m.contains(&"태그1".to_string())),
        _ => panic!("expected Set payload"),
    }
    let set_rm = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::SetRemove {
                key: k_set.clone(),
                member: "태그1".into(),
            },
        )
        .await
        .unwrap();
    assert!(!set_rm.exists);

    // ZSet
    let z_add = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::ZsetAdd {
                key: k_zset.clone(),
                member: "김철수".into(),
                score: 42.5,
            },
        )
        .await
        .unwrap();
    match z_add.payload {
        RedisValuePayload::ZSet(items) => {
            assert!(items.iter().any(|(m, s)| m == "김철수" && s == "42.5"));
        }
        _ => panic!("expected ZSet payload"),
    }
    let z_rm = backend
        .redis_mutate_key(
            &conn_id,
            RedisKeyMutationInput::ZsetRemove {
                key: k_zset.clone(),
                member: "김철수".into(),
            },
        )
        .await
        .unwrap();
    assert!(!z_rm.exists);

    // switch_database DB 0 -> DB 1 + stale expected_db rejection + console SELECT authoritative current_db
    let db1 = backend.switch_database(&conn_id, "1").await.unwrap();
    assert_eq!(db1.db_label(), "db1");

    // Stale expected_db=Some(0) while active DB is 1 must be rejected server-side without disconnecting
    let stale_scan = backend
        .redis_scan_in_db(&conn_id, Some(0), None, Some(0), Some(10))
        .await
        .unwrap_err();
    assert_eq!(stale_scan.kind, ErrorKind::Validation);
    assert!(!stale_scan.disconnected);

    let stale_get = backend
        .redis_get_in_db(&conn_id, Some(0), &k_str)
        .await
        .unwrap_err();
    assert_eq!(stale_get.kind, ErrorKind::Validation);
    assert!(!stale_get.disconnected);

    let stale_mut = backend
        .redis_mutate_key_in_db(
            &conn_id,
            Some(0),
            RedisKeyMutationInput::StringSet {
                key: format!("{prefix}:stale_should_not_write"),
                value: "blocked".into(),
                ttl_seconds: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(stale_mut.kind, ErrorKind::Validation);
    assert!(!stale_mut.disconnected);

    let stale_exec = backend
        .redis_execute_in_db(&conn_id, Some(0), "PING")
        .await
        .unwrap_err();
    assert_eq!(stale_exec.kind, ErrorKind::Validation);
    assert!(!stale_exec.disconnected);

    let db0 = backend.switch_database(&conn_id, "0").await.unwrap();
    assert_eq!(db0.db_label(), "db0");

    // Console SELECT 1 reports authoritative current_db: Some(1)
    let select1 = backend
        .redis_execute_in_db(&conn_id, Some(0), "SELECT 1")
        .await
        .unwrap();
    assert_eq!(select1.current_db, Some(1));

    // Discarded MULTI/SELECT 2/DISCARD must NOT change authoritative current_db
    let discarded = backend
        .redis_execute_in_db(&conn_id, Some(1), "MULTI\nSELECT 2\nDISCARD")
        .await
        .unwrap();
    assert_eq!(discarded.current_db, Some(1));

    // Switch back to DB 0 via console SELECT 0
    let select0 = backend
        .redis_execute_in_db(&conn_id, Some(1), "SELECT 0")
        .await
        .unwrap();
    assert_eq!(select0.current_db, Some(0));
    assert_eq!(backend.redis_current_db(&conn_id).await.unwrap(), 0);

    // Partial-failure multi-line script: SELECT 1 succeeds before WRONGTYPE fails,
    // and redis_current_db reports the authoritative server DB (1).
    let k_db1_str = format!("{prefix}:db1_str");
    backend
        .redis_execute_in_db(&conn_id, Some(0), &format!("SELECT 1\nSET {k_db1_str} plain"))
        .await
        .unwrap();
    backend
        .redis_execute_in_db(&conn_id, Some(1), "SELECT 0")
        .await
        .unwrap();
    assert_eq!(backend.redis_current_db(&conn_id).await.unwrap(), 0);

    let partial_err = backend
        .redis_execute_in_db(&conn_id, Some(0), &format!("SELECT 1\nHGETALL {k_db1_str}"))
        .await
        .unwrap_err();
    assert_eq!(partial_err.kind, ErrorKind::RedisCommand);
    assert!(!partial_err.disconnected);
    assert_eq!(
        backend.redis_current_db(&conn_id).await.unwrap(),
        1,
        "redis_current_db must report DB 1 after partial-failure SELECT 1 + WRONGTYPE"
    );

    // Clean up DB 1 test key and switch back to DB 0
    backend
        .redis_execute_in_db(&conn_id, Some(1), &format!("DEL {k_db1_str}\nSELECT 0"))
        .await
        .unwrap();
    assert_eq!(backend.redis_current_db(&conn_id).await.unwrap(), 0);

    // Unclosed MULTI; SELECT 1 must be rejected pre-wire without mutating server DB or session state
    let unclosed_multi_err = backend
        .redis_execute_in_db(&conn_id, Some(0), "MULTI\nSELECT 1")
        .await
        .unwrap_err();
    assert_eq!(unclosed_multi_err.kind, ErrorKind::Validation);
    assert!(!unclosed_multi_err.disconnected);
    assert_eq!(backend.redis_current_db(&conn_id).await.unwrap(), 0);
    let post_multi_ping = backend
        .redis_execute_in_db(&conn_id, Some(0), "PING")
        .await
        .unwrap();
    assert_eq!(post_multi_ping.text, "PONG");

    // 5. Cleanup keys, delete profile, disconnect
    let mut del_cmd = format!("DEL {k_str} {k_hash} {k_list} {k_set} {k_zset}");
    for i in 0..total_page_keys {
        del_cmd.push_str(&format!(" {page_prefix}:{i:03}"));
    }
    backend.redis_execute(&conn_id, &del_cmd).await.unwrap();

    backend.delete_saved_connection(saved.id()).await.unwrap();
    backend.disconnect(&conn_id).await.unwrap();

    let post_disc = backend.redis_get(&conn_id, &k_hash).await.unwrap_err();
    assert_eq!(post_disc.kind, ErrorKind::ConnectionClosed);
    assert!(post_disc.disconnected);
}

#[gpui::test]
#[ignore = "requires DBGATE_TEST_URL and DBGATE_REDIS_TEST_URL pointing to live Docker servers"]
fn live_core_backend_through_tokio_bridge_headlessly(cx: &mut gpui::TestAppContext) {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");
    let redis_url = std::env::var("DBGATE_REDIS_TEST_URL")
        .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");

    cx.executor().allow_parking();
    cx.update(|cx| {
        TokioBridge::init(cx);
    });

    let env = IsolatedBackendEnv::new("bridge");
    let backend: Arc<dyn DbGateBackend> = env.backend.clone();
    let result_slot: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let slot_bg = result_slot.clone();

    let task = cx.update(|cx| {
        TokioBridge::spawn(cx, async move {
            let pg_sess = backend
                .connect(
                    ConnectInput::Postgres(PostgresConnectInput::Uri {
                        uri: pg_url,
                        ssh_tunnel: None,
                        ssl_certs: None,
                    }),
                    Some("Bridge PG".into()),
                    None,
                )
                .await?;
            let qr = backend
                .execute(pg_sess.connection_id(), "SELECT 40 + 2 AS ans")
                .await?;
            let pg_ans = qr.result.rows[0][0].clone().unwrap_or_default();

            let rd_sess = backend
                .connect(
                    ConnectInput::Redis(RedisConnectInput::Uri {
                        uri: redis_url,
                        tls_verify: None,
                        ssl_certs: None,
                        ssh_tunnel: None,
                    }),
                    Some("Bridge Redis".into()),
                    None,
                )
                .await?;
            let pong = backend
                .redis_execute(rd_sess.connection_id(), "PING")
                .await?;

            backend.disconnect_all().await?;
            Ok((pg_ans, pong.text))
        })
    });

    cx.spawn(async move |_| {
        if let Ok(pair) = task.await {
            *slot_bg.lock().unwrap() = Some(pair);
        }
    })
    .detach();

    let deadline = Instant::now() + Duration::from_secs(10);
    while result_slot.lock().unwrap().is_none() && Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let pair = result_slot
        .lock()
        .unwrap()
        .clone()
        .expect("TokioBridge live PG+Redis task should complete");
    assert_eq!(pair.0, "42");
    assert_eq!(pair.1, "PONG");
}

#[gpui::test]
#[ignore = "requires DBGATE_TEST_URL pointing to an isolated PostgreSQL server"]
fn live_workspace_restore_and_grid_save_shortcut(cx: &mut gpui::TestAppContext) {
    use dbgate_gpui::ui::{DemoScene, WorkbenchApp};
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });
    let env = IsolatedBackendEnv::new("restore");
    let backend = &env.backend;
    let uri = std::env::var("DBGATE_TEST_URL").unwrap();
    let pg = parse_pg_url(&uri);
    let saved = cx
        .update(|cx| {
            TokioBridge::global(cx)
                .handle()
                .block_on(backend.save_connection(SaveConnectionInput {
                    id: None,
                    name: Some("Restore".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Uri {
                        uri,
                        ssh_tunnel: None,
                        ssl_certs: None,
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                }))
        })
        .unwrap();
    let file = backend.workspace_path().unwrap();
    assert!(file.starts_with(env.temp_dir.path()));
    std::fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({
            "connections":{(saved.id()):pg.database}, "active":saved.id(), "english":true
        }))
        .unwrap(),
    )
    .unwrap();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        WorkbenchApp::new(backend.clone(), DemoScene::DefaultData, window, cx)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| wb.read(cx).session_count() == 0) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let cid = vcx.update(|_, cx| wb.read(cx).sessions()[0].connection_id().to_string());
    let schema = vcx.update(|_, cx| {
        TokioBridge::global(cx).handle().block_on(async {
            backend
                .execute(
                    &cid,
                    "CREATE TEMP TABLE gpui_shortcut(id integer PRIMARY KEY, memo text)",
                )
                .await
                .unwrap();
            backend
                .execute(&cid, "INSERT INTO gpui_shortcut VALUES (1, 'before')")
                .await
                .unwrap();
            backend
                .execute(
                    &cid,
                    "SELECT nspname FROM pg_namespace WHERE oid=pg_my_temp_schema()",
                )
                .await
                .unwrap()
                .result
                .rows[0][0]
                .clone()
                .unwrap()
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_pg_table_tab_for_connection(
                &cid,
                &schema,
                "gpui_shortcut",
                "table",
                window,
                cx,
            );
        })
    });
    let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.update(|window, cx| {
        grid.update(cx, |view, cx| {
            assert_eq!(view.error_message(), None);
            view.begin_edit_cell(0, 1, window, cx);
            view.set_inline_edit_text("저장 확인", window, cx);
            assert_eq!(view.dirty_count(cx), 1);
        })
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| !grid.read(cx).has_uncommitted_inline_edit(cx)
            && grid.read(cx).dirty_count(cx) == 1)
    );
    vcx.simulate_keystrokes("cmd-enter");
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| grid.read(cx).is_applying() || grid.read(cx).is_loading())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    vcx.update(|_, cx| {
        TokioBridge::global(cx).handle().block_on(async {
            let result = backend
                .execute(&cid, "SELECT memo FROM pg_temp.gpui_shortcut WHERE id=1")
                .await
                .unwrap();
            assert_eq!(result.result.rows[0][0].as_deref(), Some("저장 확인"));
            backend.disconnect_all().await.unwrap();
        })
    });
    let persisted = std::fs::read_to_string(file).unwrap();
    assert!(!persisted.contains("저장 확인") && !persisted.contains("postgresql://"));
}
