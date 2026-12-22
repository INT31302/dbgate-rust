mod backend;
mod theme;
mod tokio_bridge;
mod ui;

use crate::backend::DbGateBackend;
use crate::backend::mock::MockBackend;
use crate::tokio_bridge::TokioBridge;
use crate::ui::{DemoScene, WorkbenchApp};
use gpui::*;
use gpui_component::{Root, TitleBar};
use gpui_kit_assets::Assets;
use std::sync::Arc;

fn main() {
    dbgate_core::init_crypto_provider();
    let demo_scene = DemoScene::from_args();
    let app = gpui_platform::application().with_assets(Assets);

    app.run(move |cx| {
        gpui_component::init(cx);
        TokioBridge::init(cx);
        cx.activate(true);

        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let window_bounds = WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1440.), px(900.)),
            cx,
        ));
        let options = WindowOptions {
            window_bounds: Some(window_bounds),
            window_min_size: Some(size(px(960.), px(620.))),
            ..TitleBar::window_options()
        };

        cx.spawn(async move |cx| {
            cx.open_window(options, move |window, cx| {
                let workbench = cx.new(|cx| WorkbenchApp::new(backend, demo_scene, window, cx));
                cx.new(|cx| Root::new(workbench, window, cx))
            })
            .await?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::backend::mock::{MockBackend, ORDERS_ROW_COUNT, REDIS_GENERATED_KEY_COUNT};
    use super::backend::{
        DbGateBackend, EngineKind, PgCellEditValue, PgSortDirection, PgTableChanges,
        PgTableQueryOptions, RedisKeyType, RedisMutation, RedisValuePayload,
    };
    use super::ui::pg_data_grid::{
        build_effective_updates, compute_dirty_change_count, next_staged_insert_id,
    };
    use super::ui::workbench::pick_connection_for_engine;
    use std::collections::{BTreeMap, HashSet};

    #[tokio::test]
    async fn mock_backend_serves_50k_rows_filter_sort_and_apply_changes() {
        let backend = MockBackend::new();
        let full = backend
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions::default(),
            )
            .await
            .expect("load 50k orders");
        assert_eq!(full.rows.len(), ORDERS_ROW_COUNT);
        assert_eq!(full.total_rows, ORDERS_ROW_COUNT);

        // Sort ascending by amount_krw across 50k rows
        let sorted = backend
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions {
                    limit: Some(50),
                    quick_filter: None,
                    sort_column: Some("amount_krw".into()),
                    sort_direction: Some(PgSortDirection::Asc),
                },
            )
            .await
            .expect("sort 50k orders");
        let amounts: Vec<i64> = sorted
            .rows
            .iter()
            .map(|r| r.cells[4].as_deref().unwrap().parse::<i64>().unwrap())
            .collect();
        assert!(amounts.windows(2).all(|w| w[0] <= w[1]));

        // Apply inline cell edit + verify persistence
        let mut updates = BTreeMap::new();
        let mut row_edits = BTreeMap::new();
        row_edits.insert(3usize, PgCellEditValue::Value("delivered".into()));
        row_edits.insert(7usize, PgCellEditValue::Value("한글 메모 저장 확인".into()));
        updates.insert("90421".to_string(), row_edits);

        let res = backend
            .pg_apply_table_changes(
                "conn-prof-shop-pg",
                PgTableChanges {
                    schema: "public".into(),
                    name: "orders".into(),
                    updates,
                    inserts: vec![],
                    deletes: vec![],
                },
            )
            .await
            .expect("apply changes");
        assert_eq!(res.updated, 2);

        let filtered = backend
            .pg_load_table_data(
                "conn-prof-shop-pg",
                "public",
                "orders",
                PgTableQueryOptions {
                    limit: Some(10),
                    quick_filter: Some("한글 메모 저장".into()),
                    sort_column: None,
                    sort_direction: None,
                },
            )
            .await
            .expect("filter Korean edit");
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(filtered.rows[0].row_id, "90421");
        assert_eq!(filtered.rows[0].cells[3].as_deref(), Some("delivered"));
    }

    #[tokio::test]
    async fn mock_backend_handles_redis_types_and_mutations() {
        let backend = MockBackend::new();
        let scan = backend
            .redis_scan("conn-prof-cache-redis", "*", None)
            .await
            .expect("scan keys");
        assert!(scan.keys.len() > REDIS_GENERATED_KEY_COUNT / 2);

        let hash_only = backend
            .redis_scan("conn-prof-cache-redis", "session:*", Some(RedisKeyType::Hash))
            .await
            .expect("scan hash keys");
        assert!(!hash_only.keys.is_empty());

        let updated = backend
            .redis_mutate_key(
                "conn-prof-cache-redis",
                RedisMutation::HashSet {
                    key: "session:user:1042".into(),
                    field: "theme".into(),
                    value: "native-gpui".into(),
                    original_field: None,
                },
            )
            .await
            .expect("hset");
        match updated.payload {
            RedisValuePayload::Hash(pairs) => {
                assert!(pairs.iter().any(|(f, v)| f == "theme" && v == "native-gpui"));
            }
            _ => panic!("expected Hash payload"),
        }
    }

    #[test]
    fn dirty_changes_exclude_deleted_rows_and_insert_ids_are_monotonic() {
        let mut updates: BTreeMap<String, BTreeMap<usize, PgCellEditValue>> = BTreeMap::new();
        updates
            .entry("90421".into())
            .or_default()
            .insert(3, PgCellEditValue::Value("delivered".into()));
        updates
            .entry("90421".into())
            .or_default()
            .insert(7, PgCellEditValue::Null);
        updates
            .entry("90420".into())
            .or_default()
            .insert(4, PgCellEditValue::Value("77000".into()));

        let mut deletes = HashSet::new();
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 4);

        // Staging row 90421 for deletion excludes its 2 cell edits from both count and payload.
        deletes.insert("90421".to_string());
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 3);
        let effective = build_effective_updates(&updates, &deletes);
        assert!(!effective.contains_key("90421"));
        assert_eq!(effective.len(), 1);
        assert!(effective.contains_key("90420"));

        // Un-deleting row 90421 restores its 2 staged cell edits.
        deletes.remove("90421");
        assert_eq!(compute_dirty_change_count(&updates, &deletes, 1), 4);

        // Monotonic temp IDs never collide even after removing earlier staged inserts.
        let mut seq = 1usize;
        let id1 = next_staged_insert_id(&mut seq);
        let id2 = next_staged_insert_id(&mut seq);
        let id3 = next_staged_insert_id(&mut seq);
        assert_eq!(id1, "new-1");
        assert_eq!(id2, "new-2");
        assert_eq!(id3, "new-3");
    }

    #[tokio::test]
    async fn pick_connection_prefers_active_then_falls_back_by_engine() {
        let backend = MockBackend::new();
        let pg_prod = backend.connect_profile("prof-shop-pg").await.unwrap();
        let pg_dev = backend.connect_profile("prof-dev-pg").await.unwrap();
        let redis_prod = backend.connect_profile("prof-cache-redis").await.unwrap();
        let sessions = vec![pg_prod, pg_dev, redis_prod];

        // Active Postgres connection wins when requesting Postgres.
        assert_eq!(
            pick_connection_for_engine(&sessions, Some("conn-prof-dev-pg"), EngineKind::Postgres)
                .as_deref(),
            Some("conn-prof-dev-pg")
        );
        // Active Redis connection falls back to first Postgres session when requesting Postgres.
        assert_eq!(
            pick_connection_for_engine(
                &sessions,
                Some("conn-prof-cache-redis"),
                EngineKind::Postgres
            )
            .as_deref(),
            Some("conn-prof-shop-pg")
        );
        // Requesting Redis when active is Postgres falls back to first Redis session.
        assert_eq!(
            pick_connection_for_engine(&sessions, Some("conn-prof-shop-pg"), EngineKind::Redis)
                .as_deref(),
            Some("conn-prof-cache-redis")
        );
        // Empty session list returns None rather than a hardcoded dead ID.
        assert_eq!(pick_connection_for_engine(&[], None, EngineKind::Postgres), None);
        assert_eq!(pick_connection_for_engine(&[], None, EngineKind::Redis), None);
    }

    #[test]
    fn sidebar_partition_includes_root_and_orphan_profiles() {
        use super::backend::{SavedFolder, SavedProfile};
        use super::ui::sidebar::partition_profiles_by_folder;

        let folders = vec![SavedFolder {
            id: "folder-prod".into(),
            name: "운영".into(),
            collapsed: false,
            sort_order: 0,
        }];
        let make_profile = |id: &str, folder_id: Option<&str>| SavedProfile {
            id: id.into(),
            name: id.into(),
            engine: EngineKind::Postgres,
            host: "127.0.0.1".into(),
            port: 5432,
            database: Some("postgres".into()),
            db: None,
            user: Some("postgres".into()),
            folder_id: folder_id.map(str::to_owned),
            ssh_tunnel: false,
            is_production: false,
            accent_hex: 0x52a8ff,
        };
        let profiles = vec![
            make_profile("root-pg", None),
            make_profile("prod-pg", Some("folder-prod")),
            make_profile("orphan-pg", Some("deleted-folder")),
        ];

        let (root, grouped) = partition_profiles_by_folder(&folders, &profiles);
        let root_ids: Vec<&str> = root.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(root_ids, vec!["root-pg", "orphan-pg"]);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].0.id, "folder-prod");
        let prod_ids: Vec<&str> = grouped[0].1.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(prod_ids, vec!["prod-pg"]);
    }

    #[gpui::test]
    fn korean_ime_replace_and_mark_text_in_range_preserves_utf16_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::ui::pg_sql_editor::{DEFAULT_SQL_QUERY, run_korean_ime_sequence};
        use gpui::{AppContext as _, Render};
        use gpui_component::input::EditorState;

        struct ProbeHarness {
            editor: gpui::Entity<EditorState>,
        }
        impl Render for ProbeHarness {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::div()
            }
        }

        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("sql")
                    .line_number(true)
                    .soft_wrap(false)
                    .default_value(DEFAULT_SQL_QUERY)
            });
            ProbeHarness { editor }
        });

        let result = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.editor
                    .update(cx, |editor, cx| run_korean_ime_sequence(editor, window, cx))
            })
        });

        assert!(
            result.inserted_ok,
            "Korean IME commit must append exact Hangul text; summary={}",
            result.summary
        );
        assert!(
            !result.sel_overshoot_bug,
            "gpui-base 1.1.0 replace_and_mark_text_in_range must not overshoot marked_range.end (marked1={:?}, sel1={:?}, marked2={:?}, sel2={:?})",
            result.marked_1,
            result.sel_1,
            result.marked_2,
            result.sel_2
        );
        assert_eq!(result.marked_1, result.sel_1);
        assert_eq!(result.marked_2, result.sel_2);
        assert!(result.marked_2.is_some());
        assert_eq!(result.final_marked, None);
    }

    #[gpui::test]
    fn pg_data_grid_uses_cell_selectable_data_table(cx: &mut gpui::TestAppContext) {
        use super::tokio_bridge::TokioBridge;
        use super::ui::pg_data_grid::PgDataGridView;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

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

        // Wait for the TokioBridge load task to deliver all 50,000 rows cleanly before teardown.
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
        assert!(
            !row_header,
            "DataTable hides built-in row_header in favor of custom row action column"
        );
        assert_eq!(shown_rows, ORDERS_ROW_COUNT);
        assert_eq!(selected_cell, Some((0, 1)));
    }

    #[gpui::test]
    fn sidebar_renders_root_and_folder_profiles_headlessly(cx: &mut gpui::TestAppContext) {
        use super::backend::{SavedFolder, SavedProfile};
        use super::ui::sidebar::ConnectionSidebar;

        cx.update(gpui_component::init);
        let (sb, vcx) = cx.add_window_view(ConnectionSidebar::new);
        vcx.update(|_window, cx| {
            sb.update(cx, |sb, cx| {
                sb.set_layout(
                    vec![SavedFolder {
                        id: "f1".into(),
                        name: "운영".into(),
                        collapsed: false,
                        sort_order: 0,
                    }],
                    vec![
                        SavedProfile {
                            id: "root-p".into(),
                            name: "Root Postgres".into(),
                            engine: EngineKind::Postgres,
                            host: "localhost".into(),
                            port: 5432,
                            database: Some("app".into()),
                            db: None,
                            user: Some("postgres".into()),
                            folder_id: None,
                            ssh_tunnel: false,
                            is_production: false,
                            accent_hex: 0x52a8ff,
                        },
                        SavedProfile {
                            id: "folder-p".into(),
                            name: "Prod Redis".into(),
                            engine: EngineKind::Redis,
                            host: "redis.internal".into(),
                            port: 6379,
                            database: None,
                            db: Some(0),
                            user: None,
                            folder_id: Some("f1".into()),
                            ssh_tunnel: false,
                            is_production: true,
                            accent_hex: 0xff846e,
                        },
                    ],
                    cx,
                );
            });
        });
        vcx.run_until_parked();
    }
}
