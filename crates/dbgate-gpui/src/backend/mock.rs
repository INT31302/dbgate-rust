use super::*;
use anyhow::{anyhow, bail};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

pub const ORDERS_ROW_COUNT: usize = 50_000;
pub const REDIS_GENERATED_KEY_COUNT: usize = 1_200;

struct MockTableStore {
    kind: String,
    editable: bool,
    columns: Vec<PgColumnMeta>,
    rows: Vec<PgDataRow>,
    ddl: String,
}

#[derive(Clone)]
struct MockRedisEntry {
    key_type: RedisKeyType,
    ttl_seconds: Option<i64>,
    payload: RedisValuePayload,
}

struct MockState {
    folders: Vec<SavedFolder>,
    profiles: Vec<SavedProfile>,
    pg_tables: HashMap<(String, String), MockTableStore>,
    redis_keys: Vec<String>,
    redis_store: HashMap<String, MockRedisEntry>,
    active_dbs: HashMap<String, String>,
    next_insert_id: i64,
}

pub struct MockBackend {
    state: Arc<RwLock<MockState>>,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBackend {
    pub fn new() -> Self {
        let folders = vec![
            SavedFolder {
                id: "folder-prod".into(),
                name: "운영".into(),
                collapsed: false,
                sort_order: 0,
            },
            SavedFolder {
                id: "folder-dev".into(),
                name: "개발".into(),
                collapsed: false,
                sort_order: 1,
            },
        ];

        let profiles = vec![
            SavedProfile {
                id: "prof-shop-pg".into(),
                name: "Shop".into(),
                engine: EngineKind::Postgres,
                host: "shop-db.prod.internal".into(),
                port: 5432,
                database: Some("commerce".into()),
                db: None,
                user: Some("commerce_admin".into()),
                folder_id: Some("folder-prod".into()),
                ssh_tunnel: true,
                is_production: true,
                accent_hex: 0x52a8ff,
            },
            SavedProfile {
                id: "prof-cache-redis".into(),
                name: "Cache".into(),
                engine: EngineKind::Redis,
                host: "cache.prod.internal".into(),
                port: 6379,
                database: None,
                db: Some(0),
                user: None,
                folder_id: Some("folder-prod".into()),
                ssh_tunnel: true,
                is_production: true,
                accent_hex: 0xff846e,
            },
            SavedProfile {
                id: "prof-dev-pg".into(),
                name: "Analytics".into(),
                engine: EngineKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: Some("warehouse".into()),
                db: None,
                user: Some("postgres".into()),
                folder_id: Some("folder-dev".into()),
                ssh_tunnel: false,
                is_production: false,
                accent_hex: 0x67d29f,
            },
            SavedProfile {
                id: "prof-dev-redis".into(),
                name: "Local Redis".into(),
                engine: EngineKind::Redis,
                host: "127.0.0.1".into(),
                port: 6379,
                database: None,
                db: Some(1),
                user: None,
                folder_id: Some("folder-dev".into()),
                ssh_tunnel: false,
                is_production: false,
                accent_hex: 0xe6a85c,
            },
        ];

        let mut pg_tables = HashMap::new();
        pg_tables.insert(("public".into(), "orders".into()), build_orders_table());
        pg_tables.insert(
            ("public".into(), "customers".into()),
            build_customers_table(),
        );
        pg_tables.insert(
            ("public".into(), "order_items".into()),
            build_order_items_table(),
        );
        pg_tables.insert(("public".into(), "payments".into()), build_payments_table());
        pg_tables.insert(("public".into(), "products".into()), build_products_table());
        pg_tables.insert(
            ("public".into(), "shipments".into()),
            build_shipments_table(),
        );
        pg_tables.insert(
            ("public".into(), "v_daily_sales".into()),
            build_daily_sales_view(),
        );
        pg_tables.insert(
            ("analytics".into(), "cohort_retention".into()),
            build_cohort_table(),
        );

        let (redis_keys, redis_store) = build_redis_store();

        let mut active_dbs = HashMap::new();
        active_dbs.insert("conn-prof-shop-pg".into(), "commerce".into());
        active_dbs.insert("conn-prof-cache-redis".into(), "0".into());
        active_dbs.insert("conn-prof-dev-pg".into(), "warehouse".into());
        active_dbs.insert("conn-prof-dev-redis".into(), "1".into());

        Self {
            state: Arc::new(RwLock::new(MockState {
                folders,
                profiles,
                pg_tables,
                redis_keys,
                redis_store,
                active_dbs,
                next_insert_id: 90_422,
            })),
        }
    }

    fn relations_for_state(state: &MockState) -> Vec<PgRelation> {
        let order = [
            ("public", "orders"),
            ("public", "order_items"),
            ("public", "customers"),
            ("public", "payments"),
            ("public", "products"),
            ("public", "shipments"),
            ("public", "v_daily_sales"),
            ("analytics", "cohort_retention"),
        ];
        order
            .into_iter()
            .filter_map(|(schema, name)| {
                let tbl = state.pg_tables.get(&(schema.into(), name.into()))?;
                Some(PgRelation {
                    schema: schema.into(),
                    name: name.into(),
                    kind: tbl.kind.clone(),
                    estimated_rows: tbl.rows.len() as u64,
                })
            })
            .collect()
    }

    fn redis_entries(state: &MockState) -> Vec<RedisKeyEntry> {
        state
            .redis_keys
            .iter()
            .filter_map(|key| {
                let entry = state.redis_store.get(key)?;
                Some(RedisKeyEntry {
                    key: key.clone(),
                    key_type: entry.key_type,
                    ttl_seconds: entry.ttl_seconds,
                })
            })
            .collect()
    }
}

fn build_orders_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "order_no".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "customer_id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: true,
            editable: true,
        },
        PgColumnMeta {
            name: "status".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "amount_krw".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "payment_method".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "metadata".into(),
            type_name: "jsonb".into(),
            nullable: true,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "memo".into(),
            type_name: "text".into(),
            nullable: true,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "created_at".into(),
            type_name: "timestamptz".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];

    type SeedOrder<'a> = (
        i64,
        &'a str,
        i64,
        &'a str,
        i64,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
    );
    // Seed top 12 rows matching DbGate.rs screenshot, then generate up to 50,000 rows.
    let seeded: &[SeedOrder<'_>] = &[
        (
            90421,
            "ORD-20261222-0421",
            1042,
            "paid",
            128000,
            "card",
            Some(r#"{"channel":"ios","tier":"vip"}"#),
            Some("문 앞 배송 요청"),
            "2026-12-22 14:18:09+09",
        ),
        (
            90420,
            "ORD-20261222-0420",
            2188,
            "shipping",
            64500,
            "kakao_pay",
            Some(r#"{"channel":"web","coupon":"WINTER10"}"#),
            None,
            "2026-12-22 14:12:41+09",
        ),
        (
            90419,
            "ORD-20261222-0419",
            1042,
            "delivered",
            319000,
            "card",
            Some(r#"{"channel":"ios","gift":true}"#),
            Some("선물 포장 포함"),
            "2026-12-22 13:55:17+09",
        ),
        (
            90418,
            "ORD-20261222-0418",
            3891,
            "paid",
            42000,
            "naver_pay",
            None,
            Some("부재 시 경비실"),
            "2026-12-22 13:47:02+09",
        ),
        (
            90417,
            "ORD-20261222-0417",
            1755,
            "pending",
            89000,
            "bank_transfer",
            Some(r#"{"channel":"android","retry":1}"#),
            None,
            "2026-12-22 13:34:28+09",
        ),
        (
            90416,
            "ORD-20261222-0416",
            4210,
            "delivered",
            215000,
            "card",
            Some(r#"{"channel":"web"}"#),
            Some("빠른 배송 감사합니다"),
            "2026-12-22 13:19:53+09",
        ),
        (
            90415,
            "ORD-20261222-0415",
            2904,
            "refunded",
            53000,
            "toss_pay",
            Some(r#"{"refund_reason":"size_mismatch"}"#),
            Some("사이즈 교환 후 환불"),
            "2026-12-22 12:58:11+09",
        ),
        (
            90414,
            "ORD-20261222-0414",
            1320,
            "delivered",
            174000,
            "card",
            Some(r#"{"channel":"ios"}"#),
            None,
            "2026-12-22 12:44:36+09",
        ),
        (
            90413,
            "ORD-20261222-0413",
            5109,
            "paid",
            98500,
            "apple_pay",
            Some(r#"{"channel":"ios","express":true}"#),
            Some("새벽 배송 희망"),
            "2026-12-22 12:31:05+09",
        ),
        (
            90412,
            "ORD-20261222-0412",
            2188,
            "delivered",
            412000,
            "card",
            Some(r#"{"channel":"web","vip_discount":0.15}"#),
            None,
            "2026-12-22 12:10:49+09",
        ),
        (
            90411,
            "ORD-20261222-0411",
            3402,
            "shipping",
            76000,
            "kakao_pay",
            None,
            Some("도착 전 연락 부탁드립니다"),
            "2026-12-22 11:52:20+09",
        ),
        (
            90410,
            "ORD-20261222-0410",
            1890,
            "delivered",
            159000,
            "card",
            Some(r#"{"channel":"android"}"#),
            None,
            "2026-12-22 11:39:14+09",
        ),
    ];

    let statuses = ["paid", "shipping", "delivered", "pending", "refunded"];
    let methods = [
        "card",
        "kakao_pay",
        "naver_pay",
        "bank_transfer",
        "toss_pay",
        "apple_pay",
    ];
    let channels = ["ios", "android", "web", "pos"];
    let memos = [
        Some("문 앞 배송 요청"),
        None,
        Some("부재 시 경비실 보관"),
        None,
        Some("선물 포장 요청"),
        Some("Express shipping requested"),
        None,
    ];

    let mut rows = Vec::with_capacity(ORDERS_ROW_COUNT);
    for (id, order_no, cid, status, amount, method, meta, memo, created) in seeded {
        rows.push(PgDataRow {
            row_id: id.to_string(),
            cells: vec![
                Some(id.to_string()),
                Some((*order_no).into()),
                Some(cid.to_string()),
                Some((*status).into()),
                Some(amount.to_string()),
                Some((*method).into()),
                meta.map(str::to_owned),
                memo.map(str::to_owned),
                Some((*created).into()),
            ],
        });
    }

    for i in seeded.len()..ORDERS_ROW_COUNT {
        let id = 90421_i64 - i as i64;
        let cid = 1000 + ((i * 7919 + 42) % 8500) as i64;
        let status = statuses[(i * 7 + 3) % statuses.len()];
        let amount = 12_000 + ((i * 13_337) % 485_000) as i64;
        let amount = (amount / 500) * 500;
        let method = methods[(i * 5 + 1) % methods.len()];
        let day = 22 - (i / 2500).min(21);
        let hour = (23 - ((i / 100) % 24)) as u32;
        let minute = (59 - ((i / 2) % 60)) as u32;
        let second = (59 - (i % 60)) as u32;
        let meta = if i % 6 == 0 {
            None
        } else {
            Some(format!(
                r#"{{"channel":"{}","batch":{}}}"#,
                channels[i % channels.len()],
                i % 97
            ))
        };
        let memo = memos[i % memos.len()].map(str::to_owned);
        rows.push(PgDataRow {
            row_id: id.to_string(),
            cells: vec![
                Some(id.to_string()),
                Some(format!("ORD-202612{day:02}-{:04}", (id.abs() % 10_000))),
                Some(cid.to_string()),
                Some(status.into()),
                Some(amount.to_string()),
                Some(method.into()),
                meta,
                memo,
                Some(format!(
                    "2026-12-{day:02} {hour:02}:{minute:02}:{second:02}+09"
                )),
            ],
        });
    }

    let ddl = r#"-- Generated DDL for public.orders (50,000 rows in PoC dataset)
CREATE TABLE public.orders (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    order_no varchar(32) NOT NULL UNIQUE,
    customer_id bigint NOT NULL REFERENCES public.customers(id),
    status varchar(24) NOT NULL DEFAULT 'pending',
    amount_krw integer NOT NULL CHECK (amount_krw >= 0),
    payment_method varchar(32) NOT NULL,
    metadata jsonb,
    memo text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX idx_orders_customer_created
    ON public.orders (customer_id, created_at DESC);

CREATE INDEX idx_orders_status_created
    ON public.orders (status, created_at DESC)
    WHERE status IN ('paid', 'shipping', 'delivered');"#
        .to_string();

    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl,
    }
}

fn build_customers_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "name".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "email".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "segment".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "locale".into(),
            type_name: "varchar".into(),
            nullable: true,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "created_at".into(),
            type_name: "timestamptz".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];
    let names = [
        "김민지",
        "이준호",
        "박서연",
        "정우진",
        "최하윤",
        "Alex Kim",
        "Minsoo Park",
    ];
    let segments = ["enterprise", "vip", "standard", "new_signup"];
    let locales = [Some("ko-KR"), Some("en-US"), Some("ja-JP"), None];

    let rows = (0..1_500)
        .map(|i| {
            let id = 1042 + i as i64;
            let name = names[i % names.len()];
            PgDataRow {
                row_id: id.to_string(),
                cells: vec![
                    Some(id.to_string()),
                    Some(format!("{name} #{id}")),
                    Some(format!("user{id}@example.com")),
                    Some(segments[i % segments.len()].into()),
                    locales[i % locales.len()].map(str::to_owned),
                    Some(format!("2026-0{:01}-{:02} 09:15:00+09", (i % 9) + 1, (i % 28) + 1)),
                ],
            }
        })
        .collect();

    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl: "CREATE TABLE public.customers (\n    id bigint PRIMARY KEY,\n    name varchar(120) NOT NULL,\n    email varchar(255) NOT NULL UNIQUE,\n    segment varchar(32) NOT NULL,\n    locale varchar(16),\n    created_at timestamptz NOT NULL DEFAULT now()\n);".into(),
    }
}

fn build_order_items_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "order_id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: true,
            editable: true,
        },
        PgColumnMeta {
            name: "sku".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "qty".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "unit_price_krw".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];
    let rows = (0..2_000)
        .map(|i| {
            let id = 400_000 - i as i64;
            PgDataRow {
                row_id: id.to_string(),
                cells: vec![
                    Some(id.to_string()),
                    Some((90421 - (i / 2) as i64).to_string()),
                    Some(format!("SKU-KR-{:05}", (i * 37) % 1200)),
                    Some(((i % 5) + 1).to_string()),
                    Some((((i % 19) + 1) * 14_500).to_string()),
                ],
            }
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl: "CREATE TABLE public.order_items (\n    id bigint PRIMARY KEY,\n    order_id bigint NOT NULL REFERENCES public.orders(id),\n    sku varchar(64) NOT NULL,\n    qty integer NOT NULL,\n    unit_price_krw integer NOT NULL\n);".into(),
    }
}

fn build_payments_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "order_id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: true,
            editable: true,
        },
        PgColumnMeta {
            name: "pg_provider".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "approved_krw".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "captured".into(),
            type_name: "boolean".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];
    let providers = ["tosspayments", "kakaopay", "naverpay", "nicepay", "stripe"];
    let rows = (0..1_200)
        .map(|i| {
            let id = 810_000 - i as i64;
            PgDataRow {
                row_id: id.to_string(),
                cells: vec![
                    Some(id.to_string()),
                    Some((90421 - i as i64).to_string()),
                    Some(providers[i % providers.len()].into()),
                    Some((35_000 + (i as i64 % 30) * 12_000).to_string()),
                    Some(if i % 9 == 0 { "false" } else { "true" }.into()),
                ],
            }
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl: "CREATE TABLE public.payments (\n    id bigint PRIMARY KEY,\n    order_id bigint NOT NULL REFERENCES public.orders(id),\n    pg_provider varchar(32) NOT NULL,\n    approved_krw integer NOT NULL,\n    captured boolean NOT NULL DEFAULT true\n);".into(),
    }
}

fn build_products_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "sku".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "title".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "price_krw".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "stock".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];
    let titles = [
        "울 블렌드 코트",
        "기계식 키보드 75%",
        "USB-C 썬더볼트 독",
        "프리미엄 원두 500g",
        "노이즈 캔슬링 헤드폰",
    ];
    let rows = (0..400)
        .map(|i| {
            let id = 1001 + i as i64;
            PgDataRow {
                row_id: id.to_string(),
                cells: vec![
                    Some(id.to_string()),
                    Some(format!("SKU-KR-{i:05}")),
                    Some(format!("{} v{}", titles[i % titles.len()], (i % 4) + 1)),
                    Some((29_000 + (i as i64 % 18) * 15_000).to_string()),
                    Some(((i * 11) % 240).to_string()),
                ],
            }
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl: "CREATE TABLE public.products (\n    id bigint PRIMARY KEY,\n    sku varchar(64) NOT NULL UNIQUE,\n    title varchar(200) NOT NULL,\n    price_krw integer NOT NULL,\n    stock integer NOT NULL DEFAULT 0\n);".into(),
    }
}

fn build_shipments_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "order_id".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: true,
            editable: true,
        },
        PgColumnMeta {
            name: "carrier".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "tracking_no".into(),
            type_name: "varchar".into(),
            nullable: true,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];
    let carriers = ["cj_logistics", "hanjin", "lotte", "post_kr"];
    let rows = (0..800)
        .map(|i| {
            let id = 500_000 - i as i64;
            PgDataRow {
                row_id: id.to_string(),
                cells: vec![
                    Some(id.to_string()),
                    Some((90421 - i as i64).to_string()),
                    Some(carriers[i % carriers.len()].into()),
                    if i % 8 == 0 {
                        None
                    } else {
                        Some(format!("KR2612{:08}", 58_100_000 + i))
                    },
                ],
            }
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl: "CREATE TABLE public.shipments (\n    id bigint PRIMARY KEY,\n    order_id bigint NOT NULL REFERENCES public.orders(id),\n    carrier varchar(32) NOT NULL,\n    tracking_no varchar(64)\n);".into(),
    }
}

fn build_daily_sales_view() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "sale_date".into(),
            type_name: "date".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "order_count".into(),
            type_name: "bigint".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "gross_krw".into(),
            type_name: "numeric".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: false,
        },
    ];
    let rows = (0..90)
        .map(|i| PgDataRow {
            row_id: format!("day-{i}"),
            cells: vec![
                Some(format!("2026-{:02}-{:02}", 12 - (i / 30), 28 - (i % 28))),
                Some((210 + (i * 19) % 440).to_string()),
                Some((28_400_000 + (i as i64 * 1_230_000) % 65_000_000).to_string()),
            ],
        })
        .collect();
    MockTableStore {
        kind: "view".into(),
        editable: false,
        columns,
        rows,
        ddl: "CREATE VIEW public.v_daily_sales AS\nSELECT date_trunc('day', created_at)::date AS sale_date,\n       COUNT(*) AS order_count,\n       SUM(amount_krw) AS gross_krw\nFROM public.orders\nWHERE status IN ('paid', 'shipping', 'delivered')\nGROUP BY 1\nORDER BY 1 DESC;".into(),
    }
}

