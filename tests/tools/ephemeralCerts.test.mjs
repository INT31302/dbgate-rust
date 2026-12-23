import test, { describe } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  EPHEMERAL_CERT_DIR_PREFIX,
  EPHEMERAL_CERT_SENTINEL_FILE,
  EPHEMERAL_CERT_SENTINEL_TOKEN,
  cleanupEphemeralCertDir,
  defaultCertBaseDir,
  defaultKeepStatePath,
  generateEphemeralCerts,
  isOwnedEphemeralCertDir,
  readKeepCertState,
  writeKeepCertState,
  clearKeepCertState,
} from '../docker/generate-certs.mjs';
import { cleanupPersistedCertDir, tearDownDocker } from '../run-functional-tests.mjs';

const runnerScriptPath = fileURLToPath(new URL('../run-functional-tests.mjs', import.meta.url));

function makeTempFixtureDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

describe('ephemeral certificate directory ownership and cleanup safety', () => {
  test('generating and cleaning up certs under an external DBGATE_DOCKER_CERT_DIR preserves pre-existing files', () => {
    const externalDir = makeTempFixtureDir('dbgate-external-user-dir-');
    const keepFile = path.join(externalDir, 'important-user-file.txt');
    const nestedDir = path.join(externalDir, 'existing-subdir');
    const nestedFile = path.join(nestedDir, 'notes.md');
    fs.writeFileSync(keepFile, 'do not delete me\n', 'utf8');
    fs.mkdirSync(nestedDir, { recursive: true });
    fs.writeFileSync(nestedFile, 'nested user data\n', 'utf8');

    try {
      const certs = generateEphemeralCerts({
        env: { ...process.env, DBGATE_DOCKER_CERT_DIR: externalDir },
        mtlsUser: 'dbgate_mtls_test',
      });

      assert.equal(path.dirname(certs.certDir), externalDir);
      assert.notEqual(certs.certDir, externalDir);
      assert.ok(path.basename(certs.certDir).startsWith(EPHEMERAL_CERT_DIR_PREFIX));
      assert.equal(isOwnedEphemeralCertDir(certs.certDir), true);
      assert.equal(isOwnedEphemeralCertDir(externalDir), false);

      assert.equal(fs.existsSync(certs.caCert), true);
      assert.equal(fs.existsSync(certs.serverCert), true);
      assert.equal(fs.existsSync(certs.serverKey), true);
      assert.equal(fs.existsSync(certs.clientCert), true);
      assert.equal(fs.existsSync(certs.clientKey), true);
      assert.equal(
        fs.readFileSync(path.join(certs.certDir, EPHEMERAL_CERT_SENTINEL_FILE), 'utf8').trim(),
        EPHEMERAL_CERT_SENTINEL_TOKEN,
      );

      // Pre-existing files in external directory remain intact after generation
      assert.equal(fs.readFileSync(keepFile, 'utf8'), 'do not delete me\n');
      assert.equal(fs.readFileSync(nestedFile, 'utf8'), 'nested user data\n');

      // Cleaning up removes only the generated run-owned subdirectory
      assert.equal(cleanupEphemeralCertDir(certs.certDir), true);
      assert.equal(fs.existsSync(certs.certDir), false);
      assert.equal(fs.existsSync(externalDir), true);
      assert.equal(fs.readFileSync(keepFile, 'utf8'), 'do not delete me\n');
      assert.equal(fs.readFileSync(nestedFile, 'utf8'), 'nested user data\n');

      // Second cleanup call is a safe idempotent no-op
      assert.equal(cleanupEphemeralCertDir(certs.certDir), false);
    } finally {
      fs.rmSync(externalDir, { recursive: true, force: true });
    }
  });

  test('passing an external directory via certDir option still creates a run-owned subdirectory and preserves existing files', () => {
    const externalDir = makeTempFixtureDir('dbgate-certdir-option-');
    const keepFile = path.join(externalDir, 'keep.txt');
    fs.writeFileSync(keepFile, 'preserved', 'utf8');

    try {
      const certs = generateEphemeralCerts({ certDir: externalDir });
      assert.equal(path.dirname(certs.certDir), externalDir);
      assert.equal(fs.readFileSync(keepFile, 'utf8'), 'preserved');

      assert.equal(cleanupEphemeralCertDir(certs.certDir), true);
      assert.equal(fs.existsSync(certs.certDir), false);
      assert.equal(fs.readFileSync(keepFile, 'utf8'), 'preserved');
    } finally {
      fs.rmSync(externalDir, { recursive: true, force: true });
    }
  });

  test('cleanupEphemeralCertDir refuses to delete directories without a valid sentinel marker', () => {
    const userDir = makeTempFixtureDir('dbgate-unowned-dir-');
    const userFile = path.join(userDir, 'secret.txt');
    fs.writeFileSync(userFile, 'must survive', 'utf8');

    const badSentinelDir = makeTempFixtureDir('dbgate-bad-sentinel-');
    fs.writeFileSync(
      path.join(badSentinelDir, EPHEMERAL_CERT_SENTINEL_FILE),
      'unexpected-token\n',
      'utf8',
    );
    const badSentinelFile = path.join(badSentinelDir, 'keep.txt');
    fs.writeFileSync(badSentinelFile, 'must also survive', 'utf8');

    try {
      assert.throws(() => cleanupEphemeralCertDir(userDir), /sentinel/i);
      assert.equal(fs.existsSync(userDir), true);
      assert.equal(fs.readFileSync(userFile, 'utf8'), 'must survive');

      assert.throws(() => cleanupEphemeralCertDir(badSentinelDir), /unrecognized.*sentinel/i);
      assert.equal(fs.existsSync(badSentinelDir), true);
      assert.equal(fs.readFileSync(badSentinelFile, 'utf8'), 'must also survive');

      assert.throws(() => cleanupEphemeralCertDir(os.tmpdir()), /protected directory/i);
      assert.throws(() => cleanupEphemeralCertDir(path.parse(os.tmpdir()).root), /protected directory/i);
      assert.throws(() => cleanupEphemeralCertDir(''), /empty/i);
    } finally {
      fs.rmSync(userDir, { recursive: true, force: true });
      fs.rmSync(badSentinelDir, { recursive: true, force: true });
    }
  });

  test('cleanupEphemeralCertDir refuses to follow symlinks pointing to a sentinel-marked directory', () => {
    const baseDir = makeTempFixtureDir('dbgate-symlink-base-');
    const linkPath = path.join(baseDir, 'cert-link');

    try {
      const certs = generateEphemeralCerts({ baseDir });
      fs.symlinkSync(certs.certDir, linkPath);

      assert.throws(() => cleanupEphemeralCertDir(linkPath), /symlink/i);
      assert.equal(fs.existsSync(certs.certDir), true);
      assert.equal(fs.existsSync(certs.caCert), true);

      assert.equal(cleanupEphemeralCertDir(certs.certDir), true);
      assert.equal(fs.existsSync(certs.certDir), false);
    } finally {
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('persisted --keep state cleans only the sentinel-verified run directory and ignores unowned targets', () => {
    const baseDir = makeTempFixtureDir('dbgate-keep-state-base-');
    const statePath = path.join(baseDir, 'keep-state.json');
    const keepFile = path.join(baseDir, 'user-data.txt');
    fs.writeFileSync(keepFile, 'safe', 'utf8');

    try {
      const certs = generateEphemeralCerts({ baseDir });
      writeKeepCertState(certs.certDir, statePath);
      assert.equal(readKeepCertState(statePath), certs.certDir);

      assert.equal(cleanupPersistedCertDir(statePath), true);
      assert.equal(fs.existsSync(certs.certDir), false);
      assert.equal(fs.existsSync(statePath), false);
      assert.equal(fs.readFileSync(keepFile, 'utf8'), 'safe');

      // Tampered state pointing at an unowned directory must not delete it
      fs.writeFileSync(statePath, JSON.stringify({ certDir: baseDir }), 'utf8');
      assert.equal(cleanupPersistedCertDir(statePath), false);
      assert.equal(fs.existsSync(baseDir), true);
      assert.equal(fs.readFileSync(keepFile, 'utf8'), 'safe');
      assert.equal(fs.existsSync(statePath), false);
    } finally {
      clearKeepCertState(statePath);
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('defaultCertBaseDir falls back to os.tmpdir() when DBGATE_DOCKER_CERT_DIR is unset', () => {
    assert.equal(defaultCertBaseDir({}), os.tmpdir());
    assert.equal(defaultCertBaseDir({ DBGATE_DOCKER_CERT_DIR: '   ' }), os.tmpdir());
    assert.equal(
      defaultCertBaseDir({ DBGATE_DOCKER_CERT_DIR: '/tmp/custom-base' }),
      path.resolve('/tmp/custom-base'),
    );
  });
});

describe('Docker teardown error handling and persisted state preservation', () => {
  test('failed docker compose down returns ok: false and preserves the state file and cert dir for retry', () => {
    const baseDir = makeTempFixtureDir('dbgate-teardown-docker-fail-');
    const statePath = path.join(baseDir, 'keep-state.json');

    try {
      const certs = generateEphemeralCerts({ baseDir });
      writeKeepCertState(certs.certDir, statePath);

      // Non-zero exit status from docker compose down
      let removeCalls = 0;
      const exitFailure = tearDownDocker(null, {
        cleanPersistedState: true,
        statePath,
        runComposeDown: () => ({ status: 1, error: null }),
        removeCertDir: dir => {
          removeCalls += 1;
          return cleanupEphemeralCertDir(dir);
        },
      });
      assert.equal(exitFailure.ok, false);
      assert.equal(exitFailure.dockerDownOk, false);
      assert.equal(exitFailure.certCleanupOk, true);
      assert.match(exitFailure.error, /exit code 1/);
      assert.equal(removeCalls, 0);
      assert.equal(fs.existsSync(statePath), true);
      assert.equal(readKeepCertState(statePath), certs.certDir);
      assert.equal(fs.existsSync(certs.certDir), true);

      // Spawn error (e.g. docker binary missing or daemon unreachable)
      const spawnFailure = tearDownDocker(null, {
        cleanPersistedState: true,
        statePath,
        runComposeDown: () => ({ status: null, error: new Error('spawn docker ENOENT') }),
      });
      assert.equal(spawnFailure.ok, false);
      assert.equal(spawnFailure.dockerDownOk, false);
      assert.equal(spawnFailure.certCleanupOk, true);
      assert.match(spawnFailure.error, /spawn docker ENOENT/);
      assert.equal(fs.existsSync(statePath), true);
      assert.equal(fs.existsSync(certs.certDir), true);
    } finally {
      clearKeepCertState(statePath);
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('failed certificate directory cleanup returns ok: false and preserves the persisted state file', () => {
    const baseDir = makeTempFixtureDir('dbgate-teardown-cert-fail-');
    const statePath = path.join(baseDir, 'keep-state.json');

    try {
      const certs = generateEphemeralCerts({ baseDir });
      writeKeepCertState(certs.certDir, statePath);

      const persistedFailure = tearDownDocker(null, {
        cleanPersistedState: true,
        statePath,
        runComposeDown: () => ({ status: 0, error: null }),
        removeCertDir: () => {
          throw new Error('EACCES: permission denied');
        },
      });
      assert.equal(persistedFailure.ok, false);
      assert.equal(persistedFailure.dockerDownOk, true);
      assert.equal(persistedFailure.certCleanupOk, false);
      assert.match(persistedFailure.error, /EACCES: permission denied/);
      assert.equal(fs.existsSync(statePath), true);
      assert.equal(readKeepCertState(statePath), certs.certDir);
      assert.equal(fs.existsSync(certs.certDir), true);

      // Active run cert cleanup failure alongside failed docker compose down reports both independently
      const combinedFailure = tearDownDocker(certs.certDir, {
        cleanPersistedState: false,
        runComposeDown: () => ({ status: 1, error: null }),
        removeCertDir: () => {
          throw new Error('EBUSY: resource busy');
        },
      });
      assert.equal(combinedFailure.ok, false);
      assert.equal(combinedFailure.dockerDownOk, false);
      assert.equal(combinedFailure.certCleanupOk, false);
      assert.match(combinedFailure.error, /exit code 1/);
      assert.match(combinedFailure.error, /EBUSY: resource busy/);
    } finally {
      clearKeepCertState(statePath);
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('clean teardown returns ok: true and removes both cert directory and persisted state file', () => {
    const baseDir = makeTempFixtureDir('dbgate-teardown-clean-');
    const statePath = path.join(baseDir, 'keep-state.json');
    const unrelatedFile = path.join(baseDir, 'unrelated.txt');
    fs.writeFileSync(unrelatedFile, 'keep me', 'utf8');

    try {
      const certs = generateEphemeralCerts({ baseDir });
      writeKeepCertState(certs.certDir, statePath);

      let composeInvocation = null;
      const result = tearDownDocker(null, {
        cleanPersistedState: true,
        statePath,
        runComposeDown: invocation => {
          composeInvocation = invocation;
          return { status: 0, error: null };
        },
      });
      assert.deepEqual(result, {
        ok: true,
        dockerDownOk: true,
        certCleanupOk: true,
        error: null,
      });
      assert.ok(composeInvocation);
      assert.equal(composeInvocation.command, 'docker');
      assert.ok(composeInvocation.args.includes('down'));
      assert.equal(fs.existsSync(certs.certDir), false);
      assert.equal(fs.existsSync(statePath), false);
      assert.equal(fs.readFileSync(unrelatedFile, 'utf8'), 'keep me');
    } finally {
      clearKeepCertState(statePath);
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('CLI --down exits non-zero, omits success banner, and preserves state file when docker is unavailable', () => {
    const isolatedTmp = makeTempFixtureDir('dbgate-cli-down-fail-');
    const statePath = defaultKeepStatePath(isolatedTmp);

    try {
      const certs = generateEphemeralCerts({ baseDir: isolatedTmp });
      writeKeepCertState(certs.certDir, statePath);

      const res = spawnSync(process.execPath, [runnerScriptPath, '--down'], {
        env: {
          ...process.env,
          PATH: '',
          TMPDIR: isolatedTmp,
        },
        encoding: 'utf8',
      });

      assert.notEqual(res.status, 0);
      assert.doesNotMatch(res.stdout, /Cleanly stopped disposable Docker services/);
      assert.match(res.stderr, /\[ERROR\]/);
      assert.equal(fs.existsSync(statePath), true);
      assert.equal(readKeepCertState(statePath), certs.certDir);
      assert.equal(fs.existsSync(certs.certDir), true);
    } finally {
      clearKeepCertState(statePath);
      fs.rmSync(isolatedTmp, { recursive: true, force: true });
    }
  });

  test('missing persisted state file returns null and tearDownDocker succeeds idempotently', () => {
    const baseDir = makeTempFixtureDir('dbgate-teardown-enoent-');
    const missingStatePath = path.join(baseDir, 'does-not-exist.json');

    try {
      assert.equal(readKeepCertState(missingStatePath), null);
      assert.equal(clearKeepCertState(missingStatePath), false);
      assert.equal(cleanupPersistedCertDir(missingStatePath), false);

      let removeCalls = 0;
      for (let attempt = 0; attempt < 2; attempt += 1) {
        const result = tearDownDocker(null, {
          cleanPersistedState: true,
          statePath: missingStatePath,
          runComposeDown: () => ({ status: 0, error: null }),
          removeCertDir: dir => {
            removeCalls += 1;
            return cleanupEphemeralCertDir(dir);
          },
        });
        assert.deepEqual(result, {
          ok: true,
          dockerDownOk: true,
          certCleanupOk: true,
          error: null,
        });
      }

      assert.equal(removeCalls, 0);
      assert.equal(fs.existsSync(missingStatePath), false);
    } finally {
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('corrupt JSON and malformed persisted state throw in readKeepCertState and fail tearDownDocker while preserving state and certs', () => {
    const baseDir = makeTempFixtureDir('dbgate-teardown-corrupt-state-');
    const statePath = path.join(baseDir, 'keep-state.json');

    try {
      const certs = generateEphemeralCerts({ baseDir });

      // Corrupt JSON payload
      const corruptPayload = '{ "certDir": "/tmp/truncated';
      fs.writeFileSync(statePath, corruptPayload, 'utf8');

      assert.throws(
        () => readKeepCertState(statePath),
        /Failed to parse persisted certificate state/i,
      );
      assert.throws(
        () => cleanupPersistedCertDir(statePath),
        /Failed to parse persisted certificate state/i,
      );

      let removeCalls = 0;
      const corruptResult = tearDownDocker(null, {
        cleanPersistedState: true,
        statePath,
        runComposeDown: () => ({ status: 0, error: null }),
        removeCertDir: dir => {
          removeCalls += 1;
          return cleanupEphemeralCertDir(dir);
        },
      });
      assert.equal(corruptResult.ok, false);
      assert.equal(corruptResult.dockerDownOk, true);
      assert.equal(corruptResult.certCleanupOk, false);
      assert.match(corruptResult.error, /Failed to parse persisted certificate state/i);
      assert.equal(removeCalls, 0);
      assert.equal(fs.existsSync(statePath), true);
      assert.equal(fs.readFileSync(statePath, 'utf8'), corruptPayload);
      assert.equal(fs.existsSync(certs.certDir), true);

      // Malformed JSON schema payloads (missing/non-string/empty certDir, non-object JSON)
      const malformedPayloads = [
        '{}',
        JSON.stringify({ certDir: 12345 }),
        JSON.stringify({ certDir: '   ' }),
        JSON.stringify({ certDir: null }),
        'null',
        '[]',
        '"/tmp/some-dir"',
      ];

      for (const payload of malformedPayloads) {
        fs.writeFileSync(statePath, payload, 'utf8');
        assert.throws(
          () => readKeepCertState(statePath),
          /Malformed persisted certificate state/i,
        );

        const result = tearDownDocker(null, {
          cleanPersistedState: true,
          statePath,
          runComposeDown: () => ({ status: 0, error: null }),
          removeCertDir: dir => {
            removeCalls += 1;
            return cleanupEphemeralCertDir(dir);
          },
        });
        assert.equal(result.ok, false);
        assert.equal(result.dockerDownOk, true);
        assert.equal(result.certCleanupOk, false);
        assert.match(result.error, /Malformed persisted certificate state/i);
        assert.equal(fs.existsSync(statePath), true);
        assert.equal(fs.readFileSync(statePath, 'utf8'), payload);
        assert.equal(fs.existsSync(certs.certDir), true);
      }

      assert.equal(removeCalls, 0);
    } finally {
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('unreadable persisted state file or directory at state path fails tearDownDocker and preserves the path', () => {
    const baseDir = makeTempFixtureDir('dbgate-teardown-unreadable-state-');
    const dirStatePath = path.join(baseDir, 'state-is-directory');
    const markerInsideDir = path.join(dirStatePath, 'keep.txt');
    const unreadableFilePath = path.join(baseDir, 'unreadable-state.json');

    try {
      const certs = generateEphemeralCerts({ baseDir });

      // Directory at state path (triggers EISDIR even as root)
      fs.mkdirSync(dirStatePath, { recursive: true });
      fs.writeFileSync(markerInsideDir, 'directory must survive\n', 'utf8');

      assert.throws(
        () => readKeepCertState(dirStatePath),
        /Failed to read persisted certificate state.*EISDIR/i,
      );

      let removeCalls = 0;
      const dirResult = tearDownDocker(null, {
        cleanPersistedState: true,
        statePath: dirStatePath,
        runComposeDown: () => ({ status: 0, error: null }),
        removeCertDir: dir => {
          removeCalls += 1;
          return cleanupEphemeralCertDir(dir);
        },
      });
      assert.equal(dirResult.ok, false);
      assert.equal(dirResult.dockerDownOk, true);
      assert.equal(dirResult.certCleanupOk, false);
      assert.match(dirResult.error, /Failed to read persisted certificate state.*EISDIR/i);
      assert.equal(removeCalls, 0);
      assert.equal(fs.statSync(dirStatePath).isDirectory(), true);
      assert.equal(fs.readFileSync(markerInsideDir, 'utf8'), 'directory must survive\n');
      assert.equal(fs.existsSync(certs.certDir), true);

      // chmod 0o000 unreadable state file (triggers EACCES for non-root users)
      if (process.platform !== 'win32' && typeof process.getuid === 'function' && process.getuid() !== 0) {
        writeKeepCertState(certs.certDir, unreadableFilePath);
        fs.chmodSync(unreadableFilePath, 0o000);

        assert.throws(
          () => readKeepCertState(unreadableFilePath),
          /Failed to read persisted certificate state.*EACCES/i,
        );

        const eaccesResult = tearDownDocker(null, {
          cleanPersistedState: true,
          statePath: unreadableFilePath,
          runComposeDown: () => ({ status: 0, error: null }),
          removeCertDir: dir => {
            removeCalls += 1;
            return cleanupEphemeralCertDir(dir);
          },
        });
        assert.equal(eaccesResult.ok, false);
        assert.equal(eaccesResult.dockerDownOk, true);
        assert.equal(eaccesResult.certCleanupOk, false);
        assert.match(eaccesResult.error, /Failed to read persisted certificate state.*EACCES/i);
        assert.equal(removeCalls, 0);
        assert.equal(fs.existsSync(unreadableFilePath), true);
        assert.equal(fs.existsSync(certs.certDir), true);
      }
    } finally {
      if (fs.existsSync(unreadableFilePath)) {
        fs.chmodSync(unreadableFilePath, 0o600);
      }
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('clearKeepCertState and state helpers reject invalid paths and surface non-ENOENT removal errors', () => {
    const baseDir = makeTempFixtureDir('dbgate-state-helpers-errors-');
    const dirStatePath = path.join(baseDir, 'cannot-unlink-dir');
    const readOnlyParent = path.join(baseDir, 'readonly-parent');
    const lockedStatePath = path.join(readOnlyParent, 'keep-state.json');

    try {
      assert.throws(() => readKeepCertState(''), /empty/i);
      assert.throws(() => readKeepCertState('   '), /empty/i);
      assert.throws(() => clearKeepCertState(''), /empty/i);
      assert.throws(() => writeKeepCertState(baseDir, ''), /empty/i);

      // Directory at state path must throw instead of silently succeeding
      fs.mkdirSync(dirStatePath, { recursive: true });
      assert.throws(
        () => clearKeepCertState(dirStatePath),
        /Failed to remove persisted certificate state/i,
      );
      assert.equal(fs.statSync(dirStatePath).isDirectory(), true);

      // Non-ENOENT removal failure inside a read-only parent directory must propagate through tearDownDocker
      if (process.platform !== 'win32' && typeof process.getuid === 'function' && process.getuid() !== 0) {
        const certs = generateEphemeralCerts({ baseDir });
        fs.mkdirSync(readOnlyParent, { recursive: true });
        writeKeepCertState(certs.certDir, lockedStatePath);
        fs.chmodSync(readOnlyParent, 0o555);

        assert.throws(
          () => clearKeepCertState(lockedStatePath),
          /Failed to remove persisted certificate state.*EACCES/i,
        );
        assert.equal(fs.existsSync(lockedStatePath), true);

        const persistedResult = tearDownDocker(null, {
          cleanPersistedState: true,
          statePath: lockedStatePath,
          runComposeDown: () => ({ status: 0, error: null }),
        });
        assert.equal(persistedResult.ok, false);
        assert.equal(persistedResult.dockerDownOk, true);
        assert.equal(persistedResult.certCleanupOk, false);
        assert.match(persistedResult.error, /Failed to remove persisted certificate state.*EACCES/i);
        assert.equal(fs.existsSync(lockedStatePath), true);

        assert.throws(
          () => cleanupPersistedCertDir(lockedStatePath),
          /Failed to remove persisted certificate state.*EACCES/i,
        );
        assert.equal(fs.existsSync(lockedStatePath), true);
      }
    } finally {
      if (fs.existsSync(readOnlyParent)) {
        fs.chmodSync(readOnlyParent, 0o755);
      }
      fs.rmSync(baseDir, { recursive: true, force: true });
    }
  });

  test('CLI --down exits non-zero and preserves corrupt persisted state even when docker compose down succeeds', () => {
    if (process.platform === 'win32') {
      return;
    }

    const isolatedTmp = makeTempFixtureDir('dbgate-cli-down-corrupt-');
    const fakeBinDir = path.join(isolatedTmp, 'bin');
    const fakeDockerPath = path.join(fakeBinDir, 'docker');
    const statePath = defaultKeepStatePath(isolatedTmp);

    try {
      const certs = generateEphemeralCerts({ baseDir: isolatedTmp });
      fs.mkdirSync(fakeBinDir, { recursive: true });
      fs.writeFileSync(fakeDockerPath, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
      fs.writeFileSync(statePath, '{corrupt json', 'utf8');

      const res = spawnSync(process.execPath, [runnerScriptPath, '--down'], {
        env: {
          ...process.env,
          PATH: `${fakeBinDir}:${process.env.PATH || ''}`,
          TMPDIR: isolatedTmp,
        },
        encoding: 'utf8',
      });

      assert.notEqual(res.status, 0);
      assert.doesNotMatch(res.stdout, /Cleanly stopped disposable Docker services/);
      assert.match(res.stderr, /\[ERROR\]/);
      assert.match(res.stderr, /Failed to parse persisted certificate state/i);
      assert.equal(fs.existsSync(statePath), true);
      assert.equal(fs.readFileSync(statePath, 'utf8'), '{corrupt json');
      assert.equal(fs.existsSync(certs.certDir), true);
    } finally {
      fs.rmSync(isolatedTmp, { recursive: true, force: true });
    }
  });
});
