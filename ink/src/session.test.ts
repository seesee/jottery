import { setFlagsFromString } from 'node:v8';
import { runInNewContext } from 'node:vm';
import { describe, it, expect } from 'vitest';
import { fakeContext } from './fakeContext';
import { LIMITS, MOST_RENDER_COST, absolutePoints, centreLine, openSession, outline, readInk, renderCost, renderStrokes, writeInk } from './index';
import type { Drawing, NewStroke, Stroke } from './index';
import { distanceToSegment } from './points';
import { nodeCodec, testPng } from './testPng';
import { checkedSession, drawingOf, idsFrom, spanning, stroke, uuid } from './testSession';

const pen = (points: number[], more: Partial<NewStroke> = {}): NewStroke => ({
  tool: 'pen',
  colour: '#336699',
  width: 30,
  opacity: 90,
  points,
  ...more,
});
/** A horizontal stroke with a point every 100 tenths. */
const row = (id: number, y: number, count = 11, more = {}): Stroke =>
  stroke(id, [0, y, 128, 0, ...Array.from({ length: count - 1 }, () => [100, 0, 128, 0]).flat()], more);
const find = (drawing: Drawing, id: string) => drawing.strokes.find(s => s.id === id)!;
const KNOWN = ['colour', 'id', 'opacity', 'pts', 'tool', 'width'];
const MOVE = { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };

describe('opening', () => {
  it('starts clean, with nothing to undo', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    expect(session.drawing()).toEqual(drawingOf([row(1, 100)]));
    expect(session.drawing()).toBe(session.drawing());
    expect([session.dirty, session.canUndo, session.canRedo]).toEqual([false, false, false]);
    expect([session.undo(), session.redo()]).toEqual([false, false]);
  });

  it('refuses something that is not a drawing', () => {
    expect(() => openSession({} as Drawing, idsFrom(1))).toThrow(TypeError);
  });

  it('does not follow later changes to the object it was given', () => {
    const given = drawingOf([row(1, 100)]);
    const session = checkedSession(given);
    given.strokes.pop();
    expect(session.drawing().strokes).toHaveLength(1);
  });
});

describe('addStroke', () => {
  it('rounds to whole tenths, keeps to the page and stores differences', () => {
    const session = checkedSession(drawingOf([]));
    const id = session.addStroke(pen([-5, 10.4, 300, -1, 20.6, 10.6, 127.6, 44.5, 99999, 99999, 0, 200]));
    expect(id).toBe(uuid(0x1000));
    expect(session.drawing().strokes).toEqual([
      {
        id,
        tool: 'pen',
        colour: '#336699',
        width: 30,
        opacity: 90,
        pts: [0, 10, 255, 0, 21, 1, 128, 45, 9979, 14129, 0, 90],
      },
    ]);
  });

  it('never stores a negative zero', () => {
    const session = checkedSession(drawingOf([]));
    session.addStroke(pen([-0.2, -0.2, 128, -0.2]));
    expect(session.drawing().strokes[0].pts).toStrictEqual([0, 0, 128, 0]);
  });

  it('drops a point that repeats the one before, keeping the firmer pressure', () => {
    const session = checkedSession(drawingOf([]));
    session.addStroke(pen([10, 10, 40, 5, 10.2, 9.8, 90, 7, 10, 10, 60, 5, 20, 10, 60, 5, 10, 10, 60, 5]));
    expect(absolutePoints(session.drawing().strokes[0])).toEqual([10, 10, 90, 7, 20, 10, 60, 5, 10, 10, 60, 5]);
  });

  it('keeps a stroke of one point', () => {
    const session = checkedSession(drawingOf([]));
    expect(session.addStroke(pen([5, 6, 7, 8]))).not.toBeNull();
    expect(session.drawing().strokes[0].pts).toEqual([5, 6, 7, 8]);
  });

  it.each([
    ['no points', pen([])],
    ['part of a point', pen([1, 2, 3])],
    ['a position that is not a number', pen([NaN, 2, 3, 4])],
    ['an infinite position', pen([1, Infinity, 3, 4])],
    ['a colour that is not one', pen([1, 2, 3, 4], { colour: 'red' })],
    ['a width out of range', pen([1, 2, 3, 4], { width: 2001 })],
    ['an opacity out of range', pen([1, 2, 3, 4], { opacity: 0 })],
  ])('refuses %s', (_, bad) => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    const before = session.drawing();
    expect(session.addStroke(bad)).toBeNull();
    expect(session.drawing()).toBe(before);
    expect(session.canUndo).toBe(false);
  });

  it('throws if it is given a used or malformed id, and changes nothing', () => {
    for (const bad of [uuid(1), 'nonsense']) {
      const session = checkedSession(drawingOf([row(1, 100)]), () => bad);
      expect(() => session.addStroke(pen([1, 2, 3, 4]))).toThrow(TypeError);
      expect(session.dirty).toBe(false);
    }
  });
});

