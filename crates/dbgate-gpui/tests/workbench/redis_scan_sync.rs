use crate::harness::{
    AsyncGate, RedisScanBehavior, RedisScanOutcome, TestBackendHarness, read_shared_state_stale,
};
use dbgate_core::CommandError;
use dbgate_gpui::backend::DbGateBackend;
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

    assert!(vcx.update(|_, cx| {
        let keys = browser_tab.read(cx).keys();
        !keys.is_empty() && keys.iter().all(|k| k.key.starts_with("session:"))
    }));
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
            && wb.read(cx).collect_finder_items("fresh:newer:keys").len() == 1
    }));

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
    assert!(
        read_shared_state(vcx).1,
        "newer scan error must set keys_stale = true"
    );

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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let browser_tab = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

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

    vcx.update(|window, cx| {
        browser_tab.update(cx, |v, cx| {
            v.set_pattern("session:*", window, cx);
            v.scan_keys(true, window, cx);
        });
    });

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

    assert!(vcx.update(|_, cx| {
        let keys = browser_tab.read(cx).keys();
        !keys.is_empty() && keys.iter().all(|k| k.key.starts_with("session:"))
    }));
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        wb.read(cx).redis_views().len() < 2 || wb.read(cx).redis_views()[1].read(cx).is_loading()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let views = vcx.update(|_, cx| wb.read(cx).redis_views());
    let filtered_tab = views[0].clone();
    let dirty_tab = views[1].clone();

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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        wb.read(cx).redis_views().len() < 2 || wb.read(cx).redis_views()[1].read(cx).is_loading()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let views = vcx.update(|_, cx| wb.read(cx).redis_views());
    let filtered_tab = views[0].clone();
    let ttl_tab = views[1].clone();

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

    vcx.update(|window, cx| {
        ttl_tab.update(cx, |v, cx| {
            v.set_ttl_input_text(format!(" {original_ttl} "), window, cx);
        });
    });
    assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
    assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));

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

    vcx.update(|window, cx| {
        ttl_tab.update(cx, |v, cx| v.discard_draft(window, cx));
    });
    assert_eq!(
        vcx.update(|_, cx| ttl_tab.read(cx).ttl_input_text(cx)),
        original_ttl
    );
    assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_ttl_draft(cx)));
    assert!(!vcx.update(|_, cx| ttl_tab.read(cx).has_unsaved_draft(cx)));

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_close_tab(&ttl_tab_id, cx));
        });
    });
    assert!(vcx.update(|_, cx| !wb.read(cx).open_tab_ids().contains(&ttl_tab_id)));
}

#[gpui::test]
fn redis_mutation_while_search_filter_active_updates_sidebar_and_object_finder_immediately(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::backend::{ConnectSession, RedisKeyDetail, RedisKeyType, RedisValuePayload};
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
    assert!(vcx.update(|_, cx| {
        let keys = view.read(cx).keys();
        !keys.is_empty()
            && keys.iter().all(|k| k.key.starts_with("session:"))
            && keys.iter().all(|k| k.key != "session:ephemeral:set")
    }));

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
        row_is_binary: vec![],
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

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
fn redis_key_mutation_invalidates_stale_concurrent_sibling_scan(cx: &mut gpui::TestAppContext) {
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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

    let _sibling_tab_id = vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
        })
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

    let views = vcx.update(|_, cx| wb.read(cx).redis_views());
    let filtered_tab = views[0].clone();
    let sibling_tab = views[1].clone();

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

    vcx.update(|window, cx| {
        filtered_tab.update(cx, |v, cx| {
            v.submit_set_remove("only_member".into(), window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| filtered_tab.read(cx).is_mutating() || filtered_tab.read(cx).is_loading())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .collect_finder_items("session:ephemeral:set")
            .is_empty()
    }));

    stale_scan_gate.release();
    stale_scan_gate.wait_until_completed(vcx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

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
    while vcx
        .update(|_, cx| filtered_tab.read(cx).is_mutating() || filtered_tab.read(cx).is_loading())
        && Instant::now() < deadline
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
fn redis_sibling_filtered_scans_ignore_out_of_order_stale_db_size(cx: &mut gpui::TestAppContext) {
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        wb.read(cx).redis_views().len() < 2 || wb.read(cx).redis_views()[1].read(cx).is_loading()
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

    gate_old.release();
    gate_old.wait_until_completed(vcx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| tab_a.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert_eq!(read_db_sizes(vcx), (88, 88));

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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        wb.read(cx).redis_views().len() < 2 || wb.read(cx).redis_views()[1].read(cx).is_loading()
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

    vcx.update(|window, cx| {
        sibling_tab.update(cx, |v, cx| v.scan_keys(true, window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| sibling_tab.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let (db_size_fresh, keys_fresh, wb_stale_fresh, sb_stale_fresh) = read_shared_snapshot(vcx);
    assert!(!wb_stale_fresh);
    assert!(!sb_stale_fresh);
    assert_eq!(db_size_fresh, db_size_before - 1);
    assert!(keys_fresh.iter().all(|k| k.key != "session:reloadfail:set"));
    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .collect_finder_items("session:user:1042")
            .iter()
            .any(|item| {
                item.connection_id == "conn-prof-cache-redis" && item.name == "session:user:1042"
            })
            && wb
                .read(cx)
                .collect_finder_items("session:reloadfail:set")
                .is_empty()
    }));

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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        wb.read(cx).redis_views().len() < 2 || wb.read(cx).redis_views()[1].read(cx).is_loading()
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

    vcx.update(|_, cx| {
        TokioBridge::global(cx).handle().block_on(async {
            harness
                .inner
                .seed_redis_set("session:unknown:set", vec!["only_member".into()])
                .await;
        });
    });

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

    let (wb_info, sb_info, sb_label, br_total, br_known, br_header, br_sub) = read_state(vcx);
    assert_eq!(wb_info, (1, 0, false));
    assert_eq!(sb_info, (1, 0, false));
    assert_eq!(sb_label, "db1 · ? keys");
    assert_eq!(br_total, 0);
    assert!(!br_known);
    assert_eq!(br_header, "키 브라우저 (?)");
    assert!(br_sub.starts_with("DB ?개 중 "));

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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
    assert_eq!(
        br_header,
        format!("키 브라우저 ({expected_small_db_total})")
    );
    assert!(br_sub.starts_with(&format!("DB {expected_small_db_total}개 중 1개 로드")));

    let _tab_b_id = vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_redis_console_tab_for_connection("conn-prof-cache-redis", window, cx)
        })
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
