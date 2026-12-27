import { describe, it, expect } from 'vitest';
import { centreLine, inkBox, outline, renderStrokes, shapePoints, straighten, widthAt } from './index';
import type { Sample, ShapeKind, Stroke } from './index';
import { fakeContext } from './fakeContext';
import { sharpen } from './geometry';
import { distanceToSegment, toPts } from './points';
import { drawingOf, spanning, stroke } from './testSession';

type XY = [number, number];

/** A stroke through these positions, at pressure 255 so that a pen has its full width. */
const through = (positions: XY[], more = {}): Stroke =>
  stroke(1, toPts(positions.flatMap(([x, y]) => [x, y, 255, 0])), more);
const positions = (flat: number[], size: number): XY[] =>
  Array.from({ length: flat.length / size }, (_, i) => [flat[i * size], flat[i * size + 1]]);
/** Flat points at pressure 100 and tilt 20, as input collects them. */
const flat = (at: XY[]) => at.flatMap(([x, y]) => [x, y, 100, 20]);

/** How far a position is from a line through the others. */
function distanceToLine([x, y]: XY, line: XY[]): number {
  let least = Infinity;
  for (let i = 1; i < line.length; i++) {
    least = Math.min(least, distanceToSegment(x, y, ...line[i - 1], ...line[i]));
  }
  return least;
}

/** Non-zero winding rule, as a canvas fills by default. */
function winding(polygon: XY[], [x, y]: XY): number {
  let turns = 0;
  for (let i = 0; i < polygon.length; i++) {
    const [ax, ay] = polygon[i];
    const [bx, by] = polygon[(i + 1) % polygon.length];
    const side = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
    if (ay <= y && by > y && side > 0) turns++;
    if (ay > y && by <= y && side < 0) turns--;
  }
  return turns;
}

function area(polygon: XY[]): number {
  return Math.abs(
    polygon.reduce((sum, [x, y], i) => {
      const [nextX, nextY] = polygon[(i + 1) % polygon.length];
      return sum + (x * nextY - nextX * y) / 2;
    }, 0)
  );
}

/**
 * The centripetal Catmull-Rom spline by its textbook definition (Barry and
 * Goldman's pyramid), to check the one in geometry.ts against.
 */
function pyramid(points: XY[], steps: number): XY[] {
  const mirror = ([ax, ay]: XY, [bx, by]: XY): XY => [2 * ax - bx, 2 * ay - by];
  const all = [mirror(points[0], points[1]), ...points, mirror(points.at(-1)!, points.at(-2)!)];
  const curve: XY[] = [];
  for (let i = 1; i < all.length - 2; i++) {
    const p = all.slice(i - 1, i + 3);
    const t = [0];
    for (let k = 1; k < 4; k++) t.push(t[k - 1] + Math.sqrt(Math.hypot(p[k][0] - p[k - 1][0], p[k][1] - p[k - 1][1])));
    const mix = (a: XY, b: XY, ta: number, tb: number, at: number): XY => [
      (a[0] * (tb - at) + b[0] * (at - ta)) / (tb - ta),
      (a[1] * (tb - at) + b[1] * (at - ta)) / (tb - ta),
    ];
    for (let n = 0; n <= steps; n++) {
      const at = t[1] + ((t[2] - t[1]) * n) / steps;
      const a = [0, 1, 2].map(k => mix(p[k], p[k + 1], t[k], t[k + 1], at));
      const b = [0, 1].map(k => mix(a[k], a[k + 1], t[k], t[k + 2], at));
      curve.push(mix(b[0], b[1], t[1], t[2], at));
    }
  }
  return curve;
}

describe('widthAt', () => {
  it.each([
    ['pen', 0, 0, 35],
    ['pen', 128, 45, 100 * (0.35 + (0.65 * 128) / 255)],
    ['pen', 255, 90, 100],
    ['pencil', 0, 0, 60],
    ['pencil', 128, 45, 90],
    ['pencil', 255, 90, 120],
    ['shade', 0, 0, 100],
    ['shade', 128, 45, 150],
    ['shade', 255, 90, 200],
  ] as const)('%s at pressure %i and tilt %i', (tool, pressure, tilt, width) => {
    expect(widthAt({ tool, width: 100 }, pressure, tilt)).toBeCloseTo(width, 10);
  });
});

