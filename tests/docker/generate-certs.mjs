#!/usr/bin/env node
/**
 * Generates ephemeral self-signed CA, server (PG + Redis SANs), and encrypted
 * mTLS client certificates in a dedicated run-owned temp subdirectory outside
 * the git repo. Compatible with both macOS LibreSSL and Linux OpenSSL 3.
 */
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

export const EPHEMERAL_CERT_DIR_PREFIX = 'dbgate-ephemeral-certs-';
export const EPHEMERAL_CERT_SENTINEL_FILE = '.dbgate-ephemeral-cert-dir';
export const EPHEMERAL_CERT_SENTINEL_TOKEN = 'dbgate-ephemeral-cert-dir-v1';

export function defaultCertBaseDir(env = process.env) {
  const configured = env?.DBGATE_DOCKER_CERT_DIR?.trim();
  return configured ? path.resolve(configured) : os.tmpdir();
}

export const defaultCertDir = defaultCertBaseDir;

export function defaultKeepStatePath(tempDir = os.tmpdir()) {
  return path.join(tempDir, 'dbgate-functional-test-certs-state.json');
}

function getProtectedDirs() {
  const protectedDirs = new Set();
  const addWithRealpath = dirPath => {
    if (!dirPath) return;
    const resolved = path.resolve(dirPath);
    protectedDirs.add(resolved);
    try {
      protectedDirs.add(fs.realpathSync(resolved));
    } catch {
      // Ignore paths that cannot be resolved on the host.
    }
  };
  addWithRealpath(os.tmpdir());
  try {
    addWithRealpath(os.homedir());
  } catch {
    // Ignore when HOME is unset.
  }
  return protectedDirs;
}

function isProtectedPath(candidate, protectedDirs) {
  if (!candidate) return true;
  if (path.parse(candidate).root === candidate) return true;
  return protectedDirs.has(candidate);
}

export function isOwnedEphemeralCertDir(dir) {
  if (typeof dir !== 'string' || !dir.trim()) {
    return false;
  }

  const resolved = path.resolve(dir);
  let stat;
  try {
    stat = fs.lstatSync(resolved);
  } catch {
    return false;
  }
  if (stat.isSymbolicLink() || !stat.isDirectory()) {
    return false;
  }

  let realDir;
  try {
    realDir = fs.realpathSync(resolved);
  } catch {
    return false;
  }

  const protectedDirs = getProtectedDirs();
  if (isProtectedPath(resolved, protectedDirs) || isProtectedPath(realDir, protectedDirs)) {
    return false;
  }

  const sentinelPath = path.join(resolved, EPHEMERAL_CERT_SENTINEL_FILE);
  let sentinelStat;
  try {
    sentinelStat = fs.lstatSync(sentinelPath);
  } catch {
    return false;
  }
  if (sentinelStat.isSymbolicLink() || !sentinelStat.isFile()) {
    return false;
  }

  try {
    const content = fs.readFileSync(sentinelPath, 'utf8').trim();
    return content === EPHEMERAL_CERT_SENTINEL_TOKEN;
  } catch {
    return false;
  }
}

export function cleanupEphemeralCertDir(dir) {
  if (typeof dir !== 'string' || !dir.trim()) {
    throw new Error('Refusing to clean up ephemeral certificate directory: path is empty.');
  }

  const resolved = path.resolve(dir);
  let stat;
  try {
    stat = fs.lstatSync(resolved);
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return false;
    }
    throw err;
  }

  if (stat.isSymbolicLink() || !stat.isDirectory()) {
    throw new Error(
      `Refusing to delete non-directory or symlink ephemeral certificate path: ${resolved}`,
    );
  }

  const realDir = fs.realpathSync(resolved);
  const protectedDirs = getProtectedDirs();
  if (isProtectedPath(resolved, protectedDirs) || isProtectedPath(realDir, protectedDirs)) {
    throw new Error(`Refusing to delete protected directory: ${resolved}`);
  }

  const sentinelPath = path.join(resolved, EPHEMERAL_CERT_SENTINEL_FILE);
  let sentinelStat;
  try {
    sentinelStat = fs.lstatSync(sentinelPath);
  } catch {
    throw new Error(
      `Refusing to delete directory without ephemeral certificate sentinel (${EPHEMERAL_CERT_SENTINEL_FILE}): ${resolved}`,
    );
  }
  if (sentinelStat.isSymbolicLink() || !sentinelStat.isFile()) {
    throw new Error(
      `Refusing to delete directory with invalid ephemeral certificate sentinel: ${resolved}`,
    );
  }

  const sentinelValue = fs.readFileSync(sentinelPath, 'utf8').trim();
  if (sentinelValue !== EPHEMERAL_CERT_SENTINEL_TOKEN) {
    throw new Error(
      `Refusing to delete directory with unrecognized ephemeral certificate sentinel: ${resolved}`,
    );
  }

  fs.rmSync(resolved, { recursive: true, force: true });
  return true;
}

