import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import {
  applyVersionBump,
  bumpSemver,
  compareSemver,
  detectBumpKindFromCommits,
  formatReleasePrBody,
  parseSemver,
  resolveNextVersion,
  updatePackageJson,
  updatePackageLockJson,
  updateWorkspaceCargoToml,
} from '../../scripts/bump-version.mjs';

test('parseSemver, compareSemver, and bumpSemver validate and increment versions', () => {
  assert.deepEqual(parseSemver('0.2.0'), { major: 0, minor: 2, patch: 0 });
  assert.throws(() => parseSemver('v0.2.0'), /Invalid semantic version/);
  assert.throws(() => parseSemver('0.2'), /Invalid semantic version/);
  assert.throws(() => parseSemver('0.2.0-rc.1'), /Invalid semantic version/);

  assert.equal(compareSemver('0.2.0', '0.2.0'), 0);
  assert.equal(compareSemver('0.2.0', '0.2.1'), -1);
  assert.equal(compareSemver('0.3.0', '0.2.9'), 1);
  assert.equal(compareSemver('1.0.0', '0.9.9'), 1);

  assert.equal(bumpSemver('0.2.0', 'patch'), '0.2.1');
  assert.equal(bumpSemver('0.2.3', 'minor'), '0.3.0');
  assert.equal(bumpSemver('0.2.3', 'major'), '1.0.0');
});

test('detectBumpKindFromCommits follows Conventional Commits precedence', () => {
  assert.equal(detectBumpKindFromCommits([]), null);
  assert.equal(
    detectBumpKindFromCommits([
      { subject: 'fix(gpui): guard IME escape', body: '' },
      { subject: 'chore(workspace): clean repo', body: '' },
    ]),
    'patch',
  );
  assert.equal(
    detectBumpKindFromCommits([
      { subject: 'fix(core): handle edge case', body: '' },
      { subject: 'feat(gpui): show server version in profile modal', body: '' },
    ]),
    'minor',
  );
  assert.equal(
    detectBumpKindFromCommits([
      { subject: 'feat(core)!: drop legacy format', body: '' },
    ]),
    'major',
  );
  assert.equal(
    detectBumpKindFromCommits([
      { subject: 'refactor(core): update storage', body: 'BREAKING CHANGE: new schema' },
    ]),
    'major',
  );
});

test('resolveNextVersion handles auto, explicit, and rejects downgrades or empty commits', () => {
  assert.deepEqual(
    resolveNextVersion({
      currentVersion: '0.2.0',
      mode: 'auto',
      commits: [{ subject: 'feat: add profile version banner', body: '' }],
    }),
    { nextVersion: '0.3.0', bumpKind: 'minor' },
  );
  assert.deepEqual(
    resolveNextVersion({
      currentVersion: '0.2.0',
      mode: 'auto',
      explicitVersion: '0.4.0',
      commits: [],
    }),
    { nextVersion: '0.4.0', bumpKind: 'explicit' },
  );
  assert.deepEqual(
    resolveNextVersion({ currentVersion: '0.2.0', mode: '0.2.5', commits: [] }),
    { nextVersion: '0.2.5', bumpKind: 'explicit' },
  );
  assert.throws(
    () => resolveNextVersion({ currentVersion: '0.2.0', mode: 'auto', commits: [] }),
    /No unreleased commits/,
  );
  assert.throws(
    () => resolveNextVersion({ currentVersion: '0.2.0', explicitVersion: '0.2.0' }),
    /must be greater/,
  );
  assert.throws(
    () => resolveNextVersion({ currentVersion: '0.2.0', explicitVersion: '0.1.9' }),
    /must be greater/,
  );
});

test('file updaters rewrite only [workspace.package] and package metadata versions', () => {
  const cargoToml = `[workspace]
resolver = "2"

[workspace.package]
version = "0.2.0"
edition = "2024"

[profile.release]
opt-level = 3
`;
  const updatedCargo = updateWorkspaceCargoToml(cargoToml, '0.3.0');
  assert.match(updatedCargo, /\[workspace\.package\]\nversion = "0\.3\.0"/);
  assert.throws(
    () => updateWorkspaceCargoToml('[workspace]\nresolver = "2"\n', '0.3.0'),
    /Could not find/,
  );

  const pkg = JSON.stringify({ name: 'dbgate-rust', version: '0.2.0', private: true }, null, 2);
  assert.equal(JSON.parse(updatePackageJson(pkg, '0.3.0')).version, '0.3.0');

  const lock = JSON.stringify(
    {
      name: 'dbgate-rust',
      version: '0.2.0',
      packages: { '': { name: 'dbgate-rust', version: '0.2.0' } },
    },
    null,
    2,
  );
  const updatedLock = JSON.parse(updatePackageLockJson(lock, '0.3.0'));
  assert.equal(updatedLock.version, '0.3.0');
  assert.equal(updatedLock.packages[''].version, '0.3.0');
});

test('applyVersionBump updates files, honors baseVersion floor, and generates PR notes', () => {
  const dir = mkdtempSync(join(os.tmpdir(), 'dbgate-bump-test-'));
  try {
    writeFileSync(
      join(dir, 'Cargo.toml'),
      '[workspace]\nresolver = "2"\n\n[workspace.package]\nversion = "0.2.0"\nedition = "2024"\n',
    );
    writeFileSync(
      join(dir, 'package.json'),
      `${JSON.stringify({ name: 'dbgate-rust', version: '0.2.0' }, null, 2)}\n`,
    );
    writeFileSync(
      join(dir, 'package-lock.json'),
      `${JSON.stringify(
        {
          name: 'dbgate-rust',
          version: '0.2.0',
          packages: { '': { name: 'dbgate-rust', version: '0.2.0' } },
        },
        null,
        2,
      )}\n`,
    );

    let lockSynced = 0;
    const res = applyVersionBump({
      dir,
      mode: 'auto',
      baseVersion: '0.2.1',
      commits: [
        { shortSha: 'abc1234', subject: 'feat(gpui): add server version', body: '' },
        { shortSha: 'def5678', subject: 'fix(gpui): preserve inline editor on IME Escape', body: '' },
      ],
      syncCargoLock: () => {
        lockSynced += 1;
      },
    });

    assert.equal(res.currentVersion, '0.2.1');
    assert.equal(res.nextVersion, '0.3.0');
    assert.equal(res.bumpKind, 'minor');
    assert.equal(lockSynced, 1);
    assert.match(readFileSync(join(dir, 'Cargo.toml'), 'utf8'), /version = "0\.3\.0"/);
    assert.equal(JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8')).version, '0.3.0');
    assert.equal(
      JSON.parse(readFileSync(join(dir, 'package-lock.json'), 'utf8')).packages[''].version,
      '0.3.0',
    );
    assert.match(res.notes, /### Features/);
    assert.match(res.notes, /### Fixes/);
    assert.match(res.notes, /0\.2\.1.*0\.3\.0/);

    const formatted = formatReleasePrBody({
      currentVersion: '0.2.0',
      nextVersion: '0.2.1',
      bumpKind: 'patch',
      commits: [{ shortSha: '1111111', subject: 'chore: cleanup', body: '' }],
    });
    assert.match(formatted, /### Other Changes/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