describe('limits (Review Focus 1)', () => {
  const zigzag = (count: number) =>
    Array.from({ length: count }, (_, i) => [i % 2 ? 100 : 0, 0, 128, 0]).flat();
  const deltas = (count: number) =>
    [0, 0, 128, 0, ...Array.from({ length: count - 1 }, (_, i) => [i % 2 ? -1 : 1, 0, 128, 0]).flat()];

  it('refuses a stroke more than the limit, and the drawing still saves', () => {
    const full = drawingOf(Array.from({ length: LIMITS.strokes }, (_, i) => stroke(i + 1, [i % 10000, 5, 128, 0])));
    const session = checkedSession(full, idsFrom(0x100000));
    const before = session.drawing();
    expect(session.addStroke(pen([1, 2, 3, 4]))).toBeNull();
    expect(session.duplicate([uuid(1)], 5, 5)).toEqual([]);
    expect(session.drawing()).toBe(before);
    expect([session.dirty, session.canUndo]).toEqual([false, false]);

    const saved = writeInk(testPng(nodeCodec), session.drawing(), nodeCodec);
    expect(readInk(saved, nodeCodec).kind).toBe('drawing');

    // Making room lets one in again
    expect(session.eraseStrokes([uuid(1)])).toBe(true);
    expect(session.addStroke(pen([1, 2, 3, 4]))).not.toBeNull();
  });

  it('refuses to split a stroke when there is no room for the pieces', () => {
    const many = Array.from({ length: LIMITS.strokes - 1 }, (_, i) => stroke(i + 1, [5, 9000, 128, 0]));
    const session = checkedSession(drawingOf([...many, row(0xfffff, 100)]), idsFrom(0x100000));
    const before = session.drawing();
    expect(session.eraseArea([500, 0, 500, 200], 50)).toBe(false);
    expect(session.drawing()).toBe(before);
  });

  it('refuses a stroke with a point more than the limit', () => {
    const session = checkedSession(drawingOf([]));
    expect(session.addStroke(pen(zigzag(LIMITS.pointsPerStroke + 1)))).toBeNull();
    expect(session.drawing().strokes).toHaveLength(0);
    expect(session.addStroke(pen(zigzag(LIMITS.pointsPerStroke)))).not.toBeNull();
  });

  it('refuses a point more than the drawing may hold', () => {
    const full = Array.from({ length: LIMITS.points / LIMITS.pointsPerStroke }, (_, i) =>
      stroke(i + 1, deltas(LIMITS.pointsPerStroke))
    );
    const session = checkedSession(drawingOf(full));
    const before = session.drawing();
    expect(session.addStroke(pen([1, 2, 3, 4]))).toBeNull();
    expect(session.duplicate([uuid(1)], 5, 5)).toEqual([]);
    expect(session.drawing()).toBe(before);
  });

  it('refuses what would make the JSON too large to save, but still erases', () => {
    const note = 'é'.repeat(LIMITS.payloadBytes / 2 - 400);
    const session = checkedSession(drawingOf([row(1, 100)], { note }));
    const before = session.drawing();
    expect(session.addStroke(pen(zigzag(200)))).toBeNull();
    expect(session.drawing()).toBe(before);
    expect(() => writeInk(testPng(nodeCodec), session.drawing(), nodeCodec)).not.toThrow();
    expect(session.eraseStrokes([uuid(1)])).toBe(true);
  });
});

