import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO = 'INT31302/dbgate-rust';
const rootDir = resolve(fileURLToPath(new URL('..', import.meta.url)));

function parseArgs(argv) {
  const opts = { notes: '', notesFile: '', skipBuild: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--notes' && argv[i + 1] !== undefined) {
      opts.notes = argv[++i];
    } else if (arg === '--notes-file' && argv[i + 1] !== undefined) {
      opts.notesFile = argv[++i];
    } else if (arg === '--skip-build') {
      opts.skipBuild = true;
    }
  }
  return opts;
}

function readVersions() {
  const pkg = JSON.parse(readFileSync(join(rootDir, 'package.json'), 'utf8'));
  const cargoToml = readFileSync(join(rootDir, 'src-tauri', 'Cargo.toml'), 'utf8');
  const cargoMatch = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
  if (!cargoMatch) {
    throw new Error('Could not find version in src-tauri/Cargo.toml');
  }
  const cargoVersion = cargoMatch[1];
  if (pkg.version !== cargoVersion) {
    throw new Error(`Version mismatch: package.json=${pkg.version} vs Cargo.toml=${cargoVersion}`);
  }
  const tauriConf = JSON.parse(readFileSync(join(rootDir, 'src-tauri', 'tauri.conf.json'), 'utf8'));
  return {
    version: cargoVersion,
    productName: tauriConf.productName || 'Dbgate-rs',
  };
}

function resolveSigningKey() {
  const fromEnv = process.env.TAURI_SIGNING_PRIVATE_KEY?.trim();
  if (fromEnv) return fromEnv;
  const defaultPath = join(homedir(), '.tauri', 'dbgate-rs.key');
  if (existsSync(defaultPath)) return defaultPath;
  throw new Error(
    `Missing TAURI_SIGNING_PRIVATE_KEY environment variable and default key file not found at ${defaultPath}.`,
  );
}

function resolveMacArch() {
  if (process.arch === 'arm64') return 'aarch64';
  if (process.arch === 'x64') return 'x86_64';
  throw new Error(`Unsupported macOS architecture: ${process.arch}`);
}

function resolveOpenSslDir() {
  const fromEnv = process.env.OPENSSL_DIR?.trim();
  if (fromEnv) return fromEnv;
  const brewRes = spawnSync('brew', ['--prefix', 'openssl@3'], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });
  if (brewRes.status === 0) {
    const prefix = brewRes.stdout.trim();
    if (prefix && existsSync(prefix)) return prefix;
  }
  return undefined;
}

function main() {
  if (process.platform !== 'darwin') {
    throw new Error('scripts/build-release.mjs currently supports macOS builds only.');
  }

  const opts = parseArgs(process.argv.slice(2));
  const { version, productName } = readVersions();
  const arch = resolveMacArch();
  const platformKey = `darwin-${arch}`;
  const signingKey = resolveSigningKey();

  const notes = opts.notesFile
    ? readFileSync(resolve(opts.notesFile), 'utf8').trim()
    : (opts.notes || `DbGate.rs v${version}`).trim();

  if (!opts.skipBuild) {
    const opensslDir = resolveOpenSslDir();
    const env = {
      ...process.env,
      CI: 'true',
      OPENSSL_STATIC: '1',
      ...(opensslDir ? { OPENSSL_DIR: opensslDir } : {}),
      APPLE_SIGNING_IDENTITY: process.env.APPLE_SIGNING_IDENTITY || '-',
      TAURI_SIGNING_PRIVATE_KEY: signingKey,
    };
    const res = spawnSync('npx', ['tauri', 'build', '--bundles', 'app,dmg', '--', '--locked'], {
      cwd: rootDir,
      env,
      stdio: 'inherit',
    });
    if (res.status !== 0) {
      process.exit(res.status ?? 1);
    }
  }

  const bundleDir = join(rootDir, 'src-tauri', 'target', 'release', 'bundle');
  const dmgDir = join(bundleDir, 'dmg');
  const macosDir = join(bundleDir, 'macos');

  const dmgFiles = existsSync(dmgDir) ? readdirSync(dmgDir).filter(f => f.endsWith('.dmg')) : [];
  const dmgFile =
    dmgFiles.find(f => f.includes(`_${version}_${arch}.dmg`)) ||
    dmgFiles.find(f => f.includes(version)) ||
    dmgFiles[0];
  if (!dmgFile) {
    throw new Error(`No .dmg bundle found in ${dmgDir}`);
  }

  const tarName = `${productName}.app.tar.gz`;
  const sigName = `${tarName}.sig`;
  const tarSrc = join(macosDir, tarName);
  const sigSrc = join(macosDir, sigName);
  if (!existsSync(tarSrc) || !existsSync(sigSrc)) {
    throw new Error(`Missing OTA updater artifacts in ${macosDir} (expected ${tarName} and ${sigName})`);
  }

  const outDir = join(bundleDir, 'release-assets');
  rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });

  const outDmgName = `${productName}_${version}_${arch}.dmg`;
  const outTarName = `${productName}_${version}_${arch}.app.tar.gz`;
  const outSigName = `${outTarName}.sig`;

  copyFileSync(join(dmgDir, dmgFile), join(outDir, outDmgName));
  copyFileSync(tarSrc, join(outDir, outTarName));
  copyFileSync(sigSrc, join(outDir, outSigName));

  const signature = readFileSync(sigSrc, 'utf8').trim();
  const manifest = {
    version,
    notes,
    pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, 'Z'),
    platforms: {
      [platformKey]: {
        signature,
        url: `https://github.com/${REPO}/releases/download/v${version}/${outTarName}`,
      },
    },
  };

  writeFileSync(join(outDir, 'latest.json'), `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

  console.log('\nRelease assets ready in:', outDir);
  console.log(' -', outDmgName);
  console.log(' -', outTarName);
  console.log(' -', outSigName);
  console.log(' - latest.json');
}

main();
