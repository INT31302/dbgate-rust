#!/bin/sh
set -eu

# Copy mounted ephemeral TLS certs to a postgres-owned directory with strict 0600 key perms
mkdir -p /var/lib/postgresql/certs
cp /etc/dbgate-certs/ca.crt /var/lib/postgresql/certs/ca.crt
cp /etc/dbgate-certs/server.crt /var/lib/postgresql/certs/server.crt
cp /etc/dbgate-certs/server.key /var/lib/postgresql/certs/server.key
chown -R postgres:postgres /var/lib/postgresql/certs
chmod 700 /var/lib/postgresql/certs
chmod 644 /var/lib/postgresql/certs/ca.crt /var/lib/postgresql/certs/server.crt
chmod 600 /var/lib/postgresql/certs/server.key

exec /usr/local/bin/docker-entrypoint.sh postgres \
  -c ssl=on \
  -c ssl_ca_file=/var/lib/postgresql/certs/ca.crt \
  -c ssl_cert_file=/var/lib/postgresql/certs/server.crt \
  -c ssl_key_file=/var/lib/postgresql/certs/server.key \
  -c hba_file=/etc/dbgate-init/pg_hba.conf
