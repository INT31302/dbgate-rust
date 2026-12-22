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
    const err = new Error(`${label} failed with exit code ${res.status}`);
    if (typeof res.status === 'number' && res.status !== 0) {
      err.exitCode = res.status;
    }
    throw err;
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

function defaultRunComposeDown({ args, cwd, env }) {
  return spawnSync('docker', args, {
    cwd,
    env,
    stdio: 'inherit',
  });
}

export function cleanupPersistedCertDir(statePath = defaultKeepStatePath(), options = {}) {
  const { removeCertDir = cleanupEphemeralCertDir, clearState = true } = options;
  const savedCertDir = readKeepCertState(statePath);
  if (!savedCertDir) {
    return false;
  }
  let removed;
  try {
    removed = removeCertDir(savedCertDir);
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.warn(
      `[WARN] Skipping persisted certificate directory cleanup (${savedCertDir}): ${message}`,
    );
    if (clearState && /^Refusing to (?:delete|clean up)\b/.test(message)) {
      clearKeepCertState(statePath);
    }
    return false;
  }
  if (clearState) {
    clearKeepCertState(statePath);
  }
  return removed;
}

export function tearDownDocker(certDir = null, options = {}) {
  const {
    cleanPersistedState = true,
    statePath = defaultKeepStatePath(),
    runComposeDown = defaultRunComposeDown,
    removeCertDir = cleanupEphemeralCertDir,
  } = options;

  console.log('\n==> Tearing down disposable Docker services');
  const env = composeEnv(certDir || os.tmpdir(), 'cleanup', 'cleanup');
  const composeArgs = ['compose', '-f', composeFile, 'down', '-v', '--remove-orphans'];

  let dockerDownOk = false;
  const errors = [];

  try {
    const res = runComposeDown({
      command: 'docker',
      args: composeArgs,
      composeFile,
      cwd: repoRoot,
      env,
    });
    if (!res) {
      errors.push('docker compose down returned no result');
    } else if (res.error) {
      errors.push(
        `docker compose down failed: ${
          res.error instanceof Error ? res.error.message : String(res.error)
        }`,
      );
    } else if (res.status !== 0) {
      const detail = res.signal ? `signal ${res.signal}` : `exit code ${res.status}`;
      errors.push(`docker compose down failed (${detail})`);
    } else {
      dockerDownOk = true;
    }
  } catch (err) {
    errors.push(
      `docker compose down failed: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  let certCleanupOk = true;
  const attemptedCertDirs = new Set();

  if (certDir) {
    attemptedCertDirs.add(path.resolve(certDir));
    try {
      removeCertDir(certDir);
    } catch (err) {
      certCleanupOk = false;
      const message = err instanceof Error ? err.message : String(err);
      console.warn(`[WARN] Skipping certificate directory cleanup (${certDir}): ${message}`);
      errors.push(`Certificate directory cleanup failed (${certDir}): ${message}`);
    }
  }

  if (cleanPersistedState) {
    let savedCertDir = null;
    let persistedStateReadOk = true;
    try {
      savedCertDir = readKeepCertState(statePath);
    } catch (err) {
      persistedStateReadOk = false;
      certCleanupOk = false;
      const message = err instanceof Error ? err.message : String(err);
      console.warn(`[WARN] Preserving persisted certificate state (${statePath}): ${message}`);
      errors.push(message);
    }

    if (
      persistedStateReadOk &&
      savedCertDir &&
      dockerDownOk &&
      certCleanupOk &&
      !attemptedCertDirs.has(path.resolve(savedCertDir))
    ) {
      try {
        removeCertDir(savedCertDir);
      } catch (err) {
        certCleanupOk = false;
        const message = err instanceof Error ? err.message : String(err);
        console.warn(
          `[WARN] Skipping persisted certificate directory cleanup (${savedCertDir}): ${message}`,
        );
        errors.push(
          `Persisted certificate directory cleanup failed (${savedCertDir}): ${message}`,
        );
      }
    }

    if (persistedStateReadOk && savedCertDir && dockerDownOk && certCleanupOk) {
      try {
        clearKeepCertState(statePath);
      } catch (err) {
        certCleanupOk = false;
        const message = err instanceof Error ? err.message : String(err);
        console.warn(`[WARN] ${message}`);
        errors.push(message);
      }
    }
  }

  const ok = dockerDownOk && certCleanupOk;
  return {
    ok,
    dockerDownOk,
    certCleanupOk,
    error: errors.length > 0 ? errors.join('; ') : null,
  };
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
    const result = tearDownDocker(null, { cleanPersistedState: true });
    if (!result.ok) {
      throw new Error(result.error || 'Failed to tear down disposable Docker services.');
    }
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
  const preClean = tearDownDocker(null, { cleanPersistedState: true });
  if (!preClean.ok) {
    throw new Error(
      `Pre-start Docker teardown failed: ${preClean.error || 'unknown error'}`,
    );
  }

  let activeCertDir = null;
  let keptRunning = false;
  let cleanedUp = false;
  const cleanup = () => {
    if (cleanedUp || keptRunning) return null;
    cleanedUp = true;
    return tearDownDocker(activeCertDir, { cleanPersistedState: false });
  };

  const onSignal = sig => {
    console.error(`\nReceived ${sig}, cleaning up...`);
    if (!keptRunning && !cleanedUp) {
      cleanedUp = true;
      const result = tearDownDocker(activeCertDir, { cleanPersistedState: false });
      if (!result.ok) {
        console.error(
          `[ERROR] Teardown on ${sig} failed: ${result.error || 'unknown error'}`,
        );
      }
    }
    process.exit(130);
  };
  process.on('SIGINT', onSignal);
  process.on('SIGTERM', onSignal);

  let primaryError = null;
  let teardownResult = null;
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
    }
  } catch (err) {
    primaryError = err;
  } finally {
    process.off('SIGINT', onSignal);
    process.off('SIGTERM', onSignal);
    teardownResult = cleanup();
  }

  if (primaryError) {
    if (teardownResult && !teardownResult.ok) {
      console.error(
        `\n[ERROR] Docker teardown also failed: ${teardownResult.error || 'unknown error'}`,
      );
    }
    throw primaryError;
  }

  if (teardownResult && !teardownResult.ok) {
    throw new Error(`Docker teardown failed: ${teardownResult.error || 'unknown error'}`);
  }

  if (!opts.keep) {
    console.log('\nAll unit, build, and Docker live integration tests PASSED.');
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main().catch(err => {
    console.error(`\n[ERROR] ${err instanceof Error ? err.message : String(err)}`);
    const exitCode = typeof err?.exitCode === 'number' && err.exitCode !== 0 ? err.exitCode : 1;
    process.exit(exitCode);
  });
}
