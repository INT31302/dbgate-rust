use crate::harness::{AsyncGate, TestBackendHarness};
use dbgate_core::{
    CommandError, ConnectionInfo, ExportFormat, PgCellValue, PgRowIdentity, PgSortDirection,
    TruncationReason,
};
use dbgate_gpui::backend::mock::{MockBackend, ORDERS_ROW_COUNT};
use dbgate_gpui::backend::{ConnectionEndpoint, DbGateBackend};
use dbgate_gpui::ui::pg_data_grid::format_page_range_label;
use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
fn pg_data_grid_preserves_distinct_pk_edits_across_reverse_sort_and_blocks_non_pk_resort(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness = Arc::new(TestBackendHarness::new());
    harness
        .positional_row_ids
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend: Arc<dyn DbGateBackend> = harness.clone();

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
    while vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3 == 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("edited-90421", window, cx);
            g.commit_inline_edit(window, cx);
        });
    });

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.apply_column_sort("id".into(), Some(PgSortDirection::Asc), window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let preview = vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.toggle_row_delete_at(0, window, cx);
            g.build_pending_changes_preview(cx)
        })
    });
    assert_eq!(preview.updates.len(), 1);
    assert_eq!(
        preview.updates[0].identity,
        PgRowIdentity::PrimaryKey {
            values: vec!["90421".into()]
        }
    );
    assert_eq!(preview.deletes.len(), 1);
    assert_ne!(preview.deletes[0].identity, preview.updates[0].identity);

    let harness_ctid = Arc::new(TestBackendHarness::new());
    harness_ctid
        .non_pk_mode
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend_ctid: Arc<dyn DbGateBackend> = harness_ctid;
    let (ctid_grid, vcx2) = cx.add_window_view(|window, cx| {
        PgDataGridView::new(
            backend_ctid,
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
    while vcx2.update(|_, cx| ctid_grid.read(cx).table_selection_config(cx).3 == 0)
        && Instant::now() < deadline
    {
        vcx2.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx2.update(|window, cx| {
        ctid_grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("ctid-unsaved", window, cx);
            g.commit_inline_edit(window, cx);
            g.apply_column_sort("id".into(), Some(PgSortDirection::Asc), window, cx);
        });
    });
    let err_msg = vcx2.update(|_, cx| ctid_grid.read(cx).error_message().map(str::to_owned));
    assert!(
        err_msg
            .as_deref()
            .is_some_and(|m| m.contains("기본 키(PK)")),
        "expected non-PK dirty sort guard error, got {err_msg:?}"
    );
}

#[gpui::test]
fn sql_editor_and_redis_console_execute_selected_text_first_with_korean_and_emoji(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_sql_editor::PgSqlEditorView;
    use dbgate_gpui::ui::redis_browser::{RedisBrowserView, RedisViewMode};
    use gpui::EntityInputHandler as _;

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

    let (sql_view, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend.clone(),
            "conn-prof-shop-pg".into(),
            "Shop / commerce".into(),
            false,
            window,
            cx,
        )
    });

    let doc = "DELETE FROM public.orders;\n-- 한글 🚀 주석\nSELECT '한글 🎉 결과' AS note;\nDROP TABLE public.orders;";
    let target_stmt = "SELECT '한글 🎉 결과' AS note;";
    let start_byte = doc.find(target_stmt).unwrap();
    let end_byte = start_byte + target_stmt.len();

    vcx.update(|window, cx| {
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            s.set_value(doc, window, cx);
            s.set_selected_range(start_byte..end_byte, cx);
        });
        sql_view.update(cx, |v, cx| v.execute_sql(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.executed_sql.lock().unwrap().is_empty() && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert_eq!(
        harness.executed_sql.lock().unwrap().as_slice(),
        &[target_stmt]
    );

    let start_utf16 = doc[..start_byte].encode_utf16().count();
    let end_utf16 = doc[..end_byte].encode_utf16().count();
    vcx.update(|window, cx| {
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            s.set_selected_text_range(start_utf16..end_utf16, window, cx);
        });
        assert_eq!(sql_view.read(cx).active_sql_to_execute(cx), target_stmt);
    });

    let ws_doc = "   \nSELECT 1;";
    vcx.update(|window, cx| {
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            s.set_value(ws_doc, window, cx);
            s.set_selected_range(0..4, cx);
        });
        assert_eq!(sql_view.read(cx).active_sql_to_execute(cx), "SELECT 1;");
    });

    let (rd_view, vcx_rd) = cx.add_window_view(|window, cx| {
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
    let rd_doc = "FLUSHALL\n# 한글 🔥 메모\nGET key:한글:🚀\nDEL critical:key";
    let rd_target = "GET key:한글:🚀";
    let r_start = rd_doc.find(rd_target).unwrap();
    let r_end = r_start + rd_target.len();
    vcx_rd.update(|window, cx| {
        let ta = rd_view.read(cx).console_input_state();
        ta.update(cx, |s, cx| {
            s.set_value(rd_doc, window, cx);
            s.set_selected_range(r_start..r_end, cx);
        });
        rd_view.update(cx, |v, cx| v.execute_console(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.executed_redis.lock().unwrap().is_empty() && Instant::now() < deadline {
        vcx_rd.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx_rd.run_until_parked();
    assert_eq!(
        harness.executed_redis.lock().unwrap().as_slice(),
        &[rd_target]
    );
}

#[gpui::test]
fn pg_data_grid_rejects_duplicate_apply_and_resets_applying_on_error_and_success(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness = Arc::new(TestBackendHarness::new());
    let backend: Arc<dyn DbGateBackend> = harness.clone();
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
    while vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3 == 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("apply-guard-memo", window, cx);
            g.commit_inline_edit(window, cx);
        });
    });
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

    let gate1 = AsyncGate::new();
    *harness.apply_gate.lock().unwrap() = Some(gate1.clone());
    harness
        .apply_fail_once
        .store(true, std::sync::atomic::Ordering::SeqCst);

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.apply_changes(window, cx);
            g.apply_changes(window, cx);
            g.discard_changes(cx);
        });
    });
    assert!(vcx.update(|_, cx| grid.read(cx).is_applying()));
    gate1.wait_until_entered(vcx);
    assert_eq!(
        harness
            .apply_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    gate1.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_applying()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!vcx.update(|_, cx| grid.read(cx).is_applying()));
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_applying() || grid.read(cx).dirty_count(cx) > 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!vcx.update(|_, cx| grid.read(cx).is_applying()));
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    assert_eq!(
        harness
            .apply_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[gpui::test]
fn sql_editor_tab_preserved_on_disconnect_and_rebinds_without_auto_run(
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
    while vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let sql_ed = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());
    let custom_sql = "SELECT '보존되어야 하는 사용자 SQL' AS preserved;";
    vcx.update(|window, cx| {
        let state = sql_ed.read(cx).sql_editor_state();
        state.update(cx, |s, cx| s.set_value(custom_sql, window, cx));
    });

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            app.handle_backend_error(
                Some("conn-prof-shop-pg"),
                CommandError::connection_closed(None, "connection lost"),
                cx,
            );
        });
    });

    assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 1);
    assert!(vcx.update(|_, cx| wb.read(cx).first_pg_grid().is_none()));
    let preserved = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());
    assert!(vcx.update(|_, cx| preserved.read(cx).is_disconnected()));
    assert_eq!(
        vcx.update(|_, cx| preserved.read(cx).sql_text(cx)),
        custom_sql
    );

    let count_before = harness.executed_sql.lock().unwrap().len();
    vcx.update(|window, cx| {
        preserved.update(cx, |ed, cx| ed.execute_sql(window, cx));
    });
    assert_eq!(harness.executed_sql.lock().unwrap().len(), count_before);

    let reconnected_info = ConnectionInfo {
        host: "shop-db.prod.internal".into(),
        port: 5432,
        database: "commerce".into(),
        user: "commerce_admin".into(),
        ssl_mode: "verify-full".into(),
        ssl_active: true,
        server_version: "16.4".into(),
        ssh_tunnel: None,
        ssl_certs: None,
    };
    let reconnected_endpoint = ConnectionEndpoint::from_pg_info(&reconnected_info);
    let reconnected = dbgate_gpui::backend::ConnectSession::Postgres {
        connection_id: "conn-prof-shop-pg-reconnected".into(),
        profile_id: Some("prof-shop-pg".into()),
        profile_name: "Shop".into(),
        is_production: true,
        accent_hex: 0x52a8ff,
        endpoint: reconnected_endpoint,
        reconnect_required: false,
        info: reconnected_info,
        relations: vec![],
        databases: vec!["commerce".into()],
    };
    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.on_session_connected(reconnected, window, cx);
        });
    });
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| preserved.read(cx).is_disconnected()));
    assert_eq!(
        vcx.update(|_, cx| preserved.read(cx).sql_text(cx)),
        custom_sql
    );
    assert_eq!(
        harness.executed_sql.lock().unwrap().len(),
        count_before,
        "reconnecting must never auto-execute preserved SQL"
    );
}

