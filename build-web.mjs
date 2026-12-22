import { rolldown } from 'rolldown';
import svelte from 'rollup-plugin-svelte';
import { copyFile, mkdir, rm, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

function minifyCss(css) {
  return css
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/\s+/g, ' ')
    .replace(/\s*([{}:;,>~])\s*/g, '$1')
    .replace(/;}/g, '}')
    .trim();
}

process.chdir(fileURLToPath(new URL('.', import.meta.url)));
const dir = 'dist';
await rm(dir, { recursive: true, force: true });
await mkdir(dir, { recursive: true });

const extractedCss = [];
const bundle = await rolldown({
  input: 'src/main.js',
  plugins: [
    svelte({
      emitCss: true,
    }),
    {
      name: 'collect-svelte-css',
      transform(code, id) {
        if (id.endsWith('.css')) {
          extractedCss.push(code);
          return { code: '', moduleType: 'js', moduleSideEffects: false };
        }
        return null;
      },
    },
  ],
  resolve: { conditionNames: ['browser', 'svelte', 'import', 'default'] },
});

const result = await bundle.write({
  dir,
  format: 'es',
  minify: true,
  entryFileNames: 'main.js',
  chunkFileNames: 'chunks/[name]-[hash].js',
});
await bundle.close();

const combinedCss = minifyCss(extractedCss.join('\n'));
await writeFile(dir + '/main.css', combinedCss);

const jsFiles = result.output.filter(item => item.type === 'chunk').map(item => item.fileName);
await writeFile(dir + '/manifest.json', JSON.stringify({ css: ['main.css'], js: jsFiles }, null, 2));

await copyFile('src/index.html', dir + '/index.html');
await copyFile('assets/logo.png', dir + '/logo.png');
await copyFile('assets/postgres.svg', dir + '/postgres.svg');
await copyFile('assets/redis.svg', dir + '/redis.svg');
