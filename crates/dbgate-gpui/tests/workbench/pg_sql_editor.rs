use dbgate_core::CommandError;
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::backend::{
    BackendResult, ConnectInput, ConnectSecretsOverride, ConnectSession, DbGateBackend,
    ExplainMode, PgApplyResult, PgDdl, PgQueryResult, PgTableChangesInput, PgTableData,
    PgTableQueryOptions, ProfileAppearance, QueryResult, RedisCommandOutput, RedisKeyDetail,
    RedisKeyMutationInput, RedisScanPage, RefreshResponse, ReorderConnectionsInput,
    SaveConnectionInput, SaveFolderInput, SavedFolder, SavedProfile, ScriptExecutionResult,
    StatementExecutionOutcome, StatementExecutionStatus, TestConnectionResponse, WorkspaceLayout,
    split_sql_statements,
};
use dbgate_gpui::tokio_bridge::TokioBridge;
use dbgate_gpui::ui::pg_explain_view::ExplainViewMode;
use dbgate_gpui::ui::pg_sql_editor::{
    DEFAULT_SQL_QUERY, MULTI_QUERY_PRESET, PgSqlEditorView, ResultTabSelection, SqlExecutionTarget,
};
use dbgate_gpui::ui::sql_lang::{compute_sql_completions, compute_sql_hover};
use gpui_component::input::RopeExt as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[gpui::test]
fn pg_sql_editor_multi_statement_cursor_execution_run_all_result_tabs_and_error_jump(
    cx: &mut gpui::TestAppContext,
) {
    struct ScriptTestBackend {
        inner: MockBackend,
        executed_batches: Mutex<Vec<String>>,
        fail_statement_substr: Mutex<Option<(String, u32)>>,
        cancelled: AtomicBool,
    }

    impl ScriptTestBackend {
        fn new() -> Self {
            Self {
                inner: MockBackend::new(),
                executed_batches: Mutex::new(Vec::new()),
                fail_statement_substr: Mutex::new(None),
                cancelled: AtomicBool::new(false),
            }
        }
    }

    #[async_trait::async_trait]
    impl DbGateBackend for ScriptTestBackend {
        fn is_mock(&self) -> bool {
            false
        }
        async fn list_workspace_layout(&self) -> BackendResult<WorkspaceLayout> {
            self.inner.list_workspace_layout().await
        }
        async fn save_connection(&self, input: SaveConnectionInput) -> BackendResult<SavedProfile> {
            self.inner.save_connection(input).await
        }
        async fn delete_saved_connection(&self, profile_id: &str) -> BackendResult<()> {
            self.inner.delete_saved_connection(profile_id).await
        }
        async fn save_connection_folder(
            &self,
            input: SaveFolderInput,
        ) -> BackendResult<SavedFolder> {
            self.inner.save_connection_folder(input).await
        }
        async fn delete_connection_folder(
            &self,
            folder_id: &str,
        ) -> BackendResult<WorkspaceLayout> {
            self.inner.delete_connection_folder(folder_id).await
        }
        async fn reorder_connections(
            &self,
            input: ReorderConnectionsInput,
        ) -> BackendResult<WorkspaceLayout> {
            self.inner.reorder_connections(input).await
        }
        async fn set_profile_appearance(
            &self,
            profile_id: &str,
            appearance: ProfileAppearance,
        ) -> BackendResult<()> {
            self.inner
                .set_profile_appearance(profile_id, appearance)
                .await
        }
        async fn connect(
            &self,
            input: ConnectInput,
            label: Option<String>,
            appearance: Option<ProfileAppearance>,
        ) -> BackendResult<ConnectSession> {
            self.inner.connect(input, label, appearance).await
        }
        async fn test_connection(
            &self,
            input: ConnectInput,
            profile_id: Option<&str>,
        ) -> BackendResult<TestConnectionResponse> {
            self.inner.test_connection(input, profile_id).await
        }
        async fn connect_saved_connection(
            &self,
            profile_id: &str,
            secrets: Option<ConnectSecretsOverride>,
            database_override: Option<&str>,
        ) -> BackendResult<ConnectSession> {
            self.inner
                .connect_saved_connection(profile_id, secrets, database_override)
                .await
        }
        async fn disconnect(&self, connection_id: &str) -> BackendResult<()> {
            self.inner.disconnect(connection_id).await
        }
        async fn disconnect_all(&self) -> BackendResult<()> {
            self.inner.disconnect_all().await
        }
        async fn refresh(&self, connection_id: &str) -> BackendResult<RefreshResponse> {
            self.inner.refresh(connection_id).await
        }
        async fn switch_database(
            &self,
            connection_id: &str,
            database: &str,
        ) -> BackendResult<ConnectSession> {
            self.inner.switch_database(connection_id, database).await
        }
        async fn execute(&self, connection_id: &str, sql: &str) -> BackendResult<PgQueryResult> {
            self.inner.execute(connection_id, sql).await
        }
        async fn execute_script_in_database(
            &self,
            connection_id: &str,
            _expected_database: Option<&str>,
            sql: &str,
        ) -> BackendResult<ScriptExecutionResult> {
            self.executed_batches.lock().unwrap().push(sql.to_owned());
            let stmts = split_sql_statements(sql);
            let fail_cfg = self.fail_statement_substr.lock().unwrap().clone();
            let mut outcomes = Vec::new();
            let mut succeeded_count = 0usize;
            let mut failed_index = None;

            for (ix, stmt) in stmts.iter().enumerate() {
                if let Some((ref needle, err_pos)) = fail_cfg
                    && stmt.text.contains(needle)
                {
                    failed_index = Some(stmt.index);
                    outcomes.push(StatementExecutionOutcome {
                        index: stmt.index,
                        sql: stmt.text.clone(),
                        preview: stmt.preview.clone(),
                        start_line: stmt.start_line,
                        end_line: stmt.end_line,
                        byte_start: stmt.range.start,
                        byte_end: stmt.range.end,
                        status: StatementExecutionStatus::Error,
                        result: None,
                        error: Some(CommandError::sql(
                            Some("42P01".into()),
                            "relation \"missing_tbl\" does not exist",
                        )),
                        error_position: Some(err_pos),
                        elapsed_ms: 4,
                    });
                    for skipped in &stmts[ix + 1..] {
                        outcomes.push(StatementExecutionOutcome {
                            index: skipped.index,
                            sql: skipped.text.clone(),
                            preview: skipped.preview.clone(),
                            start_line: skipped.start_line,
                            end_line: skipped.end_line,
                            byte_start: skipped.range.start,
                            byte_end: skipped.range.end,
                            status: StatementExecutionStatus::Skipped,
                            result: None,
                            error: None,
                            error_position: None,
                            elapsed_ms: 0,
                        });
                    }
                    break;
                }
                let qr: QueryResult = self.inner.execute(connection_id, &stmt.text).await?.result;
                succeeded_count += 1;
                outcomes.push(StatementExecutionOutcome {
                    index: stmt.index,
                    sql: stmt.text.clone(),
                    preview: stmt.preview.clone(),
                    start_line: stmt.start_line,
                    end_line: stmt.end_line,
                    byte_start: stmt.range.start,
                    byte_end: stmt.range.end,
                    status: StatementExecutionStatus::Success,
                    result: Some(qr),
                    error: None,
                    error_position: None,
                    elapsed_ms: 3,
                });
            }

            Ok(ScriptExecutionResult {
                statements: outcomes,
                total_elapsed_ms: 9,
                succeeded_count,
                failed_index,
                cancelled: false,
                disconnected: false,
            })
        }
        async fn cancel_pg_query(&self, _connection_id: &str) -> bool {
            self.cancelled.store(true, Ordering::SeqCst);
            true
        }
        async fn pg_get_ddl(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
        ) -> BackendResult<PgDdl> {
            self.inner.pg_get_ddl(connection_id, schema, table).await
        }
        async fn pg_load_table_data(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
            options: PgTableQueryOptions,
        ) -> BackendResult<PgTableData> {
            self.inner
                .pg_load_table_data(connection_id, schema, table, options)
                .await
        }
        async fn pg_apply_table_changes(
            &self,
            connection_id: &str,
            changes: PgTableChangesInput,
        ) -> BackendResult<PgApplyResult> {
            self.inner
                .pg_apply_table_changes(connection_id, changes)
                .await
        }
        async fn redis_scan(
            &self,
            connection_id: &str,
            pattern: Option<&str>,
            cursor: Option<u64>,
            count: Option<usize>,
        ) -> BackendResult<RedisScanPage> {
            self.inner
                .redis_scan(connection_id, pattern, cursor, count)
                .await
        }
        async fn redis_get(
            &self,
            connection_id: &str,
            key: &str,
        ) -> BackendResult<RedisKeyDetail> {
            self.inner.redis_get(connection_id, key).await
        }
        async fn redis_mutate_key(
            &self,
            connection_id: &str,
            mutation: RedisKeyMutationInput,
        ) -> BackendResult<RedisKeyDetail> {
            self.inner.redis_mutate_key(connection_id, mutation).await
        }
        async fn redis_execute(
            &self,
            connection_id: &str,
            command: &str,
        ) -> BackendResult<RedisCommandOutput> {
            self.inner.redis_execute(connection_id, command).await
        }
        async fn redis_current_db(&self, connection_id: &str) -> BackendResult<i64> {
            self.inner.redis_current_db(connection_id).await
        }
    }

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let mock = Arc::new(ScriptTestBackend::new());
    let backend: Arc<dyn DbGateBackend> = mock.clone();
    let (sql_view, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend,
            "conn-prof-shop-pg".into(),
            "Shop / commerce".into(),
            false,
            window,
            cx,
        )
    });

    let wait_settled = |vcx: &mut gpui::VisualTestContext, prev: u64| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sql_view.read(cx).settled_response_count() <= prev)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| sql_view.read(cx).settled_response_count() > prev));
    };

    let multi_doc = concat!(
        "-- 1. 주문 건수\n",
        "SELECT COUNT(*) AS total_orders FROM public.orders;\n",
        "\n",
        "-- 2. 고객 목록 (한글 주석)\n",
        "SELECT '한글', id, name FROM public.customers;\n",
        "\n",
        "-- 3. 주문 5건\n",
        "SELECT id, order_no FROM public.orders LIMIT 5;",
    );
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.set_sql_text(multi_doc, window, cx));
    });
    assert_eq!(vcx.update(|_, cx| sql_view.read(cx).statements(cx).len()), 3);

    // 1. Place cursor inside query #2 -> Cmd+Enter runs ONLY query #2.
    let q2_pos = multi_doc.find("public.customers").unwrap();
    let prev = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            let pos = s.text().offset_to_position(q2_pos);
            s.set_cursor_position(pos, window, cx);
        });
        match sql_view.read(cx).execution_target(cx) {
            SqlExecutionTarget::CurrentStatement {
                statement,
                total_statements,
            } => {
                assert_eq!(statement.index, 1);
                assert_eq!(total_statements, 3);
            }
            other => panic!("expected CurrentStatement #2, got {other:?}"),
        }
        sql_view.update(cx, |v, cx| v.execute_sql(window, cx));
    });
    wait_settled(vcx, prev);
    assert_eq!(
        mock.executed_batches.lock().unwrap().as_slice(),
        &["SELECT '한글', id, name FROM public.customers;"]
    );
    assert!(vcx.update(|_, cx| sql_view
        .read(cx)
        .result_column_names(cx)
        .contains(&"segment".to_string())));

    // 2. Place cursor on the blank line between query #1 and #2 -> runs nothing.
    let blank_between = multi_doc.find("\n\n-- 2.").unwrap() + 1;
    let batches_before = mock.executed_batches.lock().unwrap().len();
    vcx.update(|window, cx| {
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            let pos = s.text().offset_to_position(blank_between);
            s.set_cursor_position(pos, window, cx);
        });
        assert_eq!(
            sql_view.read(cx).execution_target(cx),
            SqlExecutionTarget::NoStatementAtCursor {
                total_statements: 3
            }
        );
        sql_view.update(cx, |v, cx| v.execute_sql(window, cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        mock.executed_batches.lock().unwrap().len(),
        batches_before,
        "Cmd+Enter on blank line between statements must not accidentally run any SQL"
    );

    // 3. Jump between statements cleanly.
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.jump_to_adjacent_statement(1, window, cx));
        assert!(matches!(
            sql_view.read(cx).execution_target(cx),
            SqlExecutionTarget::CurrentStatement { statement, .. } if statement.index == 1
        ));
        sql_view.update(cx, |v, cx| v.jump_to_adjacent_statement(1, window, cx));
        assert!(matches!(
            sql_view.read(cx).execution_target(cx),
            SqlExecutionTarget::CurrentStatement { statement, .. } if statement.index == 2
        ));
        sql_view.update(cx, |v, cx| v.jump_to_adjacent_statement(-1, window, cx));
        assert!(matches!(
            sql_view.read(cx).execution_target(cx),
            SqlExecutionTarget::CurrentStatement { statement, .. } if statement.index == 1
        ));
    });

    // 4. Run All executes all 3 statements and switches result tabs.
    let prev = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.execute_all_sql(window, cx));
    });
    wait_settled(vcx, prev);
    vcx.update(|_, cx| {
        let view = sql_view.read(cx);
        let script = view.script_result().expect("script result must exist");
        assert_eq!(script.statements.len(), 3);
        assert_eq!(script.succeeded_count, 3);
        assert_eq!(view.active_result_tab(), ResultTabSelection::Statement(0));
        assert_eq!(
            view.result_column_names(cx),
            vec!["total_orders".to_string(), "engine".to_string()]
        );
    });
    vcx.update(|_, cx| {
        sql_view.update(cx, |v, cx| {
            v.select_result_tab(ResultTabSelection::Statement(1), cx)
        });
        assert!(
            sql_view
                .read(cx)
                .result_column_names(cx)
                .contains(&"segment".to_string())
        );
        sql_view.update(cx, |v, cx| {
            v.select_result_tab(ResultTabSelection::Statement(2), cx)
        });
        assert!(
            sql_view
                .read(cx)
                .result_column_names(cx)
                .contains(&"order_no".to_string())
        );
        sql_view.update(cx, |v, cx| {
            v.select_result_tab(ResultTabSelection::Summary, cx)
        });
        assert_eq!(
            sql_view.read(cx).active_result_tab(),
            ResultTabSelection::Summary
        );
    });

    // 5. Partial failure in Run All: #1 succeeds, #2 fails with exact error_position, #3 is Skipped.
    let q2_sql = "SELECT '한글', id, name FROM public.customers;";
    let err_char_pos = q2_sql[..q2_sql.find("public.customers").unwrap()]
        .chars()
        .count() as u32
        + 1;
    *mock.fail_statement_substr.lock().unwrap() = Some(("public.customers".into(), err_char_pos));
    let prev = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.execute_all_sql(window, cx));
    });
    wait_settled(vcx, prev);

    vcx.update(|window, cx| {
        let view = sql_view.read(cx);
        let script = view.script_result().unwrap();
        assert_eq!(script.succeeded_count, 1);
        assert_eq!(script.failed_index, Some(1));
        assert_eq!(script.statements[0].status, StatementExecutionStatus::Success);
        assert_eq!(script.statements[1].status, StatementExecutionStatus::Error);
        assert_eq!(script.statements[2].status, StatementExecutionStatus::Skipped);
        assert_eq!(view.active_result_tab(), ResultTabSelection::Summary);
        assert!(view.has_result());
        let loc = view.error_location().expect("error location must be tracked");
        assert_eq!(loc.statement_index, 1);
        assert_eq!(loc.editor_line, 5);
        assert_eq!(loc.editor_jump_byte, q2_pos);

        sql_view.update(cx, |v, cx| v.jump_to_error(window, cx));
        let cursor = sql_view.read(cx).sql_editor_state().read(cx).cursor();
        assert_eq!(cursor, q2_pos);

        sql_view.update(cx, |v, cx| v.set_sql_text("SELECT 1;", window, cx));
        assert!(sql_view.read(cx).error_location().is_none());
    });

    // 6. Multi-statement selection runs ONLY the selected 2 statements.
    *mock.fail_statement_substr.lock().unwrap() = None;
    let sel_start = multi_doc.find("SELECT '한글'").unwrap();
    let sel_end = multi_doc.len();
    let prev = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.set_sql_text(multi_doc, window, cx));
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| s.set_selected_range(sel_start..sel_end, cx));
        assert!(matches!(
            sql_view.read(cx).execution_target(cx),
            SqlExecutionTarget::Selection {
                statement_count: 2,
                ..
            }
        ));
        sql_view.update(cx, |v, cx| v.execute_sql(window, cx));
    });
    wait_settled(vcx, prev);
    vcx.update(|_, cx| {
        let script = sql_view.read(cx).script_result().unwrap();
        assert_eq!(script.statements.len(), 2);
        assert_eq!(script.succeeded_count, 2);
    });

    // 7. Keyboard shortcuts: Ctrl+Alt+Down navigates statements, Cmd+Shift+Enter runs all.
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.set_sql_text(multi_doc, window, cx));
        sql_view.update(cx, |v, cx| v.jump_to_statement(0, window, cx));
    });
    vcx.simulate_keystrokes("ctrl-alt-down");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(matches!(
            sql_view.read(cx).execution_target(cx),
            SqlExecutionTarget::CurrentStatement { statement, .. } if statement.index == 1
        ));
    });

    let prev = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.simulate_keystrokes("cmd-shift-enter");
    wait_settled(vcx, prev);
    vcx.update(|_, cx| {
        let script = sql_view.read(cx).script_result().unwrap();
        assert_eq!(script.statements.len(), 3);
        assert_eq!(script.succeeded_count, 3);
    });
}

