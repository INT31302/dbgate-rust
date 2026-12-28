#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const rootDir = fileURLToPath(new URL('..', import.meta.url));
const SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const BREAKING_SUBJECT_RE = /^[a-z]+(?:\([^)]+\))?!:/i;
const BREAKING_BODY_RE = /^BREAKING[ -]CHANGE:/m;
const FEAT_SUBJECT_RE = /^feat(?:\([^)]+\))?:/i;
const FIX_SUBJECT_RE = /^fix(?:\([^)]+\))?:/i;

export function parseSemver(version) {
  const trimmed = String(version ?? '').trim();
  const match = SEMVER_RE.exec(trimmed);
  if (!match) {
    throw new Error(`Invalid semantic version "${version}". Expected X.Y.Z (e.g. 0.3.0).`);
  }
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
  };
}

export function compareSemver(a, b) {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;
  return 0;
}

export function bumpSemver(current, kind) {
  const { major, minor, patch } = parseSemver(current);
  if (kind === 'major') return `${major + 1}.0.0`;
  if (kind === 'minor') return `${major}.${minor + 1}.0`;
  if (kind === 'patch') return `${major}.${minor}.${patch + 1}`;
  throw new Error(`Unsupported bump kind "${kind}". Expected auto, patch, minor, major, or X.Y.Z.`);
}

export function detectBumpKindFromCommits(commits) {
  if (!Array.isArray(commits) || commits.length === 0) {
    return null;
  }
  for (const commit of commits) {
    const subject = commit.subject ?? '';
    const body = commit.body ?? '';
    if (BREAKING_SUBJECT_RE.test(subject) || BREAKING_BODY_RE.test(body)) {
      return 'major';
    }
  }
  for (const commit of commits) {
    if (FEAT_SUBJECT_RE.test(commit.subject ?? '')) {
      return 'minor';
    }
  }
  return 'patch';
}

export function resolveNextVersion({ currentVersion, mode = 'auto', explicitVersion = '', commits = [] }) {
  parseSemver(currentVersion);
  const explicit = String(explicitVersion ?? '').trim();
  const targetExplicit = explicit || (SEMVER_RE.test(String(mode ?? '').trim()) ? String(mode).trim() : '');

  if (targetExplicit) {
    parseSemver(targetExplicit);
    if (compareSemver(targetExplicit, currentVersion) <= 0) {
      throw new Error(
        `Target version ${targetExplicit} must be greater than current version ${currentVersion}.`,
      );
    }
    return { nextVersion: targetExplicit, bumpKind: 'explicit' };
  }

  if (mode === 'auto') {
    const detected = detectBumpKindFromCommits(commits);
    if (!detected) {
      throw new Error('No unreleased commits found to compute an automatic version bump.');
    }
    return { nextVersion: bumpSemver(currentVersion, detected), bumpKind: detected };
  }

  if (mode === 'patch' || mode === 'minor' || mode === 'major') {
    return { nextVersion: bumpSemver(currentVersion, mode), bumpKind: mode };
  }

  throw new Error(`Unsupported bump mode "${mode}". Expected auto, patch, minor, major, or X.Y.Z.`);
}

export function updateWorkspaceCargoToml(content, nextVersion) {
  parseSemver(nextVersion);
  const lines = content.split(/\r?\n/);
  const eol = content.includes('\r\n') ? '\r\n' : '\n';
  let inWorkspacePackage = false;
  let replaced = false;

  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (/^\[.*\]$/.test(trimmed)) {
      inWorkspacePackage = trimmed === '[workspace.package]';
      continue;
    }
    if (inWorkspacePackage && /^version\s*=\s*"[^"]*"/.test(trimmed)) {
      lines[i] = lines[i].replace(/(version\s*=\s*")[^"]*(")/, `$1${nextVersion}$2`);
      replaced = true;
      break;
    }
  }

  if (!replaced) {
    throw new Error('Could not find `version = "..."` inside [workspace.package] in Cargo.toml.');
  }
  return lines.join(eol);
}

