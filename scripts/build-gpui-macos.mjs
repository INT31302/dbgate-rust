import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, renameSync, rmSync, symlinkSync } from 'node:fs';
import { join } from 'node:path';
import { binaryName, dmgName, packageInfo, productName, rootDir } from './gpui-package.mjs';

if (process.platform !== 'darwin') throw new Error('The GPUI app bundle requires macOS');
process.chdir(rootDir);
const { version, release, output } = packageInfo();
execFileSync('cargo', ['build', '--locked', '--release', '-p', binaryName], {
  stdio: 'inherit',
  env: { ...process.env, OPENSSL_STATIC: '1' },
});

mkdirSync(output, { recursive: true });
const temp = mkdtempSync(join(output, 'build-'));
const imageRoot = join(temp, 'image');
const app = join(imageRoot, `${productName}.app`);
const contents = join(app, 'Contents');
const plist = join(contents, 'Info.plist');
const destination = join(output, `${productName}.app`);
try {
  mkdirSync(join(contents, 'MacOS'), { recursive: true });
  mkdirSync(join(contents, 'Resources'));
  const binary = join(contents, 'MacOS', binaryName);
  copyFileSync(join(release, binaryName), binary);
  // A locally signed hardened app cannot load Homebrew's separately signed libraries.
  const libraries = execFileSync('otool', ['-L', binary], { encoding: 'utf8' }).trim().split('\n').slice(1);
  for (const line of libraries) {
    if (!/^\s*\/(System\/Library|usr\/lib)\//.test(line)) {
      throw new Error(`Unexpected external library ${line.trim()}`);
    }
  }
  copyFileSync('assets/icons/icon.icns', join(contents, 'Resources', 'icon.icns'));
  execFileSync('plutil', ['-create', 'xml1', plist]);
  for (const [key, value] of Object.entries({
    CFBundleExecutable: binaryName,
    CFBundleName: productName,
    CFBundleDisplayName: productName,
    CFBundleIdentifier: 'org.dbgate.postgres',
    CFBundleIconFile: 'icon.icns',
    CFBundlePackageType: 'APPL',
    CFBundleShortVersionString: version,
    CFBundleVersion: version,
  })) {
    execFileSync('plutil', ['-insert', key, '-string', value, plist]);
  }
  execFileSync('plutil', ['-insert', 'NSHighResolutionCapable', '-bool', 'YES', plist]);
  execFileSync('codesign', ['--force', '--sign', '-', '--options', 'runtime', app]);
  execFileSync('codesign', ['--verify', '--strict', '--deep', app]);
  if (process.argv.includes('--dmg')) {
    const arch = execFileSync('lipo', ['-archs', binary], { encoding: 'utf8' }).trim();
    const filename = dmgName(version, arch);
    const image = join(temp, filename);
    symlinkSync('/Applications', join(imageRoot, 'Applications'));
    execFileSync('hdiutil', [
      'create', '-quiet', '-volname', productName, '-srcfolder', imageRoot,
      '-fs', 'HFS+', '-format', 'UDZO', image,
    ], { stdio: 'inherit' });
    execFileSync('hdiutil', ['verify', '-quiet', image], { stdio: 'inherit' });
    renameSync(image, join(output, filename));
    console.log(join(output, filename));
  }
  rmSync(destination, { force: true, recursive: true });
  renameSync(app, destination);
  console.log(destination);
} finally {
  rmSync(temp, { recursive: true, force: true });
}