fn build_cohort_table() -> MockTableStore {
    let columns = vec![
        PgColumnMeta {
            name: "cohort_month".into(),
            type_name: "varchar".into(),
            nullable: false,
            is_primary_key: true,
            is_foreign_key: false,
            editable: false,
        },
        PgColumnMeta {
            name: "users".into(),
            type_name: "integer".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
        PgColumnMeta {
            name: "d30_retention".into(),
            type_name: "numeric".into(),
            nullable: false,
            is_primary_key: false,
            is_foreign_key: false,
            editable: true,
        },
    ];
    let rows = (1..=12)
        .map(|m| PgDataRow {
            row_id: format!("2026-{m:02}"),
            cells: vec![
                Some(format!("2026-{m:02}")),
                Some((1_400 + m * 230).to_string()),
                Some(format!("{:.1}%", 38.5 + (m as f64 * 1.3) % 14.0)),
            ],
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        columns,
        rows,
        ddl: "CREATE TABLE analytics.cohort_retention (\n    cohort_month varchar(7) PRIMARY KEY,\n    users integer NOT NULL,\n    d30_retention numeric(5,2) NOT NULL\n);".into(),
    }
}

fn build_redis_store() -> (Vec<String>, HashMap<String, MockRedisEntry>) {
    let mut keys = Vec::with_capacity(REDIS_GENERATED_KEY_COUNT + 8);
    let mut store = HashMap::with_capacity(REDIS_GENERATED_KEY_COUNT + 8);

    let mut insert = |k: String, entry: MockRedisEntry| {
        if let std::collections::hash_map::Entry::Vacant(slot) = store.entry(k.clone()) {
            keys.push(k);
            slot.insert(entry);
        }
    };

    // Featured keys matching DbGate.rs screenshots across all 5 Redis types
    insert(
        "session:user:1042".into(),
        MockRedisEntry {
            key_type: RedisKeyType::Hash,
            ttl_seconds: Some(2892),
            payload: RedisValuePayload::Hash(vec![
                ("user_id".into(), "1042".into()),
                ("email".into(), "minji.kim@example.com".into()),
                ("tier".into(), "vip".into()),
                ("locale".into(), "ko-KR".into()),
                ("mfa_verified".into(), "true".into()),
                ("client_ip".into(), "10.42.8.19".into()),
                ("last_seen_at".into(), "2026-12-22T14:21:08+09:00".into()),
            ]),
        },
    );
    insert(
        "cart:user:1042".into(),
        MockRedisEntry {
            key_type: RedisKeyType::Hash,
            ttl_seconds: Some(82_800),
            payload: RedisValuePayload::Hash(vec![
                ("SKU-KR-00012".into(), "2".into()),
                ("SKU-KR-00108".into(), "1".into()),
                ("coupon".into(), "WINTER10".into()),
                ("currency".into(), "KRW".into()),
            ]),
        },
    );
    insert(
        "rate:api:checkout".into(),
        MockRedisEntry {
            key_type: RedisKeyType::String,
            ttl_seconds: Some(47),
            payload: RedisValuePayload::String(
                "{\n  \"endpoint\": \"/v2/checkout\",\n  \"limit_per_min\": 600,\n  \"current\": 184,\n  \"burst_allowed\": true,\n  \"region\": \"ap-northeast-2\"\n}".into(),
            ),
        },
    );
    insert(
        "queue:webhook:retry".into(),
        MockRedisEntry {
            key_type: RedisKeyType::List,
            ttl_seconds: None,
            payload: RedisValuePayload::List(vec![
                r#"{"event":"order.paid","order_id":90421,"attempt":1}"#.into(),
                r#"{"event":"shipment.created","order_id":90420,"attempt":2}"#.into(),
                r#"{"event":"payment.captured","order_id":90418,"attempt":1}"#.into(),
                r#"{"event":"refund.completed","order_id":90415,"attempt":3}"#.into(),
            ]),
        },
    );
    insert(
        "leaderboard:daily".into(),
        MockRedisEntry {
            key_type: RedisKeyType::ZSet,
            ttl_seconds: Some(43_200),
            payload: RedisValuePayload::ZSet(vec![
                ("user:1042 (김민지)".into(), 98_450.0),
                ("user:2188 (이준호)".into(), 87_120.0),
                ("user:3891 (박서연)".into(), 74_890.0),
                ("user:4210 (정우진)".into(), 63_200.0),
                ("user:5109 (최하윤)".into(), 51_400.0),
            ]),
        },
    );
    insert(
        "feature:flags:v2".into(),
        MockRedisEntry {
            key_type: RedisKeyType::Set,
            ttl_seconds: None,
            payload: RedisValuePayload::Set(vec![
                "native-gpui-grid".into(),
                "instant-checkout-kr".into(),
                "apple-pay-express".into(),
                "korean-ime-diagnostics".into(),
                "smart-sql-autocomplete".into(),
            ]),
        },
    );

    // Generate 1,200 additional keys for smooth virtualized Redis list scrolling
    for i in 0..REDIS_GENERATED_KEY_COUNT {
        let (key, entry) = match i % 5 {
            0 => (
                format!("cache:product:kr:{:04}", i + 100),
                MockRedisEntry {
                    key_type: RedisKeyType::String,
                    ttl_seconds: Some(300 + (i as i64 * 17) % 7200),
                    payload: RedisValuePayload::String(format!(
                        "{{\"sku\":\"SKU-KR-{i:05}\",\"price_krw\":{},\"stock\":{}}}",
                        19_000 + (i % 20) * 5_000,
                        (i * 7) % 150
                    )),
                },
            ),
            1 => (
                format!("session:user:{:04}", 2000 + i),
                MockRedisEntry {
                    key_type: RedisKeyType::Hash,
                    ttl_seconds: Some(900 + (i as i64 * 29) % 3600),
                    payload: RedisValuePayload::Hash(vec![
                        ("user_id".into(), (2000 + i).to_string()),
                        ("tier".into(), if i % 3 == 0 { "vip" } else { "standard" }.into()),
                        ("locale".into(), "ko-KR".into()),
                    ]),
                },
            ),
            2 => (
                format!("queue:jobs:shard-{}", i % 64),
                MockRedisEntry {
                    key_type: RedisKeyType::List,
                    ttl_seconds: None,
                    payload: RedisValuePayload::List(vec![
                        format!("job:{i}:resize-thumbnail"),
                        format!("job:{i}:send-receipt"),
                    ]),
                },
            ),
            3 => (
                format!("tags:campaign:{:04}", i),
                MockRedisEntry {
                    key_type: RedisKeyType::Set,
                    ttl_seconds: Some(86_400),
                    payload: RedisValuePayload::Set(vec![
                        "winter-sale".into(),
                        format!("segment-{}", i % 12),
                    ]),
                },
            ),
            _ => (
                format!("ranking:category:{:04}", i),
                MockRedisEntry {
                    key_type: RedisKeyType::ZSet,
                    ttl_seconds: Some(14_400),
                    payload: RedisValuePayload::ZSet(vec![
                        (format!("SKU-KR-{:05}", i), 1000.0 + i as f64),
                        (format!("SKU-KR-{:05}", i + 1), 850.0 + i as f64),
                    ]),
                },
            ),
        };
        insert(key, entry);
    }

    (keys, store)
}

fn matches_glob(pattern: &str, text: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() || pat == "*" {
        return true;
    }
    let pat_lower = pat.to_ascii_lowercase();
    let txt_lower = text.to_ascii_lowercase();
    if !pat_lower.contains('*') && !pat_lower.contains('?') {
        return txt_lower.contains(&pat_lower);
    }
    let p: Vec<char> = pat_lower.chars().collect();
    let t: Vec<char> = txt_lower.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn compare_cell(a: &Option<String>, b: &Option<String>, numeric: bool) -> std::cmp::Ordering {
    match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(sa), Some(sb)) => {
            if numeric
                && let (Ok(na), Ok(nb)) = (sa.parse::<f64>(), sb.parse::<f64>()) {
                    return na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal);
                }
            sa.cmp(sb)
        }
    }
}