describe('refusedByLimit', () => {
  it('is set when the drawing would be too slow to show', () => {
    const wide = pen(absolutePoints(spanning(1500)));
    const session = openSession(drawingOf([]), idsFrom(0x1000));
    let added = 0;
    while (added < 50 && session.addStroke(wide)) added++;
    expect(added).toBeGreaterThan(1);
    expect(added).toBeLessThan(50);
    expect(session.refusedByLimit).toBe(true);
    expect(renderCost(session.drawing())).toBeLessThanOrEqual(MOST_RENDER_COST);
    const ids = session.drawing().strokes.map(({ id }) => id);
    expect(session.duplicate(ids, 1, 1)).toEqual([]);
    expect(session.refusedByLimit).toBe(true);
    // What is there can still be made less
    expect(session.eraseStrokes(ids.slice(1))).toBe(true);
    expect(session.addStroke(wide)).not.toBeNull();
  });

  it('lets a drawing over that be made smaller, but not larger', () => {
    const session = openSession(drawingOf([spanning(20_000), row(2, 100)]), idsFrom(0x1000));
    expect(session.addStroke(pen([1, 2, 3, 4]))).toBeNull();
    expect(session.refusedByLimit).toBe(true);
    expect(session.eraseStrokes([uuid(2)])).toBe(true);
  });

  it('tells a limit from any other refusal, for the last operation only', () => {
    const many = Array.from({ length: LIMITS.strokes - 1 }, (_, i) => stroke(i + 1, [5, 9000, 128, 0]));
    const session = checkedSession(drawingOf([...many, row(0xfffff, 100)]), idsFrom(0x100000));
    expect(session.refusedByLimit).toBe(false);
    expect(session.addStroke(pen([1, 2, 3, 4]))).toBeNull();
    expect(session.refusedByLimit).toBe(true);
    expect(session.addStroke(pen([]))).toBeNull();
    expect(session.refusedByLimit).toBe(false);
    expect(session.eraseArea([500, 0, 500, 200], 50)).toBe(false);
    expect(session.refusedByLimit).toBe(true);
    expect(session.eraseArea([5000, 5000], 50)).toBe(false);
    expect(session.refusedByLimit).toBe(false);
    session.duplicate([uuid(1)], 1, 1);
    expect(session.refusedByLimit).toBe(true);
    expect(session.transform([uuid(1)], { ...MOVE, e: -50 })).toBe(false);
    expect(session.refusedByLimit).toBe(false);
    session.addStroke(pen(Array.from({ length: LIMITS.pointsPerStroke + 1 }, (_, i) => [i % 2, 0, 1, 1]).flat()));
    expect(session.refusedByLimit).toBe(true);
    session.eraseStrokes([uuid(1)]);
    expect(session.refusedByLimit).toBe(false);
  });
});

describe('eraseStrokes', () => {
  it('removes the strokes named and leaves the rest as they were', () => {
    const session = checkedSession(drawingOf([row(1, 100), row(2, 200), row(3, 300)]));
    const kept = session.drawing().strokes[1];
    expect(session.eraseStrokes([uuid(3), uuid(1), uuid(99)])).toBe(true);
    expect(session.drawing().strokes).toEqual([row(2, 200)]);
    expect(session.drawing().strokes[0]).toBe(kept);
  });

  it('does nothing when none are there', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    expect(session.eraseStrokes([uuid(99)])).toBe(false);
    expect(session.eraseStrokes([])).toBe(false);
    expect(session.canUndo).toBe(false);
  });
});

