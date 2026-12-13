// Fails when the checked-in dist/ is not what the sources and the installed
// packages build. The apps ship dist/ as it is in the repository, so a lock
// file bump without a rebuild leaves the old libraries in users' hands.
// Run after `npm ci`, so that node_modules is what package-lock.json says.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dist = join(root, 'dist');
const fresh = mkdtempSync(join(tmpdir(), 'jottery-webview-'));

try {
  execFileSync(process.execPath, [join(root, 'scripts/build.mjs'), fresh], { cwd: root, stdio: ['ignore', 'ignore', 'inherit'] });

  const built = readdirSync(fresh).sort();
  const shipped = readdirSync(dist).sort();
  const stale = [];
  for (const name of new Set([...built, ...shipped])) {
    if (!built.includes(name)) stale.push(`${name}: in dist, but the build no longer makes it`);
    else if (!shipped.includes(name)) stale.push(`${name}: built, but missing from dist`);
    else if (!readFileSync(join(fresh, name)).equals(readFileSync(join(dist, name)))) stale.push(`${name}: differs from a fresh build`);
  }

  if (stale.length > 0) {
    console.error('webview-bundles/dist is out of date:');
    for (const line of stale) console.error(`  ${line}`);
    console.error('Run `npm ci && npm run build` in webview-bundles and commit dist.');
    process.exit(1);
  }
  console.log(`dist is up to date (${built.join(', ')})`);
} finally {
  rmSync(fresh, { recursive: true, force: true });
}
