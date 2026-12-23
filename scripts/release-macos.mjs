import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { dmgName, packageInfo, productName, rootDir } from './gpui-package.mjs';

const REPO = 'INT31302/dbgate-rust';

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

Builds the GPUI disk image for Apple Silicon and prepares a GitHub release.

Options:
  --notes <text>        Release notes text
  --notes-file <path>   File containing release notes
  --dry-run             Run checks, tests, and build without tagging or uploading
  --publish             Publish the GitHub Release immediately (default: --draft)
  --allow-dirty         Allow running with uncommitted local changes
  --skip-tests          Skip tooling and Rust tests before building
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

  const { version, output } = packageInfo();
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
  const remoteTagSha = opts.dryRun ? null : resolveCommitOfTagRemote(tag);
  if (remoteTagSha && remoteTagSha !== headSha) {
    const msg = `Remote tag ${tag} on origin points to ${remoteTagSha.slice(0, 7)}, not HEAD (${headSha.slice(0, 7)}).`;
    if (opts.dryRun) {
      console.warn(`Warning (--dry-run): ${msg}`);
    } else {
      throw new Error(msg);
    }
  }

  console.log(`\n==> Preparing local macOS release for ${productName} ${tag} (${headSha.slice(0, 7)})`);

  if (!opts.skipTests) runInherit('npm', ['test']);
  runInherit('npm', ['run', 'build:release']);
  const image = join(output, dmgName(version, 'arm64'));
  if (!existsSync(image)) throw new Error(`Missing GPUI disk image: ${image}`);
  runInherit('hdiutil', ['verify', '-quiet', image]);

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
    image,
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