#[gpui::test]
fn pg_sql_editor_provides_catalog_autocomplete_hover_live_diagnostics_and_formatter(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (sql_view, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend,
            "conn-prof-shop-pg".into(),
            "Shop / commerce".into(),
            false,
            window,
            cx,
        )
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| sql_view.read(cx).schema_catalog().relations.is_empty())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        let catalog = sql_view.read(cx).schema_catalog();
        assert!(
            catalog
                .relations
                .iter()
                .any(|r| r.schema == "public" && r.name == "orders"),
            "schema catalog must include public.orders"
        );
        assert!(
            catalog
                .relations
                .iter()
                .any(|r| r.schema == "analytics" && r.name == "cohort_retention"),
            "schema catalog must include analytics.cohort_retention"
        );

        let ed = sql_view.read(cx).sql_editor_state();
        assert!(ed.read(cx).lsp().completion_provider.is_some());
        assert!(ed.read(cx).lsp().hover_provider.is_some());

        for preset in [DEFAULT_SQL_QUERY, MULTI_QUERY_PRESET] {
            sql_view.update(cx, |v, cx| v.set_sql_text(preset, window, cx));
            assert_eq!(
                sql_view.read(cx).diagnostic_count(),
                0,
                "preset must have 0 diagnostics"
            );
        }

        let broken = "SELECT 1;\nSELECT * FROM WHERE id = 1;";
        sql_view.update(cx, |v, cx| v.set_sql_text(broken, window, cx));
        assert!(sql_view.read(cx).diagnostic_count() > 0);
        assert!(
            !ed.read(cx).diagnostics().unwrap().is_empty(),
            "EditorState diagnostics must be populated for broken SQL"
        );
        sql_view.update(cx, |v, cx| v.jump_to_first_diagnostic(window, cx));
        assert_eq!(ed.read(cx).cursor_position().line, 1);

        let query = "SELECT o.am FROM public.orders o;";
        sql_view.update(cx, |v, cx| v.set_sql_text(query, window, cx));
        let rope = ed.read(cx).text().clone();
        let offset = query.find("o.am").unwrap() + "o.am".len();
        let completions = compute_sql_completions(query, &rope, offset, &catalog);
        assert_eq!(
            completions.first().map(|c| c.label.as_str()),
            Some("amount_krw")
        );
        let hover = compute_sql_hover(
            query,
            &rope,
            query.find("orders").unwrap() + 2,
            &catalog,
        );
        assert!(hover.is_some());

        sql_view.update(cx, |v, cx| {
            v.set_sql_text(
                "select o.id, o.amount_krw from public.orders o where o.status='paid' limit 5;",
                window,
                cx,
            );
            v.format_sql_buffer(window, cx);
        });
        let formatted = sql_view.read(cx).sql_text(cx);
        assert!(formatted.starts_with("SELECT\n  o.id,\n  o.amount_krw\nFROM public.orders o"));
        assert!(formatted.contains("WHERE o.status = 'paid'\nLIMIT 5;"));

        let two_stmts = "select 1;\n\nselect a, b from t where x=1;";
        let second_start = two_stmts.find("select a").unwrap();
        sql_view.update(cx, |v, cx| {
            v.set_sql_text(two_stmts, window, cx);
        });
        ed.update(cx, |s, cx| {
            s.set_selected_range(second_start..two_stmts.len(), cx);
        });
        sql_view.update(cx, |v, cx| v.format_sql_buffer(window, cx));
        let partial = sql_view.read(cx).sql_text(cx);
        assert!(partial.starts_with("select 1;\n\nSELECT\n  a,\n  b\nFROM t\nWHERE x = 1;"));
    });
}

