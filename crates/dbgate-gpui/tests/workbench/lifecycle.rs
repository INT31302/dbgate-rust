use crate::harness::{AsyncGate, TestBackendHarness};
use dbgate_core::{CommandError, ConnectionInfo};
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::backend::{ConnectionEndpoint, DbGateBackend};
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut dirty = 0usize;
    while dirty == 0 && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
        dirty = vcx.update(|_window, cx| wb.read(cx).total_dirty_count(cx));
    }
    vcx.run_until_parked();
    assert!(
        dirty > 0,
        "expected staged dirty edits in DataInlineEdit scene"
    );

    let deferred = vcx.update(|_window, cx| wb.update(cx, |app, cx| app.request_quit(cx)));
    assert!(deferred);
    assert!(vcx.update(|_window, cx| wb.read(cx).is_quit_confirm_open()));

    vcx.update(|_window, cx| wb.update(cx, |app, cx| app.cancel_quit_confirm(cx)));
    assert!(!vcx.update(|_window, cx| wb.read(cx).is_quit_confirm_open()));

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
    let (wb, vcx) = cx
        .add_window_view(|window, cx| WorkbenchApp::new(backend, DemoScene::SqlEditor, window, cx));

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

    let sql_gate = AsyncGate::new();
    let switch_gate = AsyncGate::new();
    *harness.sql_gate.lock().unwrap() = Some(sql_gate.clone());
    *harness.switch_gate.lock().unwrap() = Some(switch_gate.clone());

    vcx.update(|window, cx| {
        sql_ed.update(cx, |ed, cx| ed.set_sql_and_run("SELECT 1", window, cx));
    });
    assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));
    sql_gate.wait_until_entered(vcx);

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

    let count_before_blocked = harness.executed_sql.lock().unwrap().len();
    vcx.update(|window, cx| {
        sql_ed.update(cx, |ed, cx| ed.execute_sql(window, cx));
    });
    assert_eq!(
        harness.executed_sql.lock().unwrap().len(),
        count_before_blocked
    );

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

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("uncommitted-cell-draft", window, cx);
        });
    });
    assert!(vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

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

    vcx.update(|_, cx| {
        grid.update(cx, |g, cx| g.discard_changes(cx));
    });
    assert_eq!(vcx.update(|_, cx| wb.read(cx).total_dirty_count(cx)), 0);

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

    vcx.update(|window, cx| {
        redis_view.update(cx, |v, cx| {
            v.select_key("session:user:1042".into(), window, cx);
            assert_eq!(
                v.pending_local_action(),
                Some(
                    &dbgate_gpui::ui::redis_browser::PendingRedisLocalAction::SelectKey(
                        "session:user:1042".into()
                    )
                )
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
    harness
        .fake_live_mode
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend: Arc<dyn DbGateBackend> = harness.clone();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
    });
    vcx.run_until_parked();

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
            let rd_id =
                app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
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