describe('eraseArea', () => {
  /** How far the point is from a vertical path at x = 500. */
  const clear = (s: Stroke, radius: number) => {
    const points = absolutePoints(s);
    for (let i = 0; i < points.length; i += 4) expect(Math.abs(points[i] - 500)).toBeGreaterThan(radius);
  };

  it('splits a stroke into pieces with new ids, its style and no unknown fields', () => {
    const session = checkedSession(
      drawingOf([row(1, 700), row(2, 100, 11, { tool: 'pencil', width: 33, opacity: 44, extra: [1] }), row(3, 800)])
    );
    expect(session.eraseArea([500, 0, 500, 200], 120)).toBe(true);
    const [first, left, right, last] = session.drawing().strokes;
    expect(session.drawing().strokes).toHaveLength(4);
    expect([first.id, last.id]).toEqual([uuid(1), uuid(3)]);
    expect(new Set([left.id, right.id, uuid(2)]).size).toBe(3);
    for (const piece of [left, right]) {
      expect(Object.keys(piece).sort()).toEqual([...KNOWN, 'group'].sort());
      expect(piece).toMatchObject({ tool: 'pencil', width: 33, opacity: 44, colour: '#1a1a1a' });
      clear(piece, 120);
    }
    const [l, r] = [absolutePoints(left), absolutePoints(right)];
    expect(l.slice(0, 4)).toEqual([0, 100, 128, 0]);
    expect(r.slice(-4)).toEqual([1000, 100, 128, 0]);
    // Cut at the edge of the eraser, not at the nearest stored point
    expect(l.at(-4)).toBeGreaterThan(355);
    expect(r[0]).toBeLessThan(645);
  });

  it('cuts a long line between its two points', () => {
    const session = checkedSession(drawingOf([stroke(1, [0, 100, 0, 0, 1000, 0, 200, 80])]));
    expect(session.eraseArea([500, 100], 50)).toBe(true);
    const [left, right] = session.drawing().strokes.map(absolutePoints);
    expect(left).toHaveLength(8);
    expect(right).toHaveLength(8);
    // Pressure and tilt at the cut lie between those of the two ends
    expect(left[6]).toBeGreaterThan(80);
    expect(left[6]).toBeLessThan(100);
    expect(right[2]).toBeGreaterThan(100);
    expect(right[3]).toBeGreaterThan(40);
  });

  it('gives a stroke that only loses its end a new id', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    session.eraseArea([1000, 100], 50);
    expect(session.drawing().strokes).toHaveLength(1);
    expect(session.drawing().strokes[0].id).not.toBe(uuid(1));
  });

  it('removes a stroke altogether, and keeps a piece of one point', () => {
    const session = checkedSession(drawingOf([row(1, 100, 3), stroke(2, [0, 500, 1, 2, 2, 0, 3, 4])]));
    session.eraseArea([0, 100, 200, 100], 10);
    expect(session.drawing().strokes.map(s => s.id)).toEqual([uuid(2)]);
    session.eraseArea([6, 500], 2);
    expect(session.drawing().strokes.map(s => s.pts)).toEqual([[0, 500, 1, 2]]);
  });

  it.each([[0, 200], [45, 300]])('clears the ink from the path of the eraser at tilt %i', (tilt, drawn) => {
    const shade = { tool: 'shade', width: 200 };
    const across = [5000, 3000, 5000, 5000];
    const session = checkedSession(drawingOf([stroke(1, [2000, 4000, 128, tilt, 6000, 0, 128, tilt], shade)]));
    expect(session.eraseArea(across, 100)).toBe(true);
    expect(session.drawing().strokes).toHaveLength(2);
    const reach: number[] = [];
    for (const piece of session.drawing().strokes) {
      const samples = centreLine(piece);
      expect(samples[0].w).toBe(drawn);
      const edge = outline(samples);
      for (let i = 0; i < edge.length; i += 2) {
        const [a, b, c, d] = across;
        reach.push(distanceToSegment(edge[i], edge[i + 1], a, b, c, d));
      }
    }
    // Cut close to the eraser's path, but never inside it
    expect(Math.min(...reach)).toBeGreaterThanOrEqual(100);
    expect(Math.min(...reach)).toBeLessThan(115);
  });

  it('erases ink it touches without reaching the centre line', () => {
    const session = checkedSession(
      drawingOf([stroke(1, [2000, 4000, 128, 0, 6000, 0, 128, 0], { tool: 'shade', width: 200 })])
    );
    expect(session.eraseArea([5000, 3750], 100)).toBe(false);
    expect(session.eraseArea([5000, 3850], 100)).toBe(true);
    expect(session.drawing().strokes).toHaveLength(2);
  });

  it('cuts by the width at each place, which the tilt changes along the stroke', () => {
    const session = checkedSession(
      drawingOf([stroke(1, [1000, 4000, 128, 0, 8000, 0, 128, 90], { tool: 'shade', width: 200 })])
    );
    // 100 from the path: inside the wide end's ink, outside the narrow end's
    session.eraseArea([0, 3850, 10000, 3850], 10);
    const [left, ...rest] = session.drawing().strokes;
    expect(rest).toEqual([]);
    const [x, , , tilt] = absolutePoints(left).slice(-4);
    expect(x).toBeGreaterThan(4000);
    expect(x).toBeLessThan(4300);
    expect(tilt).toBe(35);
  });

  it('does nothing when the path misses, is empty or makes no sense', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    const before = session.drawing();
    expect(session.eraseArea([500, 300, 600, 300], 50)).toBe(false);
    expect(session.eraseArea([], 50)).toBe(false);
    expect(session.eraseArea([500], 50)).toBe(false);
    expect(session.eraseArea([500, 100], NaN)).toBe(false);
    expect(session.eraseArea([500, NaN], 50)).toBe(false);
    expect(session.drawing()).toBe(before);
    expect(session.canUndo).toBe(false);
  });
});