#[gpui::test]
fn pg_sql_editor_explain_and_analyze_with_production_and_dml_safety_guard(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (sql_view, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend,
            "conn-prof-shop-pg".into(),
            "Shop / commerce".into(),
            true,
            window,
            cx,
        )
    });

    let wait_settled = |vcx: &mut gpui::VisualTestContext, prev: u64| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| sql_view.read(cx).settled_response_count() <= prev)
            && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| sql_view.read(cx).settled_response_count() > prev));
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| sql_view.read(cx).settled_response_count() == 0)
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    // 1. Safe EXPLAIN (Estimate) runs immediately even on Production.
    let prev = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.explain_sql(ExplainMode::Estimate, window, cx));
    });
    wait_settled(vcx, prev);
    vcx.update(|_, cx| {
        let view = sql_view.read(cx);
        assert!(!view.has_pending_explain_confirm());
        let plan = view.last_explain_plan().expect("estimate plan must load");
        assert_eq!(plan.mode, ExplainMode::Estimate);
        assert!(plan.node_count >= 4);
        assert!(plan.execution_time_ms.is_none());
    });

    // 2. EXPLAIN ANALYZE on Production opens inline safety guard first.
    let settled_before = vcx.update(|_, cx| sql_view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| v.explain_sql(ExplainMode::Analyze, window, cx));
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(sql_view.read(cx).has_pending_explain_confirm());
        assert_eq!(sql_view.read(cx).settled_response_count(), settled_before);
    });

    // 3. Confirming ANALYZE executes EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON).
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| {
            v.confirm_pending_explain(ExplainMode::Analyze, window, cx)
        });
    });
    wait_settled(vcx, settled_before);
    vcx.update(|_, cx| {
        let view = sql_view.read(cx);
        assert!(!view.has_pending_explain_confirm());
        let plan = view.last_explain_plan().expect("analyze plan must load");
        assert_eq!(plan.mode, ExplainMode::Analyze);
        assert!(plan.execution_time_ms.is_some());
        assert!(plan.planning_time_ms.is_some());
        assert!(plan.root.exclusive_time_ms.is_some());
        sql_view.update(cx, |v, cx| {
            v.set_explain_view_mode(ExplainViewMode::Text, cx);
            v.set_explain_view_mode(ExplainViewMode::Json, cx);
            v.copy_explain_plan(cx);
        });
    });
}

