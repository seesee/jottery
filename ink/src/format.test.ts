import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { absolutePoints, isInkFilename, LIMITS, newDrawing, validateDrawing } from './index';
import type { Stroke } from './index';

const STROKE_ID = '11111111-1111-4111-8111-111111111111';
const LETTERS_ID = 'abcdefab-cdef-4abc-8def-abcdefabcdef';
const PARENT_ID = '22222222-2222-4222-8222-222222222222';

function stroke(changes: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: STROKE_ID,
    tool: 'pen',
    colour: '#1a2b3c',
    width: 20,
    opacity: 100,
    pts: [100, 200, 128, 0, 5, -5, 130, 10],
    ...changes,
  };
}

function drawing(changes: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    v: 1,
    page: { w: 1000, h: 1414, paper: 'plain' },
    strokes: [stroke()],
    parent: null,
    ...changes,
  };
}

const withStroke = (changes: Record<string, unknown>) => drawing({ strokes: [stroke(changes)] });
const withPage = (changes: Record<string, unknown>) =>
  drawing({ page: { w: 1000, h: 1414, paper: 'plain', ...changes } });
const manyStrokes = (count: number, pts = zeros(1)) =>
  Array.from({ length: count }, (_, n) =>
    stroke({ id: `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`, pts })
  );
const zeros = (points: number) => new Array<number>(points * 4).fill(0);

function nested(depth: number): unknown {
  let value: unknown = 1;
  for (let i = 0; i < depth; i++) value = [value];
  return value;
}

