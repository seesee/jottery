/**
 * The drawing files in docs/ink-fixture/, and what each one must be read as.
 * docs/ink-format.md describes the format and how the files are made.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { readInk, writeInk } from './index';
import type { InkRead } from './index';
import { nodeCodec } from './testPng';

const DIRECTORY = path.resolve(__dirname, '../../docs/ink-fixture');

const fixture = JSON.parse(fs.readFileSync(path.join(DIRECTORY, 'cases.json'), 'utf-8')) as {
  version: number;
  cases: Array<{ file: string; expect: InkRead['kind']; strokes?: number; points?: number; why: string }>;
};

const load = (file: string) => new Uint8Array(fs.readFileSync(path.join(DIRECTORY, file)));

describe('ink fixture', () => {
  it('is loaded', () => {
    expect(fixture.version).toBe(1);
    expect(fixture.cases.length).toBeGreaterThanOrEqual(23);
  });

  it.each(['trailing-stream.ink.png', 'preset-dictionary.ink.png', 'byte-order-mark.ink.png'])('has %s', file => {
    expect(fixture.cases.map(entry => entry.file)).toContain(file);
  });

  it('names every picture in the directory, once', () => {
    const pictures = fs.readdirSync(DIRECTORY).filter(name => name.endsWith('.png'));

    expect(fixture.cases.map(({ file }) => file).sort()).toEqual(pictures.sort());
  });

  for (const { file, expect: kind, strokes, points, why } of fixture.cases) {
    it(`${file}: ${kind} (${why})`, () => {
      const png = load(file);
      const read = readInk(png, nodeCodec);

      expect(read.kind).toBe(kind);
      if (read.kind !== 'drawing') return;

      const { drawing } = read;
      if (strokes !== undefined) expect(drawing.strokes).toHaveLength(strokes);
      if (points !== undefined) {
        expect(drawing.strokes.reduce((sum, stroke) => sum + stroke.pts.length / 4, 0)).toBe(points);
      }
      expect(readInk(writeInk(png, drawing, nodeCodec), nodeCodec)).toEqual(read);
    });
  }

  it('reads one group for two strokes, whatever the case of its id', () => {
    const read = readInk(load('grouped-shade.ink.png'), nodeCodec);
    if (read.kind !== 'drawing') throw new Error('expected a drawing');

    const [first, second, alone] = read.drawing.strokes.map(stroke => stroke.group);
    expect(first).toMatch(/^[0-9a-f-]{36}$/);
    expect(second).toBe(first);
    expect(alone).toBeUndefined();
  });

  it('keeps the unknown fields through a save', () => {
    const png = load('unknown-fields.ink.png');
    const first = readInk(png, nodeCodec);
    if (first.kind !== 'drawing') throw new Error('expected a drawing');

    const saved = readInk(writeInk(png, first.drawing, nodeCodec), nodeCodec);

    expect(saved).toMatchObject({
      drawing: {
        futureDrawing: { list: [1, 'two', null] },
        page: { futurePage: true },
        strokes: [{ futureStroke: 'kept' }],
      },
    });
  });
});
