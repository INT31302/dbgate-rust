#!/usr/bin/env node
/**
 * One-command Pre-GPUI & Post-Phase-1 Functional Verification Runner for DbGate.rs.
 *
 * Flags:
 *   --unit-only   Run FE unit tests, web build, and Rust unit tests (default when --live/--keep/--down omitted)
 *   --live        Run full unit suite + spin up disposable Docker PG/Redis (TLS + mTLS), seed fixtures,
 *                 execute all #[ignore] Rust live integration tests (--test-threads=1), and tear down
 *   --keep        Leave disposable Docker DBs running & print connection details for manual UI/GPUI testing.
 *                 Can be used alone (spin up + seed only) or with --live (run live tests, then keep DBs up).
 *   --down        Tear down disposable Docker containers/volumes and remove ephemeral temp certificates
 *   --help, -h    Show this usage guide
 */
import { spawnSync, execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import {
  cleanupEphemeralCertDir,
  clearKeepCertState,
  defaultCertBaseDir,
  defaultKeepStatePath,
  generateEphemeralCerts,
  readKeepCertState,
  writeKeepCertState,
} from './docker/generate-certs.mjs';
import { seedRedis } from './docker/seed-redis.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..');
const composeFile = path.join(__dirname, 'docker', 'docker-compose.test.yml');

const PG_PORT = Number(process.env.DBGATE_TEST_PG_PORT || 55432);
const REDIS_PORT = Number(process.env.DBGATE_TEST_REDIS_PORT || 56379);
const REDIS_TLS_PORT = Number(process.env.DBGATE_TEST_REDIS_TLS_PORT || 56380);
const PG_USER = process.env.DBGATE_TEST_PG_USER || 'dbgate';
const PG_DB = process.env.DBGATE_TEST_PG_DB || 'mvp_primary';
const MTLS_USER = process.env.DBGATE_TEST_MTLS_USER || 'dbgate_mtls';

function parseArgs(argv) {
  const flags = new Set(argv);
  const allowed = new Set(['--unit-only', '--live', '--keep', '--down', '--help', '-h']);
  for (const arg of argv) {
    if (!allowed.has(arg)) {
      console.error(`Unknown argument: ${arg}`);
      process.exit(2);
    }
  }
  return {
    help: flags.has('--help') || flags.has('-h'),
    unitOnly: flags.has('--unit-only'),
    live: flags.has('--live'),
    keep: flags.has('--keep'),
    down: flags.has('--down'),
  };
}

function printHelp() {
  console.log(`DbGate.rs Functional Verification Runner

Usage:
  node tests/run-functional-tests.mjs [flags]

Flags:
  --unit-only   Run web unit tests, web build, and Rust unit tests (default)
  --live        Run unit suite + Docker PG/Redis (TLS & mTLS) live integration tests
  --keep        Leave disposable Docker DBs running and print connection info for manual UI/GPUI testing
                (use alone to only start/seed DBs, or combine with --live)
  --down        Tear down disposable Docker containers and clean up ephemeral temp certificates
  --help, -h    Show this message
`);
}

function detectWorkspaceLayout() {
  const coreManifest = path.join(repoRoot, 'crates', 'dbgate-core', 'Cargo.toml');
  const rootManifest = path.join(repoRoot, 'Cargo.toml');
  const tauriManifest = path.join(repoRoot, 'src-tauri', 'Cargo.toml');
  const gpuiManifest = path.join(repoRoot, 'crates', 'dbgate-gpui', 'Cargo.toml');
  const hasCoreCrate = fs.existsSync(coreManifest) && fs.existsSync(rootManifest);
  const hasGpuiCrate = hasCoreCrate && fs.existsSync(gpuiManifest);
  return {
    hasCoreCrate,
    hasGpuiCrate,
    mode: hasGpuiCrate
      ? 'workspace (crates/dbgate-core + crates/dbgate-gpui + src-tauri)'
      : hasCoreCrate
        ? 'workspace (crates/dbgate-core + src-tauri)'
        : 'pre-gpui (src-tauri)',
    tauriManifest,
  };
}

