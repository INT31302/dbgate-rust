-- DbGate.rs Pre-GPUI & GPUI Parity Functional Verification Fixtures (mvp_primary)
-- Covers: quoted identifiers, single PK, composite PK, no PK (ctid), outgoing/incoming/composite/self FKs,
-- views, materialized views, generated columns, diverse PG types, Korean UTF-8, NULL vs empty string,
-- and a 3,000-row dataset for pagination, truncation, multi-sort, and quick-filter checks.

CREATE SCHEMA IF NOT EXISTS analytics;

-- 1. Single-PK table with quoted identifier (space in name), rich PG data types, generated col, comments, indexes
CREATE TABLE public."order items" (
  id integer PRIMARY KEY,
  sku text NOT NULL,
  label text DEFAULT '기본 상품',
  big_id bigint NOT NULL,
  amount numeric(24, 4),
  active boolean NOT NULL DEFAULT true,
  tags text[],
  scores integer[],
  payload jsonb,
  order_date date,
  order_time time without time zone,
  order_timetz time with time zone,
  created_local timestamp without time zone,
  updated_at timestamptz,
  raw_blob bytea,
  upper_sku text GENERATED ALWAYS AS (upper(sku)) STORED
);

CREATE INDEX idx_order_items_sku ON public."order items" (sku);
CREATE INDEX idx_order_items_updated ON public."order items" (updated_at DESC);
COMMENT ON TABLE public."order items" IS '공백 포함 테이블명 및 PostgreSQL 복합 데이터 타입 검증 테이블';
COMMENT ON COLUMN public."order items".label IS '한글 UTF-8 및 NULL / 빈 문자열 테스트 열';

INSERT INTO public."order items" (
  id, sku, label, big_id, amount, active, tags, scores, payload,
  order_date, order_time, order_timetz, created_local, updated_at, raw_blob
) VALUES
  (
    1,
    'sku-kr-001',
    '프리미엄 원두 (한글 테스트)',
    9007199254740993,
    12345678901234.5678,
    true,
    ARRAY['인기', '신상품', 'roast,dark'],
    ARRAY[10, 20, 30],
    '{"origin":"에티오피아","roast":"medium","nested":{"ok":true,"count":3}}'::jsonb,
    '2026-12-22',
    '09:30:15.123456',
    '09:30:15.123456+09:00',
    '2026-12-22 09:30:15.123456',
    '2026-12-22 09:30:15.123456+09:00',
    E'\\xdeadbeef00ff'
  ),
  (
    2,
    'sku-null-002',
    NULL,
    -9007199254740993,
    NULL,
    false,
    NULL,
    NULL,
    NULL,
    NULL,
    NULL,
    NULL,
    NULL,
    NULL,
    NULL
  ),
  (
    3,
    'sku-empty-003',
    '',
    42,
    0.0000,
    true,
    ARRAY[]::text[],
    ARRAY[0],
    '{"quote":"O''Reilly","multiline":"줄1\n줄2\t탭"}'::jsonb,
    '2026-01-01',
    '23:59:59',
    '23:59:59+00:00',
    '2026-01-01 00:00:00',
    '2026-01-01 00:00:00+00:00',
    E'\\x010203'
  ),
  (
    4,
    'sku-long-004',
    repeat('긴 한글 설명 텍스트 · ', 40) || E'\n두 번째 줄 내용',
    1000000000000,
    999.9500,
    true,
    ARRAY['long', 'multiline'],
    ARRAY[100],
    '{"tags":["a","b"],"valid":true}'::jsonb,
    '2026-06-15',
    '14:15:00',
    '14:15:00+09:00',
    '2026-06-15 14:15:00',
    '2026-06-15 14:15:00+09:00',
    E'\\xabcdef'
  );