function assertValidStatePath(statePath) {
  if (typeof statePath !== 'string' || !statePath.trim()) {
    throw new Error('Invalid persisted certificate state path: path is empty.');
  }
}

export function writeKeepCertState(certDir, statePath = defaultKeepStatePath()) {
  assertValidStatePath(statePath);
  if (!isOwnedEphemeralCertDir(certDir)) {
    throw new Error(
      `Refusing to persist state for directory without ephemeral certificate sentinel: ${certDir}`,
    );
  }
  fs.mkdirSync(path.dirname(statePath), { recursive: true });
  fs.writeFileSync(
    statePath,
    `${JSON.stringify({ certDir: path.resolve(certDir), createdAt: new Date().toISOString() }, null, 2)}\n`,
    { encoding: 'utf8', mode: 0o600 },
  );
  return statePath;
}

export function readKeepCertState(statePath = defaultKeepStatePath()) {
  assertValidStatePath(statePath);

  let raw;
  try {
    raw = fs.readFileSync(statePath, 'utf8');
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return null;
    }
    const message = err instanceof Error ? err.message : String(err);
    throw new Error(`Failed to read persisted certificate state (${statePath}): ${message}`, {
      cause: err,
    });
  }

  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    throw new Error(`Failed to parse persisted certificate state (${statePath}): ${message}`, {
      cause: err,
    });
  }

  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error(
      `Malformed persisted certificate state (${statePath}): expected a JSON object with a non-empty string certDir.`,
    );
  }

  if (typeof parsed.certDir !== 'string' || !parsed.certDir.trim()) {
    throw new Error(
      `Malformed persisted certificate state (${statePath}): missing or non-string certDir.`,
    );
  }

  return path.resolve(parsed.certDir.trim());
}

export function clearKeepCertState(statePath = defaultKeepStatePath()) {
  assertValidStatePath(statePath);

  try {
    fs.unlinkSync(statePath);
    return true;
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return false;
    }
    const message = err instanceof Error ? err.message : String(err);
    throw new Error(`Failed to remove persisted certificate state (${statePath}): ${message}`, {
      cause: err,
    });
  }
}