#[gpui::test]
fn pg_data_grid_ddl_refresh_reloads_and_distinguishes_bytes_vs_rows_truncation(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

    let zero_bytes =
        format_page_range_label(0, 0, None, false, true, Some(TruncationReason::Bytes));
    assert!(zero_bytes.contains("4 MiB 미리보기 용량 한도"));
    assert_ne!(zero_bytes, "0행");

    let partial_bytes =
        format_page_range_label(3, 0, None, false, true, Some(TruncationReason::Bytes));
    assert!(partial_bytes.contains("4 MiB 미리보기 용량 한도"));

    let row_cap = format_page_range_label(5000, 0, None, false, true, Some(TruncationReason::Rows));
    assert!(row_cap.contains("5,000행 미리보기 한도"));

    let clean_empty = format_page_range_label(0, 0, None, false, false, None);
    assert_eq!(clean_empty, "0행");

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness = Arc::new(TestBackendHarness::new());
    harness
        .zero_row_bytes_truncated
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend: Arc<dyn DbGateBackend> = harness.clone();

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
    while vcx.update(|_, cx| grid.read(cx).truncation_reason().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).truncation_reason()),
        Some(TruncationReason::Bytes)
    );

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.switch_to_ddl_view(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| !grid.read(cx).ddl_text(cx).contains("revision 1"))
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        harness.ddl_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.refresh_current_view(window, cx));
    });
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
}

#[gpui::test]
fn table_delegate_perform_sort_defers_without_reentrant_entity_lease_panic(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
    use gpui_component::table::{ColumnSort, TableDelegate as _};

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness_pk = Arc::new(TestBackendHarness::new());
    let backend_pk: Arc<dyn DbGateBackend> = harness_pk;
    let (pk_grid, vcx) = cx.add_window_view(|window, cx| {
        PgDataGridView::new(
            backend_pk,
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
    while vcx.update(|_, cx| pk_grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let pk_table = vcx.update(|_, cx| pk_grid.read(cx).table_state());
    vcx.update(|window, cx| {
        pk_table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .perform_sort(1, ColumnSort::Ascending, window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
        let settled = vcx.update(|_, cx| {
            !pk_grid.read(cx).is_loading()
                && pk_table.read(cx).delegate().column(1, cx).sort == Some(ColumnSort::Ascending)
        });
        if settled {
            break;
        }
    }
    assert_eq!(
        vcx.update(|_, cx| pk_table.read(cx).delegate().column(1, cx).sort),
        Some(ColumnSort::Ascending)
    );

    let harness_ctid = Arc::new(TestBackendHarness::new());
    harness_ctid
        .non_pk_mode
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend_ctid: Arc<dyn DbGateBackend> = harness_ctid;
    let (ctid_grid, vcx2) = cx.add_window_view(|window, cx| {
        PgDataGridView::new(
            backend_ctid,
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
    while vcx2.update(|_, cx| ctid_grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx2.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    vcx2.update(|window, cx| {
        ctid_grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("dirty-ctid-header-sort", window, cx);
            g.commit_inline_edit(window, cx);
        });
    });

    let ctid_table = vcx2.update(|_, cx| ctid_grid.read(cx).table_state());
    vcx2.update(|window, cx| {
        ctid_table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .perform_sort(1, ColumnSort::Ascending, window, cx);
        });
    });
    vcx2.run_until_parked();

    let err = vcx2.update(|_, cx| ctid_grid.read(cx).error_message().map(str::to_owned));
    assert!(
        err.as_deref().is_some_and(|m| m.contains("기본 키(PK)")),
        "expected non-PK dirty sort guard warning after deferred perform_sort, got {err:?}"
    );
    assert_eq!(
        vcx2.update(|_, cx| ctid_table.read(cx).delegate().column(1, cx).sort),
        Some(ColumnSort::Default)
    );
}

#[gpui::test]
fn pg_apply_in_flight_blocks_db_switch_disconnect_and_tab_close_without_double_insert(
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
            .is_none_or(|g| g.read(cx).is_loading() || g.read(cx).table_selection_config(cx).3 == 0)
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
    let pg_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.add_staged_insert(window, cx);
            g.set_inline_edit_text("ORD-20261222-9999", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 2, window, cx);
            g.set_inline_edit_text("1042", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 4, window, cx);
            g.set_inline_edit_text("55000", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 5, window, cx);
            g.set_inline_edit_text("card", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            assert!(app.request_switch_database(
                "conn-prof-shop-pg".into(),
                "warehouse".into(),
                window,
                cx,
            ));
        });
    });

    let apply_gate = AsyncGate::new();
    *harness.apply_gate.lock().unwrap() = Some(apply_gate.clone());
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    assert!(vcx.update(|_, cx| grid.read(cx).is_applying()));
    apply_gate.wait_until_entered(vcx);

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.confirm_pending_guard(window, cx);
        });
    });
    assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .banner_message()
            .is_some_and(|m| m.contains("변경 사항 적용이 완료된 뒤 다시 시도해 주세요."))
    }));

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_switch_database(
                "conn-prof-shop-pg".into(),
                "warehouse".into(),
                window,
                cx,
            ));
            assert!(!app.request_disconnect_session("conn-prof-shop-pg", cx));
            assert!(!app.request_close_tab(&pg_tab_id, cx));
        });
    });
    assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
    assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);
    assert!(vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&pg_tab_id)));

    apply_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_applying() || grid.read(cx).is_loading())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).dirty_count(cx)),
        0,
        "committed insert must be cleared cleanly after Apply completes"
    );
    assert_eq!(
        harness
            .apply_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    harness
        .switch_fail_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_switch_database(
                "conn-prof-shop-pg".into(),
                "warehouse".into(),
                window,
                cx,
            ));
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg"))
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    assert_eq!(
        harness
            .apply_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "committed insert must never be re-submitted after a failed DB switch"
    );
}

