use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

pub const ORDERS_ROW_COUNT: usize = 50_000;
pub const REDIS_GENERATED_KEY_COUNT: usize = 1_200;

struct MockTableStore {
    kind: String,
    editable: bool,
    identity_mode: PgIdentityMode,
    primary_key_columns: Vec<String>,
    read_only_reason: Option<String>,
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

#[derive(Clone)]
struct MockSessionMeta {
    profile_id: Option<String>,
    profile_name: String,
    is_production: bool,
    accent_hex: u32,
    endpoint: ConnectionEndpoint,
    reconnect_required: bool,
}

struct MockState {
    folders: Vec<SavedFolder>,
    profiles: Vec<SavedProfile>,
    pg_tables: HashMap<(String, String), MockTableStore>,
    redis_keys: Vec<String>,
    redis_store: HashMap<String, MockRedisEntry>,
    active_dbs: HashMap<String, String>,
    ad_hoc_sessions: HashMap<String, (EngineKind, String, String, u16, bool, u32)>,
    live_sessions: HashMap<String, MockSessionMeta>,
    next_insert_id: i64,
    next_seq: u64,
}

pub struct MockBackend {
    state: Arc<RwLock<MockState>>,
    next_redis_scan_db_size_known: std::sync::Mutex<Option<bool>>,
    next_redis_connect_db_size_known: std::sync::Mutex<Option<bool>>,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
fn make_col(
    name: &str,
    type_name: &str,
    nullable: bool,
    has_default: bool,
    is_primary_key: bool,
    is_foreign_key: bool,
    editable: bool,
) -> PgColumnMeta {
    PgColumnMeta {
        name: name.into(),
        type_name: type_name.into(),
        type_oid: 0,
        nullable,
        has_default,
        is_primary_key,
        is_foreign_key,
        is_generated: false,
        is_identity: is_primary_key && !editable,
        editable,
    }
}

fn make_pk_row(pk: String, cells: Vec<Option<String>>) -> PgDataRow {
    PgDataRow {
        row_id: pk.clone(),
        identity: PgRowIdentity::PrimaryKey { values: vec![pk] },
        cells,
    }
}

fn make_readonly_row(row_id: String, cells: Vec<Option<String>>) -> PgDataRow {
    PgDataRow {
        row_id,
        identity: PgRowIdentity::None,
        cells,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_mock_profile(
    id: &str,
    name: &str,
    engine: EngineKind,
    host: &str,
    port: u16,
    database: Option<&str>,
    db: Option<i64>,
    user: Option<&str>,
    folder_id: Option<&str>,
    sort_order: i64,
    ssh_tunnel: bool,
    is_production: bool,
    accent_hex: u32,
) -> SavedProfile {
    let ssh = if ssh_tunnel {
        Some(SavedSshTunnelProfile {
            host: format!("bastion.{host}"),
            port: 22,
            user: "ec2-user".into(),
            auth_mode: SshAuthMode::KeyFile,
            private_key_path: Some("~/.ssh/id_ed25519".into()),
            strict_host_key_check: true,
        })
    } else {
        None
    };

    SavedProfile {
        profile: SavedConnectionProfile {
            id: id.into(),
            name: name.into(),
            engine,
            host: host.into(),
            port,
            database: database.map(str::to_owned),
            user: user.map(str::to_owned),
            ssl_mode: if engine == EngineKind::Postgres {
                Some(if is_production { "verify-full" } else { "prefer" }.into())
            } else {
                None
            },
            pg_options: None,
            ssh_tunnel: ssh,
            db,
            username: None,
            tls: if engine == EngineKind::Redis {
                Some(is_production)
            } else {
                None
            },
            tls_verify: if engine == EngineKind::Redis {
                Some(is_production)
            } else {
                None
            },
            ssl_certs: None,
            folder_id: folder_id.map(str::to_owned),
            sort_order,
            save_secrets: true,
            has_saved_password: true,
            has_saved_ssh_password: false,
            has_saved_ssh_passphrase: false,
            has_saved_client_key_password: false,
            updated_at: now_unix_secs(),
        },
        is_production,
        accent_hex,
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
                updated_at: now_unix_secs(),
            },
            SavedFolder {
                id: "folder-dev".into(),
                name: "개발".into(),
                collapsed: false,
                sort_order: 1,
                updated_at: now_unix_secs(),
            },
        ];

        let profiles = vec![
            make_mock_profile(
                "prof-shop-pg",
                "Shop",
                EngineKind::Postgres,
                "shop-db.prod.internal",
                5432,
                Some("commerce"),
                None,
                Some("commerce_admin"),
                Some("folder-prod"),
                0,
                true,
                true,
                0x52a8ff,
            ),
            make_mock_profile(
                "prof-cache-redis",
                "Cache",
                EngineKind::Redis,
                "cache.prod.internal",
                6379,
                None,
                Some(0),
                None,
                Some("folder-prod"),
                1,
                true,
                true,
                0xff846e,
            ),
            make_mock_profile(
                "prof-dev-pg",
                "Analytics",
                EngineKind::Postgres,
                "localhost",
                5432,
                Some("warehouse"),
                None,
                Some("postgres"),
                Some("folder-dev"),
                0,
                false,
                false,
                0x67d29f,
            ),
            make_mock_profile(
                "prof-dev-redis",
                "Local Redis",
                EngineKind::Redis,
                "127.0.0.1",
                6379,
                None,
                Some(1),
                None,
                Some("folder-dev"),
                1,
                false,
                false,
                0xe6a85c,
            ),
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
                ad_hoc_sessions: HashMap::new(),
                live_sessions: HashMap::new(),
                next_insert_id: 90_422,
                next_seq: 1,
            })),
            next_redis_scan_db_size_known: std::sync::Mutex::new(None),
            next_redis_connect_db_size_known: std::sync::Mutex::new(None),
        }
    }

    pub fn set_next_redis_scan_db_size_known(&self, known: bool) {
        *self.next_redis_scan_db_size_known.lock().unwrap() = Some(known);
    }

    pub fn set_next_redis_connect_db_size_known(&self, known: bool) {
        *self.next_redis_connect_db_size_known.lock().unwrap() = Some(known);
    }

    fn take_next_redis_connect_db_size(&self, total: u64) -> (u64, bool) {
        let known = self
            .next_redis_connect_db_size_known
            .lock()
            .unwrap()
            .take()
            .unwrap_or(true);
        let db_size = if known { total } else { 0 };
        (db_size, known)
    }

    pub async fn seed_redis_list(&self, key: impl Into<String>, items: Vec<String>) {
        let key = key.into();
        let mut state = self.state.write().await;
        if !state.redis_store.contains_key(&key) {
            state.redis_keys.insert(0, key.clone());
        }
        state.redis_store.insert(
            key,
            MockRedisEntry {
                key_type: RedisKeyType::List,
                ttl_seconds: None,
                payload: RedisValuePayload::List(items),
            },
        );
    }

    pub async fn redis_list_lpop(&self, key: &str) -> Option<String> {
        let mut state = self.state.write().await;
        let mut popped = None;
        let mut became_empty = false;
        if let Some(entry) = state.redis_store.get_mut(key)
            && let RedisValuePayload::List(ref mut items) = entry.payload
            && !items.is_empty()
        {
            popped = Some(items.remove(0));
            became_empty = items.is_empty();
        }
        if became_empty {
            state.redis_store.remove(key);
            state.redis_keys.retain(|k| k != key);
        }
        popped
    }

    pub async fn seed_redis_hash(&self, key: impl Into<String>, fields: Vec<(String, String)>) {
        let key = key.into();
        let mut state = self.state.write().await;
        if !state.redis_store.contains_key(&key) {
            state.redis_keys.insert(0, key.clone());
        }
        state.redis_store.insert(
            key,
            MockRedisEntry {
                key_type: RedisKeyType::Hash,
                ttl_seconds: None,
                payload: RedisValuePayload::Hash(fields),
            },
        );
    }

    pub async fn seed_redis_set(&self, key: impl Into<String>, members: Vec<String>) {
        let key = key.into();
        let mut state = self.state.write().await;
        if !state.redis_store.contains_key(&key) {
            state.redis_keys.insert(0, key.clone());
        }
        state.redis_store.insert(
            key,
            MockRedisEntry {
                key_type: RedisKeyType::Set,
                ttl_seconds: None,
                payload: RedisValuePayload::Set(members),
            },
        );
    }

    pub async fn seed_redis_zset(&self, key: impl Into<String>, members: Vec<(String, String)>) {
        let key = key.into();
        let mut state = self.state.write().await;
        if !state.redis_store.contains_key(&key) {
            state.redis_keys.insert(0, key.clone());
        }
        state.redis_store.insert(
            key,
            MockRedisEntry {
                key_type: RedisKeyType::ZSet,
                ttl_seconds: None,
                payload: RedisValuePayload::ZSet(members),
            },
        );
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
                    estimated_rows: Some(tbl.rows.len() as u64),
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
                    key_type: entry.key_type.clone(),
                    ttl_seconds: entry.ttl_seconds,
                })
            })
            .collect()
    }
}

fn build_orders_table() -> MockTableStore {
    let columns = vec![
        make_col("id", "bigint", false, true, true, false, false),
        make_col("order_no", "varchar", false, false, false, false, true),
        make_col("customer_id", "bigint", false, false, false, true, true),
        make_col("status", "varchar", false, true, false, false, true),
        make_col("amount_krw", "integer", false, false, false, false, true),
        make_col("payment_method", "varchar", false, false, false, false, true),
        make_col("metadata", "jsonb", true, false, false, false, true),
        make_col("memo", "text", true, false, false, false, true),
        make_col("created_at", "timestamptz", false, true, false, false, true),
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
        rows.push(make_pk_row(
            id.to_string(),
            vec![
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
        ));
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
        rows.push(make_pk_row(
            id.to_string(),
            vec![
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
        ));
    }

    let ddl = r#"-- Generated DDL for public.orders (50,000 rows in Mock dataset)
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
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["id".into()],
        read_only_reason: None,
        columns,
        rows,
        ddl,
    }
}

fn build_customers_table() -> MockTableStore {
    let columns = vec![
        make_col("id", "bigint", false, true, true, false, false),
        make_col("name", "varchar", false, false, false, false, true),
        make_col("email", "varchar", false, false, false, false, true),
        make_col("segment", "varchar", false, false, false, false, true),
        make_col("locale", "varchar", true, false, false, false, true),
        make_col("created_at", "timestamptz", false, true, false, false, true),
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
            make_pk_row(
                id.to_string(),
                vec![
                    Some(id.to_string()),
                    Some(format!("{name} #{id}")),
                    Some(format!("user{id}@example.com")),
                    Some(segments[i % segments.len()].into()),
                    locales[i % locales.len()].map(str::to_owned),
                    Some(format!("2026-0{}-{:02} 09:15:00+09", (i % 9) + 1, (i % 28) + 1)),
                ],
            )
        })
        .collect();

    MockTableStore {
        kind: "table".into(),
        editable: true,
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["id".into()],
        read_only_reason: None,
        columns,
        rows,
        ddl: "CREATE TABLE public.customers (\n    id bigint PRIMARY KEY,\n    name varchar(120) NOT NULL,\n    email varchar(255) NOT NULL UNIQUE,\n    segment varchar(32) NOT NULL,\n    locale varchar(16),\n    created_at timestamptz NOT NULL DEFAULT now()\n);".into(),
    }
}