describe('centreLine', () => {
  it('cuts a stroke that would have millions of pieces into fewer', () => {
    const samples = centreLine(spanning(20_000));
    expect(samples.length).toBeLessThan(600_000);
    expect(samples.length).toBeGreaterThan(20_000);
    expect(samples.at(-1)).toMatchObject({ x: 9990 - (19_999 % 300), y: 14100 - (19_999 % 290) });
  });

  it('gives a dot one sample', () => {
    expect(centreLine(stroke(1, [50, 60, 255, 0]))).toEqual([{ x: 50, y: 60, w: 20 }]);
  });

  it('gives two points a straight line, with the width changing evenly', () => {
    const samples = centreLine(stroke(1, [0, 100, 0, 0, 1000, 0, 255, 0], { width: 100 }));
    expect(samples[0]).toEqual({ x: 0, y: 100, w: 35 });
    expect(samples.at(-1)).toEqual({ x: 1000, y: 100, w: 100 });
    for (const { x, y, w } of samples) {
      expect(y).toBeCloseTo(100, 9);
      expect(w).toBeCloseTo(35 + (65 * x) / 1000, 9);
    }
  });

  const shapes: [string, XY[]][] = [
    ['a right-angled corner', [[0, 0], [1000, 0], [1000, 1000]]],
    ['uneven gaps', [[0, 0], [3, 0], [900, 40], [905, 60], [400, 700], [401, 701]]],
    ['a turn straight back', [[0, 0], [1000, 0], [0, 0]]],
    ['points one tenth apart', [[5, 5], [6, 5], [6, 6], [7, 6]]],
  ];

  it.each(shapes)('keeps to the spline: %s', (_, points) => {
    const samples = centreLine(through(points)).map(({ x, y }): XY => [x, y]);
    const spline = pyramid(points, 2000);
    expect(samples[0]).toEqual(points[0]);
    expect(samples.at(-1)).toEqual(points.at(-1));
    // Each way: the line leaves out no part of the curve, and adds none
    for (let i = 0; i < spline.length; i += 20) expect(distanceToLine(spline[i], samples)).toBeLessThan(1);
    for (const sample of samples) expect(distanceToLine(sample, spline)).toBeLessThan(1);
  });

  it('smooths a circle stored as twelve points', () => {
    const circle = Array.from({ length: 13 }, (_, i): XY => [
      Math.round(5000 + 1000 * Math.cos((i * Math.PI) / 6)),
      Math.round(5000 + 1000 * Math.sin((i * Math.PI) / 6)),
    ]);
    // Joined by straight lines, it would be 34 off the circle between points. The
    // first and last gaps have a point on one side only, so they are less round.
    for (const { x, y } of centreLine(through(circle))) {
      const gap = Math.floor(((Math.atan2(y - 5000, x - 5000) * 6) / Math.PI + 12) % 12);
      const off = Math.abs(Math.hypot(x - 5000, y - 5000) - 1000);
      expect(off).toBeLessThan(gap === 0 || gap === 11 ? 22 : 2);
    }
  });

  it('takes no more samples than the curve needs, however far apart its points are', () => {
    const corners: XY[] = [[0, 0], [10000, 14140], [10000, 0], [0, 14140]];
    const huge = through(Array.from({ length: 2000 }, (_, i) => corners[i % 4]));
    const samples = centreLine(huge);
    // About 90 for a straight segment as long as the page. No leg of a segment's
    // Bézier is over three pages' diagonals, so 280 for the sharpest bends.
    expect(samples.length).toBeLessThanOrEqual(2000 * 280);
    expect(outline(samples).length).toBeLessThanOrEqual(samples.length * 2 * 6);

    const ctx = fakeContext();
    renderStrokes(ctx, [huge], { scale: 1, dx: 0, dy: 0 });
    expect(ctx.painted).toHaveLength(1);
    expect(inkBox(drawingOf([huge]))).toEqual({ x: 0, y: 0, w: 1000, h: 1414 });
  });

  it('passes over points in the same place', () => {
    const repeated = centreLine(through([[0, 0], [0, 0], [500, 0], [500, 0], [500, 500], [500, 500]]));
    expect(repeated).toEqual(centreLine(through([[0, 0], [500, 0], [500, 500]])));
    expect(centreLine(stroke(1, [9, 9, 0, 0, 0, 0, 255, 0]))).toEqual([{ x: 9, y: 9, w: 20 }]);
  });
});

