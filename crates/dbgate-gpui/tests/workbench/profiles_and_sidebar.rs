use crate::harness::TestBackendHarness;
use dbgate_core::{CommandError, ConnectionInfo};
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::backend::{
    ConnectInput, ConnectionEndpoint, DbGateBackend, EngineKind, ProfileAppearance,
    SavedConnectionFolder, SavedConnectionProfile, SavedProfile, SshAuthMode,
};
use dbgate_gpui::ui::connect_modal::{
    ConnectFormData, build_connect_input, build_connect_secrets_override,
    build_save_connection_input,
};
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
                pg_options: None,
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

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| app.request_delete_profile(target.clone(), cx));
    });
    assert_eq!(
        vcx.update(|_, cx| wb
            .read(cx)
            .pending_delete_profile()
            .map(|p| p.id().to_owned())),
        Some(target.id().to_owned())
    );
    assert_eq!(
        vcx.update(|_, cx| wb.read(cx).profiles().len()),
        initial_count
    );

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| app.cancel_delete_profile(cx));
    });
    assert!(vcx.update(|_, cx| wb.read(cx).pending_delete_profile().is_none()));
    assert_eq!(
        vcx.update(|_, cx| wb.read(cx).profiles().len()),
        initial_count
    );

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

    assert_eq!(initial_database_input_value(None), "postgres");
    assert_eq!(non_empty_secret(""), None);
    assert_eq!(non_empty_secret("  "), Some("  ".into()));
    assert_eq!(
        non_empty_secret(" lead trail "),
        Some(" lead trail ".into())
    );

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
            pg_options: None,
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
        ConnectModal::new(backend.clone(), vec![], Some(profile_none_db), window, cx)
    });
    let edit_form = vcx.update(|_, cx| edit_modal.read(cx).current_form_data(cx));
    assert_eq!(edit_form.database, "");
    let save_in = build_save_connection_input(&edit_form).expect("valid edit save");
    match save_in.connect_input {
        ConnectInput::Postgres(PostgresConnectInput::Params { database, .. }) => {
            assert_eq!(
                database, None,
                "editing database: None profile must preserve None"
            );
        }
        _ => panic!("expected Postgres Params"),
    }

    let (new_modal, vcx_new) =
        cx.add_window_view(|window, cx| ConnectModal::new(backend, vec![], None, window, cx));
    let new_form = vcx_new.update(|_, cx| new_modal.read(cx).current_form_data(cx));
    assert_eq!(new_form.database, "postgres");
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

    let harness = Arc::new(TestBackendHarness::new());
    harness
        .appearance_fail_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend: Arc<dyn DbGateBackend> = harness.clone();

    let (modal, vcx) = cx
        .add_window_view(|window, cx| ConnectModal::new(backend.clone(), vec![], None, window, cx));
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

    vcx.update(|window, cx| {
        modal.update(cx, |m, cx| m.submit_save(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| modal.read(cx).is_busy()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let layout_after_retry = rt_handle.block_on(backend.list_workspace_layout()).unwrap();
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

    let dev_session = vcx.update(|_, cx| {
        TokioBridge::global(cx)
            .handle()
            .block_on(harness.connect_saved_connection("prof-dev-pg", None, None))
            .unwrap()
    });
    let dev_cid = dev_session.connection_id().to_owned();
    assert!(!dev_session.is_production());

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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let (sess_name, sess_prod, sess_accent) = vcx.update(|_, cx| {
        let s = wb
            .read(cx)
            .sessions()
            .iter()
            .find(|s| s.connection_id() == dev_cid)
            .expect("active dev session");
        (
            s.profile_name().to_owned(),
            s.is_production(),
            s.accent_hex(),
        )
    });
    assert_eq!(sess_name, "Analytics Prod");
    assert!(sess_prod);
    assert_eq!(sess_accent, 0xbf9cff);

    assert!(vcx.update(|_, cx| dev_sql.read(cx).is_production()));
    assert!(vcx.update(|_, cx| {
        dev_sql
            .read(cx)
            .target_label()
            .starts_with("Analytics Prod /")
    }));
    assert!(vcx.update(|_, cx| dev_sql.read(cx).has_result()));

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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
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
                ed.read(cx).connection_id() == "conn-prof-shop-pg" && !ed.read(cx).is_disconnected()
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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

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
    assert!(
        live_prod,
        "live session must retain PROD warning after host change"
    );
    assert_eq!(live_accent, original_accent);
    assert!(live_reconnect);

    let sb_session = vcx.update(|_, cx| {
        wb.read(cx)
            .sidebar_sessions(cx)
            .into_iter()
            .find(|s| s.connection_id() == "conn-prof-shop-pg")
            .unwrap()
    });
    assert!(sb_session.is_production());
    assert!(sb_session.reconnect_required());

    assert!(vcx.update(|_, cx| prod_sql.read(cx).is_production()));
    assert!(vcx.update(|_, cx| prod_sql.read(cx).reconnect_required()));
    assert!(vcx.update(|_, cx| prod_sql.read(cx).target_label().starts_with("Shop /")));
    assert!(vcx.update(|_, cx| prod_grid.read(cx).is_production()));
    assert!(vcx.update(|_, cx| prod_grid.read(cx).reconnect_required()));

    let finder_prod_items: Vec<_> = vcx.update(|_, cx| {
        wb.read(cx)
            .collect_finder_items("orders")
            .into_iter()
            .filter(|item| item.connection_id == "conn-prof-shop-pg")
            .collect()
    });
    assert!(!finder_prod_items.is_empty());
    assert!(finder_prod_items.iter().all(|item| item.is_production));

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

    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .banner_message()
            .is_some_and(|m| m.contains("프로필 접속 대상이 변경되었습니다"))
    }));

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

    vcx.update(|_, cx| {
        disc_sql.update(cx, |ed, cx| {
            ed.request_rebind_session("conn-prof-shop-pg".into(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| disc_sql.read(cx).is_disconnected()));
    assert!(vcx.update(|_, cx| disc_sql.read(cx).is_production()));
    assert!(vcx.update(|_, cx| disc_sql.read(cx).reconnect_required()));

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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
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
    assert!(
        pg_prod_d,
        "PG live session must keep PROD warning on default DB drift"
    );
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
    while vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()) && Instant::now() < deadline {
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
    assert!(
        rd_prod_d,
        "Redis live session must keep PROD warning on default DB drift"
    );
    assert_eq!(rd_accent_d, 0xf5c163);
    assert!(rd_reconnect_d);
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
    while vcx.update(|_, cx| wb.read(cx).profiles().is_empty() || wb.read(cx).sessions().len() < 2)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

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
                s.profile_id() == Some("prof-shop-pg") && s.connection_id() != "conn-prof-shop-pg"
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
fn edit_profile_modal_shows_connected_session_server_version_and_syncs_on_disconnect(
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
    while vcx.update(|_, cx| wb.read(cx).profiles().is_empty() || wb.read(cx).session_count() == 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let shop_pg_profile = vcx.update(|_, cx| {
        wb.read(cx)
            .profiles()
            .iter()
            .find(|p| p.id() == "prof-shop-pg")
            .cloned()
            .expect("prof-shop-pg profile")
    });
    let pg_modal = vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_edit_profile_modal(shop_pg_profile, window, cx)
        })
    });
    vcx.run_until_parked();

    let pg_banner = vcx
        .update(|_, cx| pg_modal.read(cx).connected_session().cloned())
        .expect("connected PG profile modal must include active session version");
    assert_eq!(pg_banner.engine, EngineKind::Postgres);
    assert_eq!(pg_banner.server_version, "PostgreSQL 16.4 (Mock)");
    assert_eq!(pg_banner.database_label, "commerce");
    assert!(!pg_banner.reconnect_required);

    let shop_pg_cid = vcx.update(|_, cx| {
        wb.read(cx)
            .sessions()
            .iter()
            .find(|s| s.profile_id() == Some("prof-shop-pg"))
            .map(|s| s.connection_id().to_owned())
            .expect("connected prof-shop-pg session")
    });
    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            app.handle_backend_error(
                Some(&shop_pg_cid),
                CommandError::connection_closed(None, "disconnected"),
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| pg_modal.read(cx).connected_session().cloned()),
        None,
        "disconnecting active session while edit modal is open must clear connected banner"
    );

    let dev_pg_profile = vcx.update(|_, cx| {
        wb.read(cx)
            .profiles()
            .iter()
            .find(|p| p.id() == "prof-dev-pg")
            .cloned()
            .expect("prof-dev-pg profile")
    });
    let disc_modal = vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_edit_profile_modal(dev_pg_profile, window, cx)
        })
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| disc_modal.read(cx).connected_session().cloned()),
        None
    );

    let redis_profile = vcx.update(|_, cx| {
        wb.read(cx)
            .profiles()
            .iter()
            .find(|p| p.id() == "prof-cache-redis")
            .cloned()
            .expect("prof-cache-redis profile")
    });
    let redis_modal = vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_edit_profile_modal(redis_profile, window, cx)
        })
    });
    vcx.run_until_parked();

    let redis_banner = vcx
        .update(|_, cx| redis_modal.read(cx).connected_session().cloned())
        .expect("connected Redis profile modal must include active session version");
    assert_eq!(redis_banner.engine, EngineKind::Redis);
    assert_eq!(redis_banner.server_version, "Redis 7.4.1 (Mock)");
    assert_eq!(redis_banner.database_label, "db0");
    assert!(!redis_banner.reconnect_required);
}