describe('transform', () => {
  it('moves points and leaves the width alone', () => {
    const session = checkedSession(drawingOf([row(1, 100, 2), row(2, 200, 2)]));
    expect(session.transform([uuid(1)], { ...MOVE, e: 50, f: 60 })).toBe(true);
    const moved = find(session.drawing(), uuid(1));
    expect(absolutePoints(moved)).toEqual([50, 160, 128, 0, 150, 160, 128, 0]);
    expect(moved.width).toBe(20);
    expect(find(session.drawing(), uuid(2))).toEqual(row(2, 200, 2));
  });

  it('scales the width by the geometric mean of the scale factors', () => {
    const session = checkedSession(drawingOf([row(1, 100, 2)]));
    session.transform([uuid(1)], { ...MOVE, a: 2, d: 8 });
    expect(find(session.drawing(), uuid(1)).width).toBe(80);
    // A quarter turn about (1000, 1000), at the same size
    session.transform([uuid(1)], { a: 0, b: 1, c: -1, d: 0, e: 2000, f: 0 });
    expect(find(session.drawing(), uuid(1)).width).toBe(80);
  });

  it('keeps the width within 1 and 2000', () => {
    const session = checkedSession(drawingOf([stroke(1, [10, 10, 1, 1], { width: 1500 }), stroke(2, [10, 10, 1, 1])]));
    session.transform([uuid(1)], { ...MOVE, a: 3, d: 3 });
    session.transform([uuid(2)], { ...MOVE, a: 0.01, d: 0.01 });
    expect(session.drawing().strokes.map(s => s.width)).toEqual([2000, 1]);
  });

  it.each([
    ['left', { e: -1 }],
    ['top', { f: -101 }],
    ['right', { e: 9901 }],
    ['bottom', { f: 14041 }],
    ['nowhere', { e: NaN }],
  ])('refuses to move a point off the page: %s', (_, by) => {
    const session = checkedSession(drawingOf([row(1, 100, 2), row(2, 200, 2)]));
    const before = session.drawing();
    expect(session.transform([uuid(1), uuid(2)], { ...MOVE, ...by })).toBe(false);
    expect(session.drawing()).toBe(before);
    expect(session.canUndo).toBe(false);
  });

  it.each([
    ['is not finite', { a: Infinity }],
    ['is not a number', { b: NaN }],
    ['flattens', { a: 0 }],
    ['collapses', { a: 0, d: 0 }],
  ])('refuses a matrix that %s', (_, by) => {
    const session = checkedSession(drawingOf([stroke(1, [0, 0, 1, 1])]));
    expect(session.transform([uuid(1)], { ...MOVE, e: 5, ...by })).toBe(false);
    expect(session.canUndo).toBe(false);
  });

  it('adds no step for a transform that changes nothing', () => {
    const session = checkedSession(drawingOf([row(1, 100, 2, { extra: 1 })]));
    expect(session.transform([uuid(1)], MOVE)).toBe(false);
    expect(session.transform([], { ...MOVE, e: 5 })).toBe(false);
    expect(session.drawing().strokes[0].extra).toBe(1);
  });
});

