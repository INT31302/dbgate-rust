#!/usr/bin/env node
/**
 * Generates ephemeral self-signed CA, server (PG + Redis SANs), and encrypted
 * mTLS client certificates in a runtime temp directory outside the git repo.
 * Compatible with both macOS LibreSSL and Linux OpenSSL 3.
 */
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

export function defaultCertDir() {
  return process.env.DBGATE_DOCKER_CERT_DIR || path.join(os.tmpdir(), 'dbgate-functional-test-certs');
}

export function generateEphemeralCerts(options = {}) {
  const certDir = options.certDir || defaultCertDir();
  const clientKeyPassword =
    options.clientKeyPassword ||
    process.env.DBGATE_TEST_CLIENT_KEY_PASS ||
    crypto.randomBytes(18).toString('base64url');
  const mtlsUser = options.mtlsUser || process.env.DBGATE_TEST_MTLS_USER || 'dbgate_mtls';

  fs.rmSync(certDir, { recursive: true, force: true });
  fs.mkdirSync(certDir, { recursive: true, mode: 0o700 });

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
    caCert,
    serverCert,
    serverKey,
    clientCert,
    clientKey,
    clientKeyPassword,
    mtlsUser,
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const info = generateEphemeralCerts();
  console.log(
    JSON.stringify(
      {
        certDir: info.certDir,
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
