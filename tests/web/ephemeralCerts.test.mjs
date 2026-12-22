import test, { describe } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {
  EPHEMERAL_CERT_DIR_PREFIX,
  EPHEMERAL_CERT_SENTINEL_FILE,
  EPHEMERAL_CERT_SENTINEL_TOKEN,
  cleanupEphemeralCertDir,
  defaultCertBaseDir,
  generateEphemeralCerts,
  isOwnedEphemeralCertDir,
  readKeepCertState,
  writeKeepCertState,
  clearKeepCertState,
} from '../docker/generate-certs.mjs';
import { cleanupPersistedCertDir } from '../run-functional-tests.mjs';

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