#[gpui::test]
fn pg_sql_editor_adapts_completions_hover_and_diagnostics_to_connected_pg_version(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::backend::PgSchemaCatalog;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let (sql_view, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend,
            "conn-prof-shop-pg".into(),
            "Shop / commerce".into(),
            false,
            window,
            cx,
        )
    });

    // Wait for Mock PostgreSQL 16.4 catalog to load
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| sql_view.read(cx).schema_catalog().pg_major_version().is_none())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        let cat16 = sql_view.read(cx).schema_catalog();
        assert_eq!(cat16.pg_major_version(), Some(16));
        assert_eq!(cat16.version_badge().as_deref(), Some("PG 16.4"));

        // On PG 16.4: MERGE INTO is valid (0 diagnostics), EXPLAIN (MEMORY) warns (PG 17+)
        sql_view.update(cx, |v, cx| {
            v.set_sql_text(
                "MERGE INTO public.orders o USING public.customers c ON o.customer_id = c.id WHEN MATCHED THEN DO NOTHING;",
                window,
                cx,
            );
        });
        assert_eq!(sql_view.read(cx).diagnostic_count(), 0);

        sql_view.update(cx, |v, cx| {
            v.set_sql_text("EXPLAIN (ANALYZE, MEMORY) SELECT id FROM public.orders;", window, cx);
        });
        assert!(
            sql_view.read(cx).diagnostic_count() > 0,
            "PG 16.4 must warn on PG 17+ EXPLAIN (MEMORY)"
        );

        // Switching connected catalog to PG 14.12 immediately re-evaluates diagnostics!
        sql_view.update(cx, |v, cx| {
            v.set_sql_text(
                "MERGE INTO public.orders o USING public.customers c ON o.customer_id = c.id WHEN MATCHED THEN DO NOTHING;",
                window,
                cx,
            );
            v.apply_schema_catalog(
                PgSchemaCatalog {
                    server_version: Some("14.12".into()),
                    server_version_num: Some(140_012),
                    schemas: cat16.schemas.clone(),
                    relations: cat16.relations.clone(),
                    keywords: vec![],
                    functions: vec![],
                },
                cx,
            );
        });
        assert!(
            sql_view.read(cx).diagnostic_count() > 0,
            "switching to PG 14.12 must immediately warn on PG 15+ MERGE statement"
        );

        // Switching to PG 18.0 clears warnings on PG 17/18 features (MEMORY + uuidv7)
        sql_view.update(cx, |v, cx| {
            v.set_sql_text("EXPLAIN (ANALYZE, MEMORY) SELECT uuidv7();", window, cx);
            v.apply_schema_catalog(
                PgSchemaCatalog {
                    server_version: Some("18.0".into()),
                    server_version_num: Some(180_000),
                    schemas: cat16.schemas.clone(),
                    relations: cat16.relations.clone(),
                    keywords: cat16.keywords.clone(),
                    functions: cat16.functions.clone(),
                },
                cx,
            );
        });
        assert_eq!(
            sql_view.read(cx).diagnostic_count(),
            0,
            "PG 18.0 must accept EXPLAIN (MEMORY) and uuidv7() cleanly"
        );
    });
}