describe('recolour, duplicate and setPaper', () => {
  it('recolours, and refuses what is not a colour or no change', () => {
    const session = checkedSession(drawingOf([row(1, 100), row(2, 200)]));
    expect(session.recolour([uuid(1)], '#ABCDEF')).toBe(true);
    expect(session.drawing().strokes.map(s => s.colour)).toEqual(['#abcdef', '#1a1a1a']);
    const before = session.drawing();
    expect(session.recolour([uuid(1)], '#abcdef')).toBe(false);
    expect(session.recolour([uuid(1)], 'red')).toBe(false);
    expect(session.recolour([uuid(9)], '#000000')).toBe(false);
    expect(session.drawing()).toBe(before);
  });

  it('puts copies on top, in drawing order, with new ids', () => {
    const session = checkedSession(drawingOf([row(1, 100, 2, { extra: 1 }), row(2, 200, 2), row(3, 300, 2)]));
    const ids = session.duplicate([uuid(3), uuid(1)], 7, 8);
    expect(ids).toHaveLength(2);
    const strokes = session.drawing().strokes;
    expect(strokes.map(s => s.id)).toEqual([uuid(1), uuid(2), uuid(3), ...ids]);
    expect(absolutePoints(strokes[3])).toEqual([7, 108, 128, 0, 107, 108, 128, 0]);
    expect(Object.keys(strokes[3]).sort()).toEqual(KNOWN);
    expect(strokes[0].extra).toBe(1);
  });

  it('refuses to put a copy off the page', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    expect(session.duplicate([uuid(1)], -1, 0)).toEqual([]);
    expect(session.duplicate([uuid(9)], 1, 0)).toEqual([]);
    expect(session.canUndo).toBe(false);
  });

  it('changes the paper and keeps what else the page has', () => {
    const drawing = drawingOf([]);
    drawing.page.margin = 40;
    const session = checkedSession(drawing);
    expect(session.setPaper('dots')).toBe(true);
    expect(session.drawing().page).toEqual({ w: 1000, h: 1414, paper: 'dots', margin: 40 });
    expect(session.setPaper('dots')).toBe(false);
    expect(session.setPaper('lined' as 'dots')).toBe(false);
    session.undo();
    expect(session.dirty).toBe(false);
  });
});

describe('undo and redo', () => {
  it('goes all the way back and forward, exactly', () => {
    const session = checkedSession(
      drawingOf([row(1, 100, 11, { extra: { deep: [1] } }), row(2, 200)], { app: 'x' })
    );
    const seen = [session.drawing()];
    const copies = [structuredClone(session.drawing())];
    const step = (done: unknown) => {
      expect(done).toBeTruthy();
      seen.push(session.drawing());
      copies.push(structuredClone(session.drawing()));
    };
    step(session.addStroke(pen([1, 2, 3, 4])));
    step(session.transform([uuid(1)], { ...MOVE, f: 10 }));
    step(session.eraseArea([500, 0, 500, 300], 30));
    step(session.recolour([uuid(0x1000)], '#ff0000'));
    step(session.duplicate([uuid(0x1000)], 5, 5).length);
    step(session.setPaper('grid'));
    step(session.eraseStrokes([uuid(0x1000)]));
    for (let i = 0; i < 200; i++) step(session.addStroke(pen([i, 2, 3, 4])));

    for (let i = seen.length - 1; i > 0; i--) {
      expect(session.dirty).toBe(true);
      expect(session.undo()).toBe(true);
      expect(session.drawing()).toEqual(copies[i - 1]);
    }
    expect([session.dirty, session.canUndo, session.canRedo]).toEqual([false, false, true]);
    for (let i = 1; i < seen.length; i++) {
      expect(session.redo()).toBe(true);
      expect(session.drawing()).toEqual(copies[i]);
    }
    expect([session.dirty, session.canRedo]).toEqual([true, false]);
  });

  it('forgets what was undone at a new change, but not at a refused one', () => {
    const session = checkedSession(drawingOf([]));
    session.addStroke(pen([1, 2, 3, 4]));
    session.undo();
    session.addStroke(pen([]));
    expect(session.canRedo).toBe(true);
    session.addStroke(pen([5, 6, 7, 8]));
    expect(session.canRedo).toBe(false);
    expect(session.redo()).toBe(false);
  });
});

