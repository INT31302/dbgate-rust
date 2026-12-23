import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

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

export function resolveCargoTargetDir(options = {}) {
  const { cwd = rootDir, env = process.env, runCommand = spawnSync } = options;
  const resolvedCwd = resolve(cwd);

  const envTargetDir = env?.CARGO_TARGET_DIR?.trim();
  if (envTargetDir) {
    return resolve(resolvedCwd, envTargetDir);
  }

  try {
    const res = runCommand('cargo', ['metadata', '--no-deps', '--format-version', '1'], {
      cwd: resolvedCwd,
      env,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    if (!res?.error && res?.status === 0 && typeof res.stdout === 'string' && res.stdout.trim()) {
      const metadata = JSON.parse(res.stdout);
      if (typeof metadata?.target_directory === 'string' && metadata.target_directory.trim()) {
        return resolve(resolvedCwd, metadata.target_directory.trim());
      }
    }
  } catch {
    // Fall back to workspace root target directory below.
  }

  return join(resolvedCwd, 'target');
}

export function resolveBundleDir(options = {}) {
  const { profile = 'release', targetTriple = '', targetDir, ...targetDirOptions } = options;
  const resolvedTargetDir = targetDir
    ? resolve(targetDirOptions.cwd || rootDir, targetDir)
    : resolveCargoTargetDir(targetDirOptions);

  return targetTriple
    ? join(resolvedTargetDir, targetTriple, profile, 'bundle')
    : join(resolvedTargetDir, profile, 'bundle');
}

function archAliases(arch) {
  if (arch === 'x86_64') return ['x86_64', 'x64'];
  if (arch === 'aarch64') return ['aarch64', 'arm64'];
  return arch ? [arch] : [];
}

export function selectReleaseDmg(dmgFiles, options = {}) {
  const { version, arch = '', productName = '', dmgDir = '' } = options;
  if (typeof version !== 'string' || !version.trim()) {
    throw new Error('Release version is required to select a .dmg bundle.');
  }

  const normalizedVersion = version.trim();
  const normalizedArch = typeof arch === 'string' ? arch.trim() : '';
  const normalizedProductName = typeof productName === 'string' ? productName.trim() : '';
  const candidates = Array.isArray(dmgFiles)
    ? dmgFiles.filter(f => typeof f === 'string' && f.endsWith('.dmg'))
    : [];

  const location = dmgDir ? ` in ${dmgDir}` : '';
  const archSuffix = normalizedArch ? ` (${normalizedArch})` : '';
  const productSuffix = normalizedProductName ? ` for product "${normalizedProductName}"` : '';

  if (candidates.length === 0) {
    throw new Error(
      `No .dmg bundle found${location} for version ${normalizedVersion}${archSuffix}${productSuffix}.`,
    );
  }

  const aliases = archAliases(normalizedArch);
  if (normalizedProductName) {
    const productVersionPrefix = `${normalizedProductName}_${normalizedVersion}_`;
    if (aliases.length > 0) {
      for (const alias of aliases) {
        const exactProductMatch = candidates.find(
          f => f === `${productVersionPrefix}${alias}.dmg`,
        );
        if (exactProductMatch) return exactProductMatch;
      }
    } else {
      const productVersionMatch = candidates.find(
        f =>
          f.startsWith(productVersionPrefix) &&
          f.length > productVersionPrefix.length + '.dmg'.length,
      );
      if (productVersionMatch) return productVersionMatch;
    }
  } else if (aliases.length > 0) {
    for (const alias of aliases) {
      const suffixMatch = candidates.find(f => f.endsWith(`_${normalizedVersion}_${alias}.dmg`));
      if (suffixMatch) return suffixMatch;
    }
  } else {
    const versionTokenMatch = candidates.find(
      f => f.includes(`_${normalizedVersion}_`) && f.endsWith('.dmg'),
    );
    if (versionTokenMatch) return versionTokenMatch;
  }

  throw new Error(
    `No .dmg bundle matching version ${normalizedVersion}${archSuffix}${productSuffix} found${location}. Found: ${candidates.join(', ')}`,
  );
}

export function findReleaseArtifacts({ bundleDir, version, arch, productName }) {
  if (!existsSync(bundleDir)) {
    throw new Error(`Tauri bundle directory not found: ${bundleDir}`);
  }

  const dmgDir = join(bundleDir, 'dmg');
  if (!existsSync(dmgDir)) {
    throw new Error(`DMG bundle directory not found: ${dmgDir}`);
  }

  const dmgFiles = readdirSync(dmgDir).filter(f => f.endsWith('.dmg'));
  const dmgFile = selectReleaseDmg(dmgFiles, { version, arch, productName, dmgDir });

  const macosDir = join(bundleDir, 'macos');
  const tarName = `${productName}.app.tar.gz`;
  const sigName = `${tarName}.sig`;
  const tarSrc = join(macosDir, tarName);
  const sigSrc = join(macosDir, sigName);
  if (!existsSync(tarSrc) || !existsSync(sigSrc)) {
    throw new Error(
      `Missing OTA updater artifacts in ${macosDir} (expected ${tarName} and ${sigName})`,
    );
  }

  return {
    dmgDir,
    macosDir,
    dmgFile,
    dmgSrc: join(dmgDir, dmgFile),
    tarName,
    sigName,
    tarSrc,
    sigSrc,
  };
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

  const bundleDir = resolveBundleDir({ cwd: rootDir });
  const { dmgSrc, tarSrc, sigSrc } = findReleaseArtifacts({
    bundleDir,
    version,
    arch,
    productName,
  });

  const outDir = join(bundleDir, 'release-assets');
  rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });

  const outDmgName = `${productName}_${version}_${arch}.dmg`;
  const outTarName = `${productName}_${version}_${arch}.app.tar.gz`;
  const outSigName = `${outTarName}.sig`;

  copyFileSync(dmgSrc, join(outDir, outDmgName));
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

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main();
}
