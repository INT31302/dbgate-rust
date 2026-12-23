import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import test from 'node:test';
import { binaryName, dmgName, packageInfo, rootDir } from '../../scripts/gpui-package.mjs';

test('the workspace exposes only the GPUI desktop binary', () => {
  const meta = JSON.parse(execFileSync('cargo', [
    'metadata', '--no-deps', '--locked', '--format-version=1',
  ], { cwd: rootDir }));
  const binaries = meta.packages.flatMap(pkg => pkg.targets)
    .filter(target => target.kind.includes('bin'));
  assert.deepEqual(binaries.map(target => target.name), ['dbgate-gpui']);
  assert.equal(binaryName, binaries[0].name);
  const { release, output } = packageInfo();
  assert.equal(release, join(meta.target_directory, 'release'));
  assert.equal(output, join(release, 'bundle', 'gpui'));
});

test('disk images identify the GPUI version and binary architecture', () => {
  assert.equal(dmgName('1.2.3', 'arm64'), 'Dbgate-rs_GPUI_1.2.3_aarch64.dmg');
  assert.equal(dmgName('1.2.3', 'x86_64'), 'Dbgate-rs_GPUI_1.2.3_x86_64.dmg');
  assert.throws(() => dmgName('1.2.3', 'unknown'), /Unsupported/);
});
