// Builds the four self-contained pages into the directory given (default
// dist), then stamps the Content-Security-Policy. One script so that
// `npm run build` and `npm run check:dist` cannot drift apart.
import { execFileSync } from 'node:child_process';
import { rmSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const outDir = resolve(root, process.argv[2] ?? 'dist');
const vite = resolve(root, 'node_modules/vite/bin/vite.js');
const bundles = ['preview', 'calc', 'outliner', 'draw'];

rmSync(outDir, { recursive: true, force: true });
for (const bundle of bundles) {
  execFileSync(process.execPath, [vite, 'build'], {
    cwd: root,
    stdio: 'inherit',
    env: { ...process.env, BUNDLE: bundle, OUT_DIR: outDir },
  });
}
execFileSync(
  process.execPath,
  [resolve(root, 'scripts/add-csp.mjs'), ...bundles.map((bundle) => resolve(outDir, `${bundle}.html`))],
  { cwd: root, stdio: 'inherit' },
);