fn build_order_items_table() -> MockTableStore {
    let columns = vec![
        make_col("id", "bigint", false, true, true, false, false),
        make_col("order_id", "bigint", false, false, false, true, true),
        make_col("sku", "varchar", false, false, false, false, true),
        make_col("qty", "integer", false, false, false, false, true),
        make_col("unit_price_krw", "integer", false, false, false, false, true),
    ];
    let rows = (0..2_000)
        .map(|i| {
            let id = 400_000 - i as i64;
            make_pk_row(
                id.to_string(),
                vec![
                    Some(id.to_string()),
                    Some((90421 - (i / 2) as i64).to_string()),
                    Some(format!("SKU-KR-{:05}", (i * 37) % 1200)),
                    Some(((i % 5) + 1).to_string()),
                    Some((((i % 19) + 1) * 14_500).to_string()),
                ],
            )
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["id".into()],
        read_only_reason: None,
        columns,
        rows,
        ddl: "CREATE TABLE public.order_items (\n    id bigint PRIMARY KEY,\n    order_id bigint NOT NULL REFERENCES public.orders(id),\n    sku varchar(64) NOT NULL,\n    qty integer NOT NULL,\n    unit_price_krw integer NOT NULL\n);".into(),
    }
}

fn build_payments_table() -> MockTableStore {
    let columns = vec![
        make_col("id", "bigint", false, true, true, false, false),
        make_col("tx_uuid", "uuid", false, false, false, false, true),
        make_col("order_id", "bigint", false, false, false, true, true),
        make_col("pg_provider", "varchar", false, false, false, false, true),
        make_col("approved_krw", "integer", false, false, false, false, true),
        make_col("captured", "boolean", false, true, false, false, true),
    ];
    let providers = ["tosspayments", "kakaopay", "naverpay", "nicepay", "stripe"];
    let rows = (0..1_200)
        .map(|i| {
            let id = 810_000 - i as i64;
            let uuid = format!(
                "019b4a10-{:04x}-7{:03x}-8a1b-{:012x}",
                (0x1000 + i) & 0xFFFF,
                i & 0x0FFF,
                0x0010_0000_0000u64 + i as u64
            );
            make_pk_row(
                id.to_string(),
                vec![
                    Some(id.to_string()),
                    Some(uuid),
                    Some((90421 - i as i64).to_string()),
                    Some(providers[i % providers.len()].into()),
                    Some((35_000 + (i as i64 % 30) * 12_000).to_string()),
                    Some(if i % 9 == 0 { "false" } else { "true" }.into()),
                ],
            )
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["id".into()],
        read_only_reason: None,
        columns,
        rows,
        ddl: "CREATE TABLE public.payments (\n    id bigint PRIMARY KEY,\n    tx_uuid uuid NOT NULL,\n    order_id bigint NOT NULL REFERENCES public.orders(id),\n    pg_provider varchar(32) NOT NULL,\n    approved_krw integer NOT NULL,\n    captured boolean NOT NULL DEFAULT true\n);".into(),
    }
}

fn build_products_table() -> MockTableStore {
    let columns = vec![
        make_col("id", "bigint", false, true, true, false, false),
        make_col("sku", "varchar", false, false, false, false, true),
        make_col("title", "varchar", false, false, false, false, true),
        make_col("price_krw", "integer", false, false, false, false, true),
        make_col("stock", "integer", false, true, false, false, true),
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
            make_pk_row(
                id.to_string(),
                vec![
                    Some(id.to_string()),
                    Some(format!("SKU-KR-{i:05}")),
                    Some(format!("{} v{}", titles[i % titles.len()], (i % 4) + 1)),
                    Some((29_000 + (i as i64 % 18) * 15_000).to_string()),
                    Some(((i * 11) % 240).to_string()),
                ],
            )
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["id".into()],
        read_only_reason: None,
        columns,
        rows,
        ddl: "CREATE TABLE public.products (\n    id bigint PRIMARY KEY,\n    sku varchar(64) NOT NULL UNIQUE,\n    title varchar(200) NOT NULL,\n    price_krw integer NOT NULL,\n    stock integer NOT NULL DEFAULT 0\n);".into(),
    }
}

fn build_shipments_table() -> MockTableStore {
    let columns = vec![
        make_col("id", "bigint", false, true, true, false, false),
        make_col("order_id", "bigint", false, false, false, true, true),
        make_col("carrier", "varchar", false, false, false, false, true),
        make_col("tracking_no", "varchar", true, false, false, false, true),
    ];
    let carriers = ["cj_logistics", "hanjin", "lotte", "post_kr"];
    let rows = (0..800)
        .map(|i| {
            let id = 500_000 - i as i64;
            make_pk_row(
                id.to_string(),
                vec![
                    Some(id.to_string()),
                    Some((90421 - i as i64).to_string()),
                    Some(carriers[i % carriers.len()].into()),
                    if i % 8 == 0 {
                        None
                    } else {
                        Some(format!("KR2612{:08}", 58_100_000 + i))
                    },
                ],
            )
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["id".into()],
        read_only_reason: None,
        columns,
        rows,
        ddl: "CREATE TABLE public.shipments (\n    id bigint PRIMARY KEY,\n    order_id bigint NOT NULL REFERENCES public.orders(id),\n    carrier varchar(32) NOT NULL,\n    tracking_no varchar(64)\n);".into(),
    }
}

fn build_daily_sales_view() -> MockTableStore {
    let columns = vec![
        make_col("sale_date", "date", false, false, false, false, false),
        make_col("order_count", "bigint", false, false, false, false, false),
        make_col("gross_krw", "numeric", false, false, false, false, false),
    ];
    let rows = (0..90)
        .map(|i| {
            make_readonly_row(
                format!("day-{i}"),
                vec![
                    Some(format!("2026-{:02}-{:02}", 12 - (i / 30), 28 - (i % 28))),
                    Some((210 + (i * 19) % 440).to_string()),
                    Some((28_400_000 + (i as i64 * 1_230_000) % 65_000_000).to_string()),
                ],
            )
        })
        .collect();
    MockTableStore {
        kind: "view".into(),
        editable: false,
        identity_mode: PgIdentityMode::None,
        primary_key_columns: vec![],
        read_only_reason: Some("뷰(view)는 읽기 전용입니다.".into()),
        columns,
        rows,
        ddl: "CREATE VIEW public.v_daily_sales AS\nSELECT date_trunc('day', created_at)::date AS sale_date,\n       COUNT(*) AS order_count,\n       SUM(amount_krw) AS gross_krw\nFROM public.orders\nWHERE status IN ('paid', 'shipping', 'delivered')\nGROUP BY 1\nORDER BY 1 DESC;".into(),
    }
}

fn build_cohort_table() -> MockTableStore {
    let columns = vec![
        make_col("cohort_month", "varchar", false, false, true, false, false),
        make_col("users", "integer", false, false, false, false, true),
        make_col("d30_retention", "numeric", false, false, false, false, true),
    ];
    let rows = (1..=12)
        .map(|m| {
            make_pk_row(
                format!("2026-{m:02}"),
                vec![
                    Some(format!("2026-{m:02}")),
                    Some((1_400 + m * 230).to_string()),
                    Some(format!("{:.1}", 38.5 + (m as f64 * 1.3) % 14.0)),
                ],
            )
        })
        .collect();
    MockTableStore {
        kind: "table".into(),
        editable: true,
        identity_mode: PgIdentityMode::PrimaryKey,
        primary_key_columns: vec!["cohort_month".into()],
        read_only_reason: None,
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
            payload: RedisValuePayload::String {
                value: "{\n  \"endpoint\": \"/v2/checkout\",\n  \"limit_per_min\": 600,\n  \"current\": 184,\n  \"burst_allowed\": true,\n  \"region\": \"ap-northeast-2\"\n}".into(),
                is_binary: false,
            },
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
                ("user:1042 (김민지)".into(), "98450".into()),
                ("user:2188 (이준호)".into(), "87120".into()),
                ("user:3891 (박서연)".into(), "74890".into()),
                ("user:4210 (정우진)".into(), "63200".into()),
                ("user:5109 (최하윤)".into(), "51400".into()),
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

    for i in 0..REDIS_GENERATED_KEY_COUNT {
        let (key, entry) = match i % 5 {
            0 => (
                format!("cache:product:kr:{:04}", i + 100),
                MockRedisEntry {
                    key_type: RedisKeyType::String,
                    ttl_seconds: Some(300 + (i as i64 * 17) % 7200),
                    payload: RedisValuePayload::String {
                        value: format!(
                            "{{\"sku\":\"SKU-KR-{i:05}\",\"price_krw\":{},\"stock\":{}}}",
                            19_000 + (i % 20) * 5_000,
                            (i * 7) % 150
                        ),
                        is_binary: false,
                    },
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
                format!("tags:campaign:{i:04}"),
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
                format!("ranking:category:{i:04}"),
                MockRedisEntry {
                    key_type: RedisKeyType::ZSet,
                    ttl_seconds: Some(14_400),
                    payload: RedisValuePayload::ZSet(vec![
                        (format!("SKU-KR-{i:05}"), format!("{}", 1000 + i)),
                        (format!("SKU-KR-{:05}", i + 1), format!("{}", 850 + i)),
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
                && let (Ok(na), Ok(nb)) = (sa.parse::<f64>(), sb.parse::<f64>())
            {
                return na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal);
            }
            sa.cmp(sb)
        }
    }
}

fn matches_filter(cell: Option<&str>, filter: &PgTableFilterInput, numeric: bool) -> bool {
    let target = filter.value.as_deref().unwrap_or("");
    match filter.operator {
        PgFilterOperator::IsNull => cell.is_none(),
        PgFilterOperator::IsNotNull => cell.is_some(),
        PgFilterOperator::Contains => cell
            .map(|v| v.to_lowercase().contains(&target.to_lowercase()))
            .unwrap_or(false),
        PgFilterOperator::Equals => cell == Some(target),
        PgFilterOperator::NotEquals => cell.is_some_and(|v| v != target),
        PgFilterOperator::StartsWith => cell
            .map(|v| v.to_lowercase().starts_with(&target.to_lowercase()))
            .unwrap_or(false),
        PgFilterOperator::EndsWith => cell
            .map(|v| v.to_lowercase().ends_with(&target.to_lowercase()))
            .unwrap_or(false),
        PgFilterOperator::Gt
        | PgFilterOperator::Gte
        | PgFilterOperator::Lt
        | PgFilterOperator::Lte => {
            let Some(val) = cell else { return false };
            let ord = compare_cell(&Some(val.to_string()), &Some(target.to_string()), numeric);
            match filter.operator {
                PgFilterOperator::Gt => ord.is_gt(),
                PgFilterOperator::Gte => ord.is_ge(),
                PgFilterOperator::Lt => ord.is_lt(),
                PgFilterOperator::Lte => ord.is_le(),
                _ => false,
            }
        }
    }
}

fn row_matches_expected(
    row: &PgDataRow,
    columns: &[PgColumnMeta],
    expected: &HashMap<String, Option<String>>,
) -> bool {
    for (col_name, exp_val) in expected {
        if let Some(col_ix) = columns.iter().position(|c| c.name == *col_name)
            && row.cells.get(col_ix).cloned().flatten() != *exp_val
        {
            return false;
        }
    }
    true
}

fn mock_foreign_keys(schema: &str, table: &str) -> Vec<PgForeignKeyLink> {
    if schema != "public" {
        return Vec::new();
    }
    let link = |name: &str,
                direction: PgForeignKeyDirection,
                local: &str,
                target_table: &str,
                target_col: &str| PgForeignKeyLink {
        constraint_name: name.into(),
        direction,
        local_columns: vec![local.into()],
        target_schema: "public".into(),
        target_table: target_table.into(),
        target_columns: vec![target_col.into()],
    };
    match table {
        "orders" => vec![
            link(
                "orders_customer_id_fkey",
                PgForeignKeyDirection::Outgoing,
                "customer_id",
                "customers",
                "id",
            ),
            link(
                "order_items_order_id_fkey",
                PgForeignKeyDirection::Incoming,
                "id",
                "order_items",
                "order_id",
            ),
            link(
                "payments_order_id_fkey",
                PgForeignKeyDirection::Incoming,
                "id",
                "payments",
                "order_id",
            ),
            link(
                "shipments_order_id_fkey",
                PgForeignKeyDirection::Incoming,
                "id",
                "shipments",
                "order_id",
            ),
        ],
        "customers" => vec![link(
            "orders_customer_id_fkey",
            PgForeignKeyDirection::Incoming,
            "id",
            "orders",
            "customer_id",
        )],
        "order_items" => vec![
            link(
                "order_items_order_id_fkey",
                PgForeignKeyDirection::Outgoing,
                "order_id",
                "orders",
                "id",
            ),
            link(
                "order_items_sku_fkey",
                PgForeignKeyDirection::Outgoing,
                "sku",
                "products",
                "sku",
            ),
        ],
        "products" => vec![link(
            "order_items_sku_fkey",
            PgForeignKeyDirection::Incoming,
            "sku",
            "order_items",
            "sku",
        )],
        "payments" => vec![link(
            "payments_order_id_fkey",
            PgForeignKeyDirection::Outgoing,
            "order_id",
            "orders",
            "id",
        )],
        "shipments" => vec![link(
            "shipments_order_id_fkey",
            PgForeignKeyDirection::Outgoing,
            "order_id",
            "orders",
            "id",
        )],
        _ => Vec::new(),
    }
}

fn payload_len(payload: &RedisValuePayload) -> u64 {
    match payload {
        RedisValuePayload::String { value, .. } => value.len() as u64,
        RedisValuePayload::Hash(v) => v.len() as u64,
        RedisValuePayload::List(v) => v.len() as u64,
        RedisValuePayload::Set(v) => v.len() as u64,
        RedisValuePayload::ZSet(v) => v.len() as u64,
        RedisValuePayload::Stream(v) => v.len() as u64,
        RedisValuePayload::Unsupported(_) => 0,
    }
}

#[async_trait]
impl DbGateBackend for MockBackend {
    fn is_mock(&self) -> bool {
        true
    }

    fn default_table_limit(&self) -> Option<usize> {
        None
    }

    async fn list_workspace_layout(&self) -> BackendResult<WorkspaceLayout> {
        let state = self.state.read().await;
        Ok(WorkspaceLayout {
            folders: state.folders.clone(),
            profiles: state.profiles.clone(),
        })
    }

    async fn save_connection(&self, input: SaveConnectionInput) -> BackendResult<SavedProfile> {
        let mut state = self.state.write().await;
        let id = input.id.unwrap_or_else(|| {
            let seq = state.next_seq;
            state.next_seq += 1;
            format!("prof-mock-{seq}")
        });
        let existing_app = state
            .profiles
            .iter()
            .find(|p| p.profile.id == id)
            .map(|p| ProfileAppearance {
                is_production: p.is_production,
                accent_hex: p.accent_hex,
            });
        let (
            engine,
            host,
            port,
            database,
            user,
            ssl_mode,
            db,
            username,
            tls,
            tls_verify,
            ssh_tunnel,
            ssl_certs,
        ) = match input.connect_input {
            ConnectInput::Postgres(PostgresConnectInput::Params {
                host,
                port,
                database,
                user,
                ssl_mode,
                ssh_tunnel,
                ssl_certs,
                ..
            }) => (
                EngineKind::Postgres,
                host,
                port.unwrap_or(5432),
                database,
                Some(user),
                ssl_mode,
                None,
                None,
                None,
                None,
                ssh_tunnel.map(|s| SavedSshTunnelProfile {
                    host: s.host,
                    port: s.port.unwrap_or(22),
                    user: s.user,
                    auth_mode: s.auth_mode,
                    private_key_path: s.private_key_path,
                    strict_host_key_check: s.strict_host_key_check.unwrap_or(false),
                }),
                ssl_certs.map(|c| SslCertSummary {
                    ca_cert_path: c.ca_cert_path,
                    client_cert_path: c.client_cert_path,
                    client_key_path: c.client_key_path,
                }),
            ),
            ConnectInput::Postgres(PostgresConnectInput::Uri {
                uri, ssl_certs, ..
            }) => (
                EngineKind::Postgres,
                uri,
                5432,
                Some("postgres".into()),
                Some("postgres".into()),
                Some("prefer".into()),
                None,
                None,
                None,
                None,
                None,
                ssl_certs.map(|c| SslCertSummary {
                    ca_cert_path: c.ca_cert_path,
                    client_cert_path: c.client_cert_path,
                    client_key_path: c.client_key_path,
                }),
            ),
            ConnectInput::Redis(RedisConnectInput::Params {
                host,
                port,
                db,
                username,
                tls,
                tls_verify,
                ssh_tunnel,
                ssl_certs,
                ..
            }) => (
                EngineKind::Redis,
                host,
                port.unwrap_or(6379),
                None,
                None,
                None,
                Some(db.unwrap_or(0)),
                username,
                tls,
                tls_verify,
                ssh_tunnel.map(|s| SavedSshTunnelProfile {
                    host: s.host,
                    port: s.port.unwrap_or(22),
                    user: s.user,
                    auth_mode: s.auth_mode,
                    private_key_path: s.private_key_path,
                    strict_host_key_check: s.strict_host_key_check.unwrap_or(false),
                }),
                ssl_certs.map(|c| SslCertSummary {
                    ca_cert_path: c.ca_cert_path,
                    client_cert_path: c.client_cert_path,
                    client_key_path: c.client_key_path,
                }),
            ),
            ConnectInput::Redis(RedisConnectInput::Uri {
                uri, ssl_certs, ..
            }) => (
                EngineKind::Redis,
                uri,
                6379,
                None,
                None,
                None,
                Some(0),
                None,
                Some(false),
                Some(false),
                None,
                ssl_certs.map(|c| SslCertSummary {
                    ca_cert_path: c.ca_cert_path,
                    client_cert_path: c.client_cert_path,
                    client_key_path: c.client_key_path,
                }),
            ),
        };
        let name = input
            .name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{host}:{port}"));
        let app = existing_app.unwrap_or_else(|| ProfileAppearance::default_for(engine));
        let core_profile = SavedConnectionProfile {
            id: id.clone(),
            name,
            engine,
            host,
            port,
            database,
            user,
            ssl_mode,
            pg_options: None,
            ssh_tunnel,
            db,
            username,
            tls,
            tls_verify,
            ssl_certs,
            folder_id: input.folder_id,
            sort_order: state.profiles.len() as i64,
            save_secrets: input.save_secrets,
            has_saved_password: input.save_secrets,
            has_saved_ssh_password: false,
            has_saved_ssh_passphrase: false,
            has_saved_client_key_password: false,
            updated_at: now_unix_secs(),
        };
        let saved_endpoint = ConnectionEndpoint::from_saved_profile(&core_profile);
        let saved = SavedProfile::from_core(core_profile, Some(app));
        if let Some(slot) = state.profiles.iter_mut().find(|p| p.profile.id == id) {
            *slot = saved.clone();
        } else {
            state.profiles.push(saved.clone());
        }
        for meta in state.live_sessions.values_mut() {
            if meta.profile_id.as_deref() == Some(id.as_str()) {
                if meta.endpoint == saved_endpoint {
                    meta.profile_name = saved.name().to_owned();
                    meta.reconnect_required = false;
                    meta.is_production = saved.is_production;
                    meta.accent_hex = saved.accent_hex;
                } else {
                    meta.reconnect_required = true;
                }
            }
        }
        Ok(saved)
    }

    async fn delete_saved_connection(&self, profile_id: &str) -> BackendResult<()> {
        let mut state = self.state.write().await;
        state.profiles.retain(|p| p.profile.id != profile_id);
        Ok(())
    }

    async fn save_connection_folder(&self, input: SaveFolderInput) -> BackendResult<SavedFolder> {
        let name = input.name.trim().to_owned();
        if name.is_empty() {
            return Err(CommandError::validation("폴더 이름을 입력하세요.", false));
        }
        let mut state = self.state.write().await;
        if let Some(existing_id) = input.id
            && let Some(folder) = state.folders.iter_mut().find(|f| f.id == existing_id)
        {
            folder.name = name;
            if let Some(collapsed) = input.collapsed {
                folder.collapsed = collapsed;
            }
            folder.updated_at = now_unix_secs();
            return Ok(folder.clone());
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let folder = SavedFolder {
            id: format!("folder-mock-{seq}"),
            name,
            collapsed: input.collapsed.unwrap_or(false),
            sort_order: state.folders.len() as i64,
            updated_at: now_unix_secs(),
        };
        state.folders.push(folder.clone());
        Ok(folder)
    }

    async fn delete_connection_folder(&self, folder_id: &str) -> BackendResult<WorkspaceLayout> {
        let mut state = self.state.write().await;
        state.folders.retain(|f| f.id != folder_id);
        for p in &mut state.profiles {
            if p.profile.folder_id.as_deref() == Some(folder_id) {
                p.profile.folder_id = None;
            }
        }
        Ok(WorkspaceLayout {
            folders: state.folders.clone(),
            profiles: state.profiles.clone(),
        })
    }

    async fn reorder_connections(
        &self,
        input: ReorderConnectionsInput,
    ) -> BackendResult<WorkspaceLayout> {
        let mut state = self.state.write().await;
        if let Some(order) = input.folder_order {
            for (idx, fid) in order.iter().enumerate() {
                if let Some(f) = state.folders.iter_mut().find(|f| &f.id == fid) {
                    f.sort_order = idx as i64;
                }
            }
            state.folders.sort_by_key(|f| f.sort_order);
        }
        if let Some(placements) = input.profile_placements {
            for pl in placements {
                if let Some(p) = state.profiles.iter_mut().find(|p| p.profile.id == pl.id) {
                    p.profile.folder_id = pl.folder_id;
                    p.profile.sort_order = pl.sort_order;
                }
            }
            state.profiles.sort_by_key(|p| p.profile.sort_order);
        }
        Ok(WorkspaceLayout {
            folders: state.folders.clone(),
            profiles: state.profiles.clone(),
        })
    }

    async fn set_profile_appearance(
        &self,
        profile_id: &str,
        appearance: ProfileAppearance,
    ) -> BackendResult<()> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "프로필 ID가 비어 있어 표시 설정을 저장할 수 없습니다.",
                false,
            ));
        }
        let mut state = self.state.write().await;
        if let Some(p) = state
            .profiles
            .iter_mut()
            .find(|p| p.profile.id == trimmed)
        {
            p.is_production = appearance.is_production;
            p.accent_hex = appearance.accent_hex;
        }
        for meta in state.live_sessions.values_mut() {
            if meta.profile_id.as_deref() == Some(trimmed) && !meta.reconnect_required {
                meta.is_production = appearance.is_production;
                meta.accent_hex = appearance.accent_hex;
            }
        }
        Ok(())
    }

    async fn connect(
        &self,
        input: ConnectInput,
        label: Option<String>,
        appearance: Option<ProfileAppearance>,
    ) -> BackendResult<ConnectSession> {
        let mut state = self.state.write().await;
        let seq = state.next_seq;
        state.next_seq += 1;
        let connection_id = format!("conn-mock-{seq}");

        match input {
            ConnectInput::Postgres(pg_in) => {
                let (host, port, database, user, ssl_mode, ssh_tunnel) = match pg_in {
                    PostgresConnectInput::Params {
                        host,
                        port,
                        database,
                        user,
                        ssl_mode,
                        ssh_tunnel,
                        ..
                    } => (
                        host,
                        port.unwrap_or(5432),
                        database.unwrap_or_else(|| "commerce".into()),
                        user,
                        ssl_mode.unwrap_or_else(|| "prefer".into()),
                        ssh_tunnel,
                    ),
                    PostgresConnectInput::Uri {
                        uri, ssh_tunnel, ..
                    } => (
                        uri,
                        5432,
                        "commerce".into(),
                        "postgres".into(),
                        "prefer".into(),
                        ssh_tunnel,
                    ),
                };
                let app =
                    appearance.unwrap_or_else(|| ProfileAppearance::default_for(EngineKind::Postgres));
                let name = label.unwrap_or_else(|| format!("{host}:{port}"));
                state.active_dbs.insert(connection_id.clone(), database.clone());
                state.ad_hoc_sessions.insert(
                    connection_id.clone(),
                    (
                        EngineKind::Postgres,
                        name.clone(),
                        host.clone(),
                        port,
                        app.is_production,
                        app.accent_hex,
                    ),
                );
                let info = ConnectionInfo {
                    host,
                    port,
                    database,
                    user,
                    ssl_mode,
                    ssl_active: app.is_production,
                    server_version: "PostgreSQL 16.4 (Mock)".into(),
                    ssh_tunnel: ssh_tunnel.map(|s| SshTunnelInfo {
                        host: s.host,
                        port: s.port.unwrap_or(22),
                        user: s.user,
                        auth_mode: s.auth_mode,
                    }),
                    ssl_certs: None,
                };
                let endpoint = ConnectionEndpoint::from_pg_info(&info);
                state.live_sessions.insert(
                    connection_id.clone(),
                    MockSessionMeta {
                        profile_id: None,
                        profile_name: name.clone(),
                        is_production: app.is_production,
                        accent_hex: app.accent_hex,
                        endpoint: endpoint.clone(),
                        reconnect_required: false,
                    },
                );
                Ok(ConnectSession::Postgres {
                    connection_id,
                    profile_id: None,
                    profile_name: name,
                    is_production: app.is_production,
                    accent_hex: app.accent_hex,
                    endpoint,
                    reconnect_required: false,
                    info,
                    relations: Self::relations_for_state(&state),
                    databases: vec![
                        "commerce".into(),
                        "warehouse".into(),
                        "billing".into(),
                        "postgres".into(),
                    ],
                })
            }
            ConnectInput::Redis(rd_in) => {
                let (host, port, db, username, tls, tls_verify, ssh_tunnel) = match rd_in {
                    RedisConnectInput::Params {
                        host,
                        port,
                        db,
                        username,
                        tls,
                        tls_verify,
                        ssh_tunnel,
                        ..
                    } => (
                        host,
                        port.unwrap_or(6379),
                        db.unwrap_or(0),
                        username,
                        tls.unwrap_or(false),
                        tls_verify.unwrap_or(false),
                        ssh_tunnel,
                    ),
                    RedisConnectInput::Uri {
                        uri, ssh_tunnel, ..
                    } => (uri, 6379, 0, None, false, false, ssh_tunnel),
                };
                let app =
                    appearance.unwrap_or_else(|| ProfileAppearance::default_for(EngineKind::Redis));
                let name = label.unwrap_or_else(|| format!("{host}:{port}"));
                state.active_dbs.insert(connection_id.clone(), db.to_string());
                state.ad_hoc_sessions.insert(
                    connection_id.clone(),
                    (
                        EngineKind::Redis,
                        name.clone(),
                        host.clone(),
                        port,
                        app.is_production,
                        app.accent_hex,
                    ),
                );
                let all_keys = Self::redis_entries(&state);
                let total = all_keys.len() as u64;
                let (db_size, db_size_known) = self.take_next_redis_connect_db_size(total);
                let page_keys: Vec<RedisKeyEntry> = all_keys.into_iter().take(200).collect();
                let has_more = (page_keys.len() as u64) < total;
                let info = RedisConnectionInfo {
                    host,
                    port,
                    db,
                    username,
                    tls_active: tls,
                    tls_verified: tls_verify,
                    server_version: "Redis 7.4.1 (Mock)".into(),
                    db_size,
                    db_size_known,
                    ssh_tunnel: ssh_tunnel.map(|s| SshTunnelInfo {
                        host: s.host,
                        port: s.port.unwrap_or(22),
                        user: s.user,
                        auth_mode: s.auth_mode,
                    }),
                    ssl_certs: None,
                };
                let endpoint = ConnectionEndpoint::from_redis_info(&info);
                state.live_sessions.insert(
                    connection_id.clone(),
                    MockSessionMeta {
                        profile_id: None,
                        profile_name: name.clone(),
                        is_production: app.is_production,
                        accent_hex: app.accent_hex,
                        endpoint: endpoint.clone(),
                        reconnect_required: false,
                    },
                );
                Ok(ConnectSession::Redis {
                    connection_id,
                    profile_id: None,
                    profile_name: name,
                    is_production: app.is_production,
                    accent_hex: app.accent_hex,
                    endpoint,
                    reconnect_required: false,
                    keys_stale: false,
                    info,
                    keys: page_keys,
                    cursor: if has_more { 200 } else { 0 },
                    has_more,
                    databases: (0..16).collect(),
                })
            }
        }
    }

    async fn test_connection(
        &self,
        input: ConnectInput,
        _profile_id: Option<&str>,
    ) -> BackendResult<TestConnectionResponse> {
        match input {
            ConnectInput::Postgres(PostgresConnectInput::Params {
                host,
                port,
                database,
                ssl_mode,
                ssh_tunnel,
                ..
            }) => Ok(TestConnectionResponse {
                engine: SavedEngine::Postgres,
                host,
                port: port.unwrap_or(5432),
                database: Some(database.unwrap_or_else(|| "postgres".into())),
                db: None,
                server_version: "PostgreSQL 16.4 (Mock)".into(),
                tls_active: ssl_mode.as_deref() != Some("disable"),
                tls_verified: matches!(ssl_mode.as_deref(), Some("verify-ca" | "verify-full")),
                ssl_mode: Some(ssl_mode.unwrap_or_else(|| "prefer".into())),
                ssh_active: ssh_tunnel.is_some(),
                elapsed_ms: 4,
            }),
            ConnectInput::Postgres(PostgresConnectInput::Uri { uri, ssh_tunnel, .. }) => {
                Ok(TestConnectionResponse {
                    engine: SavedEngine::Postgres,
                    host: uri,
                    port: 5432,
                    database: Some("postgres".into()),
                    db: None,
                    server_version: "PostgreSQL 16.4 (Mock)".into(),
                    tls_active: false,
                    tls_verified: false,
                    ssl_mode: Some("prefer".into()),
                    ssh_active: ssh_tunnel.is_some(),
                    elapsed_ms: 4,
                })
            }
            ConnectInput::Redis(RedisConnectInput::Params {
                host,
                port,
                db,
                tls,
                tls_verify,
                ssh_tunnel,
                ..
            }) => Ok(TestConnectionResponse {
                engine: SavedEngine::Redis,
                host,
                port: port.unwrap_or(6379),
                database: None,
                db: Some(db.unwrap_or(0)),
                server_version: "Redis 7.4.1 (Mock)".into(),
                tls_active: tls.unwrap_or(false),
                tls_verified: tls_verify.unwrap_or(false),
                ssl_mode: None,
                ssh_active: ssh_tunnel.is_some(),
                elapsed_ms: 2,
            }),
            ConnectInput::Redis(RedisConnectInput::Uri { uri, ssh_tunnel, .. }) => {
                Ok(TestConnectionResponse {
                    engine: SavedEngine::Redis,
                    host: uri,
                    port: 6379,
                    database: None,
                    db: Some(0),
                    server_version: "Redis 7.4.1 (Mock)".into(),
                    tls_active: false,
                    tls_verified: false,
                    ssl_mode: None,
                    ssh_active: ssh_tunnel.is_some(),
                    elapsed_ms: 2,
                })
            }
        }
    }

    async fn connect_saved_connection(
        &self,
        profile_id: &str,
        _secrets: Option<ConnectSecretsOverride>,
        database_override: Option<&str>,
    ) -> BackendResult<ConnectSession> {
        let mut state = self.state.write().await;
        let profile = state
            .profiles
            .iter()
            .find(|p| p.profile.id == profile_id)
            .cloned()
            .ok_or_else(|| {
                CommandError::validation(format!("알 수 없는 프로필입니다: {profile_id}"), false)
            })?;
        let base_id = format!("conn-{}", profile.profile.id);
        let connection_id = if state.live_sessions.contains_key(&base_id) {
            let seq = state.next_seq;
            state.next_seq += 1;
            format!("{base_id}-{seq}")
        } else {
            base_id
        };
        let endpoint = ConnectionEndpoint::from_saved_profile(&profile.profile);

        match profile.profile.engine {
            EngineKind::Postgres => {
                let db_name = database_override
                    .map(str::to_owned)
                    .or_else(|| profile.profile.database.clone())
                    .unwrap_or_else(|| "postgres".into());
                state
                    .active_dbs
                    .insert(connection_id.clone(), db_name.clone());
                let info = ConnectionInfo {
                    host: profile.profile.host,
                    port: profile.profile.port,
                    database: db_name,
                    user: profile.profile.user.unwrap_or_else(|| "postgres".into()),
                    ssl_mode: profile
                        .profile
                        .ssl_mode
                        .unwrap_or_else(|| "prefer".into()),
                    ssl_active: profile.is_production,
                    server_version: "PostgreSQL 16.4 (Mock)".into(),
                    ssh_tunnel: profile.profile.ssh_tunnel.map(|s| SshTunnelInfo {
                        host: s.host,
                        port: s.port,
                        user: s.user,
                        auth_mode: s.auth_mode,
                    }),
                    ssl_certs: profile.profile.ssl_certs,
                };
                state.live_sessions.insert(
                    connection_id.clone(),
                    MockSessionMeta {
                        profile_id: Some(profile.profile.id.clone()),
                        profile_name: profile.profile.name.clone(),
                        is_production: profile.is_production,
                        accent_hex: profile.accent_hex,
                        endpoint: endpoint.clone(),
                        reconnect_required: false,
                    },
                );
                let relations = Self::relations_for_state(&state);
                Ok(ConnectSession::Postgres {
                    connection_id,
                    profile_id: Some(profile.profile.id),
                    profile_name: profile.profile.name,
                    is_production: profile.is_production,
                    accent_hex: profile.accent_hex,
                    endpoint,
                    reconnect_required: false,
                    info,
                    relations,
                    databases: vec![
                        "commerce".into(),
                        "warehouse".into(),
                        "billing".into(),
                        "postgres".into(),
                    ],
                })
            }
            EngineKind::Redis => {
                let db_idx = database_override
                    .and_then(|s| s.parse::<i64>().ok())
                    .or(profile.profile.db)
                    .unwrap_or(0);
                state
                    .active_dbs
                    .insert(connection_id.clone(), db_idx.to_string());
                let all_keys = Self::redis_entries(&state);
                let total = all_keys.len() as u64;
                let (db_size, db_size_known) = self.take_next_redis_connect_db_size(total);
                let page_keys: Vec<RedisKeyEntry> = all_keys.into_iter().take(200).collect();
                let has_more = (page_keys.len() as u64) < total;
                let info = RedisConnectionInfo {
                    host: profile.profile.host,
                    port: profile.profile.port,
                    db: db_idx,
                    username: profile.profile.username,
                    tls_active: profile.profile.tls.unwrap_or(profile.is_production),
                    tls_verified: profile.profile.tls_verify.unwrap_or(profile.is_production),
                    server_version: "Redis 7.4.1 (Mock)".into(),
                    db_size,
                    db_size_known,
                    ssh_tunnel: profile.profile.ssh_tunnel.map(|s| SshTunnelInfo {
                        host: s.host,
                        port: s.port,
                        user: s.user,
                        auth_mode: s.auth_mode,
                    }),
                    ssl_certs: profile.profile.ssl_certs,
                };
                state.live_sessions.insert(
                    connection_id.clone(),
                    MockSessionMeta {
                        profile_id: Some(profile.profile.id.clone()),
                        profile_name: profile.profile.name.clone(),
                        is_production: profile.is_production,
                        accent_hex: profile.accent_hex,
                        endpoint: endpoint.clone(),
                        reconnect_required: false,
                    },
                );
                Ok(ConnectSession::Redis {
                    connection_id,
                    profile_id: Some(profile.profile.id),
                    profile_name: profile.profile.name,
                    is_production: profile.is_production,
                    accent_hex: profile.accent_hex,
                    endpoint,
                    reconnect_required: false,
                    keys_stale: false,
                    info,
                    keys: page_keys,
                    cursor: if has_more { 200 } else { 0 },
                    has_more,
                    databases: (0..16).collect(),
                })
            }
        }
    }

    async fn disconnect(&self, connection_id: &str) -> BackendResult<()> {
        let mut state = self.state.write().await;
        state.ad_hoc_sessions.remove(connection_id);
        state.live_sessions.remove(connection_id);
        state.active_dbs.remove(connection_id);
        Ok(())
    }

    async fn disconnect_all(&self) -> BackendResult<()> {
        let mut state = self.state.write().await;
        state.ad_hoc_sessions.clear();
        state.live_sessions.clear();
        state.active_dbs.clear();
        Ok(())
    }

    async fn refresh(&self, _connection_id: &str) -> BackendResult<RefreshResponse> {
        let state = self.state.read().await;
        let relations = Self::relations_for_state(&state)
            .into_iter()
            .map(|r| dbgate_core::Relation {
                schema: r.schema,
                name: r.name,
                kind: r.kind,
            })
            .collect();
        Ok(RefreshResponse {
            relations,
            databases: vec![
                "commerce".into(),
                "warehouse".into(),
                "billing".into(),
                "postgres".into(),
            ],
        })
    }

    async fn switch_database(
        &self,
        connection_id: &str,
        database: &str,
    ) -> BackendResult<ConnectSession> {
        let (ad_hoc, live_meta) = {
            let mut state = self.state.write().await;
            state
                .active_dbs
                .insert(connection_id.to_string(), database.to_string());
            (
                state.ad_hoc_sessions.get(connection_id).cloned(),
                state.live_sessions.get(connection_id).cloned(),
            )
        };

        if let Some((engine, name, host, port, is_production, accent_hex)) = ad_hoc {
            let state = self.state.read().await;
            return match engine {
                EngineKind::Postgres => {
                    let info = ConnectionInfo {
                        host,
                        port,
                        database: database.to_owned(),
                        user: "postgres".into(),
                        ssl_mode: "prefer".into(),
                        ssl_active: is_production,
                        server_version: "PostgreSQL 16.4 (Mock)".into(),
                        ssh_tunnel: None,
                        ssl_certs: None,
                    };
                    let endpoint = live_meta
                        .as_ref()
                        .map(|m| m.endpoint.clone())
                        .unwrap_or_else(|| ConnectionEndpoint::from_pg_info(&info));
                    Ok(ConnectSession::Postgres {
                        connection_id: connection_id.to_owned(),
                        profile_id: None,
                        profile_name: name,
                        is_production,
                        accent_hex,
                        endpoint,
                        reconnect_required: live_meta.is_some_and(|m| m.reconnect_required),
                        info,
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
                    let db_idx = database.parse::<i64>().unwrap_or(0);
                    let all_keys = Self::redis_entries(&state);
                    let total = all_keys.len() as u64;
                    let (db_size, db_size_known) = self.take_next_redis_connect_db_size(total);
                    let page_keys: Vec<RedisKeyEntry> = all_keys.into_iter().take(200).collect();
                    let has_more = (page_keys.len() as u64) < total;
                    let info = RedisConnectionInfo {
                        host,
                        port,
                        db: db_idx,
                        username: None,
                        tls_active: is_production,
                        tls_verified: is_production,
                        server_version: "Redis 7.4.1 (Mock)".into(),
                        db_size,
                        db_size_known,
                        ssh_tunnel: None,
                        ssl_certs: None,
                    };
                    let endpoint = live_meta
                        .as_ref()
                        .map(|m| m.endpoint.clone())
                        .unwrap_or_else(|| ConnectionEndpoint::from_redis_info(&info));
                    Ok(ConnectSession::Redis {
                        connection_id: connection_id.to_owned(),
                        profile_id: None,
                        profile_name: name,
                        is_production,
                        accent_hex,
                        endpoint,
                        reconnect_required: live_meta.is_some_and(|m| m.reconnect_required),
                        keys_stale: false,
                        info,
                        keys: page_keys,
                        cursor: if has_more { 200 } else { 0 },
                        has_more,
                        databases: (0..16).collect(),
                    })
                }
            };
        }

        let state = self.state.read().await;
        let profile_id = live_meta
            .as_ref()
            .and_then(|m| m.profile_id.clone())
            .unwrap_or_else(|| {
                connection_id
                    .strip_prefix("conn-")
                    .unwrap_or(connection_id)
                    .to_string()
            });
        let saved_profile = state
            .profiles
            .iter()
            .find(|p| p.profile.id == profile_id)
            .cloned();

        let (engine, profile_name, is_production, accent_hex, endpoint, reconnect_required) =
            if let Some(meta) = live_meta {
                (
                    meta.endpoint.engine,
                    meta.profile_name,
                    meta.is_production,
                    meta.accent_hex,
                    meta.endpoint,
                    meta.reconnect_required,
                )
            } else if let Some(ref p) = saved_profile {
                (
                    p.profile.engine,
                    p.profile.name.clone(),
                    p.is_production,
                    p.accent_hex,
                    ConnectionEndpoint::from_saved_profile(&p.profile),
                    false,
                )
            } else {
                return Err(CommandError::validation(
                    format!("알 수 없는 연결입니다: {connection_id}"),
                    false,
                ));
            };

        let ssh_tunnel = saved_profile
            .as_ref()
            .and_then(|p| p.profile.ssh_tunnel.as_ref())
            .map(|s| SshTunnelInfo {
                host: s.host.clone(),
                port: s.port,
                user: s.user.clone(),
                auth_mode: s.auth_mode,
            })
            .or_else(|| {
                endpoint.ssh_host.as_ref().map(|h| SshTunnelInfo {
                    host: h.clone(),
                    port: endpoint.ssh_port.unwrap_or(22),
                    user: endpoint.ssh_user.clone().unwrap_or_default(),
                    auth_mode: SshAuthMode::KeyFile,
                })
            });
        let ssl_certs = saved_profile
            .as_ref()
            .and_then(|p| p.profile.ssl_certs.clone());

        match engine {
            EngineKind::Postgres => {
                let info = ConnectionInfo {
                    host: endpoint.host.clone(),
                    port: endpoint.port,
                    database: database.to_owned(),
                    user: endpoint
                        .user
                        .clone()
                        .unwrap_or_else(|| "postgres".into()),
                    ssl_mode: endpoint
                        .ssl_mode
                        .clone()
                        .unwrap_or_else(|| "prefer".into()),
                    ssl_active: is_production,
                    server_version: "PostgreSQL 16.4 (Mock)".into(),
                    ssh_tunnel,
                    ssl_certs,
                };
                Ok(ConnectSession::Postgres {
                    connection_id: connection_id.to_owned(),
                    profile_id: Some(profile_id),
                    profile_name,
                    is_production,
                    accent_hex,
                    endpoint,
                    reconnect_required,
                    info,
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
                let db_idx = database.parse::<i64>().unwrap_or(0);
                let all_keys = Self::redis_entries(&state);
                let total = all_keys.len() as u64;
                let (db_size, db_size_known) = self.take_next_redis_connect_db_size(total);
                let page_keys: Vec<RedisKeyEntry> = all_keys.into_iter().take(200).collect();
                let has_more = (page_keys.len() as u64) < total;
                let tls_active = endpoint.ssl_mode.as_deref() != Some("plain");
                let tls_verified = endpoint.ssl_mode.as_deref() == Some("tls-verify");
                let info = RedisConnectionInfo {
                    host: endpoint.host.clone(),
                    port: endpoint.port,
                    db: db_idx,
                    username: endpoint.user.clone(),
                    tls_active,
                    tls_verified,
                    server_version: "Redis 7.4.1 (Mock)".into(),
                    db_size,
                    db_size_known,
                    ssh_tunnel,
                    ssl_certs,
                };
                Ok(ConnectSession::Redis {
                    connection_id: connection_id.to_owned(),
                    profile_id: Some(profile_id),
                    profile_name,
                    is_production,
                    accent_hex,
                    endpoint,
                    reconnect_required,
                    keys_stale: false,
                    info,
                    keys: page_keys,
                    cursor: if has_more { 200 } else { 0 },
                    has_more,
                    databases: (0..16).collect(),
                })
            }
        }
    }

    async fn execute(&self, _connection_id: &str, sql: &str) -> BackendResult<PgQueryResult> {
        let started = Instant::now();
        let trimmed = sql.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "실행할 SQL 쿼리가 비어 있습니다.",
                false,
            ));
        }
        let lower = trimmed.to_lowercase();
        let state = self.state.read().await;

        if lower.contains("group by") && lower.contains("segment") {
            let qr = QueryResult {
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
                count: 4,
                truncated: false,
                truncation_reason: None,
                statement_count: 1,
            };
            return Ok(PgQueryResult {
                result: qr,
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
            let qr = QueryResult {
                columns: vec!["total_orders".into(), "engine".into()],
                rows: vec![vec![
                    Some(count.to_string()),
                    Some("PostgreSQL 16.4 (Mock)".into()),
                ]],
                count: 1,
                truncated: false,
                truncation_reason: None,
                statement_count: 1,
            };
            return Ok(PgQueryResult {
                result: qr,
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
                result: QueryResult {
                    columns: store.columns.iter().map(|c| c.name.clone()).collect(),
                    rows,
                    count: n,
                    truncated: false,
                    truncation_reason: None,
                    statement_count: 1,
                },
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
                result: QueryResult {
                    columns: store.columns.iter().map(|c| c.name.clone()).collect(),
                    rows,
                    count: n,
                    truncated: false,
                    truncation_reason: None,
                    statement_count: 1,
                },
                elapsed_ms: started.elapsed().as_millis().max(2) as u64,
                summary: format!("{n}행"),
            });
        }

        Ok(PgQueryResult {
            result: QueryResult {
                columns: vec!["status".into(), "sql_preview".into()],
                rows: vec![vec![
                    Some("OK (Mock executed)".into()),
                    Some(trimmed.chars().take(120).collect()),
                ]],
                count: 1,
                truncated: false,
                truncation_reason: None,
                statement_count: 1,
            },
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
            summary: "1행 영향받음".into(),
        })
    }

    async fn pg_schema_catalog_in_database(
        &self,
        _connection_id: &str,
        _expected_database: Option<&str>,
    ) -> BackendResult<PgSchemaCatalog> {
        let state = self.state.read().await;
        let mut schemas: Vec<String> = Vec::new();
        let mut relations: Vec<PgCatalogRelation> = Vec::new();
        let mut keys: Vec<&(String, String)> = state.pg_tables.keys().collect();
        keys.sort();
        for (schema, name) in keys {
            if !schemas.contains(schema) {
                schemas.push(schema.clone());
            }
            if let Some(store) = state.pg_tables.get(&(schema.clone(), name.clone())) {
                relations.push(PgCatalogRelation {
                    schema: schema.clone(),
                    name: name.clone(),
                    kind: store.kind.clone(),
                    columns: store
                        .columns
                        .iter()
                        .map(|c| PgCatalogColumn {
                            name: c.name.clone(),
                            type_name: c.type_name.clone(),
                            nullable: c.nullable,
                            is_primary_key: c.is_primary_key,
                        })
                        .collect(),
                });
            }
        }
        let keywords = [
            ("merge", "U"),
            ("materialized", "U"),
            ("tablesample", "T"),
            ("grouping", "C"),
            ("rollup", "U"),
            ("cube", "U"),
            ("concurrently", "T"),
            ("overriding", "U"),
            ("json_array", "C"),
            ("json_object", "C"),
            ("generic_plan", "U"),
        ]
        .into_iter()
        .map(|(word, category)| PgCatalogKeyword {
            word: word.to_owned(),
            category: category.to_owned(),
        })
        .collect();

        let functions = vec![
            PgCatalogFunction {
                schema: "public".into(),
                name: "similarity".into(),
                args: "text, text".into(),
                return_type: "real".into(),
                is_aggregate: false,
                is_window: false,
            },
            PgCatalogFunction {
                schema: "pg_catalog".into(),
                name: "any_value".into(),
                args: "anyelement".into(),
                return_type: "anyelement".into(),
                is_aggregate: true,
                is_window: false,
            },
            PgCatalogFunction {
                schema: "pg_catalog".into(),
                name: "gen_random_uuid".into(),
                args: String::new(),
                return_type: "uuid".into(),
                is_aggregate: false,
                is_window: false,
            },
            PgCatalogFunction {
                schema: "pg_catalog".into(),
                name: "date_bin".into(),
                args: "interval, timestamp with time zone, timestamp with time zone".into(),
                return_type: "timestamp with time zone".into(),
                is_aggregate: false,
                is_window: false,
            },
            PgCatalogFunction {
                schema: "pg_catalog".into(),
                name: "pg_input_is_valid".into(),
                args: "text, text".into(),
                return_type: "boolean".into(),
                is_aggregate: false,
                is_window: false,
            },
        ];

        Ok(PgSchemaCatalog {
            server_version: Some("PostgreSQL 16.4 (Mock)".into()),
            server_version_num: Some(160_004),
            schemas,
            relations,
            keywords,
            functions,
        })
    }

    async fn explain_in_database(
        &self,
        _connection_id: &str,
        _expected_database: Option<&str>,
        sql: &str,
        mode: ExplainMode,
    ) -> BackendResult<PgExplainPlan> {
        let started = Instant::now();
        let (_wrapped, body) = build_explain_sql(sql, mode)?;
        let analyze = mode == ExplainMode::Analyze;
        let sample = if analyze {
            r#"[
              {
                "Plan": {
                  "Node Type": "Sort",
                  "Startup Cost": 1482.35,
                  "Total Cost": 1482.37,
                  "Plan Rows": 4,
                  "Plan Width": 92,
                  "Actual Startup Time": 18.420,
                  "Actual Total Time": 18.432,
                  "Actual Rows": 4,
                  "Actual Loops": 1,
                  "Sort Key": ["(sum(o.amount_krw)) DESC"],
                  "Sort Method": "quicksort",
                  "Sort Space Used": 25,
                  "Shared Hit Blocks": 418,
                  "Shared Read Blocks": 12,
                  "Plans": [
                    {
                      "Node Type": "Aggregate",
                      "Strategy": "Hashed",
                      "Parent Relationship": "Outer",
                      "Startup Cost": 1482.10,
                      "Total Cost": 1482.22,
                      "Plan Rows": 4,
                      "Plan Width": 92,
                      "Group Key": ["c.segment"],
                      "Actual Startup Time": 18.310,
                      "Actual Total Time": 18.360,
                      "Actual Rows": 4,
                      "Actual Loops": 1,
                      "Peak Memory Usage": 32,
                      "Shared Hit Blocks": 418,
                      "Shared Read Blocks": 12,
                      "Plans": [
                        {
                          "Node Type": "Hash Join",
                          "Join Type": "Inner",
                          "Parent Relationship": "Outer",
                          "Startup Cost": 28.40,
                          "Total Cost": 1356.80,
                          "Plan Rows": 4200,
                          "Plan Width": 32,
                          "Hash Cond": "(o.customer_id = c.id)",
                          "Actual Startup Time": 0.610,
                          "Actual Total Time": 15.840,
                          "Actual Rows": 8244,
                          "Actual Loops": 1,
                          "Shared Hit Blocks": 418,
                          "Shared Read Blocks": 12,
                          "Plans": [
                            {
                              "Node Type": "Seq Scan",
                              "Parent Relationship": "Outer",
                              "Relation Name": "orders",
                              "Schema": "public",
                              "Alias": "o",
                              "Startup Cost": 0.00,
                              "Total Cost": 1185.00,
                              "Plan Rows": 4200,
                              "Plan Width": 24,
                              "Filter": "(status = ANY ('{paid,shipping,delivered}'::text[]))",
                              "Rows Removed by Filter": 41756,
                              "Actual Startup Time": 0.015,
                              "Actual Total Time": 11.920,
                              "Actual Rows": 8244,
                              "Actual Loops": 1,
                              "Shared Hit Blocks": 392,
                              "Shared Read Blocks": 12
                            },
                            {
                              "Node Type": "Hash",
                              "Parent Relationship": "Inner",
                              "Startup Cost": 18.40,
                              "Total Cost": 18.40,
                              "Plan Rows": 800,
                              "Plan Width": 20,
                              "Hash Buckets": 1024,
                              "Hash Batches": 1,
                              "Peak Memory Usage": 44,
                              "Actual Startup Time": 0.560,
                              "Actual Total Time": 0.561,
                              "Actual Rows": 800,
                              "Actual Loops": 1,
                              "Shared Hit Blocks": 26,
                              "Plans": [
                                {
                                  "Node Type": "Index Scan",
                                  "Parent Relationship": "Outer",
                                  "Index Name": "customers_pkey",
                                  "Relation Name": "customers",
                                  "Schema": "public",
                                  "Alias": "c",
                                  "Startup Cost": 0.28,
                                  "Total Cost": 18.40,
                                  "Plan Rows": 800,
                                  "Plan Width": 20,
                                  "Actual Startup Time": 0.012,
                                  "Actual Total Time": 0.340,
                                  "Actual Rows": 800,
                                  "Actual Loops": 1,
                                  "Shared Hit Blocks": 26
                                }
                              ]
                            }
                          ]
                        }
                      ]
                    }
                  ]
                },
                "Planning Time": 0.428,
                "Execution Time": 18.514
              }
            ]"#
        } else {
            r#"[
              {
                "Plan": {
                  "Node Type": "Sort",
                  "Startup Cost": 1482.35,
                  "Total Cost": 1482.37,
                  "Plan Rows": 4,
                  "Plan Width": 92,
                  "Sort Key": ["(sum(o.amount_krw)) DESC"],
                  "Plans": [
                    {
                      "Node Type": "Aggregate",
                      "Strategy": "Hashed",
                      "Parent Relationship": "Outer",
                      "Startup Cost": 1482.10,
                      "Total Cost": 1482.22,
                      "Plan Rows": 4,
                      "Plan Width": 92,
                      "Group Key": ["c.segment"],
                      "Plans": [
                        {
                          "Node Type": "Hash Join",
                          "Join Type": "Inner",
                          "Parent Relationship": "Outer",
                          "Startup Cost": 28.40,
                          "Total Cost": 1356.80,
                          "Plan Rows": 4200,
                          "Plan Width": 32,
                          "Hash Cond": "(o.customer_id = c.id)",
                          "Plans": [
                            {
                              "Node Type": "Seq Scan",
                              "Parent Relationship": "Outer",
                              "Relation Name": "orders",
                              "Schema": "public",
                              "Alias": "o",
                              "Startup Cost": 0.00,
                              "Total Cost": 1185.00,
                              "Plan Rows": 4200,
                              "Plan Width": 24,
                              "Filter": "(status = ANY ('{paid,shipping,delivered}'::text[]))"
                            },
                            {
                              "Node Type": "Hash",
                              "Parent Relationship": "Inner",
                              "Startup Cost": 18.40,
                              "Total Cost": 18.40,
                              "Plan Rows": 800,
                              "Plan Width": 20,
                              "Plans": [
                                {
                                  "Node Type": "Index Scan",
                                  "Parent Relationship": "Outer",
                                  "Index Name": "customers_pkey",
                                  "Relation Name": "customers",
                                  "Schema": "public",
                                  "Alias": "c",
                                  "Startup Cost": 0.28,
                                  "Total Cost": 18.40,
                                  "Plan Rows": 800,
                                  "Plan Width": 20
                                }
                              ]
                            }
                          ]
                        }
                      ]
                    }
                  ]
                }
              }
            ]"#
        };

        parse_explain_json(sample, &body, mode, started.elapsed().as_millis().max(2) as u64)
    }

    async fn pg_get_ddl(
        &self,
        _connection_id: &str,
        schema: &str,
        table: &str,
    ) -> BackendResult<PgDdl> {
        let started = Instant::now();
        let state = self.state.read().await;
        let store = state
            .pg_tables
            .get(&(schema.to_string(), table.to_string()))
            .ok_or_else(|| {
                CommandError::sql(None, format!("릴레이션 {schema}.{table}을(를) 찾을 수 없습니다."))
            })?;
        Ok(PgDdl {
            schema: schema.to_string(),
            name: table.to_string(),
            kind: store.kind.clone(),
            ddl: store.ddl.clone(),
            notes: vec![],
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn pg_load_table_data(
        &self,
        _connection_id: &str,
        schema: &str,
        table: &str,
        options: PgTableQueryOptions,
    ) -> BackendResult<PgTableData> {
        let started = Instant::now();
        let state = self.state.read().await;
        let store = state
            .pg_tables
            .get(&(schema.to_string(), table.to_string()))
            .ok_or_else(|| {
                CommandError::sql(None, format!("릴레이션 {schema}.{table}을(를) 찾을 수 없습니다."))
            })?;

        let filter_lower = options
            .quick_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let compiled_where = match options.where_clause.as_deref() {
            Some(raw) => super::mock_where::CompiledMockWhere::parse(raw, &store.columns)?,
            None => None,
        };

        let mut rows: Vec<PgDataRow> = store
            .rows
            .iter()
            .filter(|r| {
                if let Some(ref needle) = filter_lower {
                    let matched = r.cells.iter().any(|c| {
                        c.as_deref()
                            .map(|v| v.to_lowercase().contains(needle))
                            .unwrap_or_else(|| needle == "null")
                    });
                    if !matched {
                        return false;
                    }
                }
                if let Some(ref expr) = compiled_where
                    && !expr.matches(r)
                {
                    return false;
                }
                for flt in &options.filters {
                    let Some((col_ix, col_meta)) = store
                        .columns
                        .iter()
                        .enumerate()
                        .find(|(_, c)| c.name == flt.column)
                    else {
                        return false;
                    };
                    let numeric = matches!(
                        col_meta.type_name.as_str(),
                        "bigint" | "integer" | "numeric" | "int4" | "int8"
                    );
                    let cell = r.cells.get(col_ix).and_then(|c| c.as_deref());
                    if !matches_filter(cell, flt, numeric) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        let total_rows = rows.len();

        if !options.sort.is_empty() {
            let sort_specs: Vec<(usize, bool, PgSortDirection)> = options
                .sort
                .iter()
                .filter_map(|s| {
                    let (col_ix, col_meta) = store
                        .columns
                        .iter()
                        .enumerate()
                        .find(|(_, c)| c.name == s.column)?;
                    let numeric = matches!(
                        col_meta.type_name.as_str(),
                        "bigint" | "integer" | "numeric" | "int4" | "int8"
                    );
                    Some((col_ix, numeric, s.direction))
                })
                .collect();

            if !sort_specs.is_empty() {
                rows.sort_by(|a, b| {
                    for &(col_ix, numeric, dir) in &sort_specs {
                        let ord = compare_cell(&a.cells[col_ix], &b.cells[col_ix], numeric);
                        let directed = match dir {
                            PgSortDirection::Asc => ord,
                            PgSortDirection::Desc => ord.reverse(),
                        };
                        if directed != std::cmp::Ordering::Equal {
                            return directed;
                        }
                    }
                    std::cmp::Ordering::Equal
                });
            }
        }

        let offset = options.offset;
        let effective_limit = options.limit.unwrap_or(total_rows.max(1));
        let paged_rows: Vec<PgDataRow> = if let Some(limit) = options.limit {
            rows.into_iter().skip(offset).take(limit).collect()
        } else {
            rows.into_iter().skip(offset).collect()
        };
        let has_more = options
            .limit
            .is_some_and(|lim| offset.saturating_add(lim) < total_rows);

        Ok(PgTableData {
            schema: schema.to_string(),
            name: table.to_string(),
            kind: store.kind.clone(),
            editable: store.editable,
            identity_mode: store.identity_mode,
            primary_key_columns: store.primary_key_columns.clone(),
            serial_columns: Vec::new(),
            read_only_reason: store.read_only_reason.clone(),
            columns: store.columns.clone(),
            foreign_keys: mock_foreign_keys(schema, table),
            rows: paged_rows,
            limit: effective_limit,
            offset,
            has_more,
            total_rows: Some(total_rows),
            truncated: has_more,
            truncation_reason: if has_more {
                Some(TruncationReason::Rows)
            } else {
                None
            },
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn pg_apply_table_changes(
        &self,
        _connection_id: &str,
        changes: PgTableChangesInput,
    ) -> BackendResult<PgApplyResult> {
        let started = Instant::now();
        let mut state = self.state.write().await;
        let mut next_id = state.next_insert_id;

        let store = state
            .pg_tables
            .get_mut(&(changes.schema.clone(), changes.name.clone()))
            .ok_or_else(|| {
                CommandError::sql(
                    None,
                    format!("릴레이션 {}.{}을(를) 찾을 수 없습니다.", changes.schema, changes.name),
                )
            })?;
        if !store.editable {
            return Err(CommandError::validation(
                format!("{}.{} 테이블은 읽기 전용입니다.", changes.schema, changes.name),
                false,
            ));
        }

        for upd in &changes.updates {
            let row = store
                .rows
                .iter()
                .find(|r| r.identity == upd.identity)
                .ok_or_else(|| {
                    CommandError::sql(
                        None,
                        "대상 행을 찾을 수 없거나 다른 세션에서 이미 삭제되었습니다.",
                    )
                })?;
            if !upd.expected_cells.is_empty()
                && !row_matches_expected(row, &store.columns, &upd.expected_cells)
            {
                return Err(CommandError::sql(
                    None,
                    "낙관적 동시성 충돌: 다른 세션에서 해당 행이 수정되었습니다.",
                ));
            }
        }
        for del in &changes.deletes {
            let row = store
                .rows
                .iter()
                .find(|r| r.identity == del.identity)
                .ok_or_else(|| {
                    CommandError::sql(
                        None,
                        "삭제 대상 행을 찾을 수 없거나 이미 삭제되었습니다.",
                    )
                })?;
            if !del.expected_cells.is_empty()
                && !row_matches_expected(row, &store.columns, &del.expected_cells)
            {
                return Err(CommandError::sql(
                    None,
                    "낙관적 동시성 충돌: 다른 세션에서 해당 행이 수정되었습니다.",
                ));
            }
        }

        let mut updated = 0usize;
        for upd in &changes.updates {
            if let Some(row) = store.rows.iter_mut().find(|r| r.identity == upd.identity) {
                for (col_name, cell_val) in &upd.changes {
                    if let Some((col_ix, meta)) = store
                        .columns
                        .iter()
                        .enumerate()
                        .find(|(_, c)| c.name == *col_name)
                        && meta.editable
                    {
                        row.cells[col_ix] = match cell_val {
                            PgCellValue::Null => None,
                            PgCellValue::Default => None,
                            PgCellValue::Value { value } => Some(value.clone()),
                        };
                    }
                }
                updated += 1;
            }
        }

        let mut deleted = 0usize;
        if !changes.deletes.is_empty() {
            let before = store.rows.len();
            store
                .rows
                .retain(|r| !changes.deletes.iter().any(|d| d.identity == r.identity));
            deleted = before - store.rows.len();
        }

        let mut inserted = 0usize;
        for ins in changes.inserts {
            let new_id = next_id;
            next_id += 1;
            let mut cells = vec![None; store.columns.len()];
            for (col_ix, col) in store.columns.iter().enumerate() {
                if let Some(val) = ins.values.get(&col.name) {
                    cells[col_ix] = match val {
                        PgCellValue::Null => None,
                        PgCellValue::Default => {
                            if col.is_primary_key {
                                Some(new_id.to_string())
                            } else {
                                None
                            }
                        }
                        PgCellValue::Value { value } => Some(value.clone()),
                    };
                } else if col.is_primary_key {
                    cells[col_ix] = Some(new_id.to_string());
                }
            }
            let pk_val = cells[0].clone().unwrap_or_else(|| new_id.to_string());
            store.rows.insert(0, make_pk_row(pk_val, cells));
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

    async fn redis_scan(
        &self,
        _connection_id: &str,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> BackendResult<RedisScanPage> {
        let started = Instant::now();
        let state = self.state.read().await;
        let pat = pattern.unwrap_or("*");
        let page_size = count.unwrap_or(200).max(1);
        let start = cursor.unwrap_or(0) as usize;

        let matched: Vec<RedisKeyEntry> = state
            .redis_keys
            .iter()
            .filter_map(|k| {
                let entry = state.redis_store.get(k)?;
                if !matches_glob(pat, k) {
                    return None;
                }
                Some(RedisKeyEntry {
                    key: k.clone(),
                    key_type: entry.key_type.clone(),
                    ttl_seconds: entry.ttl_seconds,
                })
            })
            .collect();

        let keys: Vec<RedisKeyEntry> = matched
            .iter()
            .skip(start)
            .take(page_size)
            .cloned()
            .collect();
        let next_pos = start.saturating_add(keys.len());
        let has_more = next_pos < matched.len();
        let next_cursor = if has_more { next_pos as u64 } else { 0 };

        let total_db_keys_known = self
            .next_redis_scan_db_size_known
            .lock()
            .unwrap()
            .take()
            .unwrap_or(true);
        let total_db_keys = if total_db_keys_known {
            state.redis_keys.len() as u64
        } else {
            keys.len() as u64
        };

        Ok(RedisScanPage {
            keys,
            cursor: next_cursor,
            has_more,
            total_db_keys,
            total_db_keys_known,
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn redis_get(&self, _connection_id: &str, key: &str) -> BackendResult<RedisKeyDetail> {
        let started = Instant::now();
        let state = self.state.read().await;
        if let Some(entry) = state.redis_store.get(key) {
            Ok(RedisKeyDetail {
                key: key.to_string(),
                exists: true,
                key_type: entry.key_type.clone(),
                ttl_seconds: entry.ttl_seconds,
                total_length: payload_len(&entry.payload),
                truncated: false,
                truncation_reason: None,
                payload: entry.payload.clone(),
                row_is_binary: Vec::new(),
                elapsed_ms: started.elapsed().as_millis().max(1) as u64,
            })
        } else {
            Ok(RedisKeyDetail {
                key: key.to_string(),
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
                row_is_binary: Vec::new(),
                elapsed_ms: started.elapsed().as_millis().max(1) as u64,
            })
        }
    }

    async fn redis_mutate_key(
        &self,
        connection_id: &str,
        mutation: RedisKeyMutationInput,
    ) -> BackendResult<RedisKeyDetail> {
        let key_to_reload = {
            let mut state = self.state.write().await;
            match mutation {
                RedisKeyMutationInput::StringSet {
                    key,
                    value,
                    ttl_seconds,
                    expected_value,
                } => {
                    if let Some(ttl) = ttl_seconds
                        && ttl != -1
                        && ttl < 1
                    {
                        return Err(CommandError::validation(
                            "TTL은 -1(만료 없음) 또는 1 이상의 정수(초)여야 합니다.",
                            false,
                        ));
                    }
                    if let Some(entry) = state.redis_store.get_mut(&key) {
                        if entry.key_type != RedisKeyType::String {
                            return Err(CommandError::redis_command(
                                Some("WRONGTYPE".into()),
                                "WRONGTYPE Operation against a key holding the wrong kind of value",
                            ));
                        }
                        if let Some(expected) = expected_value.as_deref()
                            && !matches!(
                                &entry.payload,
                                RedisValuePayload::String { value: cur, .. } if cur == expected
                            )
                        {
                            return Err(CommandError::validation(
                                "다른 클라이언트에서 문자열 값이 변경되었습니다. 새로고침 후 다시 시도하세요.",
                                false,
                            ));
                        }
                        entry.payload = RedisValuePayload::String {
                            value,
                            is_binary: false,
                        };
                        if let Some(ttl) = ttl_seconds {
                            entry.ttl_seconds = if ttl == -1 { None } else { Some(ttl) };
                        }
                    } else {
                        if expected_value.is_some() {
                            return Err(CommandError::validation(
                                "대상 키가 만료되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요.",
                                false,
                            ));
                        }
                        state.redis_keys.insert(0, key.clone());
                        state.redis_store.insert(
                            key.clone(),
                            MockRedisEntry {
                                key_type: RedisKeyType::String,
                                ttl_seconds: ttl_seconds.filter(|t| *t > 0),
                                payload: RedisValuePayload::String {
                                    value,
                                    is_binary: false,
                                },
                            },
                        );
                    }
                    key
                }
                RedisKeyMutationInput::SetTtl { key, ttl_seconds } => {
                    if ttl_seconds != -1 && ttl_seconds < 1 {
                        return Err(CommandError::validation(
                            "TTL은 -1(만료 없음) 또는 1 이상의 정수(초)여야 합니다.",
                            false,
                        ));
                    }
                    if let Some(entry) = state.redis_store.get_mut(&key) {
                        entry.ttl_seconds = if ttl_seconds == -1 {
                            None
                        } else {
                            Some(ttl_seconds)
                        };
                    }
                    key
                }
                RedisKeyMutationInput::HashSet {
                    key,
                    field,
                    value,
                    original_field,
                    expected_original_value,
                } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Hash(ref mut pairs) = entry.payload
                    {
                        let is_rename = original_field
                            .as_deref()
                            .is_some_and(|orig| orig != field.as_str());
                        if is_rename && pairs.iter().any(|(f, _)| f == &field) {
                            return Err(CommandError::validation(
                                format!(
                                    "해시 필드 '{field}'이(가) 이미 존재합니다. 다른 필드 이름을 입력하세요."
                                ),
                                false,
                            ));
                        }
                        if let Some(expected) = expected_original_value.as_deref() {
                            let check_field = original_field.as_deref().unwrap_or(field.as_str());
                            let matches_orig = pairs
                                .iter()
                                .any(|(f, v)| f == check_field && v == expected);
                            if !matches_orig {
                                return Err(CommandError::validation(
                                    "다른 클라이언트에서 원본 해시 필드가 변경되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요.",
                                    false,
                                ));
                            }
                        }
                        if let Some(orig) = original_field
                            && orig != field
                        {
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
                RedisKeyMutationInput::HashDelete { key, field } => {
                    let mut became_empty = false;
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Hash(ref mut pairs) = entry.payload
                    {
                        pairs.retain(|(f, _)| *f != field);
                        became_empty = pairs.is_empty();
                    }
                    if became_empty {
                        state.redis_store.remove(&key);
                        state.redis_keys.retain(|k| k != &key);
                    }
                    key
                }
                RedisKeyMutationInput::ListPush {
                    key,
                    value,
                    position,
                } => {
                    let head = matches!(position, Some(RedisListPushPosition::Head));
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::List(ref mut items) = entry.payload
                    {
                        if head {
                            items.insert(0, value);
                        } else {
                            items.push(value);
                        }
                    }
                    key
                }
                RedisKeyMutationInput::ListSet {
                    key,
                    index,
                    value,
                    expected_value,
                } => {
                    if index < 0 {
                        return Err(CommandError::validation(
                            "List 인덱스는 0 이상이어야 합니다.",
                            false,
                        ));
                    }
                    let ix = index as usize;
                    if let Some(expected) = expected_value {
                        let matched = state.redis_store.get(&key).is_some_and(|entry| match &entry.payload {
                            RedisValuePayload::List(items) => {
                                items.get(ix).map(String::as_str) == Some(expected.as_str())
                            }
                            _ => false,
                        });
                        if !matched {
                            return Err(CommandError {
                                kind: ErrorKind::Validation,
                                code: Some(REDIS_LIST_ITEM_CHANGED_CODE.to_owned()),
                                message: "편집 중이던 List 항목의 원본 값이 변경되었거나 이동되어 저장을 취소했습니다. 최신 목록을 확인한 뒤 다시 반영하세요.".to_owned(),
                                disconnected: false,
                            });
                        }
                    }
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::List(ref mut items) = entry.payload
                        && ix < items.len()
                    {
                        items[ix] = value;
                    }
                    key
                }
                RedisKeyMutationInput::SetAdd { key, member } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Set(ref mut members) = entry.payload
                        && !members.contains(&member)
                    {
                        members.push(member);
                    }
                    key
                }
                RedisKeyMutationInput::SetRemove { key, member } => {
                    let mut became_empty = false;
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::Set(ref mut members) = entry.payload
                    {
                        members.retain(|m| *m != member);
                        became_empty = members.is_empty();
                    }
                    if became_empty {
                        state.redis_store.remove(&key);
                        state.redis_keys.retain(|k| k != &key);
                    }
                    key
                }
                RedisKeyMutationInput::ZsetAdd { key, member, score } => {
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::ZSet(ref mut members) = entry.payload
                    {
                        let score_str = if score.fract() == 0.0 {
                            format!("{}", score as i64)
                        } else {
                            score.to_string()
                        };
                        if let Some(existing) = members.iter_mut().find(|(m, _)| *m == member) {
                            existing.1 = score_str;
                        } else {
                            members.push((member, score_str));
                        }
                        members.sort_by(|a, b| {
                            let sa = a.1.parse::<f64>().unwrap_or(0.0);
                            let sb = b.1.parse::<f64>().unwrap_or(0.0);
                            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
                        });
                    }
                    key
                }
                RedisKeyMutationInput::ZsetRemove { key, member } => {
                    let mut became_empty = false;
                    if let Some(entry) = state.redis_store.get_mut(&key)
                        && let RedisValuePayload::ZSet(ref mut members) = entry.payload
                    {
                        members.retain(|(m, _)| *m != member);
                        became_empty = members.is_empty();
                    }
                    if became_empty {
                        state.redis_store.remove(&key);
                        state.redis_keys.retain(|k| k != &key);
                    }
                    key
                }
            }
        };

        self.redis_get(connection_id, &key_to_reload).await
    }

    async fn redis_execute(
        &self,
        connection_id: &str,
        command: &str,
    ) -> BackendResult<RedisCommandOutput> {
        let started = Instant::now();
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "실행할 Redis 명령어가 비어 있습니다.",
                false,
            ));
        }
        let sanitized_command = sanitize_redis_command_for_history(trimmed);
        let detected_db = detect_redis_db_change_in_script(trimmed);
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        let verb = parts[0].to_ascii_uppercase();

        if let Some(next_db) = detected_db {
            self.state
                .write()
                .await
                .active_dbs
                .insert(connection_id.to_owned(), next_db.to_string());
        }

        let state = self.state.read().await;
        let current_db = state
            .active_dbs
            .get(connection_id)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        let (kind, text, columns, rows) = match verb.as_str() {
            "PING" => (RedisValueKind::Simple, "PONG".to_string(), vec![], vec![]),
            "RESET" => (RedisValueKind::Simple, "RESET".to_string(), vec![], vec![]),
            "SELECT" => {
                if detected_db.is_some() {
                    (RedisValueKind::Simple, "OK".to_string(), vec![], vec![])
                } else {
                    return Err(CommandError::redis_command(
                        Some("ERR".into()),
                        "ERR value is not an integer or out of range",
                    ));
                }
            }
            "DBSIZE" => (
                RedisValueKind::Integer,
                format!("(integer) {}", state.redis_keys.len()),
                vec![],
                vec![],
            ),
            "GET" => {
                let key = parts.get(1).copied().unwrap_or("");
                match state.redis_store.get(key) {
                    Some(MockRedisEntry {
                        payload: RedisValuePayload::String { value, .. },
                        ..
                    }) => (RedisValueKind::Bulk, value.clone(), vec![], vec![]),
                    Some(_) => {
                        return Err(CommandError::redis_command(
                            Some("WRONGTYPE".into()),
                            "WRONGTYPE Operation against a key holding the wrong kind of value",
                        ));
                    }
                    None => (RedisValueKind::Nil, "(nil)".into(), vec![], vec![]),
                }
            }
            "HGETALL" => {
                let key = parts.get(1).copied().unwrap_or("");
                match state.redis_store.get(key) {
                    Some(MockRedisEntry {
                        payload: RedisValuePayload::Hash(pairs),
                        ..
                    }) => (
                        RedisValueKind::Map,
                        format!("{} fields", pairs.len()),
                        vec!["field".into(), "value".into()],
                        pairs
                            .iter()
                            .map(|(k, v)| vec![Some(k.clone()), Some(v.clone())])
                            .collect(),
                    ),
                    _ => (RedisValueKind::Nil, "(empty hash)".into(), vec![], vec![]),
                }
            }
            "KEYS" => {
                let pat = parts.get(1).copied().unwrap_or("*");
                let matched: Vec<Vec<Option<String>>> = state
                    .redis_keys
                    .iter()
                    .filter(|k| matches_glob(pat, k))
                    .take(100)
                    .enumerate()
                    .map(|(ix, k)| vec![Some((ix + 1).to_string()), Some(k.clone())])
                    .collect();
                (
                    RedisValueKind::Array,
                    format!("{} matched keys", matched.len()),
                    vec!["#".into(), "key".into()],
                    matched,
                )
            }
            _ => (
                RedisValueKind::Simple,
                format!("OK (mock executed `{sanitized_command}`)"),
                vec![],
                vec![],
            ),
        };

        let count = rows.len() as u64;
        Ok(RedisCommandOutput {
            command: sanitized_command,
            kind,
            text,
            rows,
            columns,
            count,
            truncated: false,
            truncation_reason: None,
            command_count: trimmed.lines().filter(|l| !l.trim().is_empty()).count().max(1),
            current_db: Some(current_db),
            elapsed_ms: started.elapsed().as_millis().max(1) as u64,
        })
    }

    async fn redis_current_db(&self, connection_id: &str) -> BackendResult<i64> {
        let state = self.state.read().await;
        let db = state
            .active_dbs
            .get(connection_id)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        Ok(db)
    }
}
