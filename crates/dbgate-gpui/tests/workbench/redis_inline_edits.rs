use crate::harness::{AsyncGate, TestBackendHarness};
use dbgate_core::CommandError;
use dbgate_gpui::backend::DbGateBackend;
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.request_refresh(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_collection_draft_inputs(Some("offline_field"), Some("offline_value"), window, cx);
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.begin_edit_list_index(0, item_a.clone(), window, cx);
            v.set_collection_draft_inputs(None, Some("A_edited"), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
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
        row_is_binary: vec![],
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
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
    assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
        "A_edited"
    );

    *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
        key: "queue:webhook:retry".into(),
        exists: true,
        key_type: RedisKeyType::List,
        ttl_seconds: Some(600),
        total_length: 1,
        truncated: false,
        truncation_reason: None,
        payload: RedisValuePayload::List(vec![item_b.clone()]),
        row_is_binary: vec![],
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
        row_is_binary: vec![],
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.discard_draft(window, cx));
        window.refresh();
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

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
        row_is_binary: vec![],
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
    use dbgate_gpui::ui::redis_browser::{DetachedRedisCollectionEdit, PendingRedisLocalAction};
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.begin_edit_list_index(0, first_item.clone(), window, cx);
            v.set_collection_draft_inputs(None, Some(""), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.discard_draft(window, cx));
        window.refresh();
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
    assert!(!vcx.update(|_, cx| view.read(cx).shows_non_string_draft_recovery(cx)));

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.request_refresh(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.request_refresh(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.begin_edit_list_index(0, "job-A".into(), window, cx);
            v.set_collection_draft_inputs(None, Some("job-A-edited"), window, cx);
        });
    });

    let popped = vcx.update(|_, cx| {
        TokioBridge::global(cx)
            .handle()
            .block_on(async { harness.inner.redis_list_lpop("queue:cas:orders").await })
    });
    assert_eq!(popped.as_deref(), Some("job-A"));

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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        row_is_binary: vec![],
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.discard_detached_collection_edits(cx));
        window.refresh();
    });
    vcx.run_until_parked();

    assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
        (String::new(), "active_list_edit".to_string())
    );
    assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "999");
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_collection_draft(cx)));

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
        row_is_binary: vec![],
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
        row_is_binary: vec![],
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
    assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "2345");
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));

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
    assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "555");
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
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
        row_is_binary: vec![],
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
        row_is_binary: vec![],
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
        row_is_binary: vec![],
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
        wb.read(cx).redis_views().is_empty() || wb.read(cx).redis_views()[0].read(cx).is_loading()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());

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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.begin_edit_list_index(0, "A".into(), window, cx);
            v.begin_edit_list_index(1, "B".into(), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(1)
    );
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
        "B"
    );
    assert!(vcx.update(|_, cx| view.read(cx).detached_collection_edits().is_empty()));

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_collection_draft_inputs(None, Some("B-edited"), window, cx);
            v.begin_edit_list_index(0, "A".into(), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_collection_draft_inputs(None, Some(""), window, cx);
            v.begin_edit_list_index(1, "B".into(), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(1)
    );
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_collection_draft_inputs(None, Some("B-in-progress"), window, cx);
            v.begin_edit_list_index(1, "B".into(), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(1)
    );
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx).1),
        "B-in-progress"
    );
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).detached_collection_edits().len()),
        2
    );

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.discard_draft(window, cx);
            v.set_collection_draft_inputs(None, Some("new-list-draft"), window, cx);
            v.begin_edit_list_index(0, "A".into(), window, cx);
        });
        window.refresh();
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.discard_draft(window, cx);
            v.set_collection_draft_inputs(Some("new_hash_field"), Some("new_hash_val"), window, cx);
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
