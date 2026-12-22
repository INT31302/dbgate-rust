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
use gpui_component_assets::Assets;
use std::sync::Arc;

fn main() {
    let demo_scene = DemoScene::from_args();
    let app = Application::new().with_assets(Assets);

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
            titlebar: Some(TitleBar::title_bar_options()),
            window_min_size: Some(size(px(960.), px(620.))),
            ..Default::default()
        };

        cx.spawn(async move |cx| {
            cx.open_window(options, |window, cx| {
                let workbench = cx.new(|cx| WorkbenchApp::new(backend, demo_scene, window, cx));
                cx.new(|cx| Root::new(workbench, window, cx))
            })?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::backend::mock::{MockBackend, ORDERS_ROW_COUNT, REDIS_GENERATED_KEY_COUNT};
    use super::backend::{
        DbGateBackend, PgCellEditValue, PgSortDirection, PgTableChanges, PgTableQueryOptions,
        RedisKeyType, RedisMutation, RedisValuePayload,
    };
    use std::collections::BTreeMap;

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
}