-- 2. Foreign key child tables in both `public` and `analytics` schemas
--    (also verified by `pg_table::tests::live_pg_ddl_and_data_editing`)
CREATE TABLE public.order_notes (
  note_id serial PRIMARY KEY,
  item_id integer REFERENCES public."order items"(id) ON DELETE CASCADE,
  author text NOT NULL,
  body text,
  created_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO public.order_notes (item_id, author, body) VALUES
  (1, '홍길동', '첫 번째 주문 항목 메모'),
  (1, '김영희', '추가 검수 완료'),
  (3, '관리자', '빈 문자열 라벨 검증'),
  (NULL, '시스템', 'FK NULL 점프 차단 테스트용 행');

CREATE TABLE analytics.order_audit (
  audit_id bigserial PRIMARY KEY,
  item_id integer NOT NULL REFERENCES public."order items"(id),
  event_type text NOT NULL,
  detail jsonb,
  recorded_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO analytics.order_audit (item_id, event_type, detail) VALUES
  (1, 'CREATED', '{"actor":"홍길동"}'::jsonb),
  (2, 'UPDATED', '{"actor":"system","nullCheck":true}'::jsonb),
  (4, 'INSPECTED', '{"chars":600}'::jsonb);

-- 3. Composite PK & Composite FK + Self-referencing FK
CREATE TABLE public.composite_allocations (
  tenant_id integer NOT NULL,
  sku_code text NOT NULL,
  warehouse text NOT NULL,
  quantity integer NOT NULL DEFAULT 0,
  PRIMARY KEY (tenant_id, sku_code)
);

INSERT INTO public.composite_allocations (tenant_id, sku_code, warehouse, quantity) VALUES
  (10, 'SKU-A', '서울-1', 150),
  (10, 'SKU-B', '부산-2', 45),
  (20, 'SKU-A', '인천-1', 0);

CREATE TABLE public.composite_allocation_tasks (
  task_id integer PRIMARY KEY,
  tenant_id integer NOT NULL,
  sku_code text NOT NULL,
  parent_task_id integer REFERENCES public.composite_allocation_tasks(task_id),
  title text NOT NULL,
  CONSTRAINT fk_task_allocation
    FOREIGN KEY (tenant_id, sku_code)
    REFERENCES public.composite_allocations (tenant_id, sku_code)
);

INSERT INTO public.composite_allocation_tasks (task_id, tenant_id, sku_code, parent_task_id, title) VALUES
  (1, 10, 'SKU-A', NULL, '상위 입고 작업'),
  (2, 10, 'SKU-A', 1, '하위 검수 작업'),
  (3, 20, 'SKU-A', NULL, '인천 창고 재고 조사');

-- 4. PK-less table (tests `ctid` identity + full expectedCells optimistic concurrency + `json` col without `=`)
CREATE TABLE public.event_logs_no_pk (
  seq integer,
  category text,
  payload json,
  note text,
  logged_at timestamptz DEFAULT now()
);

INSERT INTO public.event_logs_no_pk (seq, category, payload, note) VALUES
  (1, 'auth', '{"user":"홍길동","ok":true}'::json, '로그인 성공'),
  (2, 'query', '{"ms":12}'::json, NULL),
  (3, 'export', '{"format":"csv"}'::json, '');

-- 5. View & Materialized View (read-only object verification + DDL inspection)
CREATE VIEW public.order_items_summary_view AS
SELECT
  oi.id,
  oi.sku,
  oi.label,
  oi.amount,
  count(n.note_id) AS note_count
FROM public."order items" oi
LEFT JOIN public.order_notes n ON n.item_id = oi.id
GROUP BY oi.id, oi.sku, oi.label, oi.amount;

CREATE MATERIALIZED VIEW public.order_items_mv AS
SELECT id, sku, label, big_id, active
FROM public."order items";

CREATE UNIQUE INDEX idx_order_items_mv_id ON public.order_items_mv (id);

-- 6. Multi-thousand-row table (3,000 rows) for pagination, 500-row SQL cap, limit=1..5000, multi-sort & filtering
CREATE TABLE public.large_records (
  id integer PRIMARY KEY,
  category text NOT NULL,
  region text NOT NULL,
  title text NOT NULL,
  score numeric(10, 2),
  active boolean NOT NULL,
  metadata jsonb,
  created_at timestamptz NOT NULL
);

INSERT INTO public.large_records (id, category, region, title, score, active, metadata, created_at)
SELECT
  g AS id,
  (ARRAY['전자제품', '도서', '식품', '의류', '가구'])[1 + (g % 5)] AS category,
  (ARRAY['서울', '부산', '대구', '인천', '광주', '대전'])[1 + (g % 6)] AS region,
  '레코드 #' || lpad(g::text, 4, '0') || ' · ' || CASE WHEN g % 10 = 0 THEN '특수, "인용"' ELSE '일반 항목' END AS title,
  CASE WHEN g % 11 = 0 THEN NULL ELSE round(((g * 37) % 10000) / 100.0, 2) END AS score,
  (g % 2 = 0) AS active,
  jsonb_build_object('seq', g, 'bucket', g % 10, 'kr', '항목' || g) AS metadata,
  timestamptz '2026-01-01 00:00:00+09:00' + (g || ' minutes')::interval AS created_at
FROM generate_series(1, 3000) AS g;

CREATE INDEX idx_large_records_category_score ON public.large_records (category, score DESC);

-- Grant read access to mTLS test user across both schemas
GRANT USAGE ON SCHEMA public, analytics TO dbgate_mtls;
GRANT SELECT ON ALL TABLES IN SCHEMA public, analytics TO dbgate_mtls;
