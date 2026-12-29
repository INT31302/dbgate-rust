use crate::harness::{
    AsyncGate, RedisScanBehavior, RedisScanOutcome, SlowRedisGetGate, TestBackendHarness,
};
use dbgate_core::CommandError;
use dbgate_gpui::backend::DbGateBackend;
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

    let unsaved_draft = "9999-unsaved-한글-draft";
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_string_editor_text(unsaved_draft, window, cx)
        });
    });
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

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
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
        unsaved_draft
    );
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.apply_ttl("rate:api:checkout".into(), -1, window, cx)
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        view.read(cx)
            .key_detail()
            .and_then(|d| d.ttl_seconds)
            .is_some()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
        unsaved_draft
    );

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.discard_draft(window, cx));
    });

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

    slow_gate.wait_until_entered(vcx);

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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.select_key("queue:webhook:retry".into(), window, cx)
        });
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
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).editing_list_index()),
        Some(0)
    );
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

    vcx.update(|_, cx| {
        TokioBridge::global(cx)
            .handle()
            .block_on(harness.inner.seed_redis_hash(
                "ephemeral:single:hash",
                vec![("only_field".into(), "only_value".into())],
            ));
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
        view.read(cx).is_mutating() || view.read(cx).key_detail().is_none_or(|d| d.exists)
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
                key_type: dbgate_gpui::backend::RedisKeyType::Hash,
                field: "new_draft_field".into(),
                value: "new_draft_value".into(),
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

    let server_detail = vcx.update(|_, cx| {
        TokioBridge::global(cx)
            .handle()
            .block_on(
                harness
                    .inner
                    .redis_get("conn-prof-cache-redis", "rate:api:checkout"),
            )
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

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.discard_draft(window, cx));
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).string_editor_text(cx)),
        original_text
    );
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| app.refresh_active_tab(window, cx));
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
        None
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).key_detail().and_then(|d| d.ttl_seconds)),
        Some(120)
    );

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

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| app.refresh_active_tab(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none())
        && Instant::now() < deadline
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
    use dbgate_gpui::backend::{RedisKeyDetail, RedisKeyType, RedisValuePayload, TruncationReason};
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
                row_is_binary: vec![],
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
                row_is_binary: vec![],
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
                row_is_binary: vec![],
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
                row_is_binary: vec![],
        elapsed_ms: 1,
            },
            "hash",
        ),
    ];

    for (label, incompatible_detail, expected_notice_fragment) in cases {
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

        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading())
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();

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

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.request_refresh(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).pending_local_action().cloned()),
            None,
            "{label}: refresh after discard must not prompt"
        );
    }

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
        row_is_binary: vec![],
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
        view.read(cx).is_mutating() || view.read(cx).key_detail().is_none_or(|d| d.exists)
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
            v.set_collection_draft_inputs(Some("99.5"), Some("new_zset_member_draft"), window, cx);
            v.submit_zset_remove("only_zmember".into(), window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        view.read(cx).is_mutating() || view.read(cx).key_detail().is_none_or(|d| d.exists)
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
    assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "420");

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
    assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "");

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
        row_is_binary: vec![],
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
    while vcx
        .update(|_, cx| view.read(cx).is_loading_detail() || view.read(cx).key_detail().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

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

    assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&redis_tab_id)));
    assert!(vcx.update(|_, cx| view.read(cx).is_disconnected()));
    assert!(vcx.update(|_, cx| view.read(cx).key_detail().is_none()));
    assert!(!vcx.update(|_, cx| view.read(cx).has_unsaved_string_draft(cx)));
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_ttl_draft(cx)));
    assert!(vcx.update(|_, cx| view.read(cx).has_unsaved_draft(cx)));
    assert_eq!(vcx.update(|_, cx| view.read(cx).ttl_input_text(cx)), "999");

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