describe('outline', () => {
  const xy = (samples: Sample[]) => positions(outline(samples), 2);

  it('makes a circle of one sample', () => {
    const circle = xy([{ x: 100, y: 200, w: 20 }]);
    expect(circle.length).toBeGreaterThanOrEqual(16);
    for (const [x, y] of circle) expect(Math.hypot(x - 100, y - 200)).toBeCloseTo(10, 9);
    expect(outline([])).toEqual([]);
  });

  it('winds every shape the same way, so that shapes filled together never cancel out', () => {
    const signed = (polygon: XY[]) =>
      polygon.reduce((sum, [x, y], i) => {
        const [nextX, nextY] = polygon[(i + 1) % polygon.length];
        return sum + x * nextY - nextX * y;
      }, 0);
    const lines: XY[][] = [[[50, 50]], [[0, 0], [100, 0]], [[100, 0], [0, 0]], [[0, 0], [0, 100], [100, 100]], [[0, 100], [0, 0], [100, 0]]];
    for (const points of lines) expect(signed(xy(centreLine(through(points))))).toBeLessThan(0);
  });

  it.each([
    ['along the page', [0, 0], [3000, 0]],
    ['at an angle', [100, 100], [2300, 1700]],
  ] as [string, XY, XY][])('has the right area for a straight stroke %s', (_, from, to) => {
    const polygon = xy(centreLine(through([from, to], { width: 200 })));
    const length = Math.hypot(to[0] - from[0], to[1] - from[1]);
    const expected = length * 200 + Math.PI * 100 ** 2;
    expect(Math.abs(area(polygon) / expected - 1)).toBeLessThan(0.02);
  });

  it('does not cross itself for a straight stroke', () => {
    const polygon = xy(centreLine(through([[0, 0], [100, 75]], { width: 60 })));
    const side = (a: XY, b: XY, c: XY) => Math.sign((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]));
    const { length } = polygon;
    for (let i = 0; i < length; i++) {
      for (let j = i + 2; j < length; j++) {
        if (i === 0 && j === length - 1) continue;
        const [a, b, c, d] = [polygon[i], polygon[i + 1], polygon[j], polygon[(j + 1) % length]];
        expect(side(a, b, c) * side(a, b, d) < 0 && side(c, d, a) * side(c, d, b) < 0).toBe(false);
      }
    }
  });

  it.each([
    ['a tight curl', Array.from({ length: 40 }, (_, i): XY => [
      Math.round(5000 + 60 * Math.cos(i / 3)), Math.round(5000 + 60 * Math.sin(i / 3)),
    ])],
    ['a sharp corner', [[3000, 3000], [4000, 3000], [3000, 3100]] as XY[]],
    ['a turn straight back', [[3000, 3000], [4000, 3000], [3000, 3000]] as XY[]],
    ['a scribble smaller than its width', [[10, 10], [12, 10], [11, 13], [10, 11], [14, 9]] as XY[]],
  ])('covers the whole disc at every sample, without holes: %s', (_, points) => {
    const samples = centreLine(through(points, { width: 200 }));
    const polygon = xy(samples);
    for (let i = 0; i < samples.length; i += 5) {
      const { x, y } = samples[i];
      for (const reach of [0, 50, 97]) {
        for (let k = 0; k < 12; k++) {
          const at: XY = [x + reach * Math.cos(k + 0.1), y + reach * Math.sin(k + 0.1)];
          expect(winding(polygon, at), `${i} ${reach} ${k}`).not.toBe(0);
        }
      }
    }
    // And nothing reaches beyond half the width
    const line = samples.map(({ x, y }): XY => [x, y]);
    for (const at of polygon) expect(distanceToLine(at, line)).toBeLessThan(100.5);
  });
});

