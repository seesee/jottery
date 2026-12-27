// Pins each bundle's one inline script with a CSP hash. Run after vite, because
// the hash depends on the final bytes: nothing else can run in the page, and it
// can load nothing. The preview alone may show images, and only the data: URLs
// the native side supplies. The calc and outliner editors take note text too,
// so they get the same policy: default-src 'none' also means no fetch, no
// frames and no fonts, and none of the pages needs eval. The drawing page reads
// a picture's bytes and never shows it, so it needs no images either.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { basename } from 'node:path';

const files = process.argv.slice(2);
if (files.length === 0) files.push('dist/preview.html');

for (const file of files) {
  const html = readFileSync(file, 'utf8');
  if (html.includes('http-equiv="Content-Security-Policy"')) {
    throw new Error(`${file} already has a policy`);
  }

  const scripts = [...html.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script\b[^>]*>/gi)];
  if (scripts.length !== 1) {
    throw new Error(`Expected one inline script in ${file}, found ${scripts.length}`);
  }
  const hash = createHash('sha256').update(scripts[0][1], 'utf8').digest('base64');

  const csp = [
    "default-src 'none'",
    ...(basename(file) === 'preview.html' ? ['img-src data:'] : []),
    "style-src 'unsafe-inline'",
    `script-src 'sha256-${hash}'`,
    "base-uri 'none'",
    "form-action 'none'",
  ].join('; ');

  const meta = `<meta http-equiv="Content-Security-Policy" content="${csp}">`;
  if (!html.includes('<head>')) throw new Error(`No <head> in ${file}`);
  writeFileSync(file, html.replace('<head>', `<head>\n  ${meta}`));
  console.log(`CSP added to ${file}`);
}
