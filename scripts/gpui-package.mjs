import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const rootDir = fileURLToPath(new URL('..', import.meta.url));
export const productName = 'Dbgate-rs';
export const binaryName = 'dbgate-gpui';

export function packageInfo() {
  const { version } = JSON.parse(readFileSync(join(rootDir, 'package.json'), 'utf8'));
  const metadata = JSON.parse(execFileSync('cargo', [
    'metadata', '--locked', '--no-deps', '--format-version=1',
  ], { cwd: rootDir }));
  for (const name of [binaryName, 'dbgate-core']) {
    const pkg = metadata.packages.find(pkg => pkg.name === name);
    if (pkg?.version !== version) {
      throw new Error(`Expected ${name} version ${version}, got ${pkg?.version ?? 'missing'}`);
    }
  }
  const release = join(metadata.target_directory, 'release');
  return { version, release, output: join(release, 'bundle', 'gpui') };
}

export function dmgName(version, arch) {
  if (arch !== 'arm64' && arch !== 'x86_64') throw new Error(`Unsupported macOS architecture: ${arch}`);
  return `${productName}_GPUI_${version}_${arch === 'arm64' ? 'aarch64' : arch}.dmg`;
}