describe('validateDrawing', () => {
  const valid: Array<[string, unknown]> = [
    ['a drawing', drawing()],
    ['a drawing with no strokes', drawing({ strokes: [] })],
    ['a drawing with a parent', drawing({ parent: PARENT_ID })],
    ['each paper', withPage({ paper: 'dots' })],
    ['the far corner of the page', withStroke({ pts: [0, 0, 0, 0, 10000, 14140, 255, 90] })],
    ['the narrowest and faintest stroke', withStroke({ width: 1, opacity: 1 })],
    ['the widest stroke', withStroke({ width: 2000 })],
    ['a stroke in a group, by an id of any version', withStroke({ group: '33333333-3333-7333-0333-333333333333' })],
    ['a stroke at the point limit', withStroke({ pts: zeros(LIMITS.pointsPerStroke) })],
    ['as many strokes as allowed', drawing({ strokes: manyStrokes(LIMITS.strokes) })],
    [
      'as many points as allowed',
      drawing({ strokes: manyStrokes(LIMITS.points / LIMITS.pointsPerStroke, zeros(LIMITS.pointsPerStroke)) }),
    ],
    ['64 levels, counting the drawing', drawing({ extra: nested(63) })],
    ['unknown fields at every level', { ...withPage({ margin: 4 }), app: { a: [1, null] } }],
  ];

  it.each(valid)('accepts %s', (_name, value) => {
    expect(validateDrawing(value)).toEqual({ kind: 'drawing', drawing: value });
  });

  const invalid: Array<[string, unknown]> = [
    ['a group that is not an id', withStroke({ group: 'one' })],
    ['a group that is null', withStroke({ group: null })],
    ['a group that is a number', withStroke({ group: 1 })],
    ['null', null],
    ['an array', []],
    ['a string', 'drawing'],
    ['no version', drawing({ v: undefined })],
    ['v 0', drawing({ v: 0 })],
    ['v -1', drawing({ v: -1 })],
    ['v 1.5', drawing({ v: 1.5 })],
    ['v "1"', drawing({ v: '1' })],
    ['no page', drawing({ page: undefined })],
    ['page.w 999', withPage({ w: 999 })],
    ['page.h 1000', withPage({ h: 1000 })],
    ['an unknown paper', withPage({ paper: 'lined' })],
    ['a paper that is a property of every object', withPage({ paper: 'constructor' })],
    ['a parent that is not a UUID', drawing({ parent: 'abc' })],
    ['a parent that is a number', drawing({ parent: 1 })],
    ['no parent', drawing({ parent: undefined })],
    ['no strokes', drawing({ strokes: undefined })],
    ['strokes that are not a list', drawing({ strokes: { length: 0 } })],
    ['a stroke that is null', drawing({ strokes: [null] })],
    ['colour #GGGGGG', withStroke({ colour: '#GGGGGG' })],
    ['colour red', withStroke({ colour: 'red' })],
    ['a colour in capitals', withStroke({ colour: '#AABBCC' })],
    ['a colour with a line after it', withStroke({ colour: '#aabbcc\n' })],
    ['a colour in a list', withStroke({ colour: ['#aabbcc'] })],
    ['width 0', withStroke({ width: 0 })],
    ['width 2001', withStroke({ width: 2001 })],
    ['width 1.5', withStroke({ width: 1.5 })],
    ['opacity 0', withStroke({ opacity: 0 })],
    ['opacity 101', withStroke({ opacity: 101 })],
    ['tool brush', withStroke({ tool: 'brush' })],
    ['an id that is not a UUID', withStroke({ id: 'one' })],
    ['an id that is not a v4 UUID', withStroke({ id: '11111111-1111-1111-8111-111111111111' })],
    ['two strokes with one id', drawing({ strokes: [stroke(), stroke()] })],
    [
      'two strokes whose ids differ only in case',
      drawing({ strokes: [stroke({ id: LETTERS_ID }), stroke({ id: LETTERS_ID.toUpperCase() })] }),
    ],
    ['no points', withStroke({ pts: [] })],
    ['pts of length 6', withStroke({ pts: [1, 2, 3, 4, 5, 6] })],
    ['pts that are not a list', withStroke({ pts: { length: 4 } })],
    ['x 10001 after deltas', withStroke({ pts: [10000, 0, 0, 0, 1, 0, 0, 0] })],
    ['x -1 after deltas', withStroke({ pts: [0, 0, 0, 0, -1, 0, 0, 0] })],
    ['y 14141 after deltas', withStroke({ pts: [0, 14140, 0, 0, 0, 1, 0, 0] })],
    ['a point off the page that comes back', withStroke({ pts: [0, 0, 0, 0, -1, 0, 0, 0, 1, 0, 0, 0] })],
    ['pressure 256', withStroke({ pts: [0, 0, 256, 0] })],
    ['tilt 91', withStroke({ pts: [0, 0, 0, 91] })],
    ['a coordinate that is not whole', withStroke({ pts: [0.5, 0, 0, 0] })],
    ['a coordinate that is a string', withStroke({ pts: ['0', 0, 0, 0] })],
    ['a coordinate that is not a number', withStroke({ pts: [NaN, 0, 0, 0] })],
    ['a missing coordinate', withStroke({ pts: [null, 0, 0, 0] })],
    ['too many points in a stroke', withStroke({ pts: zeros(LIMITS.pointsPerStroke + 1) })],
    ['too many strokes', drawing({ strokes: manyStrokes(LIMITS.strokes + 1) })],
    [
      'too many points in all',
      drawing({
        strokes: [
          ...manyStrokes(LIMITS.points / LIMITS.pointsPerStroke, zeros(LIMITS.pointsPerStroke)),
          stroke({ pts: zeros(1) }),
        ],
      }),
    ],
    ['v past 2^53 - 1', drawing({ v: 2 ** 53 })],
    ['65 levels, counting the drawing', drawing({ extra: nested(64) })],
    ['an unknown field nested deeper than the stack', drawing({ extra: nested(200_000) })],
  ];

  it.each(invalid)('rejects %s', (_name, value) => {
    expect(validateDrawing(value)).toEqual({ kind: 'none' });
  });

  it('takes ids in capitals, and gives them in lower case', () => {
    const upper = LETTERS_ID.toUpperCase();

    expect(validateDrawing(drawing({ strokes: [stroke({ id: upper })], parent: upper }))).toEqual({
      kind: 'drawing',
      drawing: drawing({ strokes: [stroke({ id: LETTERS_ID })], parent: LETTERS_ID }),
    });
  });

  it('has a point limit that fits in the payload limit', () => {
    // Four small numbers and their commas, as handwriting typically needs
    expect(LIMITS.points).toBe(500_000);
    expect(LIMITS.points * '12,-9,128,30,'.length).toBeLessThan(LIMITS.payloadBytes);
  });

  it('reports a newer version without judging the rest', () => {
    expect(validateDrawing({ v: 2, strokes: 'something new' })).toEqual({ kind: 'newer', v: 2 });
  });

  it('is not polluted by prototype keys, at any depth', () => {
    const hostile = '{"polluted":true}';
    const json = JSON.stringify(drawing({ extra: { list: [{ KEYS: 1 }] }, KEYS: 1 })).replaceAll(
      '"KEYS":1',
      `"__proto__":${hostile},"constructor":{"prototype":${hostile}},"prototype":${hostile},"kept":1`
    );

    const read = validateDrawing(JSON.parse(json));

    if (read.kind !== 'drawing') throw new Error('expected a drawing');
    const inner = (read.drawing.extra as { list: object[] }).list[0];
    for (const object of [read.drawing, inner]) {
      expect(Object.getPrototypeOf(object)).toBe(Object.prototype);
      expect(object).toHaveProperty('kept', 1);
      for (const key of ['__proto__', 'constructor', 'prototype']) {
        expect(Object.hasOwn(object, key)).toBe(false);
      }
      expect('polluted' in object).toBe(false);
    }
    expect('polluted' in {}).toBe(false);
  });
});

