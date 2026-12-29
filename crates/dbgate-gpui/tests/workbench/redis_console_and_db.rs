use crate::harness::{AsyncGate, SlowRedisGetGate, TestBackendHarness};
use dbgate_core::CommandError;
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::backend::{DbGateBackend, RedisValuePayload};
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

    vcx.update(|window, cx| {
        browser_tab.update(cx, |v, cx| v.switch_db(12, window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| console_tab.read(cx).current_db() != 12) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 12);
    assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 12);
    assert!(vcx.update(|_, cx| browser_tab.read(cx).databases().contains(&15)));

    vcx.update(|window, cx| {
        let ta = console_tab.read(cx).console_input_state();
        ta.update(cx, |s, cx| s.set_value("SELECT 14", window, cx));
        console_tab.update(cx, |v, cx| v.execute_console(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| browser_tab.read(cx).current_db() != 14) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 14);
    assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 14);
}

#[gpui::test]
fn redis_console_history_redacts_auth_and_hello_auth_credentials(cx: &mut gpui::TestAppContext) {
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

    let script =
        "AUTH default supersecret123\nHELLO 3 AUTH \"admin user\" \"top secret\" SETNAME cli";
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

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| app.cancel_pending_guard(cx));
    });
    assert!(harness.executed_redis.lock().unwrap().is_empty());
    assert_eq!(
        vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)),
        draft
    );
    assert_eq!(vcx.update(|_, cx| browser_tab.read(cx).current_db()), 0);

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
    assert_eq!(
        vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)),
        draft
    );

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
    assert_eq!(
        vcx.update(|_, cx| browser_tab.read(cx).string_editor_text(cx)),
        draft
    );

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

    let exec_gate = AsyncGate::new();
    *harness.redis_execute_gate.lock().unwrap() = Some(exec_gate.clone());
    vcx.update(|window, cx| {
        let ta = console_tab.read(cx).console_input_state();
        ta.update(cx, |s, cx| s.set_value("SELECT 2", window, cx));
        console_tab.update(cx, |v, cx| v.execute_console(window, cx));
    });
    exec_gate.wait_until_entered(vcx);
    assert!(vcx.update(|_, cx| console_tab.read(cx).is_console_running()));

    vcx.update(|window, cx| {
        let ta = console_tab.read(cx).console_input_state();
        ta.update(cx, |s, cx| s.set_value("PING", window, cx));
        console_tab.update(cx, |v, cx| v.execute_console(window, cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        harness.executed_redis.lock().unwrap().as_slice(),
        &["SELECT 2"]
    );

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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.confirm_pending_local_action(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).has_unsaved_draft(cx))
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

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

    let exec_gate = AsyncGate::new();
    *harness.redis_execute_gate.lock().unwrap() = Some(exec_gate.clone());
    vcx.update(|window, cx| {
        let ta = console_tab.read(cx).console_input_state();
        ta.update(cx, |s, cx| s.set_value("SELECT 1", window, cx));
        console_tab.update(cx, |v, cx| v.execute_console(window, cx));
    });
    exec_gate.wait_until_entered(vcx);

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

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_close_tab(&console_tab_id, cx));
            assert!(!app.request_disconnect_session("conn-prof-cache-redis", cx));
        });
    });
    assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&console_tab_id)));
    assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);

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

    blpop_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        console_a.read(cx).is_console_running() || console_a.read(cx).console_history().is_empty()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        vcx.update(|_, cx| console_a.read(cx).console_history().len()),
        1
    );
    assert_eq!(
        vcx.update(|_, cx| console_a.read(cx).console_history()[0].command.clone()),
        "BLPOP jobs 2"
    );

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
    assert_eq!(
        harness.executed_redis.lock().unwrap().as_slice(),
        &["BLPOP jobs 2"]
    );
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

    let server_detail = vcx.update(|_, cx| {
        TokioBridge::global(cx)
            .handle()
            .block_on(
                harness
                    .inner
                    .redis_get("conn-prof-cache-redis", "queue:webhook:retry"),
            )
            .unwrap()
    });
    match server_detail.payload {
        RedisValuePayload::List(items) => {
            assert_eq!(
                items.first().map(String::as_str),
                Some("prepended-under-noperm")
            );
        }
        _ => panic!("expected List payload"),
    }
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
            let id = app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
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

    ok_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| browser_tab.read(cx).is_mutating() || browser_tab.read(cx).is_loading())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_mutating()));
    let has_locale_after =
        vcx.update(
            |_, cx| match browser_tab.read(cx).key_detail().map(|d| &d.payload) {
                Some(RedisValuePayload::Hash(pairs)) => pairs.iter().any(|(f, _)| f == "locale"),
                _ => true,
            },
        );
    assert!(
        !has_locale_after,
        "original HDEL Ok result must be delivered and reflected in key_detail"
    );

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
fn redis_sidebar_filter_survives_new_console_and_key_list_toggles_and_switch_db_guards_drafts(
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
    while vcx.update(|_, cx| {
        wb.read(cx).redis_views().is_empty()
            || wb.read(cx).redis_views()[0].read(cx).is_loading()
            || wb.read(cx).redis_views()[0].read(cx).selected_key().is_none()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let browser_tab = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

    // R3-CR10: Toggle key list pane while a key is selected.
    assert!(!vcx.update(|_, cx| browser_tab.read(cx).is_key_list_pane_visible()));
    vcx.update(|_, cx| {
        browser_tab.update(cx, |v, cx| v.toggle_key_list_pane(cx));
    });
    assert!(vcx.update(|_, cx| browser_tab.read(cx).is_key_list_pane_visible()));

    // R3-CR11: Sidebar filtered scan (`session:*`) must survive opening a new Redis Console tab
    // whose startup runs an unfiltered `*` scan.
    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.scan_redis_sidebar(
                "conn-prof-cache-redis".into(),
                "session:*".into(),
                window,
                cx,
            );
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        wb.read(cx)
            .sidebar_redis_filtered_results("conn-prof-cache-redis", cx)
            .is_none()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        wb.read(cx).redis_views().len() < 2 || wb.read(cx).redis_views()[1].read(cx).is_loading()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let filtered = vcx.update(|_, cx| {
        wb.read(cx)
            .sidebar_redis_filtered_results("conn-prof-cache-redis", cx)
    });
    let filtered = filtered.expect("sidebar filtered results must not be wiped by new console scan");
    assert_eq!(filtered.pattern, "session:*");
    assert!(!filtered.keys.is_empty());
    assert!(filtered.keys.iter().all(|k| k.key.starts_with("session:")));

    // R3-CR14: Calling `switch_db` directly on a sibling tab must go through workbench draft guard.
    let console_tab = vcx.update(|_, cx| wb.read(cx).redis_views()[1].clone());
    vcx.update(|window, cx| {
        browser_tab.update(cx, |v, cx| {
            v.select_key("rate:api:checkout".into(), window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        browser_tab.read(cx).is_loading()
            || browser_tab.read(cx).selected_key() != Some("rate:api:checkout")
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.update(|window, cx| {
        browser_tab.update(cx, |v, cx| {
            v.set_string_editor_text("unsaved-sibling-draft", window, cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| browser_tab.read(cx).has_unsaved_draft(cx)));

    vcx.update(|window, cx| {
        console_tab.update(cx, |v, cx| v.switch_db(3, window, cx));
    });
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| wb.read(cx).pending_guard_action().is_some()),
        "direct switch_db must trigger workbench draft guard instead of discarding sibling draft"
    );
    assert_eq!(vcx.update(|_, cx| console_tab.read(cx).current_db()), 0);
}