#[gpui::test]
fn pg_data_grid_gates_inline_edits_during_post_apply_reload(cx: &mut gpui::TestAppContext) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness = Arc::new(TestBackendHarness::new());
    let backend: Arc<dyn DbGateBackend> = harness.clone();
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
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("before-reload-gate", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });
    let reload_gate = AsyncGate::new();
    *harness.pg_load_gate.lock().unwrap() = Some(reload_gate.clone());

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    reload_gate.wait_until_entered(vcx);
    assert!(vcx.update(|_, cx| !grid.read(cx).is_applying() && grid.read(cx).is_loading()));

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.add_staged_insert(window, cx);
            g.toggle_row_delete_at(0, window, cx);
        });
    });
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    assert!(!vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));

    reload_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("after-reload-settled", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
}

#[gpui::test]
fn unsaved_connection_sql_tab_clears_results_on_disconnect_and_rebinds_explicitly_without_auto_run(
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
    harness
        .fake_live_mode
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let backend: Arc<dyn DbGateBackend> = harness.clone();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
    });
    vcx.run_until_parked();

    let make_adhoc_pg = |cid: &str, db: &str| {
        let info = ConnectionInfo {
            host: "127.0.0.1".into(),
            port: 5432,
            database: db.into(),
            user: "postgres".into(),
            ssl_mode: "prefer".into(),
            ssl_active: false,
            server_version: "16.4".into(),
            ssh_tunnel: None,
            ssl_certs: None,
        };
        let endpoint = ConnectionEndpoint::from_pg_info(&info);
        ConnectSession::Postgres {
            connection_id: cid.into(),
            profile_id: None,
            profile_name: format!("AdHoc-{cid}"),
            is_production: false,
            accent_hex: 0x74baff,
            endpoint,
            reconnect_required: false,
            info,
            relations: vec![],
            databases: vec![db.into()],
        }
    };

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.on_session_connected(make_adhoc_pg("conn-adhoc-1", "commerce"), window, cx);
        });
    });
    let sql_ed = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());

    vcx.update(|window, cx| {
        sql_ed.update(cx, |ed, cx| ed.set_sql_and_run("SELECT 1;", window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| !sql_ed.read(cx).has_result()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(vcx.update(|_, cx| sql_ed.read(cx).has_result()));

    let preserved_sql = "SELECT 'unsaved-session-sql-preserved' AS note;";
    vcx.update(|window, cx| {
        let state = sql_ed.read(cx).sql_editor_state();
        state.update(cx, |s, cx| s.set_value(preserved_sql, window, cx));
    });

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            app.handle_backend_error(
                Some("conn-adhoc-1"),
                CommandError::connection_closed(None, "socket dropped"),
                cx,
            );
        });
    });
    assert!(vcx.update(|_, cx| sql_ed.read(cx).is_disconnected()));
    assert!(!vcx.update(|_, cx| sql_ed.read(cx).has_result()));
    assert!(vcx.update(|_, cx| sql_ed.read(cx).last_summary().is_none()));
    assert_eq!(
        vcx.update(|_, cx| sql_ed.read(cx).sql_text(cx)),
        preserved_sql
    );

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.on_session_connected(make_adhoc_pg("conn-adhoc-2", "warehouse"), window, cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| sql_ed.read(cx).is_disconnected()));
    assert!(vcx.update(|_, cx| {
        sql_ed
            .read(cx)
            .available_pg_targets()
            .iter()
            .any(|t| t.connection_id == "conn-adhoc-2")
    }));

    let exec_count_before = harness.executed_sql.lock().unwrap().len();
    vcx.update(|_, cx| {
        sql_ed.update(cx, |ed, cx| {
            ed.request_rebind_session("conn-adhoc-2".into(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| sql_ed.read(cx).is_disconnected()));
    assert_eq!(
        vcx.update(|_, cx| sql_ed.read(cx).connection_id().to_owned()),
        "conn-adhoc-2"
    );
    assert_eq!(
        vcx.update(|_, cx| sql_ed.read(cx).sql_text(cx)),
        preserved_sql
    );
    assert_eq!(
        harness.executed_sql.lock().unwrap().len(),
        exec_count_before,
        "explicit rebind must never auto-execute preserved SQL"
    );

    vcx.update(|window, cx| {
        sql_ed.update(cx, |ed, cx| ed.execute_sql(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| !sql_ed.read(cx).has_result()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(vcx.update(|_, cx| sql_ed.read(cx).has_result()));
}

#[gpui::test]
fn pg_data_grid_blocks_switch_during_post_apply_reload_and_recovers_interrupted_reload_on_non_disconnecting_switch_error(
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
            .is_none_or(|g| g.read(cx).is_loading() || g.read(cx).table_selection_config(cx).3 == 0)
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
    let pg_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.add_staged_insert(window, cx);
            g.set_inline_edit_text("ORD-20261222-8888", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 2, window, cx);
            g.set_inline_edit_text("1042", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 4, window, cx);
            g.set_inline_edit_text("44000", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 5, window, cx);
            g.set_inline_edit_text("card", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });

    let apply_gate = AsyncGate::new();
    let post_apply_reload_gate = AsyncGate::new();
    *harness.apply_gate.lock().unwrap() = Some(apply_gate.clone());
    *harness.pg_load_gate.lock().unwrap() = Some(post_apply_reload_gate.clone());

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    apply_gate.wait_until_entered(vcx);

    *harness.switch_error_next.lock().unwrap() = Some(CommandError::sql(
        Some("3D000".into()),
        "database \"nonexistent_db\" does not exist",
    ));

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_switch_database(
                "conn-prof-shop-pg".into(),
                "nonexistent_db".into(),
                window,
                cx,
            ));
        });
    });
    assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));

    apply_gate.release();
    post_apply_reload_gate.wait_until_entered(vcx);
    assert!(vcx.update(|_, cx| {
        !grid.read(cx).is_applying()
            && grid.read(cx).is_pending_post_apply_reload()
            && grid.read(cx).is_loading()
    }));

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_switch_database(
                "conn-prof-shop-pg".into(),
                "nonexistent_db".into(),
                window,
                cx,
            ));
            assert!(!app.request_disconnect_session("conn-prof-shop-pg", cx));
            assert!(!app.request_close_tab(&pg_tab_id, cx));
        });
    });
    assert!(!vcx.update(|_, cx| wb.read(cx).is_connection_switching("conn-prof-shop-pg")));
    assert!(vcx.update(|_, cx| wb.read(cx).first_pg_grid().is_some()));

    post_apply_reload_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| grid.read(cx).is_loading() || grid.read(cx).is_pending_post_apply_reload())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    assert_eq!(
        harness
            .apply_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    let cancelled_load_gate = AsyncGate::new();
    *harness.pg_load_gate.lock().unwrap() = Some(cancelled_load_gate.clone());
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.reload_data(window, cx));
    });
    cancelled_load_gate.wait_until_entered(vcx);

    let switch_gate = AsyncGate::new();
    let recovery_load_gate = AsyncGate::new();
    *harness.switch_gate.lock().unwrap() = Some(switch_gate.clone());
    *harness.pg_load_gate.lock().unwrap() = Some(recovery_load_gate.clone());

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_switch_database(
                "conn-prof-shop-pg".into(),
                "nonexistent_db".into(),
                window,
                cx,
            ));
        });
    });
    switch_gate.wait_until_entered(vcx);
    cancelled_load_gate.wait_until_cancelled(vcx);
    vcx.run_until_parked();

    switch_gate.release();
    recovery_load_gate.wait_until_entered(vcx);

    assert_eq!(vcx.update(|_, cx| wb.read(cx).session_count()), 2);
    assert!(vcx.update(|_, cx| wb.read(cx).first_pg_grid().is_some()));
    assert!(vcx.update(|_, cx| wb.read(cx).has_error_banner()));
    assert!(vcx.update(|_, cx| grid.read(cx).is_loading()));
    assert!(!vcx.update(|_, cx| grid.read(cx).is_disconnected()));

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.add_staged_insert(window, cx);
        });
    });
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);

    recovery_load_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
    assert_eq!(
        harness
            .apply_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("edit-before-failed-post-apply-reload", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });
    *harness.pg_load_error_next.lock().unwrap() = Some(CommandError::sql(
        Some("42P01".into()),
        "relation \"public.orders\" does not exist",
    ));
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        grid.read(cx).is_applying()
            || grid.read(cx).is_loading()
            || !grid.read(cx).is_pending_post_apply_reload()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(vcx.update(|_, cx| grid.read(cx).is_pending_post_apply_reload()));
    assert!(!vcx.update(|_, cx| grid.read(cx).is_loading()));
    assert!(!vcx.update(|_, cx| grid.read(cx).is_disconnected()));
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.add_staged_insert(window, cx);
            g.toggle_row_delete_at(0, window, cx);
        });
    });
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);

    let redis_view = vcx.update(|_, cx| wb.read(cx).redis_views()[0].clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        redis_view.read(cx).is_loading_detail() || redis_view.read(cx).key_detail().is_none()
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.update(|window, cx| {
        redis_view.update(cx, |v, cx| {
            v.set_collection_draft_inputs(Some("f"), Some("v"), window, cx);
        });
        wb.update(cx, |app, cx| {
            assert!(app.request_quit(cx));
            assert_eq!(
                app.pending_guard_action(),
                Some(&dbgate_gpui::ui::workbench::PendingGuardAction::Quit)
            );
            app.cancel_pending_guard(cx);
            assert!(!app.request_close_tab(&pg_tab_id, cx));
        });
    });
    assert!(!vcx.update(|_, cx| wb.read(cx).open_tab_ids().contains(&pg_tab_id)));
}