describe('newDrawing', () => {
  it('is an empty, valid page', () => {
    const made = newDrawing('ruled', PARENT_ID);

    expect(made).toEqual({
      v: 1,
      page: { w: 1000, h: 1414, paper: 'ruled' },
      strokes: [],
      parent: PARENT_ID,
    });
    expect(validateDrawing(made).kind).toBe('drawing');
  });
});

describe('absolutePoints', () => {
  it('undoes the deltas of x and y, and leaves pressure and tilt alone', () => {
    const pts = [1000, 2000, 128, 10, 15, -20, 140, 12, -5, 30, 90, 0];
    const line = stroke({ pts }) as Stroke;

    expect(absolutePoints(line)).toEqual([1000, 2000, 128, 10, 1015, 1980, 140, 12, 1010, 2010, 90, 0]);
    expect(line.pts).toEqual([1000, 2000, 128, 10, 15, -20, 140, 12, -5, 30, 90, 0]);
  });
});

describe('isInkFilename', () => {
  it.each(['Drawing 2026-12-26.ink.png', 'a.INK.PNG', 'a.b.ink.png'])('accepts %s', name => {
    expect(isInkFilename(name)).toBe(true);
  });

  it.each(['a.png', 'ink.png', 'a.ink.png.txt', 'a.ink.jpg', 'a.ink.png\n', 'a-ink-png', ''])(
    'rejects %j',
    name => {
      expect(isInkFilename(name)).toBe(false);
    }
  );
});

describe('a group', () => {
  it('is read in lower case', () => {
    const read = validateDrawing(withStroke({ group: LETTERS_ID.toUpperCase() }));
    expect(read).toMatchObject({ kind: 'drawing', drawing: { strokes: [{ group: LETTERS_ID }] } });
  });

  it('is not added to a stroke that has none', () => {
    const read = validateDrawing(drawing());
    expect(read.kind === 'drawing' && 'group' in read.drawing.strokes[0]).toBe(false);
  });
});

describe('the directory', () => {
  const library = fs
    .readdirSync(__dirname)
    .filter(name => name.endsWith('.ts') && !name.endsWith('.test.ts') && !/^test[A-Z]/.test(name));

  // webview-bundles builds from here with only its own node_modules installed
  it('imports nothing from outside itself', () => {
    expect(library).toContain('png.ts');
    for (const name of library) {
      const source = fs.readFileSync(path.join(__dirname, name), 'utf-8');
      const imported = [...source.matchAll(/(?:\bfrom|\bimport)\s*\(?\s*['"]([^'"]+)['"]/g)].map(m => m[1]);
      for (const from of imported) expect(from).toMatch(/^\.\/[\w]+$/);
    }
  });

  it('uses no page, clock or chance: those are passed in', () => {
    for (const name of library) {
      const code = fs
        .readFileSync(path.join(__dirname, name), 'utf-8')
        .replace(/\/\*[\s\S]*?\*\/|\/\/.*/g, '');
      expect(code, name).not.toMatch(
        /\b(document|window|HTMLCanvasElement|performance|crypto|Date|setTimeout|Intl)\b|Math\.random|toLocale/
      );
    }
  });
});
