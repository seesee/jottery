/**
 * pdf.js will not open a document when its API and its worker are different
 * versions. The worker used to be a file copied by hand into public/, and a
 * dependency bump left it behind. The build now takes it from the package.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';

const root = path.resolve(__dirname, '../../..');
const read = (file: string) => fs.readFileSync(path.join(root, file), 'utf-8');

describe('the pdf.js worker', () => {
  const config = read('vite.config.ts');
  const workerPath = config.match(/PDF_WORKER = '([^']+)'/)?.[1] ?? '';

  it('is copied by the build from the installed package', () => {
    expect(workerPath).toBe('node_modules/pdfjs-dist/build/pdf.worker.min.mjs');
    // Flat: the viewer asks for it beside index.html, not under node_modules/.
    expect(config).toMatch(
      /viteStaticCopy\(\{\s*targets: \[\{ src: PDF_WORKER, dest: '\.', rename: \{ stripBase: true \} \}\]/
    );
  });

  it('is the same version as the library', () => {
    const library = JSON.parse(read('node_modules/pdfjs-dist/package.json')).version as string;
    const worker = read(workerPath);

    expect(library).toMatch(/^\d+\.\d+\.\d+$/);
    expect(worker).toContain(`"${library}"`);
  });

  it('has no second copy that could go stale', () => {
    expect(fs.existsSync(path.join(root, 'public/pdf.worker.min.mjs'))).toBe(false);
  });

  it('is loaded from beside the page, not from the site root', () => {
    const viewer = read('src/lib/components/PdfViewer.svelte');

    expect(viewer).toContain("new URL('pdf.worker.min.mjs', document.baseURI)");
    expect(viewer).not.toContain("'/pdf.worker.min.mjs'");
  });
});