#[gpui::test]
fn pg_data_grid_recovery_export_includes_staged_updates_inserts_deletes_and_active_inline_edit(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::backend::ExportFormat;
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
            .is_none_or(|g| g.read(cx).is_loading() || g.read(cx).table_selection_config(cx).3 < 3)
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());

    let clean_snapshot = vcx
        .update(|_, cx| grid.read(cx).build_effective_export_table_data(cx))
        .expect("clean snapshot must be available");
    let deleted_row_order_no = clean_snapshot.rows[1].cells[1]
        .clone()
        .expect("row 1 order_no");

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("staged-update-memo-recovery", window, cx);
            assert!(g.commit_inline_edit(window, cx));

            g.begin_edit_cell(0, 6, window, cx);
            g.commit_inline_edit_special(PgCellValue::Null, window, cx);

            g.toggle_row_delete_at(1, window, cx);

            g.add_staged_insert(window, cx);
            g.set_inline_edit_text("ORD-EXPORT-INSERT-777", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 2, window, cx);
            g.set_inline_edit_text("1042", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 4, window, cx);
            g.set_inline_edit_text("88000", window, cx);
            assert!(g.commit_inline_edit(window, cx));
            g.begin_edit_cell(0, 5, window, cx);
            g.set_inline_edit_text("card", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(3, 7, window, cx);
            g.set_inline_edit_text("in-progress-inline-edit-memo", window, cx);
        });
    });
    assert!(vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            app.handle_backend_error(
                Some("conn-prof-shop-pg"),
                CommandError::connection_closed(None, "network lost"),
                cx,
            );
        });
    });
    assert!(vcx.update(|_, cx| grid.read(cx).is_disconnected()));

    for fmt in [
        ExportFormat::Csv,
        ExportFormat::Json,
        ExportFormat::SqlInsert,
    ] {
        let payload = vcx
            .update(|_, cx| grid.read(cx).prepare_export_payload(fmt, cx))
            .expect("recovery export payload must be generated while disconnected");
        assert!(
            payload.content.contains("staged-update-memo-recovery"),
            "{fmt:?} export must contain staged update"
        );
        assert!(
            payload.content.contains("ORD-EXPORT-INSERT-777"),
            "{fmt:?} export must contain staged insert"
        );
        assert!(
            payload.content.contains("in-progress-inline-edit-memo"),
            "{fmt:?} export must contain active uncommitted inline cell edit"
        );
        assert!(
            !payload.content.contains(&deleted_row_order_no),
            "{fmt:?} export must exclude staged deleted row {deleted_row_order_no}"
        );
        if fmt == ExportFormat::SqlInsert {
            let insert_line = payload
                .content
                .lines()
                .find(|l| l.contains("ORD-EXPORT-INSERT-777"))
                .expect("SQL INSERT line for staged insert row");
            assert!(
                insert_line.ends_with(
                    "VALUES (DEFAULT, 'ORD-EXPORT-INSERT-777', 1042, DEFAULT, 88000, 'card', NULL, NULL, DEFAULT);"
                ),
                "orders staged insert must emit DEFAULT for id/status/created_at and NULL for nullable metadata/memo; got: {insert_line}"
            );

            let updated_row_line = payload
                .content
                .lines()
                .find(|l| l.contains("staged-update-memo-recovery"))
                .expect("SQL INSERT line for row 0 with explicit NULL metadata edit");
            assert!(
                updated_row_line.contains(", NULL, 'staged-update-memo-recovery',"),
                "explicit NULL edit on nullable metadata column must stay NULL; got: {updated_row_line}"
            );
        }
    }
}