#[async_trait]
impl DbGateBackend for MockBackend {
    async fn list_workspace_layout(&self) -> Result<WorkspaceLayout> {
        let state = self.state.read().await;
        Ok(WorkspaceLayout {
            folders: state.folders.clone(),
            profiles: state.profiles.clone(),
        })
    }

    async fn connect_profile(&self, profile_id: &str) -> Result<ConnectSession> {
        let state = self.state.read().await;
        let profile = state
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
            .ok_or_else(|| anyhow!("unknown profile: {profile_id}"))?;
        let connection_id = format!("conn-{}", profile.id);

        match profile.engine {
            EngineKind::Postgres => {
                let db_name = state
                    .active_dbs
                    .get(&connection_id)
                    .cloned()
                    .or_else(|| profile.database.clone())
                    .unwrap_or_else(|| "postgres".into());
                Ok(ConnectSession::Postgres {
                    connection_id,
                    profile_id: profile.id,
                    profile_name: profile.name,
                    is_production: profile.is_production,
                    accent_hex: profile.accent_hex,
                    info: PgConnectionInfo {
                        host: profile.host,
                        port: profile.port,
                        database: db_name,
                        user: profile.user.unwrap_or_else(|| "postgres".into()),
                        server_version: "PostgreSQL 16.4 (Mock)".into(),
                        ssl_active: profile.is_production,
                        ssh_tunnel: profile.ssh_tunnel,
                    },
                    relations: Self::relations_for_state(&state),
                    databases: vec![
                        "commerce".into(),
                        "warehouse".into(),
                        "billing".into(),
                        "postgres".into(),
                    ],
                })
            }
            EngineKind::Redis => {
                let db_idx = state
                    .active_dbs
                    .get(&connection_id)
                    .and_then(|s| s.parse::<i64>().ok())
                    .or(profile.db)
                    .unwrap_or(0);
                let keys = Self::redis_entries(&state);
                Ok(ConnectSession::Redis {
                    connection_id,
                    profile_id: profile.id,
                    profile_name: profile.name,
                    is_production: profile.is_production,
                    accent_hex: profile.accent_hex,
                    info: RedisConnectionInfo {
                        host: profile.host,
                        port: profile.port,
                        db: db_idx,
                        server_version: "Redis 7.4.1 (Mock)".into(),
                        db_size: keys.len() as u64,
                        tls_active: profile.is_production,
                        ssh_tunnel: profile.ssh_tunnel,
                    },
                    keys,
                    databases: (0..16).collect(),
                })
            }
        }
    }