#[gpui::test]
fn pg_sql_editor_autocomplete_triggers_on_typing_space_tab_and_shortcuts(
    cx: &mut gpui::TestAppContext,
) {
    use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
    use gpui::{AppContext as _, EntityInputHandler as _};
    use gpui_component::Root;

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
    let mut wb_holder: Option<gpui::Entity<WorkbenchApp>> = None;
    let (_root, vcx) = cx.add_window_view(|window, cx| {
        let wb = cx.new(|cx| WorkbenchApp::new(backend, DemoScene::SqlEditor, window, cx));
        wb_holder = Some(wb.clone());
        Root::new(wb, window, cx)
    });
    let wb = wb_holder.unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| {
        wb.read(cx)
            .first_pg_sql_editor()
            .is_none_or(|ed| ed.read(cx).schema_catalog().relations.is_empty())
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    vcx.run_until_parked();
    let sql_view = vcx.update(|_, cx| wb.read(cx).first_pg_sql_editor().unwrap());

    // 1. Initial cursor starts on the SQL statement (line 2), NOT trapped inside the line 1 comment.
    vcx.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        let pos = ed.read(cx).cursor_position();
        assert!(
            pos.line >= 1,
            "initial cursor must land on the executable SQL statement rather than the header comment, got {pos:?}"
        );
    });

    // 1b. Typing `E` right before `SELECT` after a period-terminated comment (`-- ... 누르세요.\n|SELECT`)
    //     must immediately open `EXPLAIN` completions and insert `"EXPLAIN "` on Tab!
    vcx.update(|window, cx| {
        let live_sql = "-- SQL 쿼리를 입력하고 ⌘+Enter(현재 쿼리/선택) 또는 ⌘+Shift+Enter(전체 실행)를 누르세요.\nSELECT current_database() AS database, current_user AS user_name, version();";
        sql_view.update(cx, |v, cx| {
            v.set_sql_text(live_sql, window, cx);
            v.focus_editor(window, cx);
        });
        let select_start = live_sql.find("SELECT").unwrap();
        let ed = sql_view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            s.set_selected_range(select_start..select_start, cx);
        });
        window.draw(cx).clear(cx);
        ed.update(cx, |s, cx| {
            s.replace_text_in_range(None, "E", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        let menu = ed.read(cx).completion_menu_state();
        assert!(
            menu.open,
            "typing E before SELECT after a period-terminated comment must open completions"
        );
        assert_eq!(
            menu.items.first().map(|i| i.label.as_str()),
            Some("EXPLAIN"),
            "EXPLAIN must rank #1 when typing E before SELECT"
        );
    });
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        assert!(
            ed.read(cx).value().contains("\nEXPLAIN SELECT current_database()"),
            "accepting EXPLAIN immediately before SELECT must insert a separating space, got: {}",
            ed.read(cx).value()
        );
    });

    // 2. Manual trigger via `ctrl-space` on empty buffer opens curated statement starters (`SELECT` first).
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| {
            v.set_sql_text("", window, cx);
            v.focus_editor(window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("ctrl-space");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        let menu = ed.read(cx).completion_menu_state();
        assert!(menu.open, "ctrl-space must open completion menu");
        assert_eq!(
            menu.items.first().map(|i| i.label.as_str()),
            Some("SELECT"),
            "SELECT must rank #1 on empty buffer"
        );
    });

    // 3. Pressing `tab` accepts the selected completion item (`SELECT`).
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        assert_eq!(ed.read(cx).value().as_str(), "SELECT");
        assert!(!ed.read(cx).completion_menu_state().open);
    });

    // 4. Typing ` * f` puts `FROM` #1, `enter` accepts it, then typing space (` `) auto-opens table list!
    for ch in [" ", "*", " ", "f"] {
        vcx.update(|window, cx| {
            let ed = sql_view.read(cx).sql_editor_state();
            ed.update(cx, |s, cx| s.replace_text_in_range(None, ch, window, cx));
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
    }
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        let menu = ed.read(cx).completion_menu_state();
        assert!(menu.open, "typing `f` after `SELECT * ` must open completions");
        assert_eq!(menu.items.first().map(|i| i.label.as_str()), Some("FROM"));
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        assert_eq!(ed.read(cx).value().as_str(), "SELECT * FROM");
        ed.update(cx, |s, cx| s.replace_text_in_range(None, " ", window, cx));
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        let menu = ed.read(cx).completion_menu_state();
        assert!(
            menu.open,
            "typing space after `FROM` must automatically open relation completions"
        );
        assert!(
            menu.items.iter().any(|i| i.label == "orders"),
            "relation completions must include catalog tables"
        );
    });

    // 5. Typing `EXPLAIN (` auto-opens EXPLAIN options; `alt-space` also triggers completions manually.
    vcx.update(|window, cx| {
        sql_view.update(cx, |v, cx| {
            v.set_sql_text("EXPLAIN ", window, cx);
            v.focus_editor(window, cx);
        });
        let ed = sql_view.read(cx).sql_editor_state();
        let end = ed.read(cx).value().len();
        ed.update(cx, |s, cx| {
            s.set_selected_range(end..end, cx);
            s.replace_text_in_range(None, "(", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        let menu = ed.read(cx).completion_menu_state();
        assert!(menu.open, "typing `(` after EXPLAIN must open EXPLAIN options");
        assert_eq!(menu.items.first().map(|i| i.label.as_str()), Some("ANALYZE"));
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("alt-space");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let ed = sql_view.read(cx).sql_editor_state();
        assert!(
            ed.read(cx).completion_menu_state().open,
            "alt-space must manually reopen completions"
        );
    });
}

#[gpui::test]
fn pg_sql_editor_review_regressions_shortcuts_undo_confirm_and_stale_errors(
    cx: &mut gpui::TestAppContext,
) {
    struct ReviewRegressionBackend {
        inner: MockBackend,
        hold_release: Mutex<Option<Arc<tokio::sync::Notify>>>,
        cancelled_requests: Mutex<Vec<String>>,
        fail_catalog_disconnect: AtomicBool,
    }

    impl ReviewRegressionBackend {
        fn new() -> Self {
            Self {
                inner: MockBackend::new(),
                hold_release: Mutex::new(None),
                cancelled_requests: Mutex::new(Vec::new()),
                fail_catalog_disconnect: AtomicBool::new(false),
            }
        }
        fn set_hold(&self, release: Arc<tokio::sync::Notify>) {
            *self.hold_release.lock().unwrap() = Some(release);
        }
        fn clear_hold(&self) {
            *self.hold_release.lock().unwrap() = None;
        }
        fn cancelled_count(&self) -> usize {
            self.cancelled_requests.lock().unwrap().len()
        }
    }

    #[async_trait::async_trait]
    impl DbGateBackend for ReviewRegressionBackend {
        fn is_mock(&self) -> bool {
            false
        }
        async fn list_workspace_layout(&self) -> BackendResult<WorkspaceLayout> {
            self.inner.list_workspace_layout().await
        }
        async fn save_connection(&self, input: SaveConnectionInput) -> BackendResult<SavedProfile> {
            self.inner.save_connection(input).await
        }
        async fn delete_saved_connection(&self, profile_id: &str) -> BackendResult<()> {
            self.inner.delete_saved_connection(profile_id).await
        }
        async fn save_connection_folder(
            &self,
            input: SaveFolderInput,
        ) -> BackendResult<SavedFolder> {
            self.inner.save_connection_folder(input).await
        }
        async fn delete_connection_folder(
            &self,
            folder_id: &str,
        ) -> BackendResult<WorkspaceLayout> {
            self.inner.delete_connection_folder(folder_id).await
        }
        async fn reorder_connections(
            &self,
            input: ReorderConnectionsInput,
        ) -> BackendResult<WorkspaceLayout> {
            self.inner.reorder_connections(input).await
        }
        async fn set_profile_appearance(
            &self,
            profile_id: &str,
            appearance: ProfileAppearance,
        ) -> BackendResult<()> {
            self.inner
                .set_profile_appearance(profile_id, appearance)
                .await
        }
        async fn connect(
            &self,
            input: ConnectInput,
            label: Option<String>,
            appearance: Option<ProfileAppearance>,
        ) -> BackendResult<ConnectSession> {
            self.inner.connect(input, label, appearance).await
        }
        async fn test_connection(
            &self,
            input: ConnectInput,
            profile_id: Option<&str>,
        ) -> BackendResult<TestConnectionResponse> {
            self.inner.test_connection(input, profile_id).await
        }
        async fn connect_saved_connection(
            &self,
            profile_id: &str,
            secrets: Option<ConnectSecretsOverride>,
            database_override: Option<&str>,
        ) -> BackendResult<ConnectSession> {
            self.inner
                .connect_saved_connection(profile_id, secrets, database_override)
                .await
        }
        async fn disconnect(&self, connection_id: &str) -> BackendResult<()> {
            self.inner.disconnect(connection_id).await
        }
        async fn disconnect_all(&self) -> BackendResult<()> {
            self.inner.disconnect_all().await
        }
        async fn refresh(&self, connection_id: &str) -> BackendResult<RefreshResponse> {
            self.inner.refresh(connection_id).await
        }
        async fn switch_database(
            &self,
            connection_id: &str,
            database: &str,
        ) -> BackendResult<ConnectSession> {
            self.inner.switch_database(connection_id, database).await
        }
        async fn execute(&self, connection_id: &str, sql: &str) -> BackendResult<PgQueryResult> {
            self.inner.execute(connection_id, sql).await
        }
        async fn execute_script_in_database_with_request(
            &self,
            _connection_id: &str,
            _expected_database: Option<&str>,
            sql: &str,
            _request_id: Option<&str>,
        ) -> BackendResult<ScriptExecutionResult> {
            let hold = self.hold_release.lock().unwrap().clone();
            if let Some(notify) = hold {
                notify.notified().await;
            }
            let stmts = split_sql_statements(sql);
            let mut outcomes = Vec::new();
            let mut failed_index = None;
            let mut succeeded_count = 0usize;
            for stmt in &stmts {
                if stmt.text.contains("missing_tbl") {
                    failed_index = Some(stmt.index);
                    outcomes.push(StatementExecutionOutcome {
                        index: stmt.index,
                        sql: stmt.text.clone(),
                        preview: stmt.preview.clone(),
                        start_line: stmt.start_line,
                        end_line: stmt.end_line,
                        byte_start: stmt.range.start,
                        byte_end: stmt.range.end,
                        status: StatementExecutionStatus::Error,
                        result: None,
                        error: Some(CommandError::sql(
                            Some("42P01".into()),
                            "relation \"missing_tbl\" does not exist",
                        )),
                        error_position: Some(15),
                        elapsed_ms: 2,
                    });
                    break;
                }
                succeeded_count += 1;
                outcomes.push(StatementExecutionOutcome {
                    index: stmt.index,
                    sql: stmt.text.clone(),
                    preview: stmt.preview.clone(),
                    start_line: stmt.start_line,
                    end_line: stmt.end_line,
                    byte_start: stmt.range.start,
                    byte_end: stmt.range.end,
                    status: StatementExecutionStatus::Success,
                    result: Some(QueryResult {
                        columns: vec!["ok".into()],
                        rows: vec![vec![Some("1".into())]],
                        count: 1,
                        truncated: false,
                        truncation_reason: None,
                        statement_count: 1,
                    }),
                    error: None,
                    error_position: None,
                    elapsed_ms: 1,
                });
            }
            Ok(ScriptExecutionResult {
                statements: outcomes,
                total_elapsed_ms: 3,
                succeeded_count,
                failed_index,
                cancelled: false,
                disconnected: false,
            })
        }
        async fn cancel_pg_request(&self, _connection_id: &str, request_id: &str) -> bool {
            self.cancelled_requests
                .lock()
                .unwrap()
                .push(request_id.to_owned());
            true
        }
        async fn pg_schema_catalog_in_database(
            &self,
            _connection_id: &str,
            _expected_database: Option<&str>,
        ) -> BackendResult<dbgate_gpui::backend::PgSchemaCatalog> {
            if self.fail_catalog_disconnect.load(Ordering::Acquire) {
                return Err(CommandError::connection_closed(
                    None,
                    "연결이 종료되었습니다.",
                ));
            }
            Ok(dbgate_gpui::backend::PgSchemaCatalog::default())
        }
        async fn pg_get_ddl(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
        ) -> BackendResult<PgDdl> {
            self.inner.pg_get_ddl(connection_id, schema, table).await
        }
        async fn pg_load_table_data(
            &self,
            connection_id: &str,
            schema: &str,
            table: &str,
            opts: PgTableQueryOptions,
        ) -> BackendResult<PgTableData> {
            self.inner
                .pg_load_table_data(connection_id, schema, table, opts)
                .await
        }
        async fn pg_apply_table_changes(
            &self,
            connection_id: &str,
            input: PgTableChangesInput,
        ) -> BackendResult<PgApplyResult> {
            self.inner
                .pg_apply_table_changes(connection_id, input)
                .await
        }
        async fn redis_scan(
            &self,
            connection_id: &str,
            pattern: Option<&str>,
            cursor: Option<u64>,
            count: Option<usize>,
        ) -> BackendResult<RedisScanPage> {
            self.inner
                .redis_scan(connection_id, pattern, cursor, count)
                .await
        }
        async fn redis_get(
            &self,
            connection_id: &str,
            key: &str,
        ) -> BackendResult<RedisKeyDetail> {
            self.inner.redis_get(connection_id, key).await
        }
        async fn redis_mutate_key(
            &self,
            connection_id: &str,
            mutation: RedisKeyMutationInput,
        ) -> BackendResult<RedisKeyDetail> {
            self.inner.redis_mutate_key(connection_id, mutation).await
        }
        async fn redis_execute(
            &self,
            connection_id: &str,
            command: &str,
        ) -> BackendResult<RedisCommandOutput> {
            self.inner.redis_execute(connection_id, command).await
        }
        async fn redis_current_db(&self, connection_id: &str) -> BackendResult<i64> {
            self.inner.redis_current_db(connection_id).await
        }
    }

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let backend = Arc::new(ReviewRegressionBackend::new());
    let backend_dyn: Arc<dyn DbGateBackend> = backend.clone();
    let (view, vcx) = cx.add_window_view(|window, cx| {
        PgSqlEditorView::new(
            backend_dyn,
            "conn-pg-rev".into(),
            "Local PG / shop".into(),
            false,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    // CR8: EXPLAIN ANALYZE confirm opened on DELETE must clear when cursor moves to SELECT.
    vcx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |v, cx| {
            v.set_sql_text(
                "DELETE FROM public.orders WHERE id = 1;\nSELECT 2;",
                window,
                cx,
            );
            v.focus_editor(window, cx);
            v.jump_to_statement(0, window, cx);
            v.explain_sql(ExplainMode::Analyze, window, cx);
        });
        assert!(view.read(cx).has_pending_explain_confirm());
        view.update(cx, |v, cx| v.jump_to_statement(1, window, cx));
        window.draw(cx).clear(cx);
        assert!(
            !view.read(cx).has_pending_explain_confirm(),
            "moving cursor from DELETE to SELECT must invalidate pending EXPLAIN ANALYZE confirmation"
        );
    });

    // CR9 + CR10: Real keystroke `cmd-shift-f` formats SQL (not Find/Replace), keeps statement #2 active,
    // and supports `cmd-z` undo!
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_sql_text(
                "delete from public.orders where id=1;\nselect id, status from public.orders;",
                window,
                cx,
            );
            v.focus_editor(window, cx);
            v.jump_to_statement(1, window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.simulate_keystrokes("cmd-shift-f");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let text = view.read(cx).sql_text(cx);
        assert!(
            text.contains("DELETE\nFROM public.orders\nWHERE id = 1;"),
            "cmd-shift-f must format the SQL buffer instead of opening Find/Replace, got: {text:?}"
        );
        match view.read(cx).execution_target(cx) {
            SqlExecutionTarget::CurrentStatement { statement, .. } => {
                assert_eq!(
                    statement.index, 1,
                    "full-buffer format must preserve active statement #2 instead of jumping to #1 DELETE"
                );
            }
            other => panic!("expected CurrentStatement #2 after format, got {other:?}"),
        }
    });
    let undo_keystroke = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    vcx.simulate_keystrokes(undo_keystroke);
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            view.read(cx)
                .sql_text(cx)
                .starts_with("delete from public.orders"),
            "{undo_keystroke} must undo full-buffer SQL formatting"
        );
    });

    // CR10 + CR4: Real keystroke `cmd-.` invokes per-request backend cancel while a query is running.
    let slow_release = Arc::new(tokio::sync::Notify::new());
    backend.set_hold(Arc::clone(&slow_release));
    let before_settled = vcx.update(|_, cx| view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_sql_text("SELECT 1;", window, cx);
            v.focus_editor(window, cx);
            v.execute_sql(window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-.");
    vcx.run_until_parked();
    let cancel_deadline = Instant::now() + Duration::from_secs(3);
    while backend.cancelled_count() == 0 && Instant::now() < cancel_deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        backend.cancelled_count(),
        1,
        "real keystroke cmd-. must invoke per-request backend cancel during execution"
    );
    slow_release.notify_waiters();
    let done_deadline = Instant::now() + Duration::from_secs(3);
    while vcx.update(|_, cx| view.read(cx).settled_response_count() == before_settled)
        && Instant::now() < done_deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    // CR13: Editing SQL while a failing query is in flight must NOT attach stale error markers to the new SQL.
    backend.clear_hold();
    let err_release = Arc::new(tokio::sync::Notify::new());
    backend.set_hold(Arc::clone(&err_release));
    let before_err_settled = vcx.update(|_, cx| view.read(cx).settled_response_count());
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_sql_text("SELECT * FROM missing_tbl;", window, cx);
            v.focus_editor(window, cx);
            v.execute_sql(window, cx);
        });
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        let ed = view.read(cx).sql_editor_state();
        ed.update(cx, |s, cx| {
            s.replace_all("SELECT 42;", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    err_release.notify_waiters();
    let err_deadline = Instant::now() + Duration::from_secs(3);
    while vcx.update(|_, cx| view.read(cx).settled_response_count() == before_err_settled)
        && Instant::now() < err_deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert_eq!(
            view.read(cx).error_location(),
            None,
            "delayed error response must NOT attach stale byte range onto modified buffer"
        );
        assert_eq!(
            view.read(cx).diagnostic_count(),
            0,
            "valid modified SQL `SELECT 42;` must have 0 diagnostics after stale error settles"
        );
    });

    // CR12: Disconnecting error during `refresh_schema_catalog` must emit `BackendError` (never swallowed).
    let emitted_disconnect = Arc::new(AtomicBool::new(false));
    let emitted_flag = Arc::clone(&emitted_disconnect);
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &dbgate_gpui::ui::pg_sql_editor::PgSqlEditorEvent, _| {
            if let dbgate_gpui::ui::pg_sql_editor::PgSqlEditorEvent::BackendError { error, .. } =
                event
                && error.disconnected
            {
                emitted_flag.store(true, Ordering::Release);
            }
        })
    });
    backend.fail_catalog_disconnect.store(true, Ordering::Release);
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.refresh_schema_catalog(cx));
    });
    let disc_deadline = Instant::now() + Duration::from_secs(3);
    while !emitted_disconnect.load(Ordering::Acquire) && Instant::now() < disc_deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        emitted_disconnect.load(Ordering::Acquire),
        "disconnect error during schema catalog refresh must emit BackendError"
    );
}