#[gpui::test]
fn pg_data_grid_blocks_export_during_apply_and_pending_or_failed_post_apply_reload(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness = Arc::new(TestBackendHarness::new());
    let backend: Arc<dyn DbGateBackend> = harness.clone();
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
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!vcx.update(|_, cx| grid.read(cx).export_disabled()));

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 7, window, cx);
            g.set_inline_edit_text("fresh-after-apply-export", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });

    let apply_gate = AsyncGate::new();
    let reload_gate = AsyncGate::new();
    *harness.apply_gate.lock().unwrap() = Some(apply_gate.clone());
    *harness.pg_load_gate.lock().unwrap() = Some(reload_gate.clone());
    *harness.pg_load_error_next.lock().unwrap() = Some(CommandError::sql(
        Some("40001".into()),
        "transient post-apply reload failure",
    ));

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.apply_changes(window, cx));
    });
    apply_gate.wait_until_entered(vcx);

    assert!(vcx.update(|_, cx| grid.read(cx).is_applying()));
    assert!(vcx.update(|_, cx| grid.read(cx).export_disabled()));
    assert!(vcx.update(|_, cx| {
        grid.read(cx)
            .prepare_export_payload(ExportFormat::Csv, cx)
            .is_none()
    }));

    apply_gate.release();
    reload_gate.wait_until_entered(vcx);
    assert!(vcx.update(|_, cx| {
        !grid.read(cx).is_applying()
            && grid.read(cx).is_loading()
            && grid.read(cx).is_pending_post_apply_reload()
    }));
    assert!(vcx.update(|_, cx| grid.read(cx).export_disabled()));
    assert!(vcx.update(|_, cx| {
        grid.read(cx)
            .prepare_export_payload(ExportFormat::Json, cx)
            .is_none()
    }));

    reload_gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(vcx.update(|_, cx| grid.read(cx).is_pending_post_apply_reload()));
    assert!(vcx.update(|_, cx| grid.read(cx).export_disabled()));
    assert!(vcx.update(|_, cx| {
        grid.read(cx)
            .prepare_export_payload(ExportFormat::SqlInsert, cx)
            .is_none()
    }));
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.export_data(ExportFormat::Csv, window, cx));
    });
    assert!(vcx.update(|_, cx| {
        grid.read(cx)
            .error_message()
            .is_some_and(|m| m.contains("적용 후 최신 데이터를 다시 불러온 뒤 내보낼 수 있습니다."))
    }));

    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.reload_data(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx
        .update(|_, cx| grid.read(cx).is_loading() || grid.read(cx).is_pending_post_apply_reload())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!vcx.update(|_, cx| grid.read(cx).export_disabled()));
    let fresh_payload = vcx
        .update(|_, cx| grid.read(cx).prepare_export_payload(ExportFormat::Csv, cx))
        .expect("export must re-enable after successful post-apply reload");
    assert!(fresh_payload.content.contains("fresh-after-apply-export"));
}