    async fn disconnect(&self, _connection_id: &str) -> Result<()> {
        Ok(())
    }

    async fn switch_database(&self, connection_id: &str, database: &str) -> Result<ConnectSession> {
        let profile_id = connection_id
            .strip_prefix("conn-")
            .unwrap_or(connection_id)
            .to_string();
        {
            let mut state = self.state.write().await;
            state
                .active_dbs
                .insert(connection_id.to_string(), database.to_string());
        }
        self.connect_profile(&profile_id).await
    }

    async fn pg_load_table_data(
        &self,
        _connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> Result<PgTableData> {
        let started = Instant::now();
        let state = self.state.read().await;
        let store = state
            .pg_tables
            .get(&(schema.to_string(), table.to_string()))
            .ok_or_else(|| anyhow!("relation {schema}.{table} not found"))?;

        let filter_lower = options
            .quick_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let mut rows: Vec<PgDataRow> = if let Some(ref needle) = filter_lower {
            store
                .rows
                .iter()
                .filter(|r| {
                    r.cells.iter().any(|c| {
                        c.as_deref()
                            .map(|v| v.to_lowercase().contains(needle))
                            .unwrap_or_else(|| needle == "null")
                    })
                })
                .cloned()
                .collect()
        } else {
            store.rows.clone()
        };

        let total_rows = rows.len();

        if let (Some(col_name), Some(dir)) = (&options.sort_column, options.sort_direction)
            && let Some((col_ix, col_meta)) = store
                .columns
                .iter()
                .enumerate()
                .find(|(_, c)| c.name == *col_name)
            {
                let numeric = matches!(
                    col_meta.type_name.as_str(),
                    "bigint" | "integer" | "numeric" | "int4" | "int8"
                );
                rows.sort_by(|a, b| {
                    let ord = compare_cell(&a.cells[col_ix], &b.cells[col_ix], numeric);
                    match dir {
                        PgSortDirection::Asc => ord,
                        PgSortDirection::Desc => ord.reverse(),
                    }
                });
            }

        if let Some(limit) = options.limit
            && rows.len() > limit {
                rows.truncate(limit);
            }

        Ok(PgTableData {
            schema: schema.to_string(),
            name: table.to_string(),
            kind: store.kind.clone(),
            editable: store.editable,
            columns: store.columns.clone(),
            rows,
            total_rows,
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn pg_apply_table_changes(
        &self,
        _connection_id: &str,
        changes: PgTableChanges,
    ) -> Result<PgApplyResult> {
        let started = Instant::now();
        let mut state = self.state.write().await;
        let next_id_start = state.next_insert_id;
        let mut next_id = next_id_start;

        let store = state
            .pg_tables
            .get_mut(&(changes.schema.clone(), changes.name.clone()))
            .ok_or_else(|| anyhow!("relation {}.{} not found", changes.schema, changes.name))?;
        if !store.editable {
            bail!("relation {}.{} is read-only", changes.schema, changes.name);
        }

        let mut updated = 0usize;
        for (row_id, cell_edits) in &changes.updates {
            if let Some(row) = store.rows.iter_mut().find(|r| r.row_id == *row_id) {
                for (&col_ix, edit_val) in cell_edits {
                    if col_ix < row.cells.len() && store.columns[col_ix].editable {
                        row.cells[col_ix] = match edit_val {
                            PgCellEditValue::Null => None,
                            PgCellEditValue::Value(v) => Some(v.clone()),
                        };
                        updated += 1;
                    }
                }
            }
        }

        let mut deleted = 0usize;
        if !changes.deletes.is_empty() {
            let before = store.rows.len();
            store
                .rows
                .retain(|r| !changes.deletes.iter().any(|d| d == &r.row_id));
            deleted = before - store.rows.len();
        }

        let mut inserted = 0usize;
        for mut cells in changes.inserts {
            let new_id = next_id;
            next_id += 1;
            if cells.len() < store.columns.len() {
                cells.resize(store.columns.len(), None);
            }
            if !store.columns.is_empty() && store.columns[0].is_primary_key && cells[0].is_none() {
                cells[0] = Some(new_id.to_string());
            }
            let row_id = cells[0].clone().unwrap_or_else(|| new_id.to_string());
            store.rows.insert(0, PgDataRow { row_id, cells });
            inserted += 1;
        }

        state.next_insert_id = next_id;
        Ok(PgApplyResult {
            updated,
            inserted,
            deleted,
            elapsed_ms: started.elapsed().as_millis().max(2) as u64,
        })
    }

    async fn pg_get_ddl(
        &self,
        _connection_id: &str,
        schema: &str,
        table: &str,
    ) -> Result<PgDdl> {
        let started = Instant::now();
        let state = self.state.read().await;
        let store = state
            .pg_tables
            .get(&(schema.to_string(), table.to_string()))
            .ok_or_else(|| anyhow!("relation {schema}.{table} not found"))?;
        Ok(PgDdl {
            schema: schema.to_string(),
            name: table.to_string(),
            ddl: store.ddl.clone(),
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn pg_execute_sql(&self, _connection_id: &str, sql: &str) -> Result<PgQueryResult> {
        let started = Instant::now();
        let trimmed = sql.trim();
        if trimmed.is_empty() {
            bail!("실행할 SQL 쿼리가 비어 있습니다.");
        }
        let lower = trimmed.to_lowercase();
        let state = self.state.read().await;

        if lower.contains("group by") && lower.contains("segment") {
            return Ok(PgQueryResult {
                columns: vec![
                    "segment".into(),
                    "order_count".into(),
                    "paid_revenue_krw".into(),
                    "avg_order_krw".into(),
                    "latest_order_at".into(),
                ],
                rows: vec![
                    vec![
                        Some("enterprise".into()),
                        Some("412".into()),
                        Some("128,450,000".into()),
                        Some("311,771".into()),
                        Some("2026-12-22 14:18:09+09".into()),
                    ],
                    vec![
                        Some("vip".into()),
                        Some("1,284".into()),
                        Some("214,920,000".into()),
                        Some("167,383".into()),
                        Some("2026-12-22 14:12:41+09".into()),
                    ],
                    vec![
                        Some("standard".into()),
                        Some("5,630".into()),
                        Some("342,185,000".into()),
                        Some("60,779".into()),
                        Some("2026-12-22 13:55:17+09".into()),
                    ],
                    vec![
                        Some("new_signup".into()),
                        Some("918".into()),
                        Some("41,290,000".into()),
                        Some("44,978".into()),
                        Some("2026-12-22 13:47:02+09".into()),
                    ],
                ],
                affected_rows: 4,
                elapsed_ms: started.elapsed().as_millis().max(2) as u64,
                summary: "4행".into(),
            });
        }

        if lower.contains("count(") && lower.contains("orders") {
            let count = state
                .pg_tables
                .get(&("public".into(), "orders".into()))
                .map(|t| t.rows.len())
                .unwrap_or(0);
            return Ok(PgQueryResult {
                columns: vec!["total_orders".into(), "engine".into()],
                rows: vec![vec![
                    Some(count.to_string()),
                    Some("PostgreSQL 16.4 (Mock)".into()),
                ]],
                affected_rows: 1,
                elapsed_ms: started.elapsed().as_millis().max(1) as u64,
                summary: "1행".into(),
            });
        }

        if lower.contains("customers") {
            let store = state
                .pg_tables
                .get(&("public".into(), "customers".into()))
                .unwrap();
            let rows: Vec<Vec<Option<String>>> = store
                .rows
                .iter()
                .take(100)
                .map(|r| r.cells.clone())
                .collect();
            let n = rows.len() as u64;
            return Ok(PgQueryResult {
                columns: store.columns.iter().map(|c| c.name.clone()).collect(),
                rows,
                affected_rows: n,
                elapsed_ms: started.elapsed().as_millis().max(2) as u64,
                summary: format!("{n}행"),
            });
        }

        if lower.contains("orders") || lower.starts_with("select") || lower.starts_with("--") {
            let store = state
                .pg_tables
                .get(&("public".into(), "orders".into()))
                .unwrap();
            let limit = if lower.contains("limit 5") {
                5
            } else if lower.contains("limit 20") {
                20
            } else {
                250
            };
            let rows: Vec<Vec<Option<String>>> = store
                .rows
                .iter()
                .take(limit)
                .map(|r| r.cells.clone())
                .collect();
            let n = rows.len() as u64;
            return Ok(PgQueryResult {
                columns: store.columns.iter().map(|c| c.name.clone()).collect(),
                rows,
                affected_rows: n,
                elapsed_ms: started.elapsed().as_millis().max(2) as u64,
                summary: format!("{n}행"),
            });
        }

        Ok(PgQueryResult {
            columns: vec!["status".into(), "sql_preview".into()],
            rows: vec![vec![
                Some("OK (Mock executed)".into()),
                Some(trimmed.chars().take(120).collect()),
            ]],
            affected_rows: 1,
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
            summary: "1행 영향받음".into(),
        })
    }

    async fn redis_scan(
        &self,
        _connection_id: &str,
        pattern: &str,
        type_filter: Option<RedisKeyType>,
    ) -> Result<RedisScanPage> {
        let started = Instant::now();
        let state = self.state.read().await;
        let total_db_keys = state.redis_keys.len();
        let keys = state
            .redis_keys
            .iter()
            .filter_map(|k| {
                let entry = state.redis_store.get(k)?;
                if let Some(tf) = type_filter
                    && entry.key_type != tf {
                        return None;
                    }
                if !matches_glob(pattern, k) {
                    return None;
                }
                Some(RedisKeyEntry {
                    key: k.clone(),
                    key_type: entry.key_type,
                    ttl_seconds: entry.ttl_seconds,
                })
            })
            .collect();

        Ok(RedisScanPage {
            keys,
            total_db_keys,
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn redis_get_key(&self, _connection_id: &str, key: &str) -> Result<RedisKeyDetail> {
        let started = Instant::now();
        let state = self.state.read().await;
        if let Some(entry) = state.redis_store.get(key) {
            Ok(RedisKeyDetail {
                key: key.to_string(),
                exists: true,
                key_type: entry.key_type,
                ttl_seconds: entry.ttl_seconds,
                payload: entry.payload.clone(),
                elapsed_ms: started.elapsed().as_millis().max(1) as u64,
            })
        } else {
            Ok(RedisKeyDetail {
                key: key.to_string(),
                exists: false,
                key_type: RedisKeyType::String,
                ttl_seconds: None,
                payload: RedisValuePayload::String(String::new()),
                elapsed_ms: started.elapsed().as_millis().max(1) as u64,
            })
        }
    }

    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisMutation,
    ) -> Result<RedisKeyDetail> {
        let key_to_reload = {
            let mut state = self.state.write().await;
            match mutation {
                RedisMutation::SetString { key, value } => {
                    if let Some(entry) = state.redis_store.get_mut(&key) {
                        entry.payload = RedisValuePayload::String(value);
                    } else {
                        state.redis_keys.insert(0, key.clone());
                        state.redis_store.insert(
                            key.clone(),
                            MockRedisEntry {
                                key_type: RedisKeyType::String,
                                ttl_seconds: None,
                                payload: RedisValuePayload::String(value),
                            },
                        );
                    }
                    key
                }
                RedisMutation::SetTtl { key, ttl_seconds } => {
                    if let Some(entry) = state.redis_store.get_mut(&key) {
                        entry.ttl_seconds = ttl_seconds;
                    }
                    key
                }
                RedisMutation::HashSet {
                    key,
                    field,
                    value,
                    original_field,
                } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Hash(ref mut pairs) = entry.payload {
                            if let Some(orig) = original_field
                                && orig != field {
                                    pairs.retain(|(f, _)| *f != orig);
                                }
                            if let Some(existing) = pairs.iter_mut().find(|(f, _)| *f == field) {
                                existing.1 = value;
                            } else {
                                pairs.push((field, value));
                            }
                        }
                    key
                }
                RedisMutation::HashDelete { key, field } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Hash(ref mut pairs) = entry.payload {
                            pairs.retain(|(f, _)| *f != field);
                        }
                    key
                }
                RedisMutation::ListPush { key, value, head } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::List(ref mut items) = entry.payload {
                            if head {
                                items.insert(0, value);
                            } else {
                                items.push(value);
                            }
                        }
                    key
                }
                RedisMutation::ListSet { key, index, value } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::List(ref mut items) = entry.payload
                            && index < items.len() {
                                items[index] = value;
                            }
                    key
                }
                RedisMutation::ListDelete { key, index } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::List(ref mut items) = entry.payload
                            && index < items.len() {
                                items.remove(index);
                            }
                    key
                }
                RedisMutation::SetAdd { key, member } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Set(ref mut members) = entry.payload
                            && !members.contains(&member) {
                                members.push(member);
                            }
                    key
                }
                RedisMutation::SetRemove { key, member } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Set(ref mut members) = entry.payload {
                            members.retain(|m| *m != member);
                        }
                    key
                }
                RedisMutation::ZSetAdd { key, member, score } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::ZSet(ref mut members) = entry.payload {
                            if let Some(existing) = members.iter_mut().find(|(m, _)| *m == member) {
                                existing.1 = score;
                            } else {
                                members.push((member, score));
                            }
                            members.sort_by(|a, b| {
                                b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
                            });
                        }
                    key
                }
                RedisMutation::ZSetRemove { key, member } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::ZSet(ref mut members) = entry.payload {
                            members.retain(|(m, _)| *m != member);
                        }
                    key
                }
            }
        };

        self.redis_get_key(connection_id, &key_to_reload).await
    }

