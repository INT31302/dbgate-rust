import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveBundleDir } from './build-release.mjs';

const REPO = 'INT31302/dbgate-rust';
const rootDir = resolve(fileURLToPath(new URL('..', import.meta.url)));

function parseArgs(argv) {
  const opts = {
    notes: '',
    notesFile: '',
    dryRun: false,
    allowDirty: false,
    skipTests: false,
    publish: false,
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--notes' && argv[i + 1] !== undefined) {
      opts.notes = argv[++i];
    } else if (arg === '--notes-file' && argv[i + 1] !== undefined) {
      opts.notesFile = argv[++i];
    } else if (arg === '--dry-run') {
      opts.dryRun = true;
    } else if (arg === '--allow-dirty') {
      opts.allowDirty = true;
    } else if (arg === '--skip-tests') {
      opts.skipTests = true;
    } else if (arg === '--publish') {
      opts.publish = true;
    } else if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function printHelp() {
  console.log(`Usage: npm run release:macos -- [options]

Builds, signs, and uploads a macOS Apple Silicon GitHub Release locally.

Options:
  --notes <text>        Release notes text for latest.json
  --notes-file <path>   File containing release notes for latest.json
  --dry-run             Run checks, tests, and build without tagging or uploading
  --publish             Publish the GitHub Release immediately (default: --draft)
  --allow-dirty         Allow running with uncommitted local changes
  --skip-tests          Skip local cargo test --locked before building
  -h, --help            Show this help message
`);
}

function runCapture(cmd, args, { allowFailure = false } = {}) {
  const res = spawnSync(cmd, args, {
    cwd: rootDir,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  if (res.error) {
    throw new Error(`Failed to execute ${cmd}: ${res.error.message}`);
  }
  if (!allowFailure && res.status !== 0) {
    const detail = (res.stderr || res.stdout || '').trim();
    throw new Error(`${cmd} ${args.join(' ')} failed (exit ${res.status})${detail ? `: ${detail}` : ''}`);
  }
  return res;
}

function runInherit(cmd, args, env = process.env) {
  const res = spawnSync(cmd, args, {
    cwd: rootDir,
    env,
    stdio: 'inherit',
  });
  if (res.error) {
    throw new Error(`Failed to execute ${cmd}: ${res.error.message}`);
  }
  if (res.status !== 0) {
    process.exit(res.status ?? 1);
  }
}

function verifyVersions() {
  const pkg = JSON.parse(readFileSync(join(rootDir, 'package.json'), 'utf8'));
  const metaRes = runCapture('cargo', [
    'metadata',
    '--locked',
    '--no-deps',
    '--format-version',
    '1',
    '--manifest-path',
    'src-tauri/Cargo.toml',
  ]);
  const meta = JSON.parse(metaRes.stdout);
  const tauriPkg = meta.packages?.find(p => p.name === 'dbgate-tauri') ?? meta.packages?.[0];
  const cargoVersion = tauriPkg?.version;
  if (!cargoVersion) {
    throw new Error('Could not read package version from src-tauri/Cargo.toml via cargo metadata.');
  }
  if (pkg.version !== cargoVersion) {
    throw new Error(`Version mismatch: package.json=${pkg.version} vs src-tauri/Cargo.toml=${cargoVersion}`);
  }
  const tauriConf = JSON.parse(readFileSync(join(rootDir, 'src-tauri', 'tauri.conf.json'), 'utf8'));
  return {
    version: cargoVersion,
    productName: tauriConf.productName || 'Dbgate-rs',
  };
}

function verifySigningKeyExists() {
  const fromEnv = process.env.TAURI_SIGNING_PRIVATE_KEY?.trim();
  if (fromEnv) return;
  const defaultPath = join(homedir(), '.tauri', 'dbgate-rs.key');
  if (existsSync(defaultPath)) return;
  throw new Error(
    `Missing TAURI_SIGNING_PRIVATE_KEY environment variable and default key file not found at ${defaultPath}.`,
  );
}

function resolveCommitOfTagLocal(tag) {
  const res = runCapture('git', ['rev-list', '-n', '1', `refs/tags/${tag}`], { allowFailure: true });
  return res.status === 0 ? res.stdout.trim() : null;
}

function resolveCommitOfTagRemote(tag) {
  // Check peeled commit (for annotated tags) first, then lightweight tag ref.
  const res = runCapture('git', ['ls-remote', '--tags', 'origin', `refs/tags/${tag}`, `refs/tags/${tag}^{}`], {
    allowFailure: true,
  });
  if (res.status !== 0 || !res.stdout.trim()) return null;
  const lines = res.stdout.trim().split('\n');
  const peeled = lines.find(l => l.endsWith(`refs/tags/${tag}^{}`));
  const target = peeled || lines[0];
  return target.split(/\s+/)[0] || null;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  if (process.platform !== 'darwin' || process.arch !== 'arm64') {
    throw new Error(
      `scripts/release-macos.mjs must run on Apple Silicon macOS (detected ${process.platform}/${process.arch}).`,
    );
  }

  if (!opts.allowDirty) {
    const status = runCapture('git', ['status', '--porcelain']).stdout.trim();
    if (status) {
      throw new Error(
        'Working tree is not clean. Commit or stash local changes before releasing (or pass --allow-dirty).',
      );
    }
  }

  verifySigningKeyExists();
  const { version, productName } = verifyVersions();
  const tag = `v${version}`;
  const headSha = runCapture('git', ['rev-parse', 'HEAD']).stdout.trim();

  if (!opts.dryRun) {
    runCapture('gh', ['auth', 'status']);
    const existingRelease = runCapture('gh', ['release', 'view', tag, '--repo', REPO], { allowFailure: true });
    if (existingRelease.status === 0) {
      throw new Error(`GitHub Release ${tag} already exists in ${REPO}. Bump version before releasing again.`);
    }
  }

  const localTagSha = resolveCommitOfTagLocal(tag);
  if (localTagSha && localTagSha !== headSha) {
    const msg = `Local tag ${tag} points to ${localTagSha.slice(0, 7)}, not HEAD (${headSha.slice(0, 7)}).`;
    if (opts.dryRun) {
      console.warn(`Warning (--dry-run): ${msg}`);
    } else {
      throw new Error(msg);
    }
  }
  const remoteTagSha = resolveCommitOfTagRemote(tag);
  if (remoteTagSha && remoteTagSha !== headSha) {
    const msg = `Remote tag ${tag} on origin points to ${remoteTagSha.slice(0, 7)}, not HEAD (${headSha.slice(0, 7)}).`;
    if (opts.dryRun) {
      console.warn(`Warning (--dry-run): ${msg}`);
    } else {
      throw new Error(msg);
    }
  }

  console.log(`\n==> Preparing local macOS release for ${productName} ${tag} (${headSha.slice(0, 7)})`);

  if (!opts.skipTests) {
    console.log('\n==> Building frontend and running macOS Rust tests...');
    runInherit('npm', ['run', 'test:web']);
    runInherit('npm', ['run', 'build:web']);
    runInherit('cargo', ['test', '--locked', '--workspace']);
  }

  console.log('\n==> Building Apple Silicon DMG and signing OTA updater package...');
  const buildArgs = ['scripts/build-release.mjs'];
  if (opts.notes) buildArgs.push('--notes', opts.notes);
  if (opts.notesFile) buildArgs.push('--notes-file', opts.notesFile);
  runInherit('node', buildArgs);

  const outDir = join(resolveBundleDir({ cwd: rootDir }), 'release-assets');
  const expectedFiles = [
    `${productName}_${version}_aarch64.dmg`,
    `${productName}_${version}_aarch64.app.tar.gz`,
    `${productName}_${version}_aarch64.app.tar.gz.sig`,
    'latest.json',
  ];
  const assetPaths = expectedFiles.map(name => {
    const full = join(outDir, name);
    if (!existsSync(full)) {
      throw new Error(`Expected release asset missing: ${full}`);
    }
    return full;
  });

  const ghNotesArgs = opts.notesFile
    ? ['--notes-file', resolve(opts.notesFile)]
    : opts.notes
      ? ['--notes', opts.notes]
      : ['--generate-notes'];

  const ghReleaseArgs = [
    'release',
    'create',
    tag,
    '--repo',
    REPO,
    '--verify-tag',
    ...(opts.publish ? [] : ['--draft']),
    ...ghNotesArgs,
    '--title',
    `${productName} ${tag}`,
    ...assetPaths,
  ];

  if (opts.dryRun) {
    console.log('\n==> Dry run complete. Would tag and upload with:');
    if (!localTagSha) console.log(`  git tag -a ${tag} -m "${productName} ${tag}"`);
    if (!remoteTagSha) console.log(`  git push origin refs/tags/${tag}`);
    console.log(`  gh ${ghReleaseArgs.join(' ')}`);
    return;
  }

  if (!localTagSha) {
    console.log(`\n==> Creating annotated tag ${tag}...`);
    runInherit('git', ['tag', '-a', tag, '-m', `${productName} ${tag}`]);
  }
  if (!remoteTagSha) {
    console.log(`\n==> Pushing tag ${tag} to origin...`);
    runInherit('git', ['push', 'origin', `refs/tags/${tag}`]);
  }

  console.log(`\n==> Creating GitHub Release ${tag} (${opts.publish ? 'published' : 'draft'})...`);
  runInherit('gh', ghReleaseArgs);
}

main();