#[gpui::test]
fn pg_data_grid_supports_column_reordering_preserves_order_and_edits_canonical_column(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
    use gpui_component::table::TableDelegate as _;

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
    while vcx.update(|_, cx| grid.read(cx).is_loading() || grid.read(cx).settled_load_count() == 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let original_order = vcx.update(|_, cx| grid.read(cx).column_order_names(cx));
    assert!(
        original_order.len() >= 4,
        "expected >=4 columns, got {original_order:?}"
    );
    let moved_col_name = original_order[3].clone();

    let (col_movable, col0_movable, col1_movable) = vcx.update(|_, cx| {
        let ts = grid.read(cx).table_state();
        let tbl = ts.read(cx);
        (
            tbl.col_movable,
            tbl.delegate().column(0, cx).movable,
            tbl.delegate().column(1, cx).movable,
        )
    });
    assert!(col_movable, "PgDataGrid TableState must enable col_movable");
    assert!(!col0_movable, "row action column 0 (#) must stay immovable");
    assert!(col1_movable, "data columns must be movable");

    vcx.update(|window, cx| {
        let ts = grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| {
            tbl.delegate_mut().move_column(0, 2, window, cx);
            tbl.delegate_mut().move_column(2, 0, window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).column_order_names(cx)),
        original_order,
        "pinned row action column 0 must not move"
    );

    vcx.update(|window, cx| {
        let ts = grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| {
            let expected = tbl.delegate_mut().fit_column(4, window, cx).unwrap();
            tbl.delegate_mut().move_column(4, 1, window, cx);
            tbl.refresh(cx);
            assert_eq!(tbl.delegate_mut().fit_column(1, window, cx), Some(expected));
            assert!(tbl.fit_col(1, window, cx));
            assert!(tbl.col_width(1).unwrap() >= expected);
        });
    });
    let reordered = vcx.update(|_, cx| grid.read(cx).column_order_names(cx));
    assert_eq!(reordered[0], moved_col_name);
    assert_eq!(reordered[1], original_order[0]);

    let prev_loads = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| v.reload_data(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).settled_load_count() <= prev_loads)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).column_order_names(cx)),
        reordered,
        "reload_data must preserve reordered columns"
    );

    vcx.update(|_, cx| {
        let ts = grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| {
            tbl.set_selected_cell(0, 1, cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
        Some((0, 1)),
        "visual selection must remain at (0, 1) on the moved column"
    );
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| {
            v.begin_edit_cell(0, 3, window, cx);
            v.set_inline_edit_text("refunded", window, cx);
            assert!(v.commit_inline_edit(window, cx));
        });
    });
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
        Some((0, 1)),
        "begin_edit_cell on canonical col 3 must select its reordered visual col 1"
    );
    let preview = vcx.update(|_, cx| grid.read(cx).build_pending_changes_preview(cx));
    assert_eq!(preview.updates.len(), 1);
    assert!(
        preview.updates[0].changes.contains_key(&moved_col_name),
        "edit after column reorder must target canonical column '{moved_col_name}', got {:?}",
        preview.updates[0].changes
    );

    vcx.update(|_, cx| {
        grid.update(cx, |v, cx| v.reset_column_order(cx));
    });
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).column_order_names(cx)),
        original_order,
        "reset_column_order must restore canonical column order"
    );
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
        Some((0, 4)),
        "reset_column_order must re-sync visual selection to canonical col 3 -> visual col 4"
    );
}

#[gpui::test]
fn pg_sql_editor_supports_result_column_reordering_and_reset(cx: &mut gpui::TestAppContext) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_sql_editor::PgSqlEditorView;
    use gpui_component::table::TableDelegate as _;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (editor, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend,
            "conn-prof-shop-pg".into(),
            "Shop PG · commerce".into(),
            false,
            window,
            cx,
        )
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| editor.read(cx).result_column_names(cx).is_empty())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();

    let original_cols = vcx.update(|_, cx| editor.read(cx).result_column_names(cx));
    assert!(
        original_cols.len() >= 3,
        "expected >=3 SQL result columns, got {original_cols:?}"
    );
    assert!(
        vcx.update(|_, cx| editor.read(cx).result_table_state().read(cx).col_movable),
        "SQL result table must enable col_movable"
    );

    vcx.update(|window, cx| {
        let ts = editor.read(cx).result_table_state();
        ts.update(cx, |tbl, cx| {
            let expected = tbl.delegate_mut().fit_column(2, window, cx).unwrap();
            tbl.delegate_mut().move_column(2, 0, window, cx);
            tbl.refresh(cx);
            assert_eq!(tbl.delegate_mut().fit_column(0, window, cx), Some(expected));
            assert!(tbl.fit_col(0, window, cx));
            assert!(tbl.col_width(0).unwrap() >= expected);
        });
    });
    let moved_cols = vcx.update(|_, cx| editor.read(cx).result_column_names(cx));
    assert_eq!(moved_cols[0], original_cols[2]);
    assert_eq!(moved_cols[1], original_cols[0]);

    vcx.update(|_, cx| {
        editor.update(cx, |v, cx| v.reset_result_column_order(cx));
    });
    assert_eq!(
        vcx.update(|_, cx| editor.read(cx).result_column_names(cx)),
        original_cols,
        "reset_result_column_order must restore original SQL result column order"
    );
}

