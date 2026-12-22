import test, { describe } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  findReleaseArtifacts,
  resolveBundleDir,
  resolveCargoTargetDir,
  selectReleaseDmg,
} from '../../scripts/build-release.mjs';

const repoRoot = path.resolve(fileURLToPath(new URL('../..', import.meta.url)));

describe('build-release.mjs — Cargo workspace target and bundle path resolution', () => {
  test('resolves Cargo workspace target directory from cargo metadata rather than src-tauri/target', () => {
    const cleanEnv = { ...process.env };
    delete cleanEnv.CARGO_TARGET_DIR;

    const targetDir = resolveCargoTargetDir({ cwd: repoRoot, env: cleanEnv });
    assert.equal(targetDir, path.join(repoRoot, 'target'));
    assert.notEqual(targetDir, path.join(repoRoot, 'src-tauri', 'target'));

    const bundleDir = resolveBundleDir({ cwd: repoRoot, env: cleanEnv });
    assert.equal(bundleDir, path.join(repoRoot, 'target', 'release', 'bundle'));
  });

  test('respects CARGO_TARGET_DIR when configured', () => {
    const customTarget = path.join(os.tmpdir(), 'dbgate-custom-cargo-target');
    const targetDir = resolveCargoTargetDir({
      cwd: repoRoot,
      env: { CARGO_TARGET_DIR: customTarget },
      runCommand() {
        throw new Error('should not invoke cargo metadata when CARGO_TARGET_DIR is set');
      },
    });
    assert.equal(targetDir, path.resolve(customTarget));
    assert.equal(
      resolveBundleDir({ cwd: repoRoot, env: { CARGO_TARGET_DIR: 'out/cargo-target' } }),
      path.join(repoRoot, 'out', 'cargo-target', 'release', 'bundle'),
    );
  });

  test('uses target_directory reported by cargo metadata and falls back to <root>/target when unavailable', () => {
    const mockedMetadataTarget = resolveCargoTargetDir({
      cwd: '/workspace/dbgate',
      env: {},
      runCommand() {
        return {
          status: 0,
          stdout: JSON.stringify({ target_directory: '/shared/cargo-target' }),
        };
      },
    });
    assert.equal(mockedMetadataTarget, path.resolve('/shared/cargo-target'));

    const fallbackOnError = resolveCargoTargetDir({
      cwd: '/workspace/dbgate',
      env: {},
      runCommand() {
        return { status: 1, error: new Error('cargo not found'), stdout: '' };
      },
    });
    assert.equal(fallbackOnError, path.resolve('/workspace/dbgate', 'target'));

    const fallbackOnMalformedJson = resolveCargoTargetDir({
      cwd: '/workspace/dbgate',
      env: {},
      runCommand() {
        return { status: 0, stdout: '{invalid-json' };
      },
    });
    assert.equal(fallbackOnMalformedJson, path.resolve('/workspace/dbgate', 'target'));
  });
});