export function updatePackageJson(content, nextVersion) {
  parseSemver(nextVersion);
  const pkg = JSON.parse(content);
  pkg.version = nextVersion;
  return `${JSON.stringify(pkg, null, 2)}\n`;
}

export function updatePackageLockJson(content, nextVersion) {
  parseSemver(nextVersion);
  const lock = JSON.parse(content);
  lock.version = nextVersion;
  if (lock.packages && lock.packages['']) {
    lock.packages[''].version = nextVersion;
  }
  return `${JSON.stringify(lock, null, 2)}\n`;
}

export function formatReleasePrBody({ currentVersion, nextVersion, bumpKind, commits }) {
  const features = [];
  const fixes = [];
  const others = [];

  for (const c of commits) {
    const line = c.shortSha ? `- ${c.subject} (\`${c.shortSha}\`)` : `- ${c.subject}`;
    if (FEAT_SUBJECT_RE.test(c.subject)) {
      features.push(line);
    } else if (FIX_SUBJECT_RE.test(c.subject)) {
      fixes.push(line);
    } else {
      others.push(line);
    }
  }

  const sections = [
    `## Release \`v${nextVersion}\``,
    '',
    `- **Version**: \`${currentVersion}\` → \`${nextVersion}\` (\`${bumpKind}\`)`,
    '- **Updated files**: `Cargo.toml`, `Cargo.lock`, `package.json`, `package-lock.json`',
    '',
  ];

  if (features.length > 0) {
    sections.push('### Features', ...features, '');
  }
  if (fixes.length > 0) {
    sections.push('### Fixes', ...fixes, '');
  }
  if (others.length > 0) {
    sections.push('### Other Changes', ...others, '');
  }

  sections.push(
    '---',
    '이 PR이 `main`에 머지되면 `release` 워크플로우가 자동으로 `v' +
      nextVersion +
      '` 태그 생성, macOS 테스트·DMG 빌드, GitHub Draft Release 업로드를 실행합니다.',
  );

  return `${sections.join('\n')}\n`;
}

function readCommitsSince(sinceRef, cwd = rootDir) {
  const range = sinceRef ? `${sinceRef}..HEAD` : 'HEAD';
  const raw = execFileSync(
    'git',
    ['log', '--no-merges', '--format=%h%x1f%s%x1f%b%x1e', range],
    { cwd, encoding: 'utf8' },
  );
  return raw
    .split('\x1e')
    .map(entry => entry.trim())
    .filter(Boolean)
    .map(entry => {
      const [shortSha = '', subject = '', body = ''] = entry.split('\x1f');
      return { shortSha: shortSha.trim(), subject: subject.trim(), body: body.trim() };
    })
    .filter(c => c.subject.length > 0);
}

function readWorkspaceCargoVersion(cargoTomlContent) {
  const lines = cargoTomlContent.split(/\r?\n/);
  let inWorkspacePackage = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (/^\[.*\]$/.test(trimmed)) {
      inWorkspacePackage = trimmed === '[workspace.package]';
      continue;
    }
    if (inWorkspacePackage) {
      const match = /^version\s*=\s*"([^"]*)"/.exec(trimmed);
      if (match) return match[1];
    }
  }
  throw new Error('Missing [workspace.package] version in Cargo.toml.');
}