#[gpui::test]
fn pg_data_grid_clean_export_and_sql_editor_metadata_update_preserve_state(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
    use dbgate_gpui::ui::pg_sql_editor::PgSqlEditorView;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (grid, gcx) = cx.add_window_view(|window, cx| {
        PgDataGridView::new(
            backend.clone(),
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
    while gcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        gcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let clean_export = gcx
        .update(|_, cx| grid.read(cx).build_effective_export_table_data(cx))
        .expect("clean grid should return loaded table data verbatim");
    assert_eq!(clean_export.rows.len(), ORDERS_ROW_COUNT);
    assert_eq!(clean_export.schema, "public");
    assert_eq!(clean_export.name, "orders");

    let (editor, ecx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend,
            "conn-prof-shop-pg".into(),
            "Shop PG · commerce".into(),
            false,
            window,
            cx,
        )
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while ecx.update(|_, cx| !editor.read(cx).has_result()) && Instant::now() < deadline {
        ecx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let sql_before = ecx.update(|_, cx| editor.read(cx).sql_text(cx));
    let cols_before = ecx.update(|_, cx| editor.read(cx).result_column_names(cx));
    ecx.update(|_, cx| {
        editor.update(cx, |v, cx| {
            v.update_session_metadata("Shop Prod · commerce".into(), true, cx);
        });
    });
    assert_eq!(ecx.update(|_, cx| editor.read(cx).target_label().to_owned()), "Shop Prod · commerce");
    assert!(ecx.update(|_, cx| editor.read(cx).is_production()));
    assert!(ecx.update(|_, cx| editor.read(cx).has_result()));
    assert_eq!(ecx.update(|_, cx| editor.read(cx).sql_text(cx)), sql_before);
    assert_eq!(
        ecx.update(|_, cx| editor.read(cx).result_column_names(cx)),
        cols_before
    );
}

#[gpui::test]
fn pg_data_grid_datagrip_where_bar_shortcuts_cell_filter_and_quick_clear(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
    use gpui::Focusable as _;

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

    let wait_load = |vcx: &mut gpui::VisualTestContext, prev: u64| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| grid.read(cx).settled_load_count() <= prev)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| grid.read(cx).settled_load_count() > prev),
            "expected PgDataGridView reload to settle"
        );
    };

    wait_load(vcx, 0);
    let initial_rows = vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3);
    assert!(
        initial_rows > 10,
        "expected seeded orders rows, got {initial_rows}"
    );

    vcx.update(|window, cx| {
        let focus = grid.read(cx).table_state().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();

    vcx.simulate_keystrokes("cmd-f");
    vcx.run_until_parked();
    assert!(
        vcx.update(|window, cx| grid.read(cx).is_where_focused(window, cx)),
        "⌘F must focus the SQL WHERE input bar"
    );

    vcx.simulate_keystrokes("s t");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).where_text(cx)),
        "status ",
        "Tab must complete column name with trailing space"
    );
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).where_text(cx)),
        "status = ''",
        "second Tab after column must insert type-appropriate operator snippet"
    );

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        !vcx.update(|window, cx| grid.read(cx).is_where_focused(window, cx)),
        "Escape in WHERE bar must return focus to the grid"
    );

    vcx.simulate_keystrokes("cmd-shift-f");
    vcx.run_until_parked();
    assert!(
        vcx.update(|window, cx| grid.read(cx).is_quick_search_focused(window, cx)),
        "⇧⌘F must focus quick search"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();

    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| {
            v.set_where_text_and_apply(
                "WHERE (status = 'paid' OR status = 'delivered') AND amount_krw >= 300000 AND metadata->>'channel' = 'ios'",
                window,
                cx,
            );
        });
    });
    wait_load(vcx, prev);
    let filtered_data = vcx.update(|_, cx| {
        grid.read(cx)
            .build_effective_export_table_data(cx)
            .expect("filtered data loaded")
    });
    assert!(
        !filtered_data.rows.is_empty() && filtered_data.rows.len() < initial_rows,
        "SQL WHERE must narrow rows (got {})",
        filtered_data.rows.len()
    );
    for row in &filtered_data.rows {
        let status = row.cells[3].as_deref().unwrap_or("");
        let amount: i64 = row.cells[4].as_deref().unwrap().parse().unwrap();
        assert!(status == "paid" || status == "delivered");
        assert!(amount >= 300_000);
    }
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        "(status = 'paid' OR status = 'delivered') AND amount_krw >= 300000 AND metadata->>'channel' = 'ios'"
    );
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).where_history().len()),
        1,
        "successful WHERE must be recorded in history"
    );

    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| {
            v.set_where_text_and_apply("nonexistent_col = 1", window, cx);
        });
    });
    wait_load(vcx, prev);
    assert!(
        vcx.update(|_, cx| grid.read(cx).error_message().is_some()),
        "unknown column in WHERE must display an error"
    );
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).where_history().len()),
        1,
        "failed WHERE must not pollute history"
    );

    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| v.clear_where_filter(window, cx));
    });
    wait_load(vcx, prev);
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        ""
    );
    assert!(vcx.update(|_, cx| grid.read(cx).error_message().is_none()));
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3),
        initial_rows
    );

    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|_, cx| {
        let ts = grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| tbl.set_selected_cell(0, 4, cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-alt-f");
    wait_load(vcx, prev);
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        "status = 'paid'"
    );
    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|_, cx| {
        let ts = grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| tbl.set_selected_cell(0, 5, cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-alt-shift-f");
    wait_load(vcx, prev);
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        "status = 'paid' AND amount_krw = 128000"
    );

    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| v.clear_all_filters(window, cx));
    });
    wait_load(vcx, prev);
    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| {
            v.set_quick_filter_text_and_apply("경비실", window, cx);
        });
    });
    wait_load(vcx, prev);
    let quick_count = vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3);
    assert!(quick_count > 0 && quick_count < initial_rows);

    let prev = vcx.update(|_, cx| grid.read(cx).settled_load_count());
    vcx.update(|window, cx| {
        grid.update(cx, |v, cx| v.clear_quick_filter(window, cx));
    });
    wait_load(vcx, prev);
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_quick_filter().to_owned()),
        ""
    );
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).3),
        initial_rows,
        "clearing quick search via × must immediately reload unfiltered rows"
    );
}

#[gpui::test]
fn pg_data_grid_cmd_n_adds_row_uuid_v7_and_pk_fk_relation_navigation(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use gpui::Focusable as _;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
    });

    let wait_until = |vcx: &mut gpui::VisualTestContext, pred: &dyn Fn(&mut gpui::App) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !vcx.update(|_, cx| pred(cx)) && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| pred(cx)),
            "timed out waiting for workbench state"
        );
    };

    wait_until(vcx, &|cx| {
        wb.read(cx)
            .first_pg_grid()
            .is_some_and(|g| !g.read(cx).is_loading() && g.read(cx).table_selection_config(cx).3 > 0)
    });

    let orders_grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());
    let orders_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| wb.read(cx).connect_modal().is_none()),
        "⌘N in PG Data grid must NOT open New Connection modal"
    );
    assert_eq!(
        vcx.update(|_, cx| orders_grid.read(cx).dirty_count(cx)),
        1,
        "⌘N in PG Data grid must stage a new insert row"
    );
    vcx.update(|window, cx| {
        orders_grid.update(cx, |g, cx| g.discard_changes(cx));
        let focus = orders_grid.read(cx).table_state().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let ts = orders_grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| tbl.set_selected_cell(0, 1, cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-down");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| orders_grid.read(cx).open_relation_picker_count()),
        3,
        "orders.id PK must list all 3 incoming referencing tables (order_items, payments, shipments)"
    );
    vcx.simulate_keystrokes("down enter");
    wait_until(vcx, &|cx| {
        wb.read(cx).pg_grids().len() == 2 && !wb.read(cx).pg_grids()[1].read(cx).is_loading()
    });
    let payments_grid = vcx.update(|_, cx| wb.read(cx).pg_grids()[1].clone());
    assert_eq!(
        vcx.update(|_, cx| payments_grid.read(cx).where_text(cx)),
        "order_id = 90421",
        "selecting payments from PK relation picker must jump with typed WHERE order_id = 90421"
    );

    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    let preview = vcx.update(|_, cx| payments_grid.read(cx).build_pending_changes_preview(cx));
    assert_eq!(preview.inserts.len(), 1);
    let generated_1 = match preview.inserts[0].values.get("tx_uuid") {
        Some(PgCellValue::Value { value }) => value.clone(),
        other => panic!("expected auto-generated UUIDv7 for tx_uuid, got {other:?}"),
    };
    assert_eq!(generated_1.len(), 36);
    assert_eq!(
        &generated_1[14..15],
        "7",
        "auto-generated UUID must be v7: {generated_1}"
    );

    vcx.update(|window, cx| {
        payments_grid.update(cx, |g, cx| {
            g.generate_uuid_v7_for_cell(0, 1, window, cx);
        });
    });
    let preview2 = vcx.update(|_, cx| payments_grid.read(cx).build_pending_changes_preview(cx));
    let generated_2 = match preview2.inserts[0].values.get("tx_uuid") {
        Some(PgCellValue::Value { value }) => value.clone(),
        other => panic!("expected regenerated UUIDv7, got {other:?}"),
    };
    assert_eq!(&generated_2[14..15], "7");
    assert!(
        generated_2 > generated_1,
        "regenerated UUIDv7 must advance monotonically"
    );

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.select_tab(&orders_tab_id, cx);
        });
        let focus = orders_grid.read(cx).table_state().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let ts = orders_grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| tbl.set_selected_cell(0, 4, cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-down");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| orders_grid.read(cx).open_relation_picker_count()),
        4,
        "pressing ⌘↓ on a non-key column must fall back to all 4 row-level PK/FK relations"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| orders_grid.read(cx).open_relation_picker_count()),
        0
    );

    vcx.update(|_, cx| {
        let ts = orders_grid.read(cx).table_state();
        ts.update(cx, |tbl, cx| tbl.set_selected_cell(0, 3, cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-down");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| wb.read(cx).pg_grids().len()), 3);
    let cust_tab = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

    vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.select_tab(&orders_tab_id, cx);
        });
        let focus = orders_grid.read(cx).table_state().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-down");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| wb.read(cx).pg_grids().len()),
        3,
        "re-jumping to identical relation target must reuse the existing tab"
    );
    assert_eq!(
        vcx.update(|_, cx| wb.read(cx).active_tab_id().map(str::to_owned)),
        Some(cust_tab)
    );
}