describe('unknown fields (Review Focus 2)', () => {
  it('stay on what an operation leaves alone and go from what it changes', () => {
    const extra = { labels: ['a', 'b'] };
    const session = checkedSession(
      drawingOf([1, 2, 3].map(n => row(n, n * 1000, 11, { extra })), { app: { nested: 1 } })
    );
    const original = structuredClone(session.drawing());

    session.eraseArea([500, 1000], 50);
    session.transform([uuid(2)], { ...MOVE, f: 10 });
    session.recolour([uuid(3)], '#ff0000');
    const changed = structuredClone(session.drawing());
    expect(changed.app).toEqual({ nested: 1 });
    expect(changed.strokes).toHaveLength(4);
    expect(changed.strokes.map(s => s.extra)).toEqual([undefined, undefined, undefined, extra]);

    while (session.undo());
    expect(session.drawing()).toEqual(original);
    while (session.redo());
    expect(session.drawing()).toEqual(changed);
  });
});

describe('strokes that belong together', () => {
  const G = uuid(0x99);
  const wide = { tool: 'shade', width: 200, opacity: 40 };
  /** How many shapes each fill has, bottom first. */
  const fills = (drawing: Drawing) => {
    const ctx = fakeContext();
    renderStrokes(ctx, drawing.strokes, { scale: 1, dx: 0, dy: 0 });
    return ctx.painted.map(p => p.shapes.length);
  };
  /** Shading back and forth between x = 2000 and 6000, in passes that overlap. */
  const scribble = (id: number, y: number) =>
    stroke(id, [2000, y, 128, 0, ...[1, -1, 1, -1, 1].flatMap(way => [way * 4000, 80, 128, 0])], wide);

  it('shares a group among the pieces of each stroke an eraser cuts, so shading stays even', () => {
    const session = checkedSession(drawingOf([scribble(1, 2000), scribble(2, 2100)]));
    expect(fills(session.drawing())).toEqual([1, 1]);
    expect(session.eraseArea([4000, 1000, 4000, 4000], 100)).toBe(true);
    const strokes = session.drawing().strokes;
    expect(strokes.length).toBeGreaterThan(10);
    expect(new Set(strokes.map(s => s.group)).size).toBe(2);
    const sizes = fills(session.drawing());
    expect(sizes).toHaveLength(2);
    expect(sizes[0] + sizes[1]).toBe(strokes.length);
    // Cutting the pieces again starts no new group
    const groups = new Set(strokes.map(s => s.group));
    session.eraseArea([3000, 1000, 3000, 4000], 50);
    expect(new Set(session.drawing().strokes.map(s => s.group))).toEqual(groups);
  });

  it('stays one fill when an eraser only grazes the edge', () => {
    const session = checkedSession(drawingOf([stroke(1, [2000, 4000, 128, 0, 6000, 0, 128, 0], wide)]));
    session.eraseArea([5000, 3850], 100);
    expect(fills(session.drawing())).toEqual([2]);
  });

  it('fills a recoloured member apart, and keeps its group', () => {
    const session = checkedSession(drawingOf([scribble(1, 2000)]));
    session.eraseArea([4000, 1000, 4000, 4000], 100);
    const { id, group } = session.drawing().strokes[0];
    session.recolour([id], '#ff0000');
    expect(session.drawing().strokes[0].group).toBe(group);
    expect(fills(session.drawing())).toEqual([1, session.drawing().strokes.length - 1]);
  });

  it('keeps the group when points move', () => {
    const session = checkedSession(drawingOf([row(1, 100, 3, { group: G, extra: 1 })]));
    session.transform([uuid(1)], { ...MOVE, f: 10 });
    expect(session.drawing().strokes[0].group).toBe(G);
    expect(Object.keys(session.drawing().strokes[0]).sort()).toEqual([...KNOWN, 'group'].sort());
  });

  it('gives copies groups of their own, shared as the originals shared them', () => {
    const H = uuid(0x98);
    const session = checkedSession(
      drawingOf([row(1, 100, 3, { group: G }), row(2, 200, 3, { group: H }), row(3, 300, 3, { group: G }), row(4, 400, 3)])
    );
    session.duplicate([1, 2, 3, 4].map(uuid), 5, 5);
    const [a, b, c, d] = session.drawing().strokes.slice(4);
    expect(a.group).toBe(c.group);
    expect(new Set([G, H, a.group, b.group]).size).toBe(4);
    expect('group' in d).toBe(false);
  });

  it('adds a stroke to a group it is given, and refuses one that is not an id', () => {
    const session = checkedSession(drawingOf([]));
    const group = session.newGroup();
    session.addStroke(pen([1, 2, 3, 4], { group }));
    session.addStroke(pen([1, 2, 3, 4]));
    expect(session.drawing().strokes[0].group).toBe(group);
    expect('group' in session.drawing().strokes[1]).toBe(false);
    expect(session.addStroke(pen([1, 2, 3, 4], { group: 'mine' }))).toBeNull();
    expect(session.newGroup()).not.toBe(group);
  });
});