function runStep(label, command, args, extraEnv = {}) {
  console.log(`\n==> ${label}`);
  console.log(`$ ${command} ${args.join(' ')}`);
  const res = spawnSync(command, args, {
    cwd: repoRoot,
    env: { ...process.env, ...extraEnv },
    stdio: 'inherit',
  });
  if (res.error) {
    throw res.error;
  }
  if (res.status !== 0) {
    throw new Error(`${label} failed with exit code ${res.status}`);
  }
}

export function composeEnv(certDir, pgPass, redisPass) {
  return {
    ...process.env,
    DBGATE_DOCKER_CERT_DIR: certDir || os.tmpdir(),
    DBGATE_TEST_PG_PORT: String(PG_PORT),
    DBGATE_TEST_REDIS_PORT: String(REDIS_PORT),
    DBGATE_TEST_REDIS_TLS_PORT: String(REDIS_TLS_PORT),
    DBGATE_TEST_PG_USER: PG_USER,
    DBGATE_TEST_PG_PASS: pgPass,
    DBGATE_TEST_PG_DB: PG_DB,
    DBGATE_TEST_REDIS_PASS: redisPass,
  };
}

export function cleanupPersistedCertDir(statePath = defaultKeepStatePath()) {
  const savedCertDir = readKeepCertState(statePath);
  if (!savedCertDir) {
    return false;
  }
  try {
    return cleanupEphemeralCertDir(savedCertDir);
  } catch (err) {
    console.warn(
      `[WARN] Skipping persisted certificate directory cleanup (${savedCertDir}): ${
        err instanceof Error ? err.message : String(err)
      }`,
    );
    return false;
  } finally {
    clearKeepCertState(statePath);
  }
}

export function tearDownDocker(certDir = null, options = {}) {
  const { cleanPersistedState = true, statePath = defaultKeepStatePath() } = options;
  console.log('\n==> Tearing down disposable Docker services');
  const env = composeEnv(certDir || os.tmpdir(), 'cleanup', 'cleanup');
  spawnSync('docker', ['compose', '-f', composeFile, 'down', '-v', '--remove-orphans'], {
    cwd: repoRoot,
    env,
    stdio: 'inherit',
  });
  if (certDir) {
    try {
      cleanupEphemeralCertDir(certDir);
    } catch (err) {
      console.warn(
        `[WARN] Skipping certificate directory cleanup (${certDir}): ${
          err instanceof Error ? err.message : String(err)
        }`,
      );
    }
  }
  if (cleanPersistedState) {
    cleanupPersistedCertDir(statePath);
  }
}