#[gpui::test]
fn pg_data_grid_escape_cancels_untouched_insert_and_confirms_when_modified(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;
    use gpui::Focusable as _;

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
            "payments".into(),
            "table".into(),
            false,
            window,
            cx,
        )
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading() || grid.read(cx).settled_load_count() == 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        let focus = grid.read(cx).table_state().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();

    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()));
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).dirty_count(cx)),
        0,
        "Esc on an untouched new row (even with auto-generated UUIDv7) must cancel immediately"
    );

    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.set_inline_edit_text("019b4a10-0000-7000-8000-000000000001", window, cx);
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()),
        "Esc on a modified new row must open the confirmation dialog"
    );
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()));
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()));
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()));
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).dirty_count(cx)),
        0,
        "Confirming discard dialog with Enter must remove the staged insert row"
    );

    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 2, window, cx);
            g.set_inline_edit_text("90421", window, cx);
            assert!(g.commit_inline_edit(window, cx));
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()),
        "Esc while a modified new row is selected must open the confirmation dialog"
    );
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
}

#[gpui::test]
fn pg_data_grid_failed_filter_preserves_applied_state_and_syncs_tab_title_target_and_close_sidebar(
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
        WorkbenchApp::new(backend, DemoScene::DefaultData, window, cx)
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        wb.read(cx).pg_grids().is_empty()
            || wb.read(cx).pg_grids()[0].read(cx).is_loading()
            || wb.read(cx).pg_grids()[0].read(cx).settled_load_count() == 0
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let grid = vcx.update(|_, cx| wb.read(cx).pg_grids()[0].clone());
    let tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());

    // Apply a valid WHERE clause -> title & sidebar_target should reflect it (R2-CR8).
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.set_where_text_and_apply("status = 'paid'", window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        "status = 'paid'"
    );
    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .tab_title(&tab_id)
            .is_some_and(|t| t.contains("status = 'paid'"))
    }));
    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .tab_sidebar_target(&tab_id)
            .is_some_and(|t| t.contains(":where:status = 'paid'"))
    }));

    // Apply an invalid WHERE clause that the backend rejects -> previous applied_where_clause stays intact (R2-CR7).
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.set_where_text_and_apply("nonexistent_col_xyz = 1", window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| grid.read(cx).error_message().is_some()));
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        "status = 'paid'",
        "failed filter reload must keep previous applied_where_clause matching displayed rows"
    );

    // Clear WHERE filter -> tab title & sidebar_target drop the `:where:...` suffix (R2-CR8).
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.clear_where_filter(window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).is_loading()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| grid.read(cx).applied_where_clause().to_owned()),
        ""
    );
    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .tab_sidebar_target(&tab_id)
            .is_some_and(|t| !t.contains(":where:"))
    }));

    // Open a second table tab, then close it -> sidebar active target syncs back to remaining tab (R2-CR11).
    let second_tab = vcx.update(|window, cx| {
        wb.update(cx, |app, cx| {
            app.open_pg_table_tab_for_connection(
                "conn-prof-shop-pg",
                "public",
                "customers",
                "table",
                window,
                cx,
            )
        })
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| {
        wb.read(cx)
            .sidebar_active_target(cx)
            .is_some_and(|t| t.contains("customers"))
    }));
    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            assert!(!app.request_close_tab(&second_tab, cx));
            assert!(!app.open_tab_ids().contains(&second_tab));
        });
    });
    vcx.run_until_parked();
    let expected_target = vcx.update(|_, cx| {
        let app = wb.read(cx);
        app.active_tab_id()
            .and_then(|id| app.tab_sidebar_target(id))
            .map(str::to_owned)
    });
    assert!(
        expected_target
            .as_deref()
            .is_none_or(|t| !t.contains("customers")),
        "newly active tab after closing customers must not be customers"
    );
    assert_eq!(
        vcx.update(|_, cx| wb.read(cx).sidebar_active_target(cx)),
        expected_target,
        "closing active tab must sync sidebar selection to the newly active tab"
    );
}

#[gpui::test]
fn pg_data_grid_opened_during_db_switch_reloads_when_switch_ends(cx: &mut gpui::TestAppContext) {
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::pg_data_grid::PgDataGridView;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (grid, vcx) = cx.add_window_view(|window, cx| {
        PgDataGridView::new_with_session_state(
            backend,
            "conn-prof-shop-pg".into(),
            Some("commerce".into()),
            false,
            0x3b82f6,
            "public".into(),
            "orders".into(),
            "table".into(),
            false,
            true,
            1,
            vec![],
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| grid.read(cx).settled_load_count()), 0);

    // Simulate failed DB switch unlocking the grid without changing database (R2-CR10).
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| g.set_db_switching(false, 1, window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| grid.read(cx).settled_load_count() == 0 || grid.read(cx).is_loading())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        vcx.update(|_, cx| grid.read(cx).settled_load_count() >= 1),
        "grid opened while DB switch was in progress must trigger initial load once switching ends"
    );
}
