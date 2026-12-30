// @vitest-environment node
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

const generator = path.resolve(__dirname, '../../scripts/sealed-item-fixture.mjs');

const run = (...args: string[]) =>
  execFileSync(process.execPath, [generator, ...args], { encoding: 'utf8' });

// The other clients trust the committed file, so it must not drift from its source.
describe('docs/sealed-item-fixture.json', () => {
  it('is what the generator writes', () => {
    expect(run('--check')).toContain('up to date');
  });
});