#[gpui::test]
fn connect_modal_blocks_background_sql_execution_and_running_sql_blocks_tab_close_and_disconnect(
    cx: &mut gpui::TestAppContext,
) {
    use crate::harness::{AsyncGate, TestBackendHarness};
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
    });

    let harness = Arc::new(TestBackendHarness::new());
    let backend: Arc<dyn DbGateBackend> = harness.clone();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        WorkbenchApp::new(backend, DemoScene::SqlEditor, window, cx)
    });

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
    let executed_before = harness.executed_sql.lock().unwrap().len();

    // Open ConnectModal via Cmd+N and verify background SQL tab does NOT execute on Cmd+Enter.
    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| wb.read(cx).connect_modal().is_some()),
        "Cmd+N must open connect modal"
    );
    let modal_id = vcx.update(|_, cx| wb.read(cx).connect_modal().unwrap().entity_id());

    // Pressing Cmd+N again while modal is open must NOT replace the existing modal.
    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| wb.read(cx).connect_modal().unwrap().entity_id()),
        modal_id,
        "Cmd+N while ConnectModal is open must keep the existing modal"
    );

    // Pressing Cmd+Enter while ConnectModal is open must NOT execute SQL in the background tab.
    vcx.simulate_keystrokes("cmd-enter");
    vcx.run_until_parked();
    std::thread::sleep(Duration::from_millis(30));
    vcx.run_until_parked();
    assert_eq!(
        harness.executed_sql.lock().unwrap().len(),
        executed_before,
        "Cmd+Enter must not execute background SQL while ConnectModal is open"
    );

    // Close ConnectModal via Escape.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| wb.read(cx).connect_modal().is_none()));

    // DUP-2: While a SQL query is running, tab close and disconnect must be blocked.
    let gate = AsyncGate::new();
    *harness.sql_gate.lock().unwrap() = Some(gate.clone());
    vcx.update(|window, cx| {
        sql_ed.update(cx, |ed, cx| {
            ed.set_sql_and_run("INSERT INTO t VALUES (1)", window, cx)
        });
    });
    gate.wait_until_entered(vcx);

    let active_tab_id = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            let deferred = app.request_close_tab(&active_tab_id, cx);
            assert!(!deferred);
        });
    });
    assert!(
        vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(active_tab_id.as_str())),
        "running SQL tab must not be closed while query is in flight"
    );

    vcx.update(|_, cx| {
        wb.update(cx, |app, cx| {
            let deferred = app.request_disconnect_session("conn-prof-shop-pg", cx);
            assert!(!deferred);
        });
    });
    assert!(
        vcx.update(|_, cx| wb.read(cx).session_count() > 0),
        "disconnect must be blocked while a SQL query is running on that connection"
    );

    gate.release();
    gate.wait_until_completed(vcx);
}

