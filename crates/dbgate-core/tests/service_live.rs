//! End-to-end live integration tests exercising [`DbGateService`] directly against real
//! PostgreSQL (`DBGATE_TEST_URL`) and Redis (`DBGATE_REDIS_TEST_URL`) instances.
//!
//! All tests use an isolated temporary config directory and an in-memory [`SecretStore`]
//! so real user `~/.config` / `Application Support` files and OS Keychain entries are never touched.
//! Run against the disposable Docker stack via:
//! `node tests/run-functional-tests.mjs --live`

use dbgate_core::{
    export_pg_table_cells, export_pg_table_data, format_cell_display,
    validate_and_normalize_table_changes, CommandError, ConnectInput, ConnectResponse,
    DbGateService, ErrorKind, ExportFormat, PgApplyChangesResult, PgCellValue, PgDeleteRowInput,
    PgFilterOperator, PgIdentityMode, PgInsertRowInput, PgRowIdentity, PgSortDirection,
    PgTableChangesInput, PgTableDataQueryOptions, PgTableFilterInput, PgTableSortInput,
    PgUpdateRowInput, PostgresConnectInput, ProfilePlacementInput, ProfileStore,
    RedisConnectInput, RedisKeyMutationInput, RedisListPushPosition, ReorderConnectionsInput,
    SaveConnectionInput, SaveFolderInput, SecretBundle, SecretStore, SqlExportCell,
    TruncationReason,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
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
            "dbgate_service_live_{label}_{}_{nanos}",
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

/// Ensures `DBGATE_TAURI_CONFIG_DIR` cannot redirect `DbGateService` away from our isolated
/// temp directory if the caller happens to have it set in the environment.
struct IsolatedServiceEnv {
    _temp_dir: TempDirGuard,
    service: DbGateService,
    profiles_file: PathBuf,
}

impl IsolatedServiceEnv {
    fn new(label: &str) -> Self {
        let temp_dir = TempDirGuard::new(label);
        let dir_path = temp_dir.path().to_path_buf();
        let store = ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default()));
        // If DBGATE_TAURI_CONFIG_DIR is unset (normal test run), DbGateService uses `dir_path`.
        // Note: live tests run with `--test-threads=1`, so checking env avoids unsafe mutation.
        let service = DbGateService::with_profile_store(Some(dir_path.clone()), store);
        let profiles_file = service
            .resolve_profiles_path()
            .expect("resolve_profiles_path should succeed");
        assert!(
            profiles_file.starts_with(&dir_path),
            "DBGATE_TAURI_CONFIG_DIR must not override isolated test temp dir (got {})",
            profiles_file.display()
        );
        Self {
            _temp_dir: temp_dir,
            service,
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
async fn live_service_postgres_end_to_end() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");
    let pg = parse_pg_url(&pg_url);

    let env = IsolatedServiceEnv::new("pg");
    let svc = &env.service;

    // ------------------------------------------------------------------
    // 1. Profile + Folder CRUD + Reorder + list_workspace_layout
    // ------------------------------------------------------------------
    let empty_layout = svc.list_workspace_layout().await.unwrap();
    assert!(empty_layout.folders.is_empty());
    assert!(empty_layout.profiles.is_empty());

    let folder_prod = svc
        .save_connection_folder(SaveFolderInput {
            id: None,
            name: "운영 환경".into(),
            collapsed: Some(false),
        })
        .await
        .unwrap();
    let folder_dev = svc
        .save_connection_folder(SaveFolderInput {
            id: None,
            name: "개발 환경".into(),
            collapsed: Some(true),
        })
        .await
        .unwrap();

    // Update folder name + collapsed flag
    let folder_prod_renamed = svc
        .save_connection_folder(SaveFolderInput {
            id: Some(folder_prod.id.clone()),
            name: "프로덕션 DB".into(),
            collapsed: Some(true),
        })
        .await
        .unwrap();
    assert_eq!(folder_prod_renamed.id, folder_prod.id);
    assert_eq!(folder_prod_renamed.name, "프로덕션 DB");
    assert!(folder_prod_renamed.collapsed);

    let pg_profile = svc
        .save_connection(SaveConnectionInput {
            id: None,
            name: Some("Live PG Primary".into()),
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
    assert_eq!(pg_profile.folder_id.as_deref(), Some(folder_prod.id.as_str()));
    assert_eq!(pg_profile.has_saved_password, pg.password.is_some());

    let secondary_profile = svc
        .save_connection(SaveConnectionInput {
            id: None,
            name: Some("Secondary Slot".into()),
            connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                host: pg.host.clone(),
                port: Some(pg.port),
                database: Some("mvp_secondary".into()),
                user: pg.user.clone(),
                password: None,
                ssl_mode: Some("prefer".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            }),
            folder_id: Some(folder_dev.id.clone()),
            save_secrets: false,
            keep_existing_secrets: false,
        })
        .await
        .unwrap();

    // Verify connections.json on disk contains ZERO database passwords
    if let Some(ref pw) = pg.password {
        let on_disk = std::fs::read_to_string(&env.profiles_file).unwrap();
        assert!(
            !on_disk.contains(pw),
            "connections.json must never persist plaintext secrets"
        );
    }

    // Reorder folders and move profiles across folder/root
    let reordered = svc
        .reorder_connections(ReorderConnectionsInput {
            folder_order: Some(vec![folder_dev.id.clone(), folder_prod.id.clone()]),
            profile_placements: Some(vec![
                ProfilePlacementInput {
                    id: pg_profile.id.clone(),
                    folder_id: None,
                    sort_order: 0,
                },
                ProfilePlacementInput {
                    id: secondary_profile.id.clone(),
                    folder_id: Some(folder_dev.id.clone()),
                    sort_order: 0,
                },
            ]),
        })
        .await
        .unwrap();
    assert_eq!(reordered.folders[0].id, folder_dev.id);
    assert_eq!(reordered.folders[1].id, folder_prod.id);
    assert_eq!(
        reordered
            .profiles
            .iter()
            .find(|p| p.id == pg_profile.id)
            .unwrap()
            .folder_id,
        None
    );

    // Deleting folder_dev moves secondary_profile safely to root
    let after_del_folder = svc.delete_connection_folder(&folder_dev.id).await.unwrap();
    assert_eq!(after_del_folder.folders.len(), 1);
    assert_eq!(
        after_del_folder
            .profiles
            .iter()
            .find(|p| p.id == secondary_profile.id)
            .unwrap()
            .folder_id,
        None
    );

    let layout = svc.list_workspace_layout().await.unwrap();
    assert_eq!(layout.folders.len(), 1);
    assert_eq!(layout.profiles.len(), 2);

    // ------------------------------------------------------------------
    // 2. test_connection (direct & saved-profile secret merge)
    // ------------------------------------------------------------------
    let test_direct = svc
        .test_connection(
            ConnectInput::Postgres(PostgresConnectInput::Uri {
                uri: pg_url.clone(),
                ssh_tunnel: None,
                ssl_certs: None,
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(test_direct.database.as_deref(), Some(pg.database.as_str()));
    assert!(!test_direct.server_version.is_empty());
    assert!(
        svc.active_connection_ids().await.is_empty(),
        "test_connection must not register a persistent session"
    );

    // Merge saved password via profile_id without sending password in payload
    let test_saved = svc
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
            Some(&pg_profile.id),
        )
        .await
        .unwrap();
    assert_eq!(test_saved.host, pg.host);
    assert!(svc.active_connection_ids().await.is_empty());

    // ------------------------------------------------------------------
    // 3. connect & connect_saved_connection + disconnect isolation
    // ------------------------------------------------------------------
    let saved_conn = svc
        .connect_saved_connection(&pg_profile.id, None, None)
        .await
        .unwrap();
    let (conn_id, initial_dbs) = match saved_conn {
        ConnectResponse::Postgres {
            connection_id,
            info,
            databases,
            ..
        } => {
            assert_eq!(info.database, pg.database);
            (connection_id, databases)
        }
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    // Direct connect creates a second independent session that disconnects cleanly
    let direct_conn = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url.clone(),
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let direct_conn_id = match direct_conn {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };
    assert_eq!(svc.active_connection_ids().await.len(), 2);
    svc.disconnect(&direct_conn_id).await.unwrap();
    assert_eq!(svc.active_connection_ids().await, vec![conn_id.clone()]);

    // Cross-engine guard: Redis call on PG connection fails with Validation without dropping session
    let wrong_engine = svc
        .redis_scan(&conn_id, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(wrong_engine.kind, ErrorKind::Validation);
    assert!(!wrong_engine.disconnected);

    // ------------------------------------------------------------------
    // 4. switch_database (when mvp_secondary exists) & refresh
    // ------------------------------------------------------------------
    if initial_dbs.iter().any(|d| d == "mvp_secondary") {
        let switched = svc
            .switch_database(&conn_id, "mvp_secondary")
            .await
            .unwrap();
        match switched {
            ConnectResponse::Postgres { info, .. } => {
                assert_eq!(info.database, "mvp_secondary");
            }
            ConnectResponse::Redis { .. } => panic!("expected Postgres response"),
        }

        let switched_back = svc.switch_database(&conn_id, &pg.database).await.unwrap();
        match switched_back {
            ConnectResponse::Postgres { info, .. } => {
                assert_eq!(info.database, pg.database);
            }
            ConnectResponse::Redis { .. } => panic!("expected Postgres response"),
        }
    }

    // Create an isolated schema for all DDL, query, table load & mutation checks
    let schema = format!("dbgate_svc_live_{}", std::process::id());
    let setup_sql = format!(
        r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
           CREATE SCHEMA "{schema}";
           CREATE TABLE "{schema}"."live items" (
             id integer PRIMARY KEY,
             sku text NOT NULL,
             label text DEFAULT '기본값',
             big_id bigint NOT NULL,
             amount numeric(14, 2),
             active boolean NOT NULL DEFAULT true,
             payload jsonb,
             upper_sku text GENERATED ALWAYS AS (upper(sku)) STORED
           );
           INSERT INTO "{schema}"."live items" (id, sku, label, big_id, amount, active, payload) VALUES
             (1, 'sku-1', '첫 번째 원두', 9007199254740993, 120.50, true, '{{"kr":"가나"}}'::jsonb),
             (2, 'sku-2', NULL, 42, NULL, false, NULL),
             (3, 'sku-3', '세 번째 항목', 100, 999.95, true, '{{"tier":3}}'::jsonb),
             (4, 'sku-4', repeat('한', 500), 200, 55.00, true, '{{"long":true}}'::jsonb);
           CREATE TABLE "{schema}".live_no_pk (
             seq integer,
             note text,
             payload json
           );
           INSERT INTO "{schema}".live_no_pk (seq, note, payload) VALUES
             (1, '초기 메모', '{{"v":1}}'::json),
             (2, NULL, '{{"v":2}}'::json);"#
    );
    svc.execute(&conn_id, &setup_sql).await.unwrap();

    // refresh() picks up our newly created schema tables
    let refreshed = svc.refresh(&conn_id).await.unwrap();
    assert!(!refreshed.databases.is_empty());
    assert!(refreshed
        .relations
        .iter()
        .any(|r| r.schema == schema && r.name == "live items"));
    assert!(refreshed
        .relations
        .iter()
        .any(|r| r.schema == schema && r.name == "live_no_pk"));

    // ------------------------------------------------------------------
    // 5. execute (SQL query + non-fatal error recovery) & pg_get_ddl
    // ------------------------------------------------------------------
    let qr = svc
        .execute(
            &conn_id,
            &format!(
                "SELECT id, label, big_id FROM \"{schema}\".\"live items\" ORDER BY id ASC"
            ),
        )
        .await
        .unwrap();
    assert_eq!(qr.columns, vec!["id", "label", "big_id"]);
    assert_eq!(qr.rows.len(), 4);
    assert_eq!(qr.rows[0][1].as_deref(), Some("첫 번째 원두"));
    assert_eq!(qr.rows[0][2].as_deref(), Some("9007199254740993"));
    assert_eq!(qr.rows[1][1], None);

    // SQL division-by-zero error leaves session healthy
    let div_err = svc.execute(&conn_id, "SELECT 1 / 0").await.unwrap_err();
    assert_eq!(div_err.kind, ErrorKind::Sql);
    assert_eq!(div_err.code.as_deref(), Some("22012"));
    assert!(!div_err.disconnected);
    let ok_after_err = svc.execute(&conn_id, "SELECT 42 AS answer").await.unwrap();
    assert_eq!(ok_after_err.rows[0][0].as_deref(), Some("42"));

    // pg_get_ddl
    let ddl = svc.pg_get_ddl(&conn_id, &schema, "live items").await.unwrap();
    assert_eq!(ddl.schema, schema);
    assert_eq!(ddl.name, "live items");
    assert_eq!(ddl.kind, "table");
    assert!(ddl.ddl.contains("CREATE TABLE"));
    assert!(ddl.ddl.contains("\"live items\""));
    assert!(ddl.ddl.contains("GENERATED ALWAYS AS"));

    // ------------------------------------------------------------------
    // 6. pg_load_table_data (sort, filter, pagination, PgRowIdentity)
    // ------------------------------------------------------------------
    let paged = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "live items",
            &PgTableDataQueryOptions {
                limit: Some(2),
                quick_filter: None,
                filters: vec![
                    PgTableFilterInput {
                        column: "active".into(),
                        operator: PgFilterOperator::Equals,
                        value: Some("true".into()),
                    },
                    PgTableFilterInput {
                        column: "amount".into(),
                        operator: PgFilterOperator::IsNotNull,
                        value: None,
                    },
                ],
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Desc,
                }],
            },
        )
        .await
        .unwrap();
    assert!(paged.editable);
    assert_eq!(paged.identity_mode, PgIdentityMode::PrimaryKey);
    assert_eq!(paged.primary_key_columns, vec!["id"]);
    assert_eq!(paged.limit, 2);
    assert!(paged.truncated);
    assert_eq!(paged.truncation_reason, Some(TruncationReason::Rows));
    assert_eq!(paged.rows.len(), 2);
    assert_eq!(
        paged.rows[0].identity,
        PgRowIdentity::PrimaryKey {
            values: vec!["4".into()]
        }
    );
    assert_eq!(
        paged.rows[1].identity,
        PgRowIdentity::PrimaryKey {
            values: vec!["3".into()]
        }
    );

    // Smoke-check our new export + cell display primitives directly on real PgTableDataResponse!
    let long_cell = paged.rows[0].cells[2].as_deref(); // repeat('한', 500) = 1,500 UTF-8 bytes
    let disp = format_cell_display(long_cell, 10);
    assert!(disp.truncated);
    assert_eq!(disp.size_label, "1.5 KB");

    let exported_sql = export_pg_table_data(&paged, ExportFormat::SqlInsert);
    assert!(exported_sql.contains(&format!("INSERT INTO \"{schema}\".\"live items\"")));

    // ------------------------------------------------------------------
    // 7. pg_apply_table_changes (PK insert/update/delete + validator)
    // ------------------------------------------------------------------
    let mut ins_vals = HashMap::new();
    ins_vals.insert("id".into(), PgCellValue::Value { value: " 5 ".into() });
    ins_vals.insert("sku".into(), PgCellValue::Value { value: "sku-5".into() });
    ins_vals.insert("label".into(), PgCellValue::Default);
    ins_vals.insert(
        "big_id".into(),
        PgCellValue::Value {
            value: "9007199254740999".into(),
        },
    );
    ins_vals.insert("amount".into(), PgCellValue::Null);
    ins_vals.insert(
        "active".into(),
        PgCellValue::Value {
            value: "yes".into(),
        },
    );

    let mut upd_vals = HashMap::new();
    upd_vals.insert(
        "label".into(),
        PgCellValue::Value {
            value: "수정된 한글 라벨".into(),
        },
    );
    upd_vals.insert(
        "active".into(),
        PgCellValue::Value { value: "0".into() },
    );

    let raw_pk_changes = PgTableChangesInput {
        schema: schema.clone(),
        name: "live items".into(),
        identity_mode: PgIdentityMode::PrimaryKey,
        inserts: vec![PgInsertRowInput { values: ins_vals }],
        updates: vec![PgUpdateRowInput {
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["1".into()],
            },
            expected_cells: HashMap::new(),
            changes: upd_vals,
        }],
        deletes: vec![PgDeleteRowInput {
            identity: PgRowIdentity::PrimaryKey {
                values: vec!["2".into()],
            },
            expected_cells: HashMap::new(),
        }],
    };

    // Validate & normalize via pg_type_editor before calling DbGateService!
    let normalized_pk_changes =
        validate_and_normalize_table_changes(&paged.columns, &raw_pk_changes).unwrap();
    let pk_res = svc
        .pg_apply_table_changes(&conn_id, &normalized_pk_changes)
        .await
        .unwrap();
    assert_eq!(
        pk_res,
        PgApplyChangesResult {
            inserted: 1,
            updated: 1,
            deleted: 1
        }
    );

    let after_pk = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "live items",
            &PgTableDataQueryOptions {
                limit: Some(20),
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
    assert_eq!(after_pk.rows.len(), 4); // 4 - 1 deleted + 1 inserted = 4
    assert_eq!(after_pk.rows[0].cells[0].as_deref(), Some("1"));
    assert_eq!(after_pk.rows[0].cells[2].as_deref(), Some("수정된 한글 라벨"));
    assert_eq!(after_pk.rows[0].cells[5].as_deref(), Some("false"));
    assert_eq!(after_pk.rows[3].cells[0].as_deref(), Some("5"));
    assert_eq!(after_pk.rows[3].cells[2].as_deref(), Some("기본값"));
    assert_eq!(after_pk.rows[3].cells[4], None);
    assert_eq!(after_pk.rows[3].cells[5].as_deref(), Some("true"));

    // ------------------------------------------------------------------
    // 8. Optimistic concurrency (`expected_cells`) conflict rejection on ctid table
    // ------------------------------------------------------------------
    let no_pk = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "live_no_pk",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert!(no_pk.editable);
    assert_eq!(no_pk.identity_mode, PgIdentityMode::Ctid);
    assert_eq!(no_pk.rows.len(), 2);
    assert!(matches!(no_pk.rows[0].identity, PgRowIdentity::Ctid { .. }));

    // Stale expected_cells alongside a sentinel insert -> conflict rejects & rolls back atomically!
    let mut stale_expected = HashMap::new();
    stale_expected.insert("seq".into(), Some("1".into()));
    stale_expected.insert("note".into(), Some("STALE_MISMATCH".into()));
    let mut stale_chg = HashMap::new();
    stale_chg.insert(
        "note".into(),
        PgCellValue::Value {
            value: "should_not_apply".into(),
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

    let conflict_err = svc
        .pg_apply_table_changes(
            &conn_id,
            &PgTableChangesInput {
                schema: schema.clone(),
                name: "live_no_pk".into(),
                identity_mode: PgIdentityMode::Ctid,
                inserts: vec![PgInsertRowInput {
                    values: sentinel_ins,
                }],
                updates: vec![PgUpdateRowInput {
                    identity: no_pk.rows[0].identity.clone(),
                    expected_cells: stale_expected,
                    changes: stale_chg,
                }],
                deletes: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(conflict_err.kind, ErrorKind::Sql);
    assert!(!conflict_err.disconnected);

    // Confirm atomic rollback: still 2 rows and original row 0 untouched
    let after_conflict = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "live_no_pk",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(after_conflict.rows.len(), 2);
    assert_eq!(after_conflict.rows[0].cells[1].as_deref(), Some("초기 메모"));

    // Matching expected_cells updates row 0 and deletes row 1 cleanly
    let mut row0_expected = HashMap::new();
    for (col, val) in after_conflict
        .columns
        .iter()
        .zip(after_conflict.rows[0].cells.iter())
    {
        row0_expected.insert(col.name.clone(), val.clone());
    }
    let mut row0_chg = HashMap::new();
    row0_chg.insert(
        "note".into(),
        PgCellValue::Value {
            value: "낙관적 동시성 통과".into(),
        },
    );

    let mut row1_expected = HashMap::new();
    for (col, val) in after_conflict
        .columns
        .iter()
        .zip(after_conflict.rows[1].cells.iter())
    {
        row1_expected.insert(col.name.clone(), val.clone());
    }

    let ctid_ok = svc
        .pg_apply_table_changes(
            &conn_id,
            &PgTableChangesInput {
                schema: schema.clone(),
                name: "live_no_pk".into(),
                identity_mode: PgIdentityMode::Ctid,
                inserts: vec![],
                updates: vec![PgUpdateRowInput {
                    identity: after_conflict.rows[0].identity.clone(),
                    expected_cells: row0_expected,
                    changes: row0_chg,
                }],
                deletes: vec![PgDeleteRowInput {
                    identity: after_conflict.rows[1].identity.clone(),
                    expected_cells: row1_expected,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ctid_ok,
        PgApplyChangesResult {
            inserted: 0,
            updated: 1,
            deleted: 1
        }
    );

    // ------------------------------------------------------------------
    // 9. Cleanup isolated schema, saved profiles, and disconnect
    // ------------------------------------------------------------------
    svc.execute(&conn_id, &format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await
        .unwrap();

    svc.delete_saved_connection(&pg_profile.id).await.unwrap();
    svc.delete_saved_connection(&secondary_profile.id)
        .await
        .unwrap();
    svc.delete_connection_folder(&folder_prod.id).await.unwrap();
    assert!(svc.list_saved_connections().await.unwrap().is_empty());

    svc.disconnect(&conn_id).await.unwrap();
    assert!(svc.active_connection_ids().await.is_empty());

    let post_disc = svc.execute(&conn_id, "SELECT 1").await.unwrap_err();
    assert_eq!(post_disc.kind, ErrorKind::ConnectionClosed);
    assert!(post_disc.disconnected);
}

#[tokio::test]
#[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
async fn live_service_redis_end_to_end() {
    let redis_url = std::env::var("DBGATE_REDIS_TEST_URL")
        .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");
    let rd = parse_redis_url(&redis_url);

    let env = IsolatedServiceEnv::new("redis");
    let svc = &env.service;

    // ------------------------------------------------------------------
    // 1. Save Redis profile, test_connection, connect_saved_connection
    // ------------------------------------------------------------------
    let profile = svc
        .save_connection(SaveConnectionInput {
            id: None,
            name: Some("Live Redis".into()),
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

    let probe = svc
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
            Some(&profile.id),
        )
        .await
        .unwrap();
    assert_eq!(probe.db, Some(rd.db));
    assert!(!probe.server_version.is_empty());
    assert!(svc.active_connection_ids().await.is_empty());

    let connected = svc
        .connect_saved_connection(&profile.id, None, None)
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Redis {
            connection_id,
            info,
            databases,
            ..
        } => {
            assert_eq!(info.db, rd.db);
            assert!(databases.contains(&0));
            connection_id
        }
        ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
    };

    // Cross-engine guard: SQL execute on Redis connection fails with Validation without disconnect
    let wrong_engine = svc.execute(&conn_id, "SELECT 1").await.unwrap_err();
    assert_eq!(wrong_engine.kind, ErrorKind::Validation);
    assert!(!wrong_engine.disconnected);

    let prefix = format!("__dbgate_svc_live_{}", std::process::id());
    let k_str = format!("{prefix}:str");
    let k_hash = format!("{prefix}:hash");
    let k_list = format!("{prefix}:list");
    let k_set = format!("{prefix}:set");
    let k_zset = format!("{prefix}:zset");
    let page_prefix = format!("{prefix}:page");

    // ------------------------------------------------------------------
    // 2. redis_execute (PING, Korean UTF-8, WRONGTYPE recovery)
    // ------------------------------------------------------------------
    let ping = svc.redis_execute(&conn_id, "PING").await.unwrap();
    assert_eq!(ping.formatted, "PONG");

    // Seed 220 keys under `page_prefix` to guarantee multi-page cursor pagination in redis_scan
    let total_page_keys: usize = 220;
    for chunk_start in (0..total_page_keys).step_by(55) {
        let mut cmd = String::from("MSET");
        for i in chunk_start..(chunk_start + 55).min(total_page_keys) {
            cmd.push_str(&format!(" {page_prefix}:{i:03} \"값-{i:03}\""));
        }
        svc.redis_execute(&conn_id, &cmd).await.unwrap();
    }

    // ------------------------------------------------------------------
    // 3. redis_scan (pattern filter + cursor pagination across multiple pages)
    // ------------------------------------------------------------------
    let pattern = format!("{page_prefix}:*");
    let mut cursor = Some(0u64);
    let mut pages = 0usize;
    let mut seen_keys: HashSet<String> = HashSet::new();
    loop {
        let scan = svc
            .redis_scan(&conn_id, Some(&pattern), cursor, Some(50))
            .await
            .unwrap();
        pages += 1;
        for entry in &scan.keys {
            assert!(
                entry.key.starts_with(&format!("{page_prefix}:")),
                "pattern filter leaked key: {}",
                entry.key
            );
            assert_eq!(entry.key_type, "string");
            seen_keys.insert(entry.key.clone());
        }
        if !scan.has_more || scan.cursor == 0 {
            break;
        }
        assert!(pages < 50, "redis_scan pagination did not terminate");
        cursor = Some(scan.cursor);
    }
    assert!(
        pages >= 2,
        "expected cursor pagination across >=2 pages for {total_page_keys} keys (got {pages})"
    );
    assert_eq!(seen_keys.len(), total_page_keys);

    // ------------------------------------------------------------------
    // 4. redis_mutate_key (String, Hash, List, Set, ZSet, TTL) + redis_get
    // ------------------------------------------------------------------
    // String + TTL set + KEEPTTL + Persist (-1)
    let s1 = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::StringSet {
                key: k_str.clone(),
                value: "안녕하세요 Redis".into(),
                ttl_seconds: Some(120),
            },
        )
        .await
        .unwrap();
    assert_eq!(s1.string_value.as_deref(), Some("안녕하세요 Redis"));
    assert!(s1.ttl_seconds.is_some_and(|t| t > 0 && t <= 120));

    let s2 = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::SetTtl {
                key: k_str.clone(),
                ttl_seconds: 300,
            },
        )
        .await
        .unwrap();
    assert!(s2.ttl_seconds.is_some_and(|t| t > 120 && t <= 300));

    let s3 = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::SetTtl {
                key: k_str.clone(),
                ttl_seconds: -1,
            },
        )
        .await
        .unwrap();
    assert_eq!(s3.ttl_seconds, None);

    let got_str = svc.redis_get(&conn_id, &k_str).await.unwrap();
    assert!(got_str.exists);
    assert_eq!(got_str.key_type, "string");
    assert_eq!(got_str.string_value.as_deref(), Some("안녕하세요 Redis"));

    // WRONGTYPE console error leaves session intact
    let wt = svc
        .redis_execute(&conn_id, &format!("HGETALL {k_str}"))
        .await
        .unwrap_err();
    assert_eq!(wt.kind, ErrorKind::RedisCommand);
    assert_eq!(wt.code.as_deref(), Some("WRONGTYPE"));
    assert!(!wt.disconnected);

    // Hash: add, rename, delete
    let _ = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f1".into(),
                value: "값1".into(),
                original_field: None,
            },
        )
        .await
        .unwrap();
    let _ = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f2".into(),
                value: "값2".into(),
                original_field: None,
            },
        )
        .await
        .unwrap();
    let h_renamed = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f1_renamed".into(),
                value: "값1_수정".into(),
                original_field: Some("f1".into()),
            },
        )
        .await
        .unwrap();
    assert!(h_renamed
        .rows
        .iter()
        .any(|r| r[0] == "f1_renamed" && r[1] == "값1_수정"));
    assert!(!h_renamed.rows.iter().any(|r| r[0] == "f1"));

    let h_deleted = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::HashDelete {
                key: k_hash.clone(),
                field: "f2".into(),
            },
        )
        .await
        .unwrap();
    assert!(!h_deleted.rows.iter().any(|r| r[0] == "f2"));

    // List: tail push, head push, set element
    let _ = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::ListPush {
                key: k_list.clone(),
                value: "second".into(),
                position: Some(RedisListPushPosition::Tail),
            },
        )
        .await
        .unwrap();
    let _ = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::ListPush {
                key: k_list.clone(),
                value: "first".into(),
                position: Some(RedisListPushPosition::Head),
            },
        )
        .await
        .unwrap();
    let l_set = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::ListSet {
                key: k_list.clone(),
                index: 1,
                value: "두번째".into(),
                expected_value: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(l_set.rows, vec![vec!["0", "first"], vec!["1", "두번째"]]);

    // Set: add & remove
    let set_added = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::SetAdd {
                key: k_set.clone(),
                member: "태그A".into(),
            },
        )
        .await
        .unwrap();
    assert!(set_added.rows.iter().any(|r| r[0] == "태그A"));
    let set_removed = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::SetRemove {
                key: k_set.clone(),
                member: "태그A".into(),
            },
        )
        .await
        .unwrap();
    assert!(!set_removed.exists);

    // ZSet: add, score update, remove
    let z1 = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::ZsetAdd {
                key: k_zset.clone(),
                member: "김철수".into(),
                score: 12.5,
            },
        )
        .await
        .unwrap();
    assert!(z1.rows.iter().any(|r| r[0] == "김철수" && r[1] == "12.5"));
    let z2 = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::ZsetAdd {
                key: k_zset.clone(),
                member: "김철수".into(),
                score: 99.0,
            },
        )
        .await
        .unwrap();
    assert!(z2.rows.iter().any(|r| r[0] == "김철수" && r[1] == "99"));
    let z3 = svc
        .redis_mutate_key(
            &conn_id,
            &RedisKeyMutationInput::ZsetRemove {
                key: k_zset.clone(),
                member: "김철수".into(),
            },
        )
        .await
        .unwrap();
    assert!(!z3.exists);

    // Delete key via redis_execute and verify redis_get reports exists=false
    svc.redis_execute(&conn_id, &format!("DEL {k_str}"))
        .await
        .unwrap();
    let after_del = svc.redis_get(&conn_id, &k_str).await.unwrap();
    assert!(!after_del.exists);

    // switch_database DB 0 -> DB 1 -> DB 0
    let db1 = svc.switch_database(&conn_id, "1").await.unwrap();
    match db1 {
        ConnectResponse::Redis { info, .. } => assert_eq!(info.db, 1),
        ConnectResponse::Postgres { .. } => panic!("expected Redis response"),
    }
    let db0 = svc.switch_database(&conn_id, "0").await.unwrap();
    match db0 {
        ConnectResponse::Redis { info, .. } => assert_eq!(info.db, 0),
        ConnectResponse::Postgres { .. } => panic!("expected Redis response"),
    }

    // ------------------------------------------------------------------
    // 5. Cleanup all temporary keys, delete profile, disconnect
    // ------------------------------------------------------------------
    let mut del_all = format!("DEL {k_str} {k_hash} {k_list} {k_set} {k_zset}");
    for i in 0..total_page_keys {
        del_all.push_str(&format!(" {page_prefix}:{i:03}"));
    }
    svc.redis_execute(&conn_id, &del_all).await.unwrap();

    svc.delete_saved_connection(&profile.id).await.unwrap();
    svc.disconnect(&conn_id).await.unwrap();
    assert!(svc.active_connection_ids().await.is_empty());

    let post_disc = svc.redis_get(&conn_id, &k_hash).await.unwrap_err();
    assert_eq!(post_disc.kind, ErrorKind::ConnectionClosed);
    assert!(post_disc.disconnected);
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_pg_stable_row_id_and_database_guard() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");
    let pg = parse_pg_url(&pg_url);

    let env = IsolatedServiceEnv::new("pg_guard");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url.clone(),
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let (conn_id, databases) = match connected {
        ConnectResponse::Postgres {
            connection_id,
            databases,
            ..
        } => (connection_id, databases),
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 0);

    let schema = format!("dbgate_guard_live_{}", std::process::id());
    svc.execute_in_database(
        &conn_id,
        Some(&pg.database),
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";
               CREATE TABLE "{schema}".comp_keys (
                 part_a text NOT NULL,
                 part_b text NOT NULL,
                 label text NOT NULL,
                 PRIMARY KEY (part_a, part_b)
               );
               INSERT INTO "{schema}".comp_keys (part_a, part_b, label) VALUES
                 ('a|b', 'c', 'first'),
                 ('a', 'b|c', 'second'),
                 ('한글|키', '2', 'third');"#
        ),
    )
    .await
    .unwrap();

    // Stable, collision-free row_id across reversed sort orders on composite PK with delimiters
    let asc = svc
        .pg_load_table_data_in_database(
            &conn_id,
            Some(&pg.database),
            &schema,
            "comp_keys",
            PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let desc = svc
        .pg_load_table_data_in_database(
            &conn_id,
            Some(&pg.database),
            &schema,
            "comp_keys",
            PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Desc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(asc.rows.len(), 3);
    assert_eq!(desc.rows.len(), 3);
    let asc_ids: HashSet<&str> = asc.rows.iter().map(|r| r.row_id.as_str()).collect();
    assert_eq!(asc_ids.len(), 3, "composite PK row_ids with delimiters must not collide");
    assert_eq!(asc.rows[0].row_id, desc.rows[2].row_id);
    assert_eq!(asc.rows[1].row_id, desc.rows[1].row_id);
    assert_eq!(asc.rows[2].row_id, desc.rows[0].row_id);

    // Matching expected_database succeeds for DDL & table changes
    let ddl = svc
        .pg_get_ddl_in_database(&conn_id, Some(&pg.database), &schema, "comp_keys")
        .await
        .unwrap();
    assert!(ddl.ddl.contains("comp_keys"));

    // Stale expected_database rejects execute, load, DDL, and apply WITHOUT mutating or disconnecting
    let stale_exec = svc
        .execute_in_database(
            &conn_id,
            Some("stale_other_db"),
            &format!("DELETE FROM \"{schema}\".comp_keys"),
        )
        .await
        .unwrap_err();
    assert_eq!(stale_exec.kind, ErrorKind::Validation);
    assert!(!stale_exec.disconnected);
    assert!(stale_exec
        .message
        .contains("데이터베이스가 전환되어 이전 대상에 대한 요청을 중단했습니다"));

    let stale_load = svc
        .pg_load_table_data_in_database(
            &conn_id,
            Some("stale_other_db"),
            &schema,
            "comp_keys",
            PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(stale_load.kind, ErrorKind::Validation);
    assert!(!stale_load.disconnected);

    let stale_ddl = svc
        .pg_get_ddl_in_database(&conn_id, Some("stale_other_db"), &schema, "comp_keys")
        .await
        .unwrap_err();
    assert_eq!(stale_ddl.kind, ErrorKind::Validation);
    assert!(!stale_ddl.disconnected);

    let stale_apply = svc
        .pg_apply_table_changes_in_database(
            &conn_id,
            Some("stale_other_db"),
            PgTableChangesInput {
                schema: schema.clone(),
                name: "comp_keys".into(),
                identity_mode: PgIdentityMode::PrimaryKey,
                inserts: vec![],
                updates: vec![],
                deletes: vec![PgDeleteRowInput {
                    identity: PgRowIdentity::PrimaryKey {
                        values: vec!["a|b".into(), "c".into()],
                    },
                    expected_cells: HashMap::new(),
                }],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(stale_apply.kind, ErrorKind::Validation);
    assert!(!stale_apply.disconnected);

    // Confirm zero side effects from rejected stale requests
    let still_intact = svc
        .execute_in_database(
            &conn_id,
            Some(&pg.database),
            &format!("SELECT count(*) FROM \"{schema}\".comp_keys"),
        )
        .await
        .unwrap();
    assert_eq!(still_intact.rows[0][0].as_deref(), Some("3"));

    // Verify generation bumps and stale-DB guard across real switch_database when mvp_secondary exists
    if databases.iter().any(|d| d == "mvp_secondary") {
        svc.switch_database(&conn_id, "mvp_secondary").await.unwrap();
        assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 1);

        let rejected_old_db = svc
            .execute_in_database(&conn_id, Some(&pg.database), "SELECT current_database()")
            .await
            .unwrap_err();
        assert_eq!(rejected_old_db.kind, ErrorKind::Validation);
        assert!(!rejected_old_db.disconnected);

        let ok_new_db = svc
            .execute_in_database(&conn_id, Some("mvp_secondary"), "SELECT current_database()")
            .await
            .unwrap();
        assert_eq!(ok_new_db.rows[0][0].as_deref(), Some("mvp_secondary"));

        svc.switch_database(&conn_id, &pg.database).await.unwrap();
        assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 2);
    }

    svc.execute(&conn_id, &format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await
        .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_pg_sql_insert_export_restores_generated_and_identity_tables() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_export_restore");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let (conn_id, relations) = match connected {
        ConnectResponse::Postgres {
            connection_id,
            relations,
            ..
        } => (connection_id, relations),
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_export_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE; CREATE SCHEMA "{schema}";"#),
    )
    .await
    .unwrap();

    // 1. Export seeded `public."order items"` (which includes GENERATED ALWAYS `upper_sku`,
    //    bigint, numeric, boolean, arrays, jsonb, bytea, timestamps, Korean UTF-8, NULL, "")
    //    and restore it into an identical empty clone table.
    assert!(
        relations
            .iter()
            .any(|r| r.schema == "public" && r.name == "order items"),
        "expected seeded public.\"order items\" table in live PostgreSQL database"
    );
    let seeded = svc
        .pg_load_table_data(
            &conn_id,
            "public",
            "order items",
            &PgTableDataQueryOptions {
                limit: Some(100),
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
    assert!(!seeded.rows.is_empty());
    assert!(seeded.columns.iter().any(|c| c.name == "upper_sku" && c.is_generated));

    // Display formats still contain the generated column
    let csv = export_pg_table_data(&seeded, ExportFormat::Csv);
    assert!(csv.contains("upper_sku"));
    assert!(csv.contains("SKU-KR-001"));

    // SQL INSERT omits `upper_sku` and restores cleanly into an identical empty clone table
    let exported_order_items_sql = export_pg_table_data(&seeded, ExportFormat::SqlInsert);
    assert!(exported_order_items_sql.contains("INSERT INTO \"public\".\"order items\""));
    assert!(!exported_order_items_sql.contains("\"upper_sku\""));

    svc.execute(
        &conn_id,
        &format!(
            r#"CREATE TABLE "{schema}"."order items" (LIKE public."order items" INCLUDING ALL);"#
        ),
    )
    .await
    .unwrap();
    let clone_restore_sql = exported_order_items_sql.replace(
        "\"public\".\"order items\"",
        &format!("\"{schema}\".\"order items\""),
    );
    svc.execute(&conn_id, &clone_restore_sql).await.unwrap();

    let restored = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "order items",
            &PgTableDataQueryOptions {
                limit: Some(100),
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
    assert_eq!(restored.rows.len(), seeded.rows.len());
    for (orig, copy) in seeded.rows.iter().zip(restored.rows.iter()) {
        assert_eq!(copy.row_id, orig.row_id);
        assert_eq!(copy.cells, orig.cells);
    }

    // 2. Restore tables with GENERATED ALWAYS AS IDENTITY (+ GENERATED STORED) and
    //    GENERATED BY DEFAULT AS IDENTITY directly via exported SQL INSERT.
    svc.execute(
        &conn_id,
        &format!(
            r#"CREATE TABLE "{schema}".identity_always_items (
                 id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                 sku text NOT NULL,
                 note text,
                 upper_sku text GENERATED ALWAYS AS (upper(sku)) STORED
               );
               INSERT INTO "{schema}".identity_always_items (id, sku, note)
               OVERRIDING SYSTEM VALUE VALUES
                 (10, 'alpha-10', 'O''Reilly 한글'),
                 (25, 'beta-25', NULL);

               CREATE TABLE "{schema}".identity_default_items (
                 id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
                 label text NOT NULL
               );
               INSERT INTO "{schema}".identity_default_items (id, label) VALUES
                 (7, '기본 항목'),
                 (19, '');"#
        ),
    )
    .await
    .unwrap();

    let always_orig = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "identity_always_items",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let always_sql = export_pg_table_data(&always_orig, ExportFormat::SqlInsert);
    assert!(always_sql.contains("OVERRIDING SYSTEM VALUE"));
    assert!(!always_sql.contains("\"upper_sku\""));

    svc.execute(
        &conn_id,
        &format!(r#"TRUNCATE TABLE "{schema}".identity_always_items;"#),
    )
    .await
    .unwrap();
    svc.execute(&conn_id, &always_sql).await.unwrap();

    let always_restored = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "identity_always_items",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(always_restored.rows.len(), always_orig.rows.len());
    for (orig, copy) in always_orig.rows.iter().zip(always_restored.rows.iter()) {
        assert_eq!(copy.cells, orig.cells);
    }

    let default_orig = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "identity_default_items",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let default_sql = export_pg_table_data(&default_orig, ExportFormat::SqlInsert);
    assert!(default_sql.contains("OVERRIDING SYSTEM VALUE"));

    svc.execute(
        &conn_id,
        &format!(r#"TRUNCATE TABLE "{schema}".identity_default_items;"#),
    )
    .await
    .unwrap();
    svc.execute(&conn_id, &default_sql).await.unwrap();

    let default_restored = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "identity_default_items",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(default_restored.rows.len(), default_orig.rows.len());
    for (orig, copy) in default_orig.rows.iter().zip(default_restored.rows.iter()) {
        assert_eq!(copy.cells, orig.cells);
    }

    // 3. Table where EVERY column is GENERATED ALWAYS AS (...) STORED emits
    //    `INSERT INTO ... DEFAULT VALUES;` per row and restores exact row count into an empty clone.
    svc.execute(
        &conn_id,
        &format!(
            r#"CREATE TABLE "{schema}".all_generated_only (
                 tag text GENERATED ALWAYS AS ('const') STORED
               );
               INSERT INTO "{schema}".all_generated_only DEFAULT VALUES;
               INSERT INTO "{schema}".all_generated_only DEFAULT VALUES;
               CREATE TABLE "{schema}".all_generated_only_clone (
                 LIKE "{schema}".all_generated_only INCLUDING ALL
               );"#
        ),
    )
    .await
    .unwrap();

    let all_gen_data = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "all_generated_only",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(all_gen_data.rows.len(), 2);
    assert!(all_gen_data.columns.iter().all(|c| c.is_generated));

    let all_gen_sql = export_pg_table_data(&all_gen_data, ExportFormat::SqlInsert);
    assert_eq!(
        all_gen_sql,
        [
            format!("INSERT INTO \"{schema}\".\"all_generated_only\" DEFAULT VALUES;"),
            format!("INSERT INTO \"{schema}\".\"all_generated_only\" DEFAULT VALUES;"),
        ]
        .join("\n")
    );

    let clone_gen_sql = all_gen_sql.replace(
        &format!("\"{schema}\".\"all_generated_only\""),
        &format!("\"{schema}\".\"all_generated_only_clone\""),
    );
    svc.execute(&conn_id, &clone_gen_sql).await.unwrap();

    let count_res = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT count(*) FROM "{schema}".all_generated_only_clone"#),
        )
        .await
        .unwrap();
    assert_eq!(count_res.rows[0][0].as_deref(), Some("2"));

    let clone_rows = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "all_generated_only_clone",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(clone_rows.rows.len(), 2);
    assert!(clone_rows
        .rows
        .iter()
        .all(|r| r.cells[0].as_deref() == Some("const")));

    svc.execute(&conn_id, &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))
        .await
        .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_pg_pkless_inherits_parent_is_read_only_with_unique_row_ids() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_inherits");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_inherits_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";
               CREATE TABLE "{schema}".inherit_parent (
                 note text NOT NULL
               );
               CREATE TABLE "{schema}".inherit_child ()
                 INHERITS ("{schema}".inherit_parent);
               INSERT INTO "{schema}".inherit_parent (note) VALUES ('parent_row');
               INSERT INTO "{schema}".inherit_child (note) VALUES ('child_row');"#
        ),
    )
    .await
    .unwrap();

    // Confirm both parent and child rows share the exact same physical ctid `(0,1)`.
    let ctids = svc
        .execute(
            &conn_id,
            &format!(
                r#"SELECT tableoid::regclass::text, ctid::text, note FROM "{schema}".inherit_parent"#
            ),
        )
        .await
        .unwrap();
    assert_eq!(ctids.rows.len(), 2);
    assert_eq!(ctids.rows[0][1].as_deref(), Some("(0,1)"));
    assert_eq!(ctids.rows[1][1].as_deref(), Some("(0,1)"));
    assert_ne!(ctids.rows[0][0], ctids.rows[1][0]);

    // Parent table without PK is strictly read-only with distinct row_ids.
    let parent_data = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "inherit_parent",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert!(!parent_data.editable);
    assert_eq!(parent_data.identity_mode, PgIdentityMode::None);
    assert_eq!(
        parent_data.read_only_reason.as_deref(),
        Some("상속 부모 테이블은 인라인 편집을 지원하지 않습니다. 자식 테이블에서 편집하거나 SQL 탭을 사용하세요.")
    );
    assert!(parent_data.columns.iter().all(|c| !c.editable));
    assert_eq!(parent_data.rows.len(), 2);
    let unique_ids: HashSet<&str> = parent_data.rows.iter().map(|r| r.row_id.as_str()).collect();
    assert_eq!(
        unique_ids.len(),
        2,
        "inherited parent rows sharing ctid (0,1) must still have unique row_ids"
    );

    // Attempting to apply changes against the PK-less inherited parent is rejected.
    let mut expected_cells = HashMap::new();
    expected_cells.insert("note".into(), Some("parent_row".into()));
    let reject_ctid = svc
        .pg_apply_table_changes(
            &conn_id,
            &PgTableChangesInput {
                schema: schema.clone(),
                name: "inherit_parent".into(),
                identity_mode: PgIdentityMode::Ctid,
                inserts: vec![],
                updates: vec![],
                deletes: vec![PgDeleteRowInput {
                    identity: PgRowIdentity::Ctid {
                        ctid: "(0,1)".into(),
                    },
                    expected_cells,
                }],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(reject_ctid.kind, ErrorKind::Validation);
    assert!(!reject_ctid.disconnected);
    assert_eq!(
        reject_ctid.message,
        "상속 부모 테이블은 인라인 편집을 지원하지 않습니다. 자식 테이블에서 편집하거나 SQL 탭을 사용하세요."
    );

    // Neither row was touched.
    let intact = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT count(*) FROM "{schema}".inherit_parent"#),
        )
        .await
        .unwrap();
    assert_eq!(intact.rows[0][0].as_deref(), Some("2"));

    // Leaf child table without children of its own remains safely editable via ctid.
    let child_data = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "inherit_child",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert!(child_data.editable);
    assert_eq!(child_data.identity_mode, PgIdentityMode::Ctid);
    assert_eq!(child_data.rows.len(), 1);

    svc.execute(&conn_id, &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))
        .await
        .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_pg_pk_inherits_parent_is_read_only_and_partitioned_pk_stays_editable() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_inherits_pk");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_inherits_pk_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";
               CREATE TABLE "{schema}".inherit_pk_parent (
                 id integer PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".inherit_pk_child ()
                 INHERITS ("{schema}".inherit_pk_parent);
               INSERT INTO "{schema}".inherit_pk_parent (id, label) VALUES (1, 'parent_row');
               INSERT INTO "{schema}".inherit_pk_child (id, label) VALUES (1, 'child_row');

               CREATE TABLE "{schema}".part_pk_parent (
                 id integer PRIMARY KEY,
                 label text NOT NULL
               ) PARTITION BY RANGE (id);
               CREATE TABLE "{schema}".part_pk_p1
                 PARTITION OF "{schema}".part_pk_parent
                 FOR VALUES FROM (1) TO (100);
               INSERT INTO "{schema}".part_pk_parent (id, label) VALUES (1, 'part_row');"#
        ),
    )
    .await
    .unwrap();

    // Confirm regular INHERITS parent returns two colliding rows with id = 1.
    let colliding = svc
        .execute(
            &conn_id,
            &format!(
                r#"SELECT id, label FROM "{schema}".inherit_pk_parent ORDER BY label"#
            ),
        )
        .await
        .unwrap();
    assert_eq!(colliding.rows.len(), 2);
    assert_eq!(colliding.rows[0][0].as_deref(), Some("1"));
    assert_eq!(colliding.rows[1][0].as_deref(), Some("1"));

    // PK-having INHERITS parent must be strictly read-only with PgIdentityMode::None and unique row_ids.
    let expected_reason =
        "상속 부모 테이블은 인라인 편집을 지원하지 않습니다. 자식 테이블에서 편집하거나 SQL 탭을 사용하세요.";
    let parent_data = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "inherit_pk_parent",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert!(!parent_data.editable);
    assert_eq!(parent_data.identity_mode, PgIdentityMode::None);
    assert_eq!(
        parent_data.read_only_reason.as_deref(),
        Some(expected_reason)
    );
    assert!(parent_data.columns.iter().all(|c| !c.editable));
    assert_eq!(parent_data.rows.len(), 2);
    let unique_ids: HashSet<&str> = parent_data.rows.iter().map(|r| r.row_id.as_str()).collect();
    assert_eq!(
        unique_ids.len(),
        2,
        "inherited parent rows sharing id = 1 must still have unique row_ids"
    );

    // Attempting PK-based delete against the PK-having inherited parent must be rejected.
    let reject_pk = svc
        .pg_apply_table_changes(
            &conn_id,
            &PgTableChangesInput {
                schema: schema.clone(),
                name: "inherit_pk_parent".into(),
                identity_mode: PgIdentityMode::PrimaryKey,
                inserts: vec![],
                updates: vec![],
                deletes: vec![PgDeleteRowInput {
                    identity: PgRowIdentity::PrimaryKey {
                        values: vec!["1".into()],
                    },
                    expected_cells: HashMap::new(),
                }],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(reject_pk.kind, ErrorKind::Validation);
    assert!(!reject_pk.disconnected);
    assert_eq!(reject_pk.message, expected_reason);

    // Both parent and child rows with id = 1 remain completely intact.
    let intact = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT count(*) FROM "{schema}".inherit_pk_parent"#),
        )
        .await
        .unwrap();
    assert_eq!(intact.rows[0][0].as_deref(), Some("2"));

    // Declarative partitioned table ("p") with PK stays editable via PrimaryKey.
    let part_data = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "part_pk_parent",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    assert!(part_data.editable);
    assert_eq!(part_data.identity_mode, PgIdentityMode::PrimaryKey);
    assert_eq!(part_data.primary_key_columns, vec!["id"]);
    assert_eq!(part_data.rows.len(), 1);

    svc.execute(&conn_id, &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))
        .await
        .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
async fn live_service_redis_current_db_propagation_and_db_guard() {
    let redis_url = std::env::var("DBGATE_REDIS_TEST_URL")
        .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");
    let parsed_redis = parse_redis_url(&redis_url);

    let env = IsolatedServiceEnv::new("redis_guard");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Redis(RedisConnectInput::Uri {
            uri: redis_url,
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Redis {
            connection_id,
            info,
            ..
        } => {
            assert_eq!(info.db, 0);
            connection_id
        }
        ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
    };
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 0);
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 0);

    let prefix = format!("__dbgate_guard_live_{}", std::process::id());
    let stale_key = format!("{prefix}:stale_must_not_exist");
    let db1_key = format!("{prefix}:db1_ok");

    // Matching DB 0 command succeeds and reports current_db == 0
    let ping0 = svc
        .redis_execute_in_db(&conn_id, Some(0), "PING".into())
        .await
        .unwrap();
    assert_eq!(ping0.formatted, "PONG");
    assert_eq!(ping0.current_db, 0);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 0);

    // Console SELECT 1 updates authoritative DB, propagates current_db == 1, and bumps generation
    let sel1 = svc
        .redis_execute_in_db(&conn_id, Some(0), "SELECT 1\nPING".into())
        .await
        .unwrap();
    assert_eq!(sel1.formatted, "PONG");
    assert_eq!(sel1.current_db, 1);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 1);

    // Stale requests targeting DB 0 are rejected across all guarded Redis methods without side effects
    let stale_scan = svc
        .redis_scan_in_db(&conn_id, Some(0), Some(format!("{prefix}:*")), Some(0), Some(20))
        .await
        .unwrap_err();
    assert_eq!(stale_scan.kind, ErrorKind::Validation);
    assert!(!stale_scan.disconnected);
    assert!(stale_scan
        .message
        .contains("데이터베이스가 전환되어 이전 대상에 대한 요청을 중단했습니다"));

    let stale_get = svc
        .redis_get_in_db(&conn_id, Some(0), "app:greeting".into())
        .await
        .unwrap_err();
    assert_eq!(stale_get.kind, ErrorKind::Validation);
    assert!(!stale_get.disconnected);

    let stale_mutate = svc
        .redis_mutate_key_in_db(
            &conn_id,
            Some(0),
            RedisKeyMutationInput::StringSet {
                key: stale_key.clone(),
                value: "should_not_write".into(),
                ttl_seconds: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(stale_mutate.kind, ErrorKind::Validation);
    assert!(!stale_mutate.disconnected);

    let stale_exec = svc
        .redis_execute_in_db(&conn_id, Some(0), format!("SET {stale_key} leaked"))
        .await
        .unwrap_err();
    assert_eq!(stale_exec.kind, ErrorKind::Validation);
    assert!(!stale_exec.disconnected);

    // Matching DB 1 requests succeed and confirm stale writes never landed
    let stale_check = svc
        .redis_get_in_db(&conn_id, Some(1), stale_key.clone())
        .await
        .unwrap();
    assert!(!stale_check.exists);

    let mutated = svc
        .redis_mutate_key_in_db(
            &conn_id,
            Some(1),
            RedisKeyMutationInput::StringSet {
                key: db1_key.clone(),
                value: "DB1 정상 저장".into(),
                ttl_seconds: Some(60),
            },
        )
        .await
        .unwrap();
    assert_eq!(mutated.string_value.as_deref(), Some("DB1 정상 저장"));

    let scanned = svc
        .redis_scan_in_db(&conn_id, Some(1), Some(format!("{prefix}:*")), Some(0), Some(20))
        .await
        .unwrap();
    assert!(scanned.keys.iter().any(|k| k.key == db1_key));

    // switch_database back to DB 0 bumps generation and invalidates DB 1 expected_db
    svc.switch_database(&conn_id, "0").await.unwrap();
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 2);

    let stale_db1 = svc
        .redis_get_in_db(&conn_id, Some(1), db1_key.clone())
        .await
        .unwrap_err();
    assert_eq!(stale_db1.kind, ErrorKind::Validation);
    assert!(!stale_db1.disconnected);

    // Script where SELECT 1 succeeds before a later command errors still updates authoritative DB
    // and bumps generation so subsequent DB 0 requests are rejected.
    let partial_err = svc
        .redis_execute_in_db(&conn_id, Some(0), format!("SELECT 1\nHGETALL {db1_key}"))
        .await
        .unwrap_err();
    assert_eq!(partial_err.kind, ErrorKind::RedisCommand);
    assert_eq!(partial_err.code.as_deref(), Some("WRONGTYPE"));
    assert!(!partial_err.disconnected);
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 1);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 3);

    let rejected_after_partial = svc
        .redis_execute_in_db(&conn_id, Some(0), "PING".into())
        .await
        .unwrap_err();
    assert_eq!(rejected_after_partial.kind, ErrorKind::Validation);

    // Unbalanced MULTI / EXEC / DISCARD scripts are rejected before executing on the wire
    for unbalanced in [
        "MULTI\nSELECT 2",
        "EXEC",
        "DISCARD",
        "MULTI\nMULTI\nEXEC",
    ] {
        let err = svc
            .redis_execute_in_db(&conn_id, Some(1), unbalanced.into())
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Validation, "script:\n{unbalanced}");
        assert!(!err.disconnected);
        assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 1);
        assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 3);
    }

    // Discarded transaction inside one script leaves DB and generation unchanged
    let discarded = svc
        .redis_execute_in_db(&conn_id, Some(1), "MULTI\nSELECT 2\nDISCARD".into())
        .await
        .unwrap();
    assert_eq!(discarded.current_db, 1);
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 1);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 3);

    // Queue-time error inside MULTI automatically cleans up via DISCARD without poisoning session
    let queue_err = svc
        .redis_execute_in_db(
            &conn_id,
            Some(1),
            "MULTI\nSELECT 2\nNO_SUCH_REDIS_COMMAND\nEXEC".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(queue_err.kind, ErrorKind::RedisCommand);
    assert!(!queue_err.disconnected);
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 1);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 3);
    let ping_after_queue_err = svc
        .redis_execute_in_db(&conn_id, Some(1), "PING".into())
        .await
        .unwrap();
    assert_eq!(ping_after_queue_err.formatted, "PONG");

    // Balanced MULTI; SELECT 0; EXEC within one script updates authoritative DB & bumps generation
    let multi_exec = svc
        .redis_execute_in_db(&conn_id, Some(1), "MULTI\nSELECT 0\nPING\nEXEC".into())
        .await
        .unwrap();
    assert_eq!(multi_exec.current_db, 0);
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 0);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 4);

    // Partial runtime command error inside MULTI/EXEC still tracks committed SELECT 1 accurately
    let multi_partial = svc
        .redis_execute_in_db(
            &conn_id,
            Some(0),
            format!("MULTI\nSELECT 1\nHGETALL {db1_key}\nEXEC"),
        )
        .await;
    match multi_partial {
        Ok(res) => assert_eq!(res.current_db, 1),
        Err(err) => assert!(!err.disconnected),
    }
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 1);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 5);
    let ping_after_multi_partial = svc
        .redis_execute_in_db(&conn_id, Some(1), "PING".into())
        .await
        .unwrap();
    assert_eq!(ping_after_multi_partial.formatted, "PONG");

    // RESET resets authoritative DB back to 0 and bumps generation (re-authenticating if needed)
    let reset_script = match (&parsed_redis.username, &parsed_redis.password) {
        (Some(u), Some(p)) => format!("RESET\nAUTH \"{u}\" \"{p}\"\nPING"),
        (None, Some(p)) => format!("RESET\nAUTH \"{p}\"\nPING"),
        _ => "RESET\nPING".into(),
    };
    let reset_res = svc
        .redis_execute_in_db(&conn_id, Some(1), reset_script)
        .await
        .unwrap();
    assert_eq!(reset_res.formatted, "PONG");
    assert_eq!(reset_res.current_db, 0);
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 0);
    assert_eq!(svc.session_generation(&conn_id).await.unwrap(), 6);

    // Clean up temporary key on DB 1 and disconnect
    let cleanup = svc
        .redis_execute_in_db(&conn_id, Some(0), format!("SELECT 1\nDEL {db1_key}"))
        .await
        .unwrap();
    assert_eq!(cleanup.current_db, 1);

    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
