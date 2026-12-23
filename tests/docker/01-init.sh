#!/bin/sh
set -eu

# Create default DB matching POSTGRES_USER (for omitted-DB connections),
# secondary DB for switch_database tests, and strict mTLS role.
psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" \
  -v pg_pass="$POSTGRES_PASSWORD" <<'EOSQL'
CREATE ROLE dbgate_mtls LOGIN PASSWORD :'pg_pass';
CREATE DATABASE dbgate OWNER dbgate;
CREATE DATABASE mvp_secondary OWNER dbgate;
GRANT CONNECT ON DATABASE mvp_primary TO dbgate_mtls;
GRANT CONNECT ON DATABASE dbgate TO dbgate_mtls;
GRANT CONNECT ON DATABASE mvp_secondary TO dbgate_mtls;
EOSQL

# Seed primary verification fixtures
psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" \
  -f /etc/dbgate-init/init-postgres.sql

# Seed secondary database table expected by live_postgres switch_database test
psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "mvp_secondary" <<'EOSQL'
CREATE TABLE public.secondary_only_table (
  id integer PRIMARY KEY,
  note text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now()
);
INSERT INTO public.secondary_only_table (id, note) VALUES
  (1, '두 번째 데이터베이스 전용 테이블'),
  (2, 'Secondary DB verification row');
GRANT USAGE ON SCHEMA public TO dbgate_mtls;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO dbgate_mtls;
EOSQL