#[gpui::test]
fn pg_grid_row_delete_commits_other_row_edit_and_confirms_modified_new_row(
    cx: &mut gpui::TestAppContext,
) {
    use crate::harness::TestBackendHarness;
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};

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
            .is_none_or(|g| g.read(cx).is_loading() || g.read(cx).settled_load_count() == 0)
    }) && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    let grid = vcx.update(|_, cx| wb.read(cx).first_pg_grid().unwrap());

    // Begin editing row 0, then toggle delete on row 1: row 0's edit MUST be committed, not lost!
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.begin_edit_cell(0, 3, window, cx);
            g.set_inline_edit_text("shipping", window, cx);
            g.toggle_row_delete_at(1, window, cx);
        });
    });
    let changes = vcx.update(|_, cx| grid.read(cx).build_pending_changes_preview(cx));
    assert_eq!(
        changes.updates.len(),
        1,
        "inline edit on row 0 must be committed before toggling delete on row 1"
    );
    assert_eq!(changes.deletes.len(), 1);
    assert!(
        !changes.primary_key_columns.is_empty(),
        "primary_key_columns must be populated for PK tables"
    );

    // Add a new staged insert row, modify it, then try to delete it via toggle_row_delete_at:
    // MUST open the cancel-insert confirmation dialog instead of silently dropping it.
    vcx.update(|window, cx| {
        grid.update(cx, |g, cx| {
            g.add_staged_insert(window, cx);
            g.set_inline_edit_text("unsaved-new-row-data", window, cx);
            g.toggle_row_delete_at(0, window, cx);
        });
    });
    assert!(
        vcx.update(|_, cx| grid.read(cx).is_cancel_insert_dialog_open()),
        "deleting a modified staged insert row via toggle_row_delete must require confirmation"
    );
}