describe('shapePoints', () => {
  const at = (kind: ShapeKind, ...ends: [number, number, number, number]) => positions(shapePoints(kind, ...ends), 4);

  it('gives every point a middling pressure and no tilt', () => {
    for (const kind of ['line', 'arrow', 'rectangle', 'ellipse'] as const) {
      const points = shapePoints(kind, 100, 100, 900, 700);
      for (let i = 0; i < points.length; i += 4) expect(points.slice(i + 2, i + 4)).toEqual([128, 0]);
    }
  });

  it('draws a line and a closed rectangle', () => {
    expect(at('line', 1, 2, 3, 4)).toEqual([[1, 2], [3, 4]]);
    expect(at('rectangle', 900, 100, 200, 700)).toEqual([[900, 100], [200, 100], [200, 700], [900, 700], [900, 100]]);
  });

  it('draws an ellipse inside the box', () => {
    const points = at('ellipse', 0, 0, 2000, 1000);
    expect(points).toHaveLength(65);
    expect(points[0]).toEqual(points[64]);
    for (const [x, y] of points) expect(Math.hypot((x - 1000) / 1000, (y - 500) / 500)).toBeCloseTo(1, 2);
  });

  it('draws an arrow in one path, with a head at 25°', () => {
    const points = at('arrow', 1000, 5000, 2000, 5000);
    const dx = 120 * Math.cos((25 * Math.PI) / 180);
    const dy = 120 * Math.sin((25 * Math.PI) / 180);
    const [first, second] = [points[3], points[5]].sort((a, b) => a[1] - b[1]);
    expect(points).toHaveLength(6);
    expect([points[0], points[2], points[4]]).toEqual([[2000, 5000], [2000, 5000], [2000, 5000]]);
    expect(points[1]).toEqual([1000, 5000]);
    expect(first).toEqual([Math.round(2000 - dx), Math.round(5000 - dy)]);
    expect(second).toEqual([Math.round(2000 - dx), Math.round(5000 + dy)]);
  });

  it.each([[200, 60], [1000, 120], [9000, 300]])('gives an arrow %i long a head of %i', (length, head) => {
    const points = at('arrow', 500, 5000, 500 + length, 5000);
    expect(Math.hypot(points[3][0] - points[0][0], points[3][1] - points[0][1])).toBeCloseTo(head, -0.5);
  });

  it('keeps to the page', () => {
    for (const kind of ['line', 'arrow', 'rectangle', 'ellipse'] as const) {
      for (const [x, y] of at(kind, -500, -500, 20000, 20000)) {
        expect(x).toBeGreaterThanOrEqual(0);
        expect(x).toBeLessThanOrEqual(10000);
        expect(y).toBeGreaterThanOrEqual(0);
        expect(y).toBeLessThanOrEqual(14140);
      }
    }
    expect(at('rectangle', -500, -500, 20000, 20000)[2]).toEqual([10000, 14140]);
  });
});

describe('sharpen', () => {
  /** The spline rounds a corner widely unless points close by hold it. */
  it.each(['rectangle', 'arrow'] as const)('keeps the sides of a drawn %s straight', kind => {
    const plain = shapePoints(kind, 1000, 1000, 6000, 4300);
    const corners = positions(plain, 4);
    const drawn = (points: number[]) => centreLine(stroke(1, toPts(points)));
    const worst = (samples: Sample[]) => Math.max(...samples.map(({ x, y }) => distanceToLine([x, y], corners)));
    expect(worst(drawn(plain))).toBeGreaterThan(50);
    expect(worst(drawn(sharpen(plain)))).toBeLessThan(1.5);
    // Every corner is still a point
    const kept = positions(sharpen(plain), 4).map(String);
    for (const corner of corners) expect(kept).toContain(String(corner));
  });

  it('leaves a line alone', () => {
    const line = shapePoints('line', 0, 0, 1000, 1000);
    expect(sharpen(line)).toEqual(line);
  });
});