async function waitForDockerHealth(certDir, pgPass, redisPass, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs;
  const env = composeEnv(certDir, pgPass, redisPass);
  const containers = ['dbgate-test-postgres', 'dbgate-test-redis'];

  while (Date.now() < deadline) {
    let allHealthy = true;
    for (const name of containers) {
      try {
        const status = execFileSync(
          'docker',
          ['inspect', '--format', '{{.State.Health.Status}}', name],
          { env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
        ).trim();
        if (status !== 'healthy') {
          allHealthy = false;
          break;
        }
      } catch {
        allHealthy = false;
        break;
      }
    }
    if (allHealthy) return;
    await new Promise(resolve => setTimeout(resolve, 500));
  }
  throw new Error(`Timed out after ${timeoutMs}ms waiting for Docker containers to become healthy`);
}

function listIgnoredRustTests(cargoArgs) {
  const output = execFileSync('cargo', [...cargoArgs, '--', '--ignored', '--list'], {
    cwd: repoRoot,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  return output
    .split('\n')
    .map(line => line.trim())
    .filter(line => line.endsWith(': test'))
    .map(line => line.slice(0, -': test'.length));
}

function printManualConnectionInfo({ pgPass, redisPass, certs }) {
  const pgUrl = `postgresql://${PG_USER}:${pgPass}@localhost:${PG_PORT}/${PG_DB}`;
  const redisUrl = `redis://:${redisPass}@127.0.0.1:${REDIS_PORT}/0`;
  const redisTlsUrl = `rediss://:${redisPass}@127.0.0.1:${REDIS_TLS_PORT}/0`;

  console.log(`
========================================================================
Disposable Docker DBs are RUNNING (--keep) for manual UI / GPUI testing
========================================================================

PostgreSQL 16 (plain + TLS + mTLS):
  Host / Port : localhost:${PG_PORT}
  Databases   : ${PG_DB} (seeded), mvp_secondary, ${PG_USER} (default)
  User / Pass : ${PG_USER} / ${pgPass}
  mTLS User   : ${MTLS_USER} / ${pgPass} (requires client cert + key + passphrase)
  URI         : ${pgUrl}
  Seeded PG   : public."order items" (single PK, rich types, Korean UTF-8),
                public.order_notes & analytics.order_audit (FKs),
                public.composite_allocations & composite_allocation_tasks (composite & self FKs),
                public.event_logs_no_pk (ctid), order_items_summary_view, order_items_mv,
                public.large_records (3,000 rows)

Redis 7 (plain + TLS + optional mTLS):
  Plain       : 127.0.0.1:${REDIS_PORT}   URI: ${redisUrl}
  TLS / mTLS  : 127.0.0.1:${REDIS_TLS_PORT}   URI: ${redisTlsUrl}
  Password    : ${redisPass}
  Seeded Keys : DB 0 (app:greeting, app:large_string, user:1001, queue:big_list,
                      leaderboard:2026, session:ephemeral, cache:json:profile,
                      binary:sample, hash:config, list:recent_events, tags:featured,
                      zset:expiring_scores)
                DB 1 (db1:only_key, db1:hash:meta, db1:set:flags)

Ephemeral TLS / mTLS Certificates (${certs.certDir}):
  CA Cert     : ${certs.caCert}
  Client Cert : ${certs.clientCert}
  Client Key  : ${certs.clientKey}
  Key Pass    : ${certs.clientKeyPassword}

Tear down when finished:
  node tests/run-functional-tests.mjs --down
========================================================================
`);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  if (opts.down) {
    tearDownDocker(null, { cleanPersistedState: true });
    console.log('\nCleanly stopped disposable Docker services and removed temp certs.');
    return;
  }

  const layout = detectWorkspaceLayout();
  console.log(`DbGate.rs Functional Test Runner — detected layout: ${layout.mode}`);

  const runUnits = opts.unitOnly || opts.live || !opts.keep;
  const runDocker = opts.live || opts.keep;

  if (runUnits) {
    runStep('Frontend pure-logic unit tests (node:test)', 'npm', ['run', 'test:web']);
    runStep('Frontend production bundle (build:web)', 'npm', ['run', 'build:web']);

    if (layout.hasCoreCrate) {
      runStep(
        layout.hasGpuiCrate
          ? 'Rust workspace unit tests (dbgate-core + dbgate-gpui + dbgate-tauri)'
          : 'Rust workspace unit tests (dbgate-core + dbgate-tauri)',
        'cargo',
        ['test', '--workspace'],
      );
    } else {
      runStep('Rust unit tests (src-tauri)', 'cargo', [
        'test',
        '--manifest-path',
        'src-tauri/Cargo.toml',
      ]);
    }
  }

  if (!runDocker) {
    console.log('\nAll unit & build checks PASSED.');
    return;
  }

  const certBaseDir = defaultCertBaseDir();

  // Generate fresh ephemeral credentials & certs for this disposable test run (never committed)
  const pgPass =
    process.env.DBGATE_TEST_PG_PASS || `pg_${crypto.randomBytes(12).toString('hex')}`;
  const redisPass =
    process.env.DBGATE_TEST_REDIS_PASS || `rd_${crypto.randomBytes(12).toString('hex')}`;

  // Ensure any stale stack and previously kept run certs are cleaned up before starting fresh
  tearDownDocker(null, { cleanPersistedState: true });

  let activeCertDir = null;
  let keptRunning = false;
  let cleanedUp = false;
  const cleanup = () => {
    if (cleanedUp || keptRunning) return;
    cleanedUp = true;
    tearDownDocker(activeCertDir, { cleanPersistedState: false });
  };

  const onSignal = sig => {
    console.error(`\nReceived ${sig}, cleaning up...`);
    if (!keptRunning && !cleanedUp) {
      cleanedUp = true;
      tearDownDocker(activeCertDir, { cleanPersistedState: false });
    }
    process.exit(130);
  };
  process.on('SIGINT', onSignal);
  process.on('SIGTERM', onSignal);

  try {
    console.log('\n==> Generating ephemeral TLS/mTLS certificates in temp directory');
    const certs = generateEphemeralCerts({ baseDir: certBaseDir, mtlsUser: MTLS_USER });
    activeCertDir = certs.certDir;

    const env = composeEnv(certs.certDir, pgPass, redisPass);
    runStep(
      'Starting disposable Docker PostgreSQL 16 + Redis 7 services',
      'docker',
      ['compose', '-f', composeFile, 'up', '-d', '--force-recreate'],
      env,
    );

    console.log('\n==> Waiting for PostgreSQL and Redis healthchecks');
    await waitForDockerHealth(certs.certDir, pgPass, redisPass);
    console.log('Both services are healthy.');

    console.log('\n==> Seeding Redis DB 0 and DB 1 fixtures');
    const redisSummary = await seedRedis({
      host: '127.0.0.1',
      port: REDIS_PORT,
      password: redisPass,
    });
    console.log(
      `Seeded Redis fixtures (db0=${redisSummary.db0Keys} keys, db1=${redisSummary.db1Keys} keys).`,
    );

    if (opts.keep) {
      writeKeepCertState(certs.certDir);
      keptRunning = true;
    }

    if (opts.live) {
      const liveEnv = {
        DBGATE_TEST_URL: `postgresql://${PG_USER}:${pgPass}@localhost:${PG_PORT}/${PG_DB}`,
        DBGATE_REDIS_TEST_URL: `redis://:${redisPass}@127.0.0.1:${REDIS_PORT}/0`,
        DBGATE_REDIS_TLS_TEST_URL: `rediss://:${redisPass}@127.0.0.1:${REDIS_TLS_PORT}/0`,
        SSL_CERT_FILE: certs.caCert,
        DBGATE_TEST_CA_CERT: certs.caCert,
        DBGATE_TEST_CLIENT_CERT: certs.clientCert,
        DBGATE_TEST_CLIENT_KEY: certs.clientKey,
        DBGATE_TEST_CLIENT_KEY_PASS: certs.clientKeyPassword,
        DBGATE_TEST_MTLS_USER: certs.mtlsUser,
      };

      const targets = layout.hasCoreCrate
        ? [
            { label: 'dbgate-core live integration tests', args: ['test', '-p', 'dbgate-core'] },
            ...(layout.hasGpuiCrate
              ? [
                  {
                    label: 'dbgate-gpui live integration tests',
                    args: ['test', '-p', 'dbgate-gpui'],
                  },
                ]
              : []),
            { label: 'dbgate-tauri live integration tests', args: ['test', '-p', 'dbgate-tauri'] },
          ]
        : [
            {
              label: 'src-tauri live integration tests',
              args: ['test', '--manifest-path', 'src-tauri/Cargo.toml'],
            },
          ];

      for (const target of targets) {
        const ignored = listIgnoredRustTests(target.args);
        if (ignored.length === 0) {
          console.log(`\n==> Skipping ${target.label} (0 #[ignore] tests)`);
          continue;
        }
        console.log(`\nDiscovered ${ignored.length} live integration tests in ${target.label}:`);
        for (const name of ignored) console.log(`  - ${name}`);
        runStep(
          `${target.label} (${ignored.length} tests, --test-threads=1)`,
          'cargo',
          [...target.args, '--', '--ignored', '--test-threads=1', '--nocapture'],
          liveEnv,
        );
      }
    }

    if (opts.keep) {
      printManualConnectionInfo({ pgPass, redisPass, certs });
    } else {
      console.log('\nAll unit, build, and Docker live integration tests PASSED.');
    }
  } finally {
    process.off('SIGINT', onSignal);
    process.off('SIGTERM', onSignal);
    cleanup();
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main().catch(err => {
    console.error(`\n[ERROR] ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  });
}