describe('build-release.mjs — strict version DMG selection and artifact lookup', () => {
  test('selects the exact version and architecture DMG even when stale versions are present', () => {
    const selected = selectReleaseDmg(
      [
        'Dbgate-rs_0.1.0_aarch64.dmg',
        'Dbgate-rs_0.2.0_x86_64.dmg',
        'Dbgate-rs_0.2.0_aarch64.dmg',
      ],
      { version: '0.2.0', arch: 'aarch64', productName: 'Dbgate-rs' },
    );
    assert.equal(selected, 'Dbgate-rs_0.2.0_aarch64.dmg');

    const intelAlias = selectReleaseDmg(
      ['Dbgate-rs_0.1.0_x64.dmg', 'Dbgate-rs_0.2.0_x64.dmg'],
      { version: '0.2.0', arch: 'x86_64', productName: 'Dbgate-rs' },
    );
    assert.equal(intelAlias, 'Dbgate-rs_0.2.0_x64.dmg');
  });

  test('rejects stale-version, substring-colliding, or wrong-architecture DMGs and lists found files', () => {
    assert.throws(
      () =>
        selectReleaseDmg(['Dbgate-rs_0.1.0_aarch64.dmg'], {
          version: '0.2.0',
          arch: 'aarch64',
          productName: 'Dbgate-rs',
          dmgDir: '/tmp/target/release/bundle/dmg',
        }),
      err => {
        assert.match(err.message, /0\.2\.0/);
        assert.match(err.message, /aarch64/);
        assert.match(err.message, /Dbgate-rs_0\.1\.0_aarch64\.dmg/);
        return true;
      },
    );

    assert.throws(
      () =>
        selectReleaseDmg(
          ['Dbgate-rs_0.1.0-rc.1_aarch64.dmg', 'Dbgate-rs_10.1.0_aarch64.dmg'],
          { version: '0.1.0', arch: 'aarch64', productName: 'Dbgate-rs' },
        ),
      /Found: Dbgate-rs_0\.1\.0-rc\.1_aarch64\.dmg, Dbgate-rs_10\.1\.0_aarch64\.dmg/,
    );

    assert.throws(
      () =>
        selectReleaseDmg(['Dbgate-rs_0.2.0_x86_64.dmg'], {
          version: '0.2.0',
          arch: 'aarch64',
          productName: 'Dbgate-rs',
        }),
      /No \.dmg bundle matching version 0\.2\.0 \(aarch64\)/,
    );

    assert.throws(
      () =>
        selectReleaseDmg([], {
          version: '0.2.0',
          arch: 'aarch64',
          dmgDir: '/tmp/target/release/bundle/dmg',
        }),
      /No \.dmg bundle found in \/tmp\/target\/release\/bundle\/dmg/,
    );
  });

  test('rejects foreign-product DMGs when productName is specified instead of falling through', () => {
    assert.throws(
      () =>
        selectReleaseDmg(['OtherApp_0.1.0_aarch64.dmg'], {
          version: '0.1.0',
          arch: 'aarch64',
          productName: 'Dbgate-rs',
          dmgDir: '/shared/target/release/bundle/dmg',
        }),
      err => {
        assert.match(err.message, /Dbgate-rs/);
        assert.match(err.message, /0\.1\.0/);
        assert.match(err.message, /aarch64/);
        assert.match(err.message, /OtherApp_0\.1\.0_aarch64\.dmg/);
        return true;
      },
    );

    assert.throws(
      () =>
        selectReleaseDmg(['OtherApp_0.1.0_arm64.dmg', 'MyDbgate-rs_0.1.0_aarch64.dmg'], {
          version: '0.1.0',
          arch: 'aarch64',
          productName: 'Dbgate-rs',
        }),
      /for product "Dbgate-rs"/,
    );

    // Without arch, still strictly requires the productName prefix
    assert.throws(
      () =>
        selectReleaseDmg(['OtherApp_0.1.0_aarch64.dmg', 'Dbgate-rs_0.1.0_.dmg'], {
          version: '0.1.0',
          productName: 'Dbgate-rs',
        }),
      /for product "Dbgate-rs"/,
    );

    // When both foreign and matching product DMGs exist, selects only the matching product
    assert.equal(
      selectReleaseDmg(['OtherApp_0.1.0_aarch64.dmg', 'Dbgate-rs_0.1.0_arm64.dmg'], {
        version: '0.1.0',
        arch: 'aarch64',
        productName: 'Dbgate-rs',
      }),
      'Dbgate-rs_0.1.0_arm64.dmg',
    );
    assert.equal(
      selectReleaseDmg(['OtherApp_0.1.0_aarch64.dmg', 'Dbgate-rs_0.1.0_universal.dmg'], {
        version: '0.1.0',
        productName: 'Dbgate-rs',
      }),
      'Dbgate-rs_0.1.0_universal.dmg',
    );

    // When productName is omitted, suffix matching remains supported
    assert.equal(
      selectReleaseDmg(['OtherApp_0.1.0_aarch64.dmg'], {
        version: '0.1.0',
        arch: 'aarch64',
      }),
      'OtherApp_0.1.0_aarch64.dmg',
    );
  });

  test('findReleaseArtifacts reports missing bundle directories, stale DMGs, foreign DMGs, and missing OTA files', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'dbgate-release-bundle-'));
    try {
      const missingBundle = path.join(tmpRoot, 'target', 'release', 'bundle');
      assert.throws(
        () =>
          findReleaseArtifacts({
            bundleDir: missingBundle,
            version: '0.2.0',
            arch: 'aarch64',
            productName: 'Dbgate-rs',
          }),
        /bundle directory not found/i,
      );

      fs.mkdirSync(missingBundle, { recursive: true });
      assert.throws(
        () =>
          findReleaseArtifacts({
            bundleDir: missingBundle,
            version: '0.2.0',
            arch: 'aarch64',
            productName: 'Dbgate-rs',
          }),
        /DMG bundle directory not found/i,
      );

      const dmgDir = path.join(missingBundle, 'dmg');
      const macosDir = path.join(missingBundle, 'macos');
      fs.mkdirSync(dmgDir, { recursive: true });
      fs.mkdirSync(macosDir, { recursive: true });

      // Only stale version present -> rejected
      fs.writeFileSync(path.join(dmgDir, 'Dbgate-rs_0.1.0_aarch64.dmg'), 'stale', 'utf8');
      assert.throws(
        () =>
          findReleaseArtifacts({
            bundleDir: missingBundle,
            version: '0.2.0',
            arch: 'aarch64',
            productName: 'Dbgate-rs',
          }),
        /Dbgate-rs_0\.1\.0_aarch64\.dmg/,
      );

      // Foreign product DMG matching version & arch -> rejected
      fs.writeFileSync(path.join(dmgDir, 'OtherApp_0.2.0_aarch64.dmg'), 'foreign', 'utf8');
      assert.throws(
        () =>
          findReleaseArtifacts({
            bundleDir: missingBundle,
            version: '0.2.0',
            arch: 'aarch64',
            productName: 'Dbgate-rs',
          }),
        /for product "Dbgate-rs".*OtherApp_0\.2\.0_aarch64\.dmg/,
      );

      // Add matching version DMG without OTA files -> reports missing updater artifacts
      fs.writeFileSync(path.join(dmgDir, 'Dbgate-rs_0.2.0_aarch64.dmg'), 'fresh', 'utf8');
      assert.throws(
        () =>
          findReleaseArtifacts({
            bundleDir: missingBundle,
            version: '0.2.0',
            arch: 'aarch64',
            productName: 'Dbgate-rs',
          }),
        /Missing OTA updater artifacts/,
      );

      // Complete bundle succeeds with exact artifact paths
      fs.writeFileSync(path.join(macosDir, 'Dbgate-rs.app.tar.gz'), 'tar', 'utf8');
      fs.writeFileSync(path.join(macosDir, 'Dbgate-rs.app.tar.gz.sig'), 'sig', 'utf8');
      const artifacts = findReleaseArtifacts({
        bundleDir: missingBundle,
        version: '0.2.0',
        arch: 'aarch64',
        productName: 'Dbgate-rs',
      });
      assert.equal(artifacts.dmgFile, 'Dbgate-rs_0.2.0_aarch64.dmg');
      assert.equal(artifacts.dmgSrc, path.join(dmgDir, 'Dbgate-rs_0.2.0_aarch64.dmg'));
      assert.equal(artifacts.tarSrc, path.join(macosDir, 'Dbgate-rs.app.tar.gz'));
      assert.equal(artifacts.sigSrc, path.join(macosDir, 'Dbgate-rs.app.tar.gz.sig'));
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });
});