describe('a group of changes', () => {
  it('keeps none of the drawings in between', async () => {
    setFlagsFromString('--expose_gc');
    const collect = runInNewContext('gc') as () => void;
    const session = openSession(drawingOf([row(1, 100)]), idsFrom(0x1000));
    const before = session.drawing();
    const between: WeakRef<Drawing>[] = [];
    session.begin();
    for (let i = 0; i < 1000; i++) {
      session.transform([uuid(1)], { ...MOVE, f: 1 });
      if (i < 999) between.push(new WeakRef(session.drawing()));
    }
    // A reference lasts at least until the current job ends
    await new Promise(resolve => setImmediate(resolve));
    collect();
    expect(between.filter(ref => ref.deref()).length).toBeLessThan(10);

    session.commit();
    const after = session.drawing();
    session.undo();
    expect(session.drawing()).toBe(before);
    expect(session.canUndo).toBe(false);
    session.redo();
    expect(session.drawing()).toBe(after);
    expect(absolutePoints(after.strokes[0])[1]).toBe(1100);
  });

  it('is one step to undo', () => {
    const session = checkedSession(drawingOf([row(1, 100), row(2, 200), row(3, 300)]));
    session.begin();
    session.eraseStrokes([uuid(1)]);
    session.eraseStrokes([uuid(3)]);
    session.commit();
    expect(session.drawing().strokes).toHaveLength(1);
    expect(session.undo()).toBe(true);
    expect(session.drawing().strokes).toHaveLength(3);
    expect(session.canUndo).toBe(false);
    session.redo();
    expect(session.drawing().strokes).toHaveLength(1);
  });

  it('can be dropped, leaving undo and redo as they were', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    session.addStroke(pen([1, 2, 3, 4]));
    session.addStroke(pen([5, 6, 7, 8]));
    session.undo();
    const before = session.drawing();
    session.begin();
    session.eraseStrokes([uuid(1)]);
    session.rollback();
    expect(session.drawing()).toBe(before);
    expect(session.redo()).toBe(true);
    expect(session.drawing().strokes).toHaveLength(3);
  });

  it('adds no step when nothing in it changed, and holds undo off until it ends', () => {
    const session = checkedSession(drawingOf([row(1, 100)]));
    session.addStroke(pen([1, 2, 3, 4]));
    session.undo();
    session.begin();
    expect([session.undo(), session.redo(), session.canUndo, session.canRedo]).toEqual([false, false, false, false]);
    session.commit();
    expect([session.canUndo, session.canRedo, session.dirty]).toEqual([false, true, false]);
  });
});
