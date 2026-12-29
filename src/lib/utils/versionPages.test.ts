/**
 * Which pages of a version of a Drawing note changed, by the rule shared with iOS
 * through docs/drawing-version-fixture.json.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { picturedIds, versionPages } from './versionPages';

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/drawing-version-fixture.json'), 'utf-8')
) as {
  cases: Array<{ name: string; text: string; before: string | null; pages: string[]; changed: number[]; removed: number }>;
};

const PLAN = '3f2b8c14-9a6d-4e71-8b0f-2c5d7a1e9b43';
const SKETCH = 'a81d4e2f-5c37-4b9a-9f64-0e8b2d6c1a75';

describe('drawing version fixture', () => {
  it('is loaded', () => {
    expect(fixture.cases.length).toBeGreaterThanOrEqual(12);
  });

  it.each(fixture.cases)('$name', ({ text, before, pages, changed, removed }) => {
    const result = versionPages(text, before);
    expect(result.pages.map(p => p.attachmentId)).toEqual(pages);
    expect(result.pages.flatMap((p, index) => (p.changed ? [index] : []))).toEqual(changed);
    expect(result.changedCount).toBe(changed.length);
    expect(result.removedCount).toBe(removed);
  });

  it('gives each page its label', () => {
    expect(versionPages(`![Floor \\[1\\]](attachment:${PLAN})`, null).pages[0].label).toBe('Floor [1]');
  });
});

describe('picturedIds', () => {
  it('gives the pictures and drawings, in order', () => {
    const text = `![photo.jpg](attachment:${SKETCH})\n\nand ![drawing](attachment:${PLAN})`;
    expect(picturedIds(text)).toEqual([SKETCH, PLAN]);
  });

  it('leaves out a plain link to an attachment', () => {
    expect(picturedIds(`[x](attachment:${PLAN})`)).toEqual([]);
  });

  it('gives a repeated id once, whatever its case', () => {
    expect(picturedIds(`![a](attachment:${PLAN}) ![b](attachment:${PLAN.toUpperCase()})`)).toEqual([PLAN]);
  });

  it('leaves out what is in a code block or code span', () => {
    const text = `\`\`\`\n![a](attachment:${PLAN})\n\`\`\`\n\n\`![b](attachment:${SKETCH})\``;
    expect(picturedIds(text)).toEqual([]);
  });

  it('finds pictures in lists, tables and links', () => {
    const third = '6e9c1b07-2d48-4f35-a7c2-91b4e0d8f356';
    const text = `- ![a](attachment:${PLAN})\n\n| h |\n|---|\n| ![b](attachment:${SKETCH}) |\n\n[![c](attachment:${third})](https://example.org)`;
    expect(picturedIds(text)).toEqual([PLAN, SKETCH, third]);
  });

  it('reads an id written without hyphens, as the preview does', () => {
    expect(picturedIds(`![a](attachment:${PLAN.replaceAll('-', '')}.png)`)).toEqual([PLAN]);
  });

  it('leaves out a reference by filename, and pictures from elsewhere', () => {
    expect(picturedIds('![a](attachment:photo.jpg) ![b](https://example.org/b.png)')).toEqual([]);
  });
});