describe('straighten', () => {
  const wobble = [0, 14, -9, 21, -17, 6, -22, 11];
  /** Positions along straight sides, each pushed off them by a fixed wobble. */
  const trace = (corners: XY[], perSide: number): XY[] =>
    corners.slice(1).flatMap(([x1, y1], side) => {
      const [x0, y0] = corners[side];
      return Array.from({ length: perSide }, (_, i): XY => {
        const t = i / perSide;
        const off = wobble[(side * perSide + i) % wobble.length];
        return [x0 + (x1 - x0) * t + off, y0 + (y1 - y0) * t + off];
      });
    });

  it('makes a line of a wobbly one, from its first point to its last', () => {
    const rough = trace([[1000, 1000], [3000, 1800]], 30);
    const result = straighten(flat(rough))!;
    expect(result.kind).toBe('line');
    expect(positions(result.points, 4)).toEqual([[1000, 1000], [2939, 1779]]);
    // Drawn as heavily as the rough one was
    expect(result.points.slice(2, 4)).toEqual([100, 20]);
  });

  it('makes a rectangle of a rough one', () => {
    const rough = trace([[1000, 1000], [3000, 1000], [3000, 2200], [1000, 2200], [1000, 1060]], 15);
    const result = straighten(flat(rough))!;
    expect(result.kind).toBe('rectangle');
    const corners = positions(result.points, 4);
    expect(corners).toHaveLength(5);
    expect(Math.abs(Math.min(...corners.map(([x]) => x)) - 1000)).toBeLessThan(50);
    expect(Math.abs(Math.max(...corners.map(([, y]) => y)) - 2200)).toBeLessThan(50);
  });

  it('makes an ellipse of a rough one', () => {
    const rough = Array.from({ length: 48 }, (_, i): XY => {
      const angle = 1 + (i * Math.PI) / 24;
      const off = wobble[i % wobble.length];
      return [5000 + (1500 + off) * Math.cos(angle), 5000 + (900 + off) * Math.sin(angle)];
    });
    const result = straighten(flat(rough))!;
    expect(result.kind).toBe('ellipse');
    expect(positions(result.points, 4)).toHaveLength(65);
  });

  it('leaves a spiral alone, however many turns it has', () => {
    for (const turns of [3, 12]) {
      const spiral = Array.from({ length: turns * 24 }, (_, i): XY => {
        const radius = (1000 * i) / (turns * 24);
        return [5000 + radius * Math.cos((i * Math.PI) / 12), 5000 + radius * Math.sin((i * Math.PI) / 12)];
      });
      expect(straighten(flat(spiral))).toBeNull();
    }
  });

  it('leaves an open curve and a triangle alone', () => {
    const arc = Array.from({ length: 24 }, (_, i): XY => [
      5000 + 1000 * Math.cos((i * Math.PI) / 23), 5000 + 1000 * Math.sin((i * Math.PI) / 23),
    ]);
    expect(straighten(flat(arc))).toBeNull();
    expect(straighten(flat(trace([[1000, 1000], [3000, 1000], [2000, 2800], [1000, 1000]], 15)))).toBeNull();
    // Only its corners lie on the box: the sides between them count too
    expect(straighten(flat([[1000, 0], [2000, 1000], [1000, 2000], [0, 1000], [1000, 0]]))).toBeNull();
  });

  /** Shading: `passes` strokes from side to side, working down the height. */
  const scribble = (passes: number, height: number): XY[] =>
    Array.from({ length: passes * 30 + 1 }, (_, i): XY => {
      const along = (i % 30) / 30;
      const pass = Math.floor(i / 30);
      return [1000 + 3000 * (pass % 2 ? 1 - along : along), 1000 + (height * i) / (passes * 30)];
    });

  it.each([2, 3, 4, 6, 8, 9].flatMap(passes => [100, 300, 450].map(height => [passes, height])))(
    'leaves shading alone: %i passes, %i high',
    (passes, height) => {
      expect(straighten(flat(scribble(passes, height)))).toBeNull();
    }
  );

  it('leaves a circle drawn round twice alone', () => {
    const round = (turns: number) =>
      Array.from({ length: turns * 40 + 1 }, (_, i): XY => [
        5000 + 1000 * Math.cos((i * Math.PI) / 20), 5000 + 1000 * Math.sin((i * Math.PI) / 20),
      ]);
    expect(straighten(flat(round(1)))?.kind).toBe('ellipse');
    expect(straighten(flat(round(2)))).toBeNull();
  });

  it('snaps a slow line by a hand that trembles', () => {
    const tremor: XY[] = [[0, 15], [15, 0], [0, -15], [-15, 0]];
    const slow = Array.from({ length: 601 }, (_, i): XY => [
      1000 + i * 5 + tremor[i % 4][0], 1000 + tremor[i % 4][1],
    ]);
    expect(straighten(flat(slow))?.kind).toBe('line');
    // And a rectangle by the same hand
    const box: XY[] = [[1000, 1000], [3000, 1000], [3000, 2200], [1000, 2200], [1000, 1000]];
    const round = box.slice(1).flatMap(([x1, y1], side) =>
      Array.from({ length: 200 }, (_, i): XY => [
        box[side][0] + ((x1 - box[side][0]) * i) / 200 + tremor[i % 4][0],
        box[side][1] + ((y1 - box[side][1]) * i) / 200 + tremor[i % 4][1],
      ])
    );
    expect(straighten(flat(round))?.kind).toBe('rectangle');
  });

  it('leaves a zigzag along a line alone', () => {
    const zigzag = Array.from({ length: 101 }, (_, i): XY => [1000 + i * 20, 1000 + (i % 2) * 70]);
    expect(straighten(flat(zigzag))).toBeNull();
  });

  it('still snaps a flat rectangle', () => {
    const rough = trace([[1000, 1000], [4000, 1000], [4000, 1300], [1000, 1300], [1000, 1040]], 15);
    expect(straighten(flat(rough))?.kind).toBe('rectangle');
  });

  it('leaves a short tick and a dot alone', () => {
    expect(straighten(flat([[0, 0], [50, 0], [99, 0]]))).toBeNull();
    expect(straighten(flat([[0, 0], [50, 0], [100, 0]]))?.kind).toBe('line');
    expect(straighten(flat([[5, 5]]))).toBeNull();
    expect(straighten([])).toBeNull();
  });
});