async fn live_service_redis_switch_db_bumps_generation_when_scan_fails_after_select() {
    let redis_url = std::env::var("DBGATE_REDIS_TEST_URL")
        .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");

    let env = IsolatedServiceEnv::new("redis_switch_scan_fail");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Redis(RedisConnectInput::Uri {
            uri: redis_url,
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Redis {
            connection_id,
            info,
            ..
        } => {
            assert_eq!(info.db, 0);
            connection_id
        }
        ConnectResponse::Postgres { .. } => panic!("expected Redis ConnectResponse"),
    };

    let suffix = format!("__dbgate_nonutf8_{}", std::process::id());
    let set_nonutf8_script = format!(
        r#"EVAL "redis.call('SET', string.char(255, 254) .. '{suffix}', 'v') return 'OK'" 0"#
    );
    let del_nonutf8_script = format!(
        r#"EVAL "return redis.call('DEL', string.char(255, 254) .. '{suffix}')" 0"#
    );

    // Seed a non-UTF-8 key in DB 1, then return cleanly to DB 0.
    svc.redis_execute_in_db(&conn_id, Some(0), format!("SELECT 1\n{set_nonutf8_script}"))
        .await
        .unwrap();
    svc.switch_database(&conn_id, "0").await.unwrap();

    let gen_before = svc.session_generation(&conn_id).await.unwrap();
    assert_eq!(svc.redis_current_db(&conn_id).await.unwrap(), 0);

    // Switching to DB 1 runs SELECT 1 (succeeds) followed by SCAN (fails on non-UTF-8 key).
    let switch_res = svc.switch_database(&conn_id, "1").await;
    let observed_db = svc.redis_current_db(&conn_id).await;
    let gen_after = svc.session_generation(&conn_id).await;
    let stale_db0 = svc
        .redis_execute_in_db(&conn_id, Some(0), "PING".into())
        .await;
    let ok_db1 = svc
        .redis_execute_in_db(&conn_id, Some(1), "PING".into())
        .await;

    // Always clean up the non-UTF-8 key in DB 1 before checking assertions.
    let _ = svc
        .redis_execute(&conn_id, &format!("SELECT 1\n{del_nonutf8_script}"))
        .await;

    let switch_err = switch_res.unwrap_err();
    assert_eq!(switch_err.kind, ErrorKind::RedisCommand);
    assert!(!switch_err.disconnected);
    assert_eq!(observed_db.unwrap(), 1);
    assert_eq!(gen_after.unwrap(), gen_before + 1);

    let stale_err = stale_db0.unwrap_err();
    assert_eq!(stale_err.kind, ErrorKind::Validation);
    assert!(!stale_err.disconnected);
    assert_eq!(ok_db1.unwrap().formatted, "PONG");

    // After cleanup, switching back and forth between DB 0 and DB 1 succeeds cleanly.
    svc.switch_database(&conn_id, "0").await.unwrap();
    svc.switch_database(&conn_id, "1").await.unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_export_pg_table_cells_restores_identity_default_and_null_cleanly() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_export_cells");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_export_cells_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";
               CREATE TABLE "{schema}".tri_state_src (
                 id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                 sku text NOT NULL,
                 upper_sku text GENERATED ALWAYS AS (upper(sku)) STORED,
                 status text NOT NULL DEFAULT 'pending',
                 priority integer NOT NULL DEFAULT 10,
                 note text
               );
               INSERT INTO "{schema}".tri_state_src (id, sku, status, priority, note)
               OVERRIDING SYSTEM VALUE
               VALUES (1, 'existing-sku', 'confirmed', 5, NULL);
               CREATE TABLE "{schema}".tri_state_dst (
                 LIKE "{schema}".tri_state_src INCLUDING ALL
               );"#
        ),
    )
    .await
    .unwrap();

    let src_data = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "tri_state_src",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(src_data.rows.len(), 1);
    assert!(src_data.columns[0].is_identity);
    assert!(src_data.columns[2].is_generated);

    // Combine an existing row (explicit identity id=1, explicit NULL note) and a staged
    // insert row (DEFAULT identity id, DEFAULT NOT NULL columns, literal 'DEFAULT' text note).
    let export_rows = vec![
        vec![
            SqlExportCell::Value("1".into()),
            SqlExportCell::Value("existing-sku".into()),
            SqlExportCell::Value("EXISTING-SKU".into()),
            SqlExportCell::Value("confirmed".into()),
            SqlExportCell::Value("5".into()),
            SqlExportCell::Null,
        ],
        vec![
            SqlExportCell::Default,
            SqlExportCell::Value("new-sku".into()),
            SqlExportCell::Default,
            SqlExportCell::Default,
            SqlExportCell::Default,
            SqlExportCell::Value("DEFAULT".into()),
        ],
    ];

    let sql = export_pg_table_cells(&src_data, &export_rows, ExportFormat::SqlInsert);
    assert!(sql.contains("OVERRIDING SYSTEM VALUE"));
    assert!(sql.contains("SELECT setval(pg_get_serial_sequence("));
    assert!(!sql.contains("upper_sku"));
    assert!(sql.contains("VALUES (1, 'existing-sku', 'confirmed', 5, NULL);"));
    assert!(sql.contains("VALUES (DEFAULT, 'new-sku', DEFAULT, DEFAULT, 'DEFAULT');"));

    // Restore exported SQL into an identical empty PostgreSQL table.
    let dst_sql = sql.replace(
        &format!("\"{schema}\".\"tri_state_src\""),
        &format!("\"{schema}\".\"tri_state_dst\""),
    );
    svc.execute(&conn_id, &dst_sql).await.unwrap();

    let restored = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "tri_state_dst",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(restored.rows.len(), 2);

    // Existing row preserved explicit id=1, explicit values, recomputed generated col, explicit NULL
    assert_eq!(restored.rows[0].cells[0].as_deref(), Some("1"));
    assert_eq!(restored.rows[0].cells[1].as_deref(), Some("existing-sku"));
    assert_eq!(restored.rows[0].cells[2].as_deref(), Some("EXISTING-SKU"));
    assert_eq!(restored.rows[0].cells[3].as_deref(), Some("confirmed"));
    assert_eq!(restored.rows[0].cells[4].as_deref(), Some("5"));
    assert_eq!(restored.rows[0].cells[5], None);

    // Staged row used synced GENERATED ALWAYS AS IDENTITY DEFAULT (-> 2), NOT NULL DEFAULTs, literal 'DEFAULT'
    assert_eq!(restored.rows[1].cells[0].as_deref(), Some("2"));
    assert_eq!(restored.rows[1].cells[1].as_deref(), Some("new-sku"));
    assert_eq!(restored.rows[1].cells[2].as_deref(), Some("NEW-SKU"));
    assert_eq!(restored.rows[1].cells[3].as_deref(), Some("pending"));
    assert_eq!(restored.rows[1].cells[4].as_deref(), Some("10"));
    assert_eq!(restored.rows[1].cells[5].as_deref(), Some("DEFAULT"));

    // Subsequent plain auto-generated INSERT advances cleanly to id=3 without PK collision
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".tri_state_dst (sku) VALUES ('post-restore');"#),
    )
    .await
    .unwrap();
    let after_plain_insert = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "tri_state_dst",
            &PgTableDataQueryOptions {
                sort: vec![PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(after_plain_insert.rows.len(), 3);
    assert_eq!(after_plain_insert.rows[2].cells[0].as_deref(), Some("3"));
    assert_eq!(
        after_plain_insert.rows[2].cells[1].as_deref(),
        Some("post-restore")
    );

    svc.execute(
        &conn_id,
        &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#),
    )
    .await
    .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_export_pg_identity_zero_descending_and_multi_identity_restores() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_export_identity_edges");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_export_ident_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";

               CREATE TABLE "{schema}".asc_zero_src (
                 id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".asc_zero_dst (
                 LIKE "{schema}".asc_zero_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".desc_id_src (
                 id integer GENERATED ALWAYS AS IDENTITY (INCREMENT BY -1 START WITH -1 MAXVALUE -1) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".desc_id_dst (
                 LIKE "{schema}".desc_id_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".multi_id_src (
                 a integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 b integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 label text NOT NULL,
                 PRIMARY KEY (a, b)
               );
               CREATE TABLE "{schema}".multi_id_dst1 (
                 LIKE "{schema}".multi_id_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".multi_id_dst2 (
                 LIKE "{schema}".multi_id_src INCLUDING ALL
               );"#
        ),
    )
    .await
    .unwrap();

    // ------------------------------------------------------------------
    // 1. Explicit id = 0 on default ascending identity (MINVALUE 1) + DEFAULT + plain INSERT -> 0, 1, 2
    // ------------------------------------------------------------------
    let asc_zero_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "asc_zero_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let asc_zero_sql = export_pg_table_cells(
        &asc_zero_meta,
        &[
            vec![SqlExportCell::Value("0".into()), SqlExportCell::Value("zero".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"asc_zero_src\""),
        &format!("\"{schema}\".\"asc_zero_dst\""),
    );
    svc.execute(&conn_id, &asc_zero_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".asc_zero_dst (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_zero_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".asc_zero_dst ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_zero_rows.rows,
        vec![
            vec![Some("0".into()), Some("zero".into())],
            vec![Some("1".into()), Some("def".into())],
            vec![Some("2".into()), Some("post".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 2. Descending identity (-1, -2) + DEFAULT + plain INSERT -> -1, -2, -3, -4
    // ------------------------------------------------------------------
    let desc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "desc_id_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let desc_sql = export_pg_table_cells(
        &desc_meta,
        &[
            vec![SqlExportCell::Value("-1".into()), SqlExportCell::Value("r1".into())],
            vec![SqlExportCell::Value("-2".into()), SqlExportCell::Value("r2".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("r3".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"desc_id_src\""),
        &format!("\"{schema}\".\"desc_id_dst\""),
    );
    svc.execute(&conn_id, &desc_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".desc_id_dst (label) VALUES ('r4');"#),
    )
    .await
    .unwrap();
    let desc_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".desc_id_dst ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_rows.rows,
        vec![
            vec![Some("-1".into()), Some("r1".into())],
            vec![Some("-2".into()), Some("r2".into())],
            vec![Some("-3".into()), Some("r3".into())],
            vec![Some("-4".into()), Some("r4".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 3a. Multi-identity (a, b): (1, 1) + (DEFAULT, 2) + subsequent plain INSERT -> (1, 1), (2, 2), (3, 3)
    // ------------------------------------------------------------------
    let multi_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "multi_id_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let multi_sql_1 = export_pg_table_cells(
        &multi_meta,
        &[
            vec![
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("2".into()),
                SqlExportCell::Value("r2".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"multi_id_src\""),
        &format!("\"{schema}\".\"multi_id_dst1\""),
    );
    svc.execute(&conn_id, &multi_sql_1).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".multi_id_dst1 (label) VALUES ('r3');"#),
    )
    .await
    .unwrap();
    let multi_rows_1 = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT a, b, label FROM "{schema}".multi_id_dst1 ORDER BY a ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        multi_rows_1.rows,
        vec![
            vec![Some("1".into()), Some("1".into()), Some("r1".into())],
            vec![Some("2".into()), Some("2".into()), Some("r2".into())],
            vec![Some("3".into()), Some("3".into()), Some("r3".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 3b. Cross-mixed multi-identity (a, b): (DEFAULT, 1) + (1, DEFAULT) + subsequent plain INSERT -> (1, 2), (2, 1), (3, 3)
    // ------------------------------------------------------------------
    let multi_sql_2 = export_pg_table_cells(
        &multi_meta,
        &[
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Value("1".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r2".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"multi_id_src\""),
        &format!("\"{schema}\".\"multi_id_dst2\""),
    );
    svc.execute(&conn_id, &multi_sql_2).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".multi_id_dst2 (label) VALUES ('r3');"#),
    )
    .await
    .unwrap();
    let multi_rows_2 = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT a, b, label FROM "{schema}".multi_id_dst2 ORDER BY a ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        multi_rows_2.rows,
        vec![
            vec![Some("1".into()), Some("2".into()), Some("r2".into())],
            vec![Some("2".into()), Some("1".into()), Some("r1".into())],
            vec![Some("3".into()), Some("3".into()), Some("r3".into())],
        ]
    );

    svc.execute(
        &conn_id,
        &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#),
    )
    .await
    .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_export_pg_bounded_sequences_and_numeric_literal_identity_restores() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_export_bounded_seq");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_export_bounded_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";

               CREATE TABLE "{schema}".bounded_asc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (MINVALUE 1 MAXVALUE 10 START WITH 1) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".bounded_asc_dst1 (
                 LIKE "{schema}".bounded_asc_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".bounded_asc_dst2 (
                 LIKE "{schema}".bounded_asc_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".bounded_desc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (INCREMENT BY -1 MINVALUE -10 MAXVALUE -1 START WITH -1) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".bounded_desc_dst1 (
                 LIKE "{schema}".bounded_desc_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".bounded_desc_dst2 (
                 LIKE "{schema}".bounded_desc_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".multi_lit_src (
                 a integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 b integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 label text NOT NULL,
                 PRIMARY KEY (a, b)
               );
               CREATE TABLE "{schema}".multi_lit_dst1 (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".multi_lit_dst2 (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".multi_lit_dst3 (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".multi_lit_dst4 (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".multi_lit_dst5 (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".s (
                 id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                 label text NOT NULL
               );

               CREATE TABLE "{schema}".bounded_multi_src (
                 a integer GENERATED ALWAYS AS IDENTITY (MINVALUE 1 MAXVALUE 10 START WITH 1) UNIQUE,
                 b integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 label text NOT NULL,
                 PRIMARY KEY (a, b)
               );
               CREATE TABLE "{schema}".bounded_multi_dst (
                 LIKE "{schema}".bounded_multi_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".multi_radix_dst (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".multi_radix_bad_dst (
                 LIKE "{schema}".multi_lit_src INCLUDING ALL
               );"#
        ),
    )
    .await
    .unwrap();

    // ------------------------------------------------------------------
    // 1a. Bounded ascending (1..10): explicit 11 (out of range) + DEFAULT + plain INSERT -> 11, 1, 2
    // ------------------------------------------------------------------
    let asc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "bounded_asc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let asc_oob_sql = export_pg_table_cells(
        &asc_meta,
        &[
            vec![SqlExportCell::Value("11".into()), SqlExportCell::Value("oob".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"bounded_asc_src\""),
        &format!("\"{schema}\".\"bounded_asc_dst1\""),
    );
    svc.execute(&conn_id, &asc_oob_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".bounded_asc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_oob_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".bounded_asc_dst1 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_oob_rows.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("2".into()), Some("post".into())],
            vec![Some("11".into()), Some("oob".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 1b. Bounded ascending (1..10): explicit 3 and 11 + DEFAULT + plain INSERT -> 3, 11, 4, 5
    // ------------------------------------------------------------------
    let asc_mixed_sql = export_pg_table_cells(
        &asc_meta,
        &[
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("in".into())],
            vec![SqlExportCell::Value("11".into()), SqlExportCell::Value("oob".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"bounded_asc_src\""),
        &format!("\"{schema}\".\"bounded_asc_dst2\""),
    );
    svc.execute(&conn_id, &asc_mixed_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".bounded_asc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_mixed_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".bounded_asc_dst2 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_mixed_rows.rows,
        vec![
            vec![Some("3".into()), Some("in".into())],
            vec![Some("4".into()), Some("def".into())],
            vec![Some("5".into()), Some("post".into())],
            vec![Some("11".into()), Some("oob".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 2a. Bounded descending (-10..-1): explicit -11 + DEFAULT + plain INSERT -> -11, -1, -2
    // ------------------------------------------------------------------
    let desc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "bounded_desc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let desc_oob_sql = export_pg_table_cells(
        &desc_meta,
        &[
            vec![SqlExportCell::Value("-11".into()), SqlExportCell::Value("oob".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"bounded_desc_src\""),
        &format!("\"{schema}\".\"bounded_desc_dst1\""),
    );
    svc.execute(&conn_id, &desc_oob_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".bounded_desc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_oob_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".bounded_desc_dst1 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_oob_rows.rows,
        vec![
            vec![Some("-1".into()), Some("def".into())],
            vec![Some("-2".into()), Some("post".into())],
            vec![Some("-11".into()), Some("oob".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 2b. Bounded descending (-10..-1): explicit -2 and -11 + DEFAULT + plain INSERT -> -2, -11, -3, -4
    // ------------------------------------------------------------------
    let desc_mixed_sql = export_pg_table_cells(
        &desc_meta,
        &[
            vec![SqlExportCell::Value("-2".into()), SqlExportCell::Value("in".into())],
            vec![SqlExportCell::Value("-11".into()), SqlExportCell::Value("oob".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"bounded_desc_src\""),
        &format!("\"{schema}\".\"bounded_desc_dst2\""),
    );
    svc.execute(&conn_id, &desc_mixed_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".bounded_desc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_mixed_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".bounded_desc_dst2 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_mixed_rows.rows,
        vec![
            vec![Some("-2".into()), Some("in".into())],
            vec![Some("-3".into()), Some("def".into())],
            vec![Some("-4".into()), Some("post".into())],
            vec![Some("-11".into()), Some("oob".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 3a..3e. Cross-mixed multi-identity with exact integral numeric literals
    // ("1.0", "1e0", "1.", ".5e1", "+1.0") + post-restore plain INSERT
    // ------------------------------------------------------------------
    let multi_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "multi_lit_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    for (literal, dst_table, expected_rows) in [
        (
            "1.0",
            "multi_lit_dst1",
            vec![
                vec![Some("1".into()), Some("2".into()), Some("r2".into())],
                vec![Some("2".into()), Some("1".into()), Some("r1".into())],
                vec![Some("3".into()), Some("3".into()), Some("r3".into())],
            ],
        ),
        (
            "1e0",
            "multi_lit_dst2",
            vec![
                vec![Some("1".into()), Some("2".into()), Some("r2".into())],
                vec![Some("2".into()), Some("1".into()), Some("r1".into())],
                vec![Some("3".into()), Some("3".into()), Some("r3".into())],
            ],
        ),
        (
            "1.",
            "multi_lit_dst3",
            vec![
                vec![Some("1".into()), Some("2".into()), Some("r2".into())],
                vec![Some("2".into()), Some("1".into()), Some("r1".into())],
                vec![Some("3".into()), Some("3".into()), Some("r3".into())],
            ],
        ),
        (
            ".5e1",
            "multi_lit_dst4",
            vec![
                vec![Some("5".into()), Some("2".into()), Some("r2".into())],
                vec![Some("6".into()), Some("1".into()), Some("r1".into())],
                vec![Some("7".into()), Some("3".into()), Some("r3".into())],
            ],
        ),
        (
            "+1.0",
            "multi_lit_dst5",
            vec![
                vec![Some("1".into()), Some("2".into()), Some("r2".into())],
                vec![Some("2".into()), Some("1".into()), Some("r1".into())],
                vec![Some("3".into()), Some("3".into()), Some("r3".into())],
            ],
        ),
    ] {
        let sql = export_pg_table_cells(
            &multi_meta,
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value(literal.into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
            ],
            ExportFormat::SqlInsert,
        )
        .replace(
            &format!("\"{schema}\".\"multi_lit_src\""),
            &format!("\"{schema}\".\"{dst_table}\""),
        );
        svc.execute(&conn_id, &sql).await.unwrap();
        svc.execute(
            &conn_id,
            &format!(r#"INSERT INTO "{schema}"."{dst_table}" (label) VALUES ('r3');"#),
        )
        .await
        .unwrap();
        let rows = svc
            .execute(
                &conn_id,
                &format!(r#"SELECT a, b, label FROM "{schema}"."{dst_table}" ORDER BY a ASC"#),
            )
            .await
            .unwrap();
        assert_eq!(
            rows.rows, expected_rows,
            "cross-mixed literal {literal} restore failed"
        );
    }

    // ------------------------------------------------------------------
    // 3f. Table literally named "s" avoids alias collision in setval SQL
    //     (explicit ID + DEFAULT + post-restore plain INSERT -> 1, 2, 3)
    // ------------------------------------------------------------------
    let table_s_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "s",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let table_s_sql = export_pg_table_cells(
        &table_s_meta,
        &[
            vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("explicit".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("default".into())],
        ],
        ExportFormat::SqlInsert,
    );
    svc.execute(&conn_id, &table_s_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}"."s" (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let table_s_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}"."s" ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        table_s_rows.rows,
        vec![
            vec![Some("1".into()), Some("explicit".into())],
            vec![Some("2".into()), Some("default".into())],
            vec![Some("3".into()), Some("post".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 4. Cross-mixed bounded ascending (1..10) with both in-range (3) and out-of-range (11) later explicit values
    // ------------------------------------------------------------------
    let bounded_multi_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "bounded_multi_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let bounded_multi_sql = export_pg_table_cells(
        &bounded_multi_meta,
        &[
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Value("11".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r2".into()),
            ],
            vec![
                SqlExportCell::Value("3".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r3".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"bounded_multi_src\""),
        &format!("\"{schema}\".\"bounded_multi_dst\""),
    );
    svc.execute(&conn_id, &bounded_multi_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".bounded_multi_dst (label) VALUES ('r4');"#),
    )
    .await
    .unwrap();
    let bounded_multi_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT a, b, label FROM "{schema}".bounded_multi_dst ORDER BY a ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        bounded_multi_rows.rows,
        vec![
            vec![Some("3".into()), Some("3".into()), Some("r3".into())],
            vec![Some("4".into()), Some("1".into()), Some("r1".into())],
            vec![Some("5".into()), Some("4".into()), Some("r4".into())],
            vec![Some("11".into()), Some("2".into()), Some("r2".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 5. Cross-mixed multi-identity with PostgreSQL 16 radix (0x/0o/0b) and
    //    underscore-separated integer literals: zero 23505 collisions and exact
    //    restored integer values, plus post-restore plain INSERT
    // ------------------------------------------------------------------
    let multi_radix_sql = export_pg_table_cells(
        &multi_meta,
        &[
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Value("0x1".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r2".into()),
            ],
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("2".into()),
                SqlExportCell::Value("r3".into()),
            ],
            vec![
                SqlExportCell::Value("0o2".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r4".into()),
            ],
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("3".into()),
                SqlExportCell::Value("r5".into()),
            ],
            vec![
                SqlExportCell::Value("0b11".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r6".into()),
            ],
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("4".into()),
                SqlExportCell::Value("r7".into()),
            ],
            vec![
                SqlExportCell::Value("1_0".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r8".into()),
            ],
            vec![
                SqlExportCell::Value("-0x1".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r9".into()),
            ],
            vec![
                SqlExportCell::Value("0x_4".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r10".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"multi_lit_src\""),
        &format!("\"{schema}\".\"multi_radix_dst\""),
    );
    svc.execute(&conn_id, &multi_radix_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".multi_radix_dst (label) VALUES ('r11');"#),
    )
    .await
    .unwrap();
    let multi_radix_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT a, b, label FROM "{schema}".multi_radix_dst ORDER BY a ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        multi_radix_rows.rows,
        vec![
            vec![Some("-1".into()), Some("9".into()), Some("r9".into())],
            vec![Some("1".into()), Some("5".into()), Some("r2".into())],
            vec![Some("2".into()), Some("6".into()), Some("r4".into())],
            vec![Some("3".into()), Some("7".into()), Some("r6".into())],
            vec![Some("4".into()), Some("10".into()), Some("r10".into())],
            vec![Some("10".into()), Some("8".into()), Some("r8".into())],
            vec![Some("11".into()), Some("1".into()), Some("r1".into())],
            vec![Some("12".into()), Some("2".into()), Some("r3".into())],
            vec![Some("13".into()), Some("3".into()), Some("r5".into())],
            vec![Some("14".into()), Some("4".into()), Some("r7".into())],
            vec![Some("15".into()), Some("11".into()), Some("r11".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 6. Malformed PG 16 radix/underscore and fractional literals are emitted
    //    quoted and rejected by PostgreSQL 16 with SQLSTATE 22P02
    // ------------------------------------------------------------------
    for bad_literal in ["0x1_", "1__0", "1.2"] {
        svc.execute(
            &conn_id,
            &format!(r#"TRUNCATE TABLE "{schema}".multi_radix_bad_dst RESTART IDENTITY;"#),
        )
        .await
        .unwrap();
        let bad_sql = export_pg_table_cells(
            &multi_meta,
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value(bad_literal.into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
            ],
            ExportFormat::SqlInsert,
        )
        .replace(
            &format!("\"{schema}\".\"multi_lit_src\""),
            &format!("\"{schema}\".\"multi_radix_bad_dst\""),
        );
        assert!(
            bad_sql.contains(&format!("VALUES ('{bad_literal}', DEFAULT, 'r2');")),
            "expected quoted malformed literal {bad_literal} in SQL:\n{bad_sql}"
        );
        let bad_err = svc
            .execute(&conn_id, &bad_sql)
            .await
            .expect_err(&format!("malformed literal {bad_literal:?} must fail with 22P02"));
        assert_eq!(bad_err.kind, ErrorKind::Sql);
        assert_eq!(
            bad_err.code.as_deref(),
            Some("22P02"),
            "expected 22P02 for {bad_literal:?}, got {bad_err:?}"
        );
    }

    svc.execute(
        &conn_id,
        &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#),
    )
    .await
    .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_export_pg_stepped_sequence_lattice_and_non_integer_rejection() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_export_stepped_seq");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_export_stepped_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";

               CREATE TABLE "{schema}".step_asc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (START WITH 1 INCREMENT BY 2 MAXVALUE 10 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".step_asc_dst1 (
                 LIKE "{schema}".step_asc_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".step_asc_dst2 (
                 LIKE "{schema}".step_asc_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".step_asc_dst3 (
                 LIKE "{schema}".step_asc_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".step_desc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (START WITH -1 INCREMENT BY -2 MINVALUE -10 MAXVALUE -1 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".step_desc_dst1 (
                 LIKE "{schema}".step_desc_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".step_desc_dst2 (
                 LIKE "{schema}".step_desc_src INCLUDING ALL
               );
               CREATE TABLE "{schema}".step_desc_dst3 (
                 LIKE "{schema}".step_desc_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".step_multi_src (
                 a integer GENERATED ALWAYS AS IDENTITY (START WITH 1 INCREMENT BY 2 MAXVALUE 10 NO CYCLE) UNIQUE,
                 b integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 label text NOT NULL,
                 PRIMARY KEY (a, b)
               );
               CREATE TABLE "{schema}".step_multi_dst (
                 LIKE "{schema}".step_multi_src INCLUDING ALL
               );

               CREATE TABLE "{schema}".non_int_src (
                 a integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 b integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 label text NOT NULL,
                 PRIMARY KEY (a, b)
               );
               CREATE TABLE "{schema}".non_int_dst (
                 LIKE "{schema}".non_int_src INCLUDING ALL
               );"#
        ),
    )
    .await
    .unwrap();

    // ------------------------------------------------------------------
    // 1. Ascending START 1 INCREMENT 2 MAXVALUE 10 NO CYCLE (lattice {1, 3, 5, 7, 9})
    // ------------------------------------------------------------------
    let step_asc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "step_asc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();

    // 1a. Explicit 10 (unreachable even value) + DEFAULT + plain INSERT -> 10, 1, 3
    let asc_10_sql = export_pg_table_cells(
        &step_asc_meta,
        &[
            vec![SqlExportCell::Value("10".into()), SqlExportCell::Value("even".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_asc_src\""),
        &format!("\"{schema}\".\"step_asc_dst1\""),
    );
    svc.execute(&conn_id, &asc_10_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".step_asc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_10_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".step_asc_dst1 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_10_rows.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("3".into()), Some("post".into())],
            vec![Some("10".into()), Some("even".into())],
        ]
    );

    // 1b. Explicit 3, 10 + DEFAULT + plain INSERT -> 3, 10, 5, 7
    let asc_3_10_sql = export_pg_table_cells(
        &step_asc_meta,
        &[
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("odd".into())],
            vec![SqlExportCell::Value("10".into()), SqlExportCell::Value("even".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_asc_src\""),
        &format!("\"{schema}\".\"step_asc_dst2\""),
    );
    svc.execute(&conn_id, &asc_3_10_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".step_asc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_3_10_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".step_asc_dst2 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_3_10_rows.rows,
        vec![
            vec![Some("3".into()), Some("odd".into())],
            vec![Some("5".into()), Some("def".into())],
            vec![Some("7".into()), Some("post".into())],
            vec![Some("10".into()), Some("even".into())],
        ]
    );

    // 1c. Explicit 1, 9 (9 is terminal on lattice: 9 + 2 = 11 > 10) + DEFAULT -> 1, 9, 3
    let asc_1_9_sql = export_pg_table_cells(
        &step_asc_meta,
        &[
            vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("first".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("last".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_asc_src\""),
        &format!("\"{schema}\".\"step_asc_dst3\""),
    );
    svc.execute(&conn_id, &asc_1_9_sql).await.unwrap();
    let asc_1_9_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".step_asc_dst3 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_1_9_rows.rows,
        vec![
            vec![Some("1".into()), Some("first".into())],
            vec![Some("3".into()), Some("def".into())],
            vec![Some("9".into()), Some("last".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 2. Descending START -1 INCREMENT -2 MINVALUE -10 MAXVALUE -1 NO CYCLE (lattice {-1, -3, -5, -7, -9})
    // ------------------------------------------------------------------
    let step_desc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "step_desc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();

    // 2a. Explicit -10 (unreachable) + DEFAULT + plain INSERT -> -10, -1, -3
    let desc_neg10_sql = export_pg_table_cells(
        &step_desc_meta,
        &[
            vec![SqlExportCell::Value("-10".into()), SqlExportCell::Value("even".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_desc_src\""),
        &format!("\"{schema}\".\"step_desc_dst1\""),
    );
    svc.execute(&conn_id, &desc_neg10_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".step_desc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_neg10_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".step_desc_dst1 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_neg10_rows.rows,
        vec![
            vec![Some("-1".into()), Some("def".into())],
            vec![Some("-3".into()), Some("post".into())],
            vec![Some("-10".into()), Some("even".into())],
        ]
    );

    // 2b. Explicit -3, -10 + DEFAULT + plain INSERT -> -3, -10, -5, -7
    let desc_neg3_neg10_sql = export_pg_table_cells(
        &step_desc_meta,
        &[
            vec![SqlExportCell::Value("-3".into()), SqlExportCell::Value("odd".into())],
            vec![SqlExportCell::Value("-10".into()), SqlExportCell::Value("even".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_desc_src\""),
        &format!("\"{schema}\".\"step_desc_dst2\""),
    );
    svc.execute(&conn_id, &desc_neg3_neg10_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".step_desc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_neg3_neg10_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".step_desc_dst2 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_neg3_neg10_rows.rows,
        vec![
            vec![Some("-3".into()), Some("odd".into())],
            vec![Some("-5".into()), Some("def".into())],
            vec![Some("-7".into()), Some("post".into())],
            vec![Some("-10".into()), Some("even".into())],
        ]
    );

    // 2c. Explicit -1, -9 (-9 is terminal on lattice: -9 + -2 = -11 < -10) + DEFAULT -> -1, -9, -3
    let desc_neg1_neg9_sql = export_pg_table_cells(
        &step_desc_meta,
        &[
            vec![SqlExportCell::Value("-1".into()), SqlExportCell::Value("first".into())],
            vec![SqlExportCell::Value("-9".into()), SqlExportCell::Value("last".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_desc_src\""),
        &format!("\"{schema}\".\"step_desc_dst3\""),
    );
    svc.execute(&conn_id, &desc_neg1_neg9_sql).await.unwrap();
    let desc_neg1_neg9_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".step_desc_dst3 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_neg1_neg9_rows.rows,
        vec![
            vec![Some("-1".into()), Some("first".into())],
            vec![Some("-3".into()), Some("def".into())],
            vec![Some("-9".into()), Some("last".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 3. Cross-mixed multi-identity with stepped batch VALUES (a: 3 reachable, 10 unreachable)
    // ------------------------------------------------------------------
    let step_multi_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "step_multi_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let step_multi_sql = export_pg_table_cells(
        &step_multi_meta,
        &[
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Value("10".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r2".into()),
            ],
            vec![
                SqlExportCell::Value("3".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r3".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"step_multi_src\""),
        &format!("\"{schema}\".\"step_multi_dst\""),
    );
    svc.execute(&conn_id, &step_multi_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".step_multi_dst (label) VALUES ('r4');"#),
    )
    .await
    .unwrap();
    let step_multi_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT a, b, label FROM "{schema}".step_multi_dst ORDER BY a ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        step_multi_rows.rows,
        vec![
            vec![Some("3".into()), Some("3".into()), Some("r3".into())],
            vec![Some("5".into()), Some("1".into()), Some("r1".into())],
            vec![Some("7".into()), Some("4".into()), Some("r4".into())],
            vec![Some("10".into()), Some("2".into()), Some("r2".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 4. Non-integer literal "1.2" on identity column is quoted and rejected by PostgreSQL
    //    with SQLSTATE 22P02 instead of silently rounding to 1 and causing a PK collision (23505)
    // ------------------------------------------------------------------
    let non_int_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "non_int_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let non_int_sql = export_pg_table_cells(
        &non_int_meta,
        &[
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Value("1.2".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r2".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"non_int_src\""),
        &format!("\"{schema}\".\"non_int_dst\""),
    );
    assert!(non_int_sql.contains("VALUES ('1.2', DEFAULT, 'r2');"));
    let non_int_err = svc
        .execute(&conn_id, &non_int_sql)
        .await
        .expect_err("fractional literal '1.2' must fail with SQLSTATE 22P02");
    assert_eq!(non_int_err.kind, ErrorKind::Sql);
    assert_eq!(
        non_int_err.code.as_deref(),
        Some("22P02"),
        "expected invalid_text_representation (22P02), got {non_int_err:?}"
    );

    svc.execute(
        &conn_id,
        &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#),
    )
    .await
    .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}

#[tokio::test]
#[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
async fn live_service_export_pg_collision_free_windows_and_cycle_lattice_split() {
    let pg_url = std::env::var("DBGATE_TEST_URL")
        .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");

    let env = IsolatedServiceEnv::new("pg_export_windows_cycle");
    let svc = &env.service;

    let connected = svc
        .connect(&ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri: pg_url,
            ssh_tunnel: None,
            ssl_certs: None,
        }))
        .await
        .unwrap();
    let conn_id = match connected {
        ConnectResponse::Postgres { connection_id, .. } => connection_id,
        ConnectResponse::Redis { .. } => panic!("expected Postgres ConnectResponse"),
    };

    let schema = format!("dbgate_export_win_cycle_live_{}", std::process::id());
    svc.execute(
        &conn_id,
        &format!(
            r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE;
               CREATE SCHEMA "{schema}";

               CREATE TABLE "{schema}".win_asc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (START WITH 1 INCREMENT BY 2 MAXVALUE 10 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".win_asc_dst1 (LIKE "{schema}".win_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_asc_dst2 (LIKE "{schema}".win_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_asc_dst3 (LIKE "{schema}".win_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_asc_dst4 (LIKE "{schema}".win_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_asc_dst5 (LIKE "{schema}".win_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_asc_dst6 (LIKE "{schema}".win_asc_src INCLUDING ALL);

               CREATE TABLE "{schema}".win_desc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (START WITH -1 INCREMENT BY -2 MINVALUE -10 MAXVALUE -1 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".win_desc_dst1 (LIKE "{schema}".win_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_desc_dst2 (LIKE "{schema}".win_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_desc_dst3 (LIKE "{schema}".win_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_desc_dst4 (LIKE "{schema}".win_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".win_desc_dst5 (LIKE "{schema}".win_desc_src INCLUDING ALL);

               CREATE TABLE "{schema}".cycle_asc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (CYCLE START WITH 6 MINVALUE 1 MAXVALUE 10 INCREMENT BY 2) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".cycle_asc_dst1 (LIKE "{schema}".cycle_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_asc_dst2 (LIKE "{schema}".cycle_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_asc_dst3 (LIKE "{schema}".cycle_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_asc_dst4 (LIKE "{schema}".cycle_asc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_asc_dst5 (LIKE "{schema}".cycle_asc_src INCLUDING ALL);

               CREATE TABLE "{schema}".cycle_desc_src (
                 id integer GENERATED ALWAYS AS IDENTITY (CYCLE START WITH -6 MINVALUE -10 MAXVALUE -1 INCREMENT BY -2) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".cycle_desc_dst1 (LIKE "{schema}".cycle_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_desc_dst2 (LIKE "{schema}".cycle_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_desc_dst3 (LIKE "{schema}".cycle_desc_src INCLUDING ALL);
               CREATE TABLE "{schema}".cycle_desc_dst4 (LIKE "{schema}".cycle_desc_src INCLUDING ALL);

               CREATE TABLE "{schema}".big_max_src (
                 id bigint GENERATED ALWAYS AS IDENTITY (START WITH 9223372036854775803 INCREMENT BY 2 MAXVALUE 9223372036854775807 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".big_max_dst (LIKE "{schema}".big_max_src INCLUDING ALL);

               CREATE TABLE "{schema}".big_min_src (
                 id bigint GENERATED ALWAYS AS IDENTITY (START WITH -9223372036854775804 INCREMENT BY -2 MINVALUE -9223372036854775808 MAXVALUE -9223372036854775804 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".big_min_dst (LIKE "{schema}".big_min_src INCLUDING ALL);

               CREATE TABLE "{schema}".nocycle_start_gt_min_src (
                 id integer GENERATED ALWAYS AS IDENTITY (START WITH 6 MINVALUE 1 MAXVALUE 10 INCREMENT BY 2 NO CYCLE) PRIMARY KEY,
                 label text NOT NULL
               );
               CREATE TABLE "{schema}".nocycle_start_gt_min_dst1 (LIKE "{schema}".nocycle_start_gt_min_src INCLUDING ALL);
               CREATE TABLE "{schema}".nocycle_start_gt_min_dst2 (LIKE "{schema}".nocycle_start_gt_min_src INCLUDING ALL);

               CREATE TABLE "{schema}".multi_win_src (
                 a integer GENERATED ALWAYS AS IDENTITY (START WITH 1 INCREMENT BY 2 MAXVALUE 10 NO CYCLE) UNIQUE,
                 b integer GENERATED ALWAYS AS IDENTITY UNIQUE,
                 label text NOT NULL,
                 PRIMARY KEY (a, b)
               );
               CREATE TABLE "{schema}".multi_win_dst (LIKE "{schema}".multi_win_src INCLUDING ALL);"#
        ),
    )
    .await
    .unwrap();

    // ------------------------------------------------------------------
    // 1. Ascending START 1 INCREMENT 2 MAXVALUE 10 NO CYCLE
    // ------------------------------------------------------------------
    let win_asc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "win_asc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();

    // 1a. Explicit 7, 9 + DEFAULT + plain INSERT -> 7, 9, 1, 3
    let asc_7_9_sql = export_pg_table_cells(
        &win_asc_meta,
        &[
            vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_asc_src\""),
        &format!("\"{schema}\".\"win_asc_dst1\""),
    );
    svc.execute(&conn_id, &asc_7_9_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_asc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_7_9_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_asc_dst1 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_7_9_rows.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("3".into()), Some("post".into())],
            vec![Some("7".into()), Some("e7".into())],
            vec![Some("9".into()), Some("e9".into())],
        ]
    );

    // 1b. Explicit 7 + DEFAULT + DEFAULT + plain INSERT -> d1 takes monotonic 9, d2 takes gap 1, post takes 3
    let asc_7_two_defs_sql = export_pg_table_cells(
        &win_asc_meta,
        &[
            vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_asc_src\""),
        &format!("\"{schema}\".\"win_asc_dst2\""),
    );
    svc.execute(&conn_id, &asc_7_two_defs_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_asc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_7_two_defs_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_asc_dst2 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_7_two_defs_rows.rows,
        vec![
            vec![Some("1".into()), Some("d2".into())],
            vec![Some("3".into()), Some("post".into())],
            vec![Some("7".into()), Some("e7".into())],
            vec![Some("9".into()), Some("d1".into())],
        ]
    );

    // 1c. Exhausted NO CYCLE sequence (1, 3, 5, 7, 9) + DEFAULT -> rightly raises SQLSTATE 2200H
    let asc_full_sql = export_pg_table_cells(
        &win_asc_meta,
        &[
            vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("e1".into())],
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("5".into()), SqlExportCell::Value("e5".into())],
            vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("overflow".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_asc_src\""),
        &format!("\"{schema}\".\"win_asc_dst3\""),
    );
    let asc_full_err = svc
        .execute(&conn_id, &asc_full_sql)
        .await
        .expect_err("fully exhausted NO CYCLE sequence must fail with 2200H");
    assert_eq!(asc_full_err.kind, ErrorKind::Sql);
    assert_eq!(asc_full_err.code.as_deref(), Some("2200H"));

    // 1d. Fragmented gaps: 3, 7, 9 + DEFAULT + DEFAULT -> restores [1, 3, 5, 7, 9],
    //     and subsequent plain INSERT raises 2200H (exhausted)
    let asc_frag_sql = export_pg_table_cells(
        &win_asc_meta,
        &[
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_asc_src\""),
        &format!("\"{schema}\".\"win_asc_dst4\""),
    );
    svc.execute(&conn_id, &asc_frag_sql).await.unwrap();
    let asc_frag_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_asc_dst4 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_frag_rows.rows,
        vec![
            vec![Some("1".into()), Some("d1".into())],
            vec![Some("3".into()), Some("e3".into())],
            vec![Some("5".into()), Some("d2".into())],
            vec![Some("7".into()), Some("e7".into())],
            vec![Some("9".into()), Some("e9".into())],
        ]
    );
    let asc_frag_post_err = svc
        .execute(
            &conn_id,
            &format!(r#"INSERT INTO "{schema}".win_asc_dst4 (label) VALUES ('overflow');"#),
        )
        .await
        .expect_err("subsequent plain INSERT on exhausted ascending sequence must fail with 2200H");
    assert_eq!(asc_frag_post_err.kind, ErrorKind::Sql);
    assert_eq!(asc_frag_post_err.code.as_deref(), Some("2200H"));

    // 1e. Trailing sync after DEFAULT: 3, 9 + DEFAULT restores [1, 3, 9],
    //     and subsequent plain INSERT succeeds with 5 (no 23505 collision with 3)
    let asc_trail_sql = export_pg_table_cells(
        &win_asc_meta,
        &[
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_asc_src\""),
        &format!("\"{schema}\".\"win_asc_dst5\""),
    );
    svc.execute(&conn_id, &asc_trail_sql).await.unwrap();
    let asc_trail_before_post = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_asc_dst5 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_trail_before_post.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("3".into()), Some("e3".into())],
            vec![Some("9".into()), Some("e9".into())],
        ]
    );
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_asc_dst5 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_trail_after_post = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_asc_dst5 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_trail_after_post.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("3".into()), Some("e3".into())],
            vec![Some("5".into()), Some("post".into())],
            vec![Some("9".into()), Some("e9".into())],
        ]
    );

    // 1f. Exhausted sequence after TRUNCATE without RESTART IDENTITY, then restore unreachable explicit 2
    //     + DEFAULT + subsequent plain INSERT -> resets cleanly to seqstart and yields [1, 2, 3]
    svc.execute(
        &conn_id,
        &format!(
            r#"INSERT INTO "{schema}".win_asc_dst6 (label) VALUES ('s1'), ('s2'), ('s3'), ('s4'), ('s5');"#
        ),
    )
    .await
    .unwrap();
    let asc_trunc_exhausted = svc
        .execute(
            &conn_id,
            &format!(r#"INSERT INTO "{schema}".win_asc_dst6 (label) VALUES ('overflow');"#),
        )
        .await
        .expect_err("ascending sequence must be exhausted before TRUNCATE");
    assert_eq!(asc_trunc_exhausted.kind, ErrorKind::Sql);
    assert_eq!(asc_trunc_exhausted.code.as_deref(), Some("2200H"));
    svc.execute(
        &conn_id,
        &format!(r#"TRUNCATE TABLE "{schema}".win_asc_dst6;"#),
    )
    .await
    .unwrap();
    let asc_trunc_unreach_sql = export_pg_table_cells(
        &win_asc_meta,
        &[
            vec![SqlExportCell::Value("2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_asc_src\""),
        &format!("\"{schema}\".\"win_asc_dst6\""),
    );
    svc.execute(&conn_id, &asc_trunc_unreach_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_asc_dst6 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let asc_trunc_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_asc_dst6 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        asc_trunc_rows.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("2".into()), Some("u2".into())],
            vec![Some("3".into()), Some("post".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 2. Descending START -1 INCREMENT -2 MINVALUE -10 MAXVALUE -1 NO CYCLE
    // ------------------------------------------------------------------
    let win_desc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "win_desc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();

    // 2a. Explicit -7, -9 + DEFAULT + plain INSERT -> -7, -9, -1, -3
    let desc_neg7_neg9_sql = export_pg_table_cells(
        &win_desc_meta,
        &[
            vec![SqlExportCell::Value("-7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("-9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_desc_src\""),
        &format!("\"{schema}\".\"win_desc_dst1\""),
    );
    svc.execute(&conn_id, &desc_neg7_neg9_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_desc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_neg7_neg9_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_desc_dst1 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_neg7_neg9_rows.rows,
        vec![
            vec![Some("-1".into()), Some("def".into())],
            vec![Some("-3".into()), Some("post".into())],
            vec![Some("-7".into()), Some("e7".into())],
            vec![Some("-9".into()), Some("e9".into())],
        ]
    );

    // 2b. Explicit -7 + DEFAULT + DEFAULT + plain INSERT -> d1 takes monotonic -9, d2 takes gap -1, post takes -3
    let desc_neg7_two_defs_sql = export_pg_table_cells(
        &win_desc_meta,
        &[
            vec![SqlExportCell::Value("-7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_desc_src\""),
        &format!("\"{schema}\".\"win_desc_dst2\""),
    );
    svc.execute(&conn_id, &desc_neg7_two_defs_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_desc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_neg7_two_defs_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_desc_dst2 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_neg7_two_defs_rows.rows,
        vec![
            vec![Some("-1".into()), Some("d2".into())],
            vec![Some("-3".into()), Some("post".into())],
            vec![Some("-7".into()), Some("e7".into())],
            vec![Some("-9".into()), Some("d1".into())],
        ]
    );

    // 2c. Descending fragmented gaps: -3, -7, -9 + DEFAULT + DEFAULT -> restores [-9, -7, -5, -3, -1],
    //     and subsequent plain INSERT raises 2200H
    let desc_frag_sql = export_pg_table_cells(
        &win_desc_meta,
        &[
            vec![SqlExportCell::Value("-3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("-7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("-9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_desc_src\""),
        &format!("\"{schema}\".\"win_desc_dst3\""),
    );
    svc.execute(&conn_id, &desc_frag_sql).await.unwrap();
    let desc_frag_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_desc_dst3 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_frag_rows.rows,
        vec![
            vec![Some("-9".into()), Some("e9".into())],
            vec![Some("-7".into()), Some("e7".into())],
            vec![Some("-5".into()), Some("d2".into())],
            vec![Some("-3".into()), Some("e3".into())],
            vec![Some("-1".into()), Some("d1".into())],
        ]
    );
    let desc_frag_post_err = svc
        .execute(
            &conn_id,
            &format!(r#"INSERT INTO "{schema}".win_desc_dst3 (label) VALUES ('overflow');"#),
        )
        .await
        .expect_err("subsequent plain INSERT on exhausted descending sequence must fail with 2200H");
    assert_eq!(desc_frag_post_err.kind, ErrorKind::Sql);
    assert_eq!(desc_frag_post_err.code.as_deref(), Some("2200H"));

    // 2d. Descending trailing sync after DEFAULT: -3, -9 + DEFAULT restores [-9, -3, -1],
    //     and subsequent plain INSERT succeeds with -5
    let desc_trail_sql = export_pg_table_cells(
        &win_desc_meta,
        &[
            vec![SqlExportCell::Value("-3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("-9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_desc_src\""),
        &format!("\"{schema}\".\"win_desc_dst4\""),
    );
    svc.execute(&conn_id, &desc_trail_sql).await.unwrap();
    let desc_trail_before_post = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_desc_dst4 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_trail_before_post.rows,
        vec![
            vec![Some("-9".into()), Some("e9".into())],
            vec![Some("-3".into()), Some("e3".into())],
            vec![Some("-1".into()), Some("def".into())],
        ]
    );
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_desc_dst4 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_trail_after_post = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_desc_dst4 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_trail_after_post.rows,
        vec![
            vec![Some("-9".into()), Some("e9".into())],
            vec![Some("-5".into()), Some("post".into())],
            vec![Some("-3".into()), Some("e3".into())],
            vec![Some("-1".into()), Some("def".into())],
        ]
    );

    // 2e. Exhausted descending sequence after TRUNCATE without RESTART IDENTITY, then restore unreachable
    //     explicit -2 + DEFAULT + subsequent plain INSERT -> resets cleanly to seqstart and yields [-3, -2, -1]
    svc.execute(
        &conn_id,
        &format!(
            r#"INSERT INTO "{schema}".win_desc_dst5 (label) VALUES ('s1'), ('s2'), ('s3'), ('s4'), ('s5');"#
        ),
    )
    .await
    .unwrap();
    let desc_trunc_exhausted = svc
        .execute(
            &conn_id,
            &format!(r#"INSERT INTO "{schema}".win_desc_dst5 (label) VALUES ('overflow');"#),
        )
        .await
        .expect_err("descending sequence must be exhausted before TRUNCATE");
    assert_eq!(desc_trunc_exhausted.kind, ErrorKind::Sql);
    assert_eq!(desc_trunc_exhausted.code.as_deref(), Some("2200H"));
    svc.execute(
        &conn_id,
        &format!(r#"TRUNCATE TABLE "{schema}".win_desc_dst5;"#),
    )
    .await
    .unwrap();
    let desc_trunc_unreach_sql = export_pg_table_cells(
        &win_desc_meta,
        &[
            vec![SqlExportCell::Value("-2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"win_desc_src\""),
        &format!("\"{schema}\".\"win_desc_dst5\""),
    );
    svc.execute(&conn_id, &desc_trunc_unreach_sql)
        .await
        .unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".win_desc_dst5 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let desc_trunc_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".win_desc_dst5 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        desc_trunc_rows.rows,
        vec![
            vec![Some("-3".into()), Some("post".into())],
            vec![Some("-2".into()), Some("u2".into())],
            vec![Some("-1".into()), Some("def".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 3. Ascending CYCLE START 6 MINVALUE 1 MAXVALUE 10 INCREMENT 2
    //    Sequence order: 6, 8, 10, 1, 3, 5, 7, 9 (2 and 4 are unreachable)
    // ------------------------------------------------------------------
    let cycle_asc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "cycle_asc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();

    // 3a. Explicit 2, 4 (unreachable pre-start even values) + DEFAULT + plain INSERT -> 2, 4, 6, 8
    let cycle_2_4_sql = export_pg_table_cells(
        &cycle_asc_meta,
        &[
            vec![SqlExportCell::Value("2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Value("4".into()), SqlExportCell::Value("u4".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_asc_src\""),
        &format!("\"{schema}\".\"cycle_asc_dst1\""),
    );
    svc.execute(&conn_id, &cycle_2_4_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".cycle_asc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let cycle_2_4_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_asc_dst1 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_2_4_rows.rows,
        vec![
            vec![Some("2".into()), Some("u2".into())],
            vec![Some("4".into()), Some("u4".into())],
            vec![Some("6".into()), Some("def".into())],
            vec![Some("8".into()), Some("post".into())],
        ]
    );

    // 3b. Explicit 6, 8, 10 + DEFAULT + plain INSERT -> 6, 8, 10, 1, 3
    let cycle_6_8_10_sql = export_pg_table_cells(
        &cycle_asc_meta,
        &[
            vec![SqlExportCell::Value("6".into()), SqlExportCell::Value("e6".into())],
            vec![SqlExportCell::Value("8".into()), SqlExportCell::Value("e8".into())],
            vec![SqlExportCell::Value("10".into()), SqlExportCell::Value("e10".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_asc_src\""),
        &format!("\"{schema}\".\"cycle_asc_dst2\""),
    );
    svc.execute(&conn_id, &cycle_6_8_10_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".cycle_asc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let cycle_6_8_10_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_asc_dst2 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_6_8_10_rows.rows,
        vec![
            vec![Some("1".into()), Some("def".into())],
            vec![Some("3".into()), Some("post".into())],
            vec![Some("6".into()), Some("e6".into())],
            vec![Some("8".into()), Some("e8".into())],
            vec![Some("10".into()), Some("e10".into())],
        ]
    );

    // 3c. Explicit 1, 3, 5, 7, 9 (all post-wrap odd slots) + DEFAULT + DEFAULT -> 1, 3, 5, 7, 9, 6, 8
    //     Verifies parity-aware collision check: odd 7 does NOT block even window [6, 8].
    let cycle_odds_sql = export_pg_table_cells(
        &cycle_asc_meta,
        &[
            vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("e1".into())],
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("5".into()), SqlExportCell::Value("e5".into())],
            vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_asc_src\""),
        &format!("\"{schema}\".\"cycle_asc_dst3\""),
    );
    svc.execute(&conn_id, &cycle_odds_sql).await.unwrap();
    let cycle_odds_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_asc_dst3 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_odds_rows.rows,
        vec![
            vec![Some("1".into()), Some("e1".into())],
            vec![Some("3".into()), Some("e3".into())],
            vec![Some("5".into()), Some("e5".into())],
            vec![Some("6".into()), Some("d1".into())],
            vec![Some("7".into()), Some("e7".into())],
            vec![Some("8".into()), Some("d2".into())],
            vec![Some("9".into()), Some("e9".into())],
        ]
    );

    // 3d. Explicit 6, 8, 3, 5, 7, 9 + DEFAULT + DEFAULT -> fills both remaining slots {1, 10} cleanly
    let cycle_wrap_sql = export_pg_table_cells(
        &cycle_asc_meta,
        &[
            vec![SqlExportCell::Value("6".into()), SqlExportCell::Value("e6".into())],
            vec![SqlExportCell::Value("8".into()), SqlExportCell::Value("e8".into())],
            vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("5".into()), SqlExportCell::Value("e5".into())],
            vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_asc_src\""),
        &format!("\"{schema}\".\"cycle_asc_dst4\""),
    );
    svc.execute(&conn_id, &cycle_wrap_sql).await.unwrap();
    let cycle_wrap_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_asc_dst4 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_wrap_rows.rows,
        vec![
            vec![Some("1".into()), Some("d1".into())],
            vec![Some("3".into()), Some("e3".into())],
            vec![Some("5".into()), Some("e5".into())],
            vec![Some("6".into()), Some("e6".into())],
            vec![Some("7".into()), Some("e7".into())],
            vec![Some("8".into()), Some("e8".into())],
            vec![Some("9".into()), Some("e9".into())],
            vec![Some("10".into()), Some("d2".into())],
        ]
    );

    // 3e. Explicit SINGLE unreachable value 2 ONLY + DEFAULT + plain INSERT -> [2, 6, 8]
    //     (sequence stays untouched at START 6 instead of stepping to unreachable 4)
    let cycle_single_2_sql = export_pg_table_cells(
        &cycle_asc_meta,
        &[
            vec![SqlExportCell::Value("2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_asc_src\""),
        &format!("\"{schema}\".\"cycle_asc_dst5\""),
    );
    svc.execute(&conn_id, &cycle_single_2_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".cycle_asc_dst5 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let cycle_single_2_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_asc_dst5 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_single_2_rows.rows,
        vec![
            vec![Some("2".into()), Some("u2".into())],
            vec![Some("6".into()), Some("def".into())],
            vec![Some("8".into()), Some("post".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 4. Descending CYCLE START -6 MINVALUE -10 MAXVALUE -1 INCREMENT -2
    //    Sequence order: -6, -8, -10, -1, -3, -5, -7, -9 (-2 and -4 are unreachable)
    // ------------------------------------------------------------------
    let cycle_desc_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "cycle_desc_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();

    // 4a. Explicit -2, -4 + DEFAULT + plain INSERT -> -2, -4, -6, -8
    let cycle_desc_unreach_sql = export_pg_table_cells(
        &cycle_desc_meta,
        &[
            vec![SqlExportCell::Value("-2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Value("-4".into()), SqlExportCell::Value("u4".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_desc_src\""),
        &format!("\"{schema}\".\"cycle_desc_dst1\""),
    );
    svc.execute(&conn_id, &cycle_desc_unreach_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".cycle_desc_dst1 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let cycle_desc_unreach_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_desc_dst1 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_desc_unreach_rows.rows,
        vec![
            vec![Some("-2".into()), Some("u2".into())],
            vec![Some("-4".into()), Some("u4".into())],
            vec![Some("-6".into()), Some("def".into())],
            vec![Some("-8".into()), Some("post".into())],
        ]
    );

    // 4b. Explicit -6, -8, -10 + DEFAULT + plain INSERT -> -6, -8, -10, -1, -3
    let cycle_desc_pre_sql = export_pg_table_cells(
        &cycle_desc_meta,
        &[
            vec![SqlExportCell::Value("-6".into()), SqlExportCell::Value("e6".into())],
            vec![SqlExportCell::Value("-8".into()), SqlExportCell::Value("e8".into())],
            vec![SqlExportCell::Value("-10".into()), SqlExportCell::Value("e10".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_desc_src\""),
        &format!("\"{schema}\".\"cycle_desc_dst2\""),
    );
    svc.execute(&conn_id, &cycle_desc_pre_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".cycle_desc_dst2 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let cycle_desc_pre_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_desc_dst2 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_desc_pre_rows.rows,
        vec![
            vec![Some("-1".into()), Some("def".into())],
            vec![Some("-3".into()), Some("post".into())],
            vec![Some("-6".into()), Some("e6".into())],
            vec![Some("-8".into()), Some("e8".into())],
            vec![Some("-10".into()), Some("e10".into())],
        ]
    );

    // 4c. Explicit -1, -3, -5, -7, -9 + DEFAULT + DEFAULT -> -1, -3, -5, -7, -9, -6, -8
    let cycle_desc_odds_sql = export_pg_table_cells(
        &cycle_desc_meta,
        &[
            vec![SqlExportCell::Value("-1".into()), SqlExportCell::Value("e1".into())],
            vec![SqlExportCell::Value("-3".into()), SqlExportCell::Value("e3".into())],
            vec![SqlExportCell::Value("-5".into()), SqlExportCell::Value("e5".into())],
            vec![SqlExportCell::Value("-7".into()), SqlExportCell::Value("e7".into())],
            vec![SqlExportCell::Value("-9".into()), SqlExportCell::Value("e9".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_desc_src\""),
        &format!("\"{schema}\".\"cycle_desc_dst3\""),
    );
    svc.execute(&conn_id, &cycle_desc_odds_sql).await.unwrap();
    let cycle_desc_odds_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_desc_dst3 ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_desc_odds_rows.rows,
        vec![
            vec![Some("-1".into()), Some("e1".into())],
            vec![Some("-3".into()), Some("e3".into())],
            vec![Some("-5".into()), Some("e5".into())],
            vec![Some("-6".into()), Some("d1".into())],
            vec![Some("-7".into()), Some("e7".into())],
            vec![Some("-8".into()), Some("d2".into())],
            vec![Some("-9".into()), Some("e9".into())],
        ]
    );

    // 4d. Explicit SINGLE unreachable value -2 ONLY + DEFAULT + plain INSERT -> [-8, -6, -2]
    let cycle_desc_single_neg2_sql = export_pg_table_cells(
        &cycle_desc_meta,
        &[
            vec![SqlExportCell::Value("-2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"cycle_desc_src\""),
        &format!("\"{schema}\".\"cycle_desc_dst4\""),
    );
    svc.execute(&conn_id, &cycle_desc_single_neg2_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".cycle_desc_dst4 (label) VALUES ('post');"#),
    )
    .await
    .unwrap();
    let cycle_desc_single_neg2_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".cycle_desc_dst4 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        cycle_desc_single_neg2_rows.rows,
        vec![
            vec![Some("-8".into()), Some("post".into())],
            vec![Some("-6".into()), Some("def".into())],
            vec![Some("-2".into()), Some("u2".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 5. Extreme 64-bit BIGINT sequence boundaries (i64::MAX and i64::MIN) without overflow
    // ------------------------------------------------------------------
    let big_max_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "big_max_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let big_max_sql = export_pg_table_cells(
        &big_max_meta,
        &[
            vec![
                SqlExportCell::Value("9223372036854775805".into()),
                SqlExportCell::Value("e1".into()),
            ],
            vec![
                SqlExportCell::Value("9223372036854775807".into()),
                SqlExportCell::Value("e2".into()),
            ],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"big_max_src\""),
        &format!("\"{schema}\".\"big_max_dst\""),
    );
    svc.execute(&conn_id, &big_max_sql).await.unwrap();
    let big_max_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".big_max_dst ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        big_max_rows.rows,
        vec![
            vec![Some("9223372036854775803".into()), Some("def".into())],
            vec![Some("9223372036854775805".into()), Some("e1".into())],
            vec![Some("9223372036854775807".into()), Some("e2".into())],
        ]
    );

    let big_min_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "big_min_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let big_min_sql = export_pg_table_cells(
        &big_min_meta,
        &[
            vec![
                SqlExportCell::Value("-9223372036854775806".into()),
                SqlExportCell::Value("e1".into()),
            ],
            vec![
                SqlExportCell::Value("-9223372036854775808".into()),
                SqlExportCell::Value("e2".into()),
            ],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"big_min_src\""),
        &format!("\"{schema}\".\"big_min_dst\""),
    );
    svc.execute(&conn_id, &big_min_sql).await.unwrap();
    let big_min_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".big_min_dst ORDER BY id DESC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        big_min_rows.rows,
        vec![
            vec![Some("-9223372036854775804".into()), Some("def".into())],
            vec![Some("-9223372036854775806".into()), Some("e1".into())],
            vec![Some("-9223372036854775808".into()), Some("e2".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 6. NO CYCLE with START > MINVALUE (START 6 MINVALUE 1 MAXVALUE 10 INCREMENT 2)
    //    Values < seqstart (2, 4) are unreachable and never picked; {8, 10} falls back to 6.
    // ------------------------------------------------------------------
    let nocycle_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "nocycle_start_gt_min_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let nocycle_unreach_sql = export_pg_table_cells(
        &nocycle_meta,
        &[
            vec![SqlExportCell::Value("2".into()), SqlExportCell::Value("u2".into())],
            vec![SqlExportCell::Value("4".into()), SqlExportCell::Value("u4".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"nocycle_start_gt_min_src\""),
        &format!("\"{schema}\".\"nocycle_start_gt_min_dst1\""),
    );
    svc.execute(&conn_id, &nocycle_unreach_sql).await.unwrap();
    let nocycle_unreach_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".nocycle_start_gt_min_dst1 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        nocycle_unreach_rows.rows,
        vec![
            vec![Some("2".into()), Some("u2".into())],
            vec![Some("4".into()), Some("u4".into())],
            vec![Some("6".into()), Some("def".into())],
        ]
    );

    let nocycle_tail_sql = export_pg_table_cells(
        &nocycle_meta,
        &[
            vec![SqlExportCell::Value("8".into()), SqlExportCell::Value("e8".into())],
            vec![SqlExportCell::Value("10".into()), SqlExportCell::Value("e10".into())],
            vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"nocycle_start_gt_min_src\""),
        &format!("\"{schema}\".\"nocycle_start_gt_min_dst2\""),
    );
    svc.execute(&conn_id, &nocycle_tail_sql).await.unwrap();
    let nocycle_tail_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT id, label FROM "{schema}".nocycle_start_gt_min_dst2 ORDER BY id ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        nocycle_tail_rows.rows,
        vec![
            vec![Some("6".into()), Some("def".into())],
            vec![Some("8".into()), Some("e8".into())],
            vec![Some("10".into()), Some("e10".into())],
        ]
    );

    // ------------------------------------------------------------------
    // 7. Cross-mixed multi-identity with 2 consecutive DEFAULTs before later explicit {7, 9}
    //    -> pre-sync reserves [1, 3] for the 2 DEFAULTs, inserts {7, 9}, trailing sync picks gap 5!
    // ------------------------------------------------------------------
    let multi_win_meta = svc
        .pg_load_table_data(
            &conn_id,
            &schema,
            "multi_win_src",
            &PgTableDataQueryOptions::default(),
        )
        .await
        .unwrap();
    let multi_win_sql = export_pg_table_cells(
        &multi_win_meta,
        &[
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("r1".into()),
            ],
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("2".into()),
                SqlExportCell::Value("r2".into()),
            ],
            vec![
                SqlExportCell::Value("7".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r3".into()),
            ],
            vec![
                SqlExportCell::Value("9".into()),
                SqlExportCell::Default,
                SqlExportCell::Value("r4".into()),
            ],
        ],
        ExportFormat::SqlInsert,
    )
    .replace(
        &format!("\"{schema}\".\"multi_win_src\""),
        &format!("\"{schema}\".\"multi_win_dst\""),
    );
    svc.execute(&conn_id, &multi_win_sql).await.unwrap();
    svc.execute(
        &conn_id,
        &format!(r#"INSERT INTO "{schema}".multi_win_dst (label) VALUES ('r5');"#),
    )
    .await
    .unwrap();
    let multi_win_rows = svc
        .execute(
            &conn_id,
            &format!(r#"SELECT a, b, label FROM "{schema}".multi_win_dst ORDER BY a ASC"#),
        )
        .await
        .unwrap();
    assert_eq!(
        multi_win_rows.rows,
        vec![
            vec![Some("1".into()), Some("1".into()), Some("r1".into())],
            vec![Some("3".into()), Some("2".into()), Some("r2".into())],
            vec![Some("5".into()), Some("5".into()), Some("r5".into())],
            vec![Some("7".into()), Some("3".into()), Some("r3".into())],
            vec![Some("9".into()), Some("4".into()), Some("r4".into())],
        ]
    );

    svc.execute(
        &conn_id,
        &format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#),
    )
    .await
    .unwrap();
    svc.disconnect(&conn_id).await.unwrap();
}