export function generateEphemeralCerts(options = {}) {
  const env = options.env || process.env;
  const baseDir = path.resolve(options.baseDir || options.certDir || defaultCertBaseDir(env));
  const clientKeyPassword =
    options.clientKeyPassword ||
    env.DBGATE_TEST_CLIENT_KEY_PASS ||
    crypto.randomBytes(18).toString('base64url');
  const mtlsUser = options.mtlsUser || env.DBGATE_TEST_MTLS_USER || 'dbgate_mtls';

  fs.mkdirSync(baseDir, { recursive: true });
  const certDir = fs.mkdtempSync(path.join(baseDir, EPHEMERAL_CERT_DIR_PREFIX));
  const sentinelPath = path.join(certDir, EPHEMERAL_CERT_SENTINEL_FILE);
  fs.writeFileSync(sentinelPath, `${EPHEMERAL_CERT_SENTINEL_TOKEN}\n`, {
    encoding: 'utf8',
    mode: 0o600,
  });

  try {
    const opensslCnf = path.join(certDir, 'openssl.cnf');
    fs.writeFileSync(
      opensslCnf,
      `[req]
distinguished_name = req_distinguished_name

[req_distinguished_name]

[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always,issuer

[v3_server]
basicConstraints = CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid,issuer
subjectAltName = DNS:localhost,DNS:pg-internal.mvp.test,IP:127.0.0.1

[v3_client]
basicConstraints = CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = clientAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid,issuer
`,
      'utf8',
    );

    const caKey = path.join(certDir, 'ca.key');
    const caCert = path.join(certDir, 'ca.crt');
    const serverKey = path.join(certDir, 'server.key');
    const serverCsr = path.join(certDir, 'server.csr');
    const serverCert = path.join(certDir, 'server.crt');
    const clientKey = path.join(certDir, 'client.key');
    const clientCsr = path.join(certDir, 'client.csr');
    const clientCert = path.join(certDir, 'client.crt');

    const runOpenssl = args =>
      execFileSync('openssl', args, {
        stdio: ['ignore', 'pipe', 'pipe'],
        encoding: 'utf8',
      });

    // 1. Ephemeral CA
    runOpenssl(['genrsa', '-out', caKey, '2048']);
    runOpenssl([
      'req',
      '-x509',
      '-new',
      '-nodes',
      '-key',
      caKey,
      '-sha256',
      '-days',
      '2',
      '-subj',
      '/CN=DbGate-Test-CA',
      '-extensions',
      'v3_ca',
      '-config',
      opensslCnf,
      '-out',
      caCert,
    ]);

    // 2. Server cert (localhost + 127.0.0.1 + pg-internal.mvp.test)
    runOpenssl(['genrsa', '-out', serverKey, '2048']);
    runOpenssl([
      'req',
      '-new',
      '-key',
      serverKey,
      '-subj',
      '/CN=localhost',
      '-config',
      opensslCnf,
      '-out',
      serverCsr,
    ]);
    runOpenssl([
      'x509',
      '-req',
      '-in',
      serverCsr,
      '-CA',
      caCert,
      '-CAkey',
      caKey,
      '-CAcreateserial',
      '-out',
      serverCert,
      '-days',
      '2',
      '-sha256',
      '-extensions',
      'v3_server',
      '-extfile',
      opensslCnf,
    ]);

    // 3. Client cert + encrypted private key (CN = dbgate_mtls)
    runOpenssl([
      'genrsa',
      '-aes256',
      '-passout',
      `pass:${clientKeyPassword}`,
      '-out',
      clientKey,
      '2048',
    ]);
    runOpenssl([
      'req',
      '-new',
      '-key',
      clientKey,
      '-passin',
      `pass:${clientKeyPassword}`,
      '-subj',
      `/CN=${mtlsUser}`,
      '-config',
      opensslCnf,
      '-out',
      clientCsr,
    ]);
    runOpenssl([
      'x509',
      '-req',
      '-in',
      clientCsr,
      '-CA',
      caCert,
      '-CAkey',
      caKey,
      '-CAcreateserial',
      '-out',
      clientCert,
      '-days',
      '2',
      '-sha256',
      '-extensions',
      'v3_client',
      '-extfile',
      opensslCnf,
    ]);

    // Allow non-root container UIDs (postgres / redis) to read mounted files;
    // postgres-entrypoint.sh copies server.key to a 0600 postgres-owned path internally.
    for (const f of [caCert, serverCert, serverKey, clientCert, clientKey]) {
      fs.chmodSync(f, 0o644);
    }
    fs.chmodSync(certDir, 0o755);

    return {
      certDir,
      baseDir,
      sentinelPath,
      caCert,
      serverCert,
      serverKey,
      clientCert,
      clientKey,
      clientKeyPassword,
      mtlsUser,
    };
  } catch (err) {
    cleanupEphemeralCertDir(certDir);
    throw err;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  const info = generateEphemeralCerts();
  console.log(
    JSON.stringify(
      {
        certDir: info.certDir,
        baseDir: info.baseDir,
        caCert: info.caCert,
        clientCert: info.clientCert,
        clientKey: info.clientKey,
        mtlsUser: info.mtlsUser,
      },
      null,
      2,
    ),
  );
}