    async fn redis_execute_command(
        &self,
        _connection_id: &str,
        command: &str,
    ) -> Result<RedisCommandOutput> {
        let started = Instant::now();
        let trimmed = command.trim();
        if trimmed.is_empty() {
            bail!("실행할 Redis 명령어가 비어 있습니다.");
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        let verb = parts[0].to_ascii_uppercase();
        let state = self.state.read().await;

        let (kind, text, columns, rows) = match verb.as_str() {
            "PING" => ("simple_string", "PONG".to_string(), vec![], vec![]),
            "DBSIZE" => (
                "integer",
                format!("(integer) {}", state.redis_keys.len()),
                vec![],
                vec![],
            ),
            "GET" => {
                let key = parts.get(1).copied().unwrap_or("");
                match state.redis_store.get(key) {
                    Some(MockRedisEntry {
                        payload: RedisValuePayload::String(v),
                        ..
                    }) => ("bulk_string", v.clone(), vec![], vec![]),
                    Some(_) => (
                        "error",
                        "WRONGTYPE Operation against a key holding the wrong kind of value".into(),
                        vec![],
                        vec![],
                    ),
                    None => ("nil", "(nil)".into(), vec![], vec![]),
                }
            }
            "HGETALL" => {
                let key = parts.get(1).copied().unwrap_or("");
                match state.redis_store.get(key) {
                    Some(MockRedisEntry {
                        payload: RedisValuePayload::Hash(pairs),
                        ..
                    }) => (
                        "table",
                        format!("{} fields", pairs.len()),
                        vec!["field".into(), "value".into()],
                        pairs.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect(),
                    ),
                    _ => ("nil", "(empty hash)".into(), vec![], vec![]),
                }
            }
            "KEYS" => {
                let pat = parts.get(1).copied().unwrap_or("*");
                let matched: Vec<Vec<String>> = state
                    .redis_keys
                    .iter()
                    .filter(|k| matches_glob(pat, k))
                    .take(100)
                    .enumerate()
                    .map(|(ix, k)| vec![(ix + 1).to_string(), k.clone()])
                    .collect();
                (
                    "array",
                    format!("{} matched keys", matched.len()),
                    vec!["#".into(), "key".into()],
                    matched,
                )
            }
            _ => (
                "ok",
                format!("OK (mock executed `{trimmed}`)"),
                vec![],
                vec![],
            ),
        };

        Ok(RedisCommandOutput {
            command: trimmed.to_string(),
            kind: kind.to_string(),
            text,
            rows,
            columns,
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }
}