function parseArgs(argv) {
  const opts = {
    mode: 'auto',
    explicitVersion: '',
    since: '',
    baseVersion: '',
    dryRun: false,
    json: false,
    notesOut: '',
    help: false,
  };
  let positionalModeSet = false;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--since' && argv[i + 1] !== undefined) {
      opts.since = argv[++i];
    } else if (arg === '--version' && argv[i + 1] !== undefined) {
      opts.explicitVersion = argv[++i];
    } else if (arg === '--base-version' && argv[i + 1] !== undefined) {
      opts.baseVersion = argv[++i];
    } else if (arg === '--notes-out' && argv[i + 1] !== undefined) {
      opts.notesOut = argv[++i];
    } else if (arg === '--dry-run') {
      opts.dryRun = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (!arg.startsWith('-') && !positionalModeSet) {
      opts.mode = arg;
      positionalModeSet = true;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function printHelp() {
  console.log(`Usage: node scripts/bump-version.mjs [auto|patch|minor|major|X.Y.Z] [options]

Updates Cargo.toml, Cargo.lock, package.json, and package-lock.json together.

Options:
  --since <ref>          Git ref used to inspect unreleased commits (e.g. origin/main)
  --version <X.Y.Z>      Explicit target version overriding mode
  --base-version <X.Y.Z> Floor version (e.g. main's version) to avoid version regression
  --notes-out <path>     Write Markdown release PR notes to a file
  --dry-run              Compute next version without modifying files
  --json                 Print result summary as JSON
  -h, --help             Show this help message
`);
}

export function applyVersionBump({
  dir = rootDir,
  mode = 'auto',
  explicitVersion = '',
  baseVersion = '',
  commits = [],
  dryRun = false,
  syncCargoLock = () =>
    execFileSync('cargo', ['update', '--workspace', '--offline'], { cwd: dir, stdio: 'pipe' }),
}) {
  const cargoTomlPath = join(dir, 'Cargo.toml');
  const packageJsonPath = join(dir, 'package.json');
  const packageLockPath = join(dir, 'package-lock.json');

  const cargoToml = readFileSync(cargoTomlPath, 'utf8');
  const packageJson = readFileSync(packageJsonPath, 'utf8');
  const packageLock = readFileSync(packageLockPath, 'utf8');

  const pkgVersion = JSON.parse(packageJson).version;
  const cargoVersion = readWorkspaceCargoVersion(cargoToml);
  if (pkgVersion !== cargoVersion) {
    throw new Error(
      `Version mismatch between package.json (${pkgVersion}) and Cargo.toml (${cargoVersion}).`,
    );
  }

  let effectiveCurrent = pkgVersion;
  if (baseVersion && compareSemver(baseVersion, effectiveCurrent) > 0) {
    effectiveCurrent = baseVersion;
  }

  const { nextVersion, bumpKind } = resolveNextVersion({
    currentVersion: effectiveCurrent,
    mode,
    explicitVersion,
    commits,
  });

  if (!dryRun) {
    writeFileSync(cargoTomlPath, updateWorkspaceCargoToml(cargoToml, nextVersion));
    writeFileSync(packageJsonPath, updatePackageJson(packageJson, nextVersion));
    writeFileSync(packageLockPath, updatePackageLockJson(packageLock, nextVersion));
    syncCargoLock();
  }

  const notes = formatReleasePrBody({
    currentVersion: effectiveCurrent,
    nextVersion,
    bumpKind,
    commits,
  });

  return {
    currentVersion: effectiveCurrent,
    nextVersion,
    bumpKind,
    commitCount: commits.length,
    notes,
  };
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const commits = opts.since ? readCommitsSince(opts.since, rootDir) : [];
  const result = applyVersionBump({
    dir: rootDir,
    mode: opts.mode,
    explicitVersion: opts.explicitVersion,
    baseVersion: opts.baseVersion,
    commits,
    dryRun: opts.dryRun,
  });

  if (opts.notesOut) {
    writeFileSync(resolve(opts.notesOut), result.notes);
  }

  if (opts.json) {
    console.log(
      JSON.stringify({
        currentVersion: result.currentVersion,
        nextVersion: result.nextVersion,
        bumpKind: result.bumpKind,
        commitCount: result.commitCount,
        dryRun: opts.dryRun,
      }),
    );
  } else {
    console.log(
      `${opts.dryRun ? '[dry-run] ' : ''}${result.currentVersion} -> ${result.nextVersion} (${result.bumpKind})`,
    );
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    main();
  } catch (err) {
    console.error(`[ERROR] ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