#[gpui::test]
fn redis_collection_editor_preserves_tabs_newlines_and_blocks_binary_row_mutation(
    cx: &mut gpui::TestAppContext,
) {
    use crate::harness::TestBackendHarness;
    use dbgate_gpui::backend::{RedisKeyDetail, RedisKeyType, RedisValuePayload};
    use dbgate_gpui::tokio_bridge::TokioBridge;
    use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};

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

    let _tab = vcx.update(|window, cx| {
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

    // R3-CR4: Tabs, newlines, and leading/trailing spaces in Hash field & value must be preserved.
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_collection_draft_inputs(Some(" f\tg "), Some("a\nb\tc"), window, cx);
        });
    });
    assert_eq!(
        vcx.update(|_, cx| view.read(cx).collection_draft_inputs(cx)),
        (" f\tg ".into(), "a\nb\tc".into())
    );
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.submit_hash_save(window, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| view.read(cx).is_mutating() || view.read(cx).is_loading_detail())
        && Instant::now() < deadline
    {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    let stored_detail = vcx.update(|_, cx| view.read(cx).key_detail().cloned().unwrap());
    match stored_detail.payload {
        RedisValuePayload::Hash(pairs) => {
            assert!(
                pairs.iter().any(|(f, v)| f == " f\tg " && v == "a\nb\tc"),
                "Hash field/value must preserve leading/trailing spaces, tabs, and newlines: {pairs:?}"
            );
        }
        other => panic!("expected Hash payload, got {other:?}"),
    }

    // R3-CR5: Binary row in a Hash cannot be opened for edit or deleted via display string.
    *harness.redis_mutate_preview_override_next.lock().unwrap() = Some(RedisKeyDetail {
        key: "session:user:1042".into(),
        exists: true,
        key_type: RedisKeyType::Hash,
        ttl_seconds: Some(120),
        total_length: 1,
        truncated: false,
        truncation_reason: None,
        payload: RedisValuePayload::Hash(vec![(
            "<binary 1 bytes> ff".into(),
            "<binary 2 bytes> fe ff".into(),
        )]),
        row_is_binary: vec![true],
        elapsed_ms: 1,
    });
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.apply_ttl("session:user:1042".into(), 120, window, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while vcx.update(|_, cx| view.read(cx).is_mutating()) && Instant::now() < deadline {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.begin_edit_hash_field(
                "<binary 1 bytes> ff".into(),
                "<binary 2 bytes> fe ff".into(),
                window,
                cx,
            );
        });
    });
    assert!(
        vcx.update(|_, cx| view.read(cx).editing_hash_field().is_none()),
        "binary hash row must be blocked from inline editing"
    );
}
