import { describe, it, expect } from 'vitest';
import {
  PAPER_COLOUR,
  RULE_COLOUR,
  centreLine,
  clipToPage,
  MOST_RENDER_COST,
  inkBox,
  outline,
  renderCost,
  renderDrawing,
  renderPaper,
  renderStrokes,
  strokeBounds,
} from './index';
import type { Box, Paper, Stroke, View } from './index';
import { fakeContext } from './fakeContext';
import { drawingOf, handwritten, spanning, stroke, uuid } from './testSession';

const VIEW: View = { scale: 1.5, dx: 30, dy: -40 };
const PAGE: Box = { x: 0, y: 0, w: 1000, h: 1414 };

describe('renderStrokes', () => {
  const dot = (id: number, more = {}) => stroke(id, [100 * id, 500, 255, 0], more);

  it('draws shade first, then pen and pencil, each in drawing order', () => {
    const ctx = fakeContext();
    renderStrokes(
      ctx,
      [
        dot(1, { colour: '#000001' }),
        dot(2, { tool: 'shade', colour: '#000002' }),
        dot(3, { tool: 'pencil', colour: '#000003' }),
        dot(4, { tool: 'shade', colour: '#000004' }),
        dot(5, { colour: '#000005' }),
      ],
      VIEW
    );
    expect(ctx.painted.map(p => p.colour)).toEqual(['#000002', '#000004', '#000001', '#000003', '#000005']);
  });

  it('fills each stroke once, whatever it crosses, with its outline in units', () => {
    const ctx = fakeContext();
    // Crosses itself: drawn piece by piece, the crossing would be darker
    const loop = stroke(1, [1000, 1000, 255, 0, 500, 500, 255, 0, 0, -500, 255, 0, -500, 500, 255, 0], {
      tool: 'shade',
      opacity: 40,
      width: 200,
    });
    renderStrokes(ctx, [loop, { ...loop, id: 'another' }], VIEW);
    expect(ctx.painted).toHaveLength(2);
    for (const { kind, alpha, shapes, transform } of ctx.painted) {
      expect([kind, alpha, shapes.length]).toEqual(['fill', 0.4, 1]);
      expect(shapes[0]).toEqual(outline(centreLine(loop)).map(value => value / 10));
      expect(transform).toEqual([1.5, 0, 0, 1.5, 30, -40]);
    }
  });

  const G = uuid(0x99);
  const shade = (id: number, more = {}) => dot(id, { tool: 'shade', opacity: 40, group: G, ...more });

  it('fills the shade strokes of a group together, where the first of them lies', () => {
    const ctx = fakeContext();
    const members = [shade(1), shade(3)];
    renderStrokes(ctx, [members[0], shade(2, { group: undefined, colour: '#000002' }), members[1]], VIEW);
    expect(ctx.painted.map(p => [p.colour, p.shapes.length])).toEqual([['#1a1a1a', 2], ['#000002', 1]]);
    expect(ctx.painted[0].shapes).toEqual(
      members.map(member => outline(centreLine(member)).map(value => value / 10))
    );
  });

  it('fills a member apart if its colour or opacity differs, or its group', () => {
    const ctx = fakeContext();
    renderStrokes(
      ctx,
      [shade(1), shade(2, { colour: '#ff0000' }), shade(3, { opacity: 41 }), shade(4, { group: uuid(0x98) }), shade(5)],
      VIEW
    );
    expect(ctx.painted.map(p => p.shapes.length)).toEqual([2, 1, 1, 1]);
  });

  it('fills every pen and pencil stroke by itself, group or not', () => {
    const ctx = fakeContext();
    renderStrokes(ctx, [1, 2].flatMap(n => [dot(n, { group: G }), dot(n + 2, { tool: 'pencil', group: G })]), VIEW);
    expect(ctx.painted.map(p => p.shapes.length)).toEqual([1, 1, 1, 1]);
  });

  it('gives the pencil strokes of a group one tone, by the mean pressure of all their points', () => {
    const ctx = fakeContext();
    const pencil = (id: number, pressures: number[], more = {}) =>
      stroke(id, pressures.flatMap((p, i) => [i ? 10 : 0, 0, p, 0]), { tool: 'pencil', group: G, ...more });
    renderStrokes(
      ctx,
      // The pen has the same group, but isn't pencil
      [pencil(1, [255]), pencil(2, [0, 0, 0]), pencil(3, [255], { group: undefined }), dot(4, { group: G })],
      VIEW
    );
    const alphas = ctx.painted.map(p => p.alpha);
    expect(alphas[0]).toBeCloseTo(0.55 + 0.45 / 4, 10);
    expect(alphas[1]).toBe(alphas[0]);
    expect(alphas[2]).toBeCloseTo(1, 10);
  });

  it('makes a pencil fainter by its mean pressure', () => {
    const ctx = fakeContext();
    const pencil = (id: number, a: number, b: number) =>
      stroke(id, [0, 0, a, 0, 10, 0, b, 0], { tool: 'pencil', opacity: 80 });
    renderStrokes(ctx, [pencil(1, 0, 0), pencil(2, 0, 255), pencil(3, 255, 255)], VIEW);
    const alphas = ctx.painted.map(p => p.alpha);
    expect(alphas[0]).toBeCloseTo(0.8 * 0.55, 10);
    expect(alphas[1]).toBeCloseTo(0.8 * 0.775, 10);
    expect(alphas[2]).toBeCloseTo(0.8, 10);
  });

  it('leaves the context as it found it', () => {
    const ctx = fakeContext();
    renderDrawing(ctx, drawingOf([dot(1, { opacity: 50 })], { page: { w: 1000, h: 1414, paper: 'dots' } }), PAGE, VIEW);
    expect([ctx.depth, ctx.globalAlpha, ctx.fillStyle]).toEqual([0, 1, '#000000']);
  });

  it('asks for exactly the same drawing every time', () => {
    const strokes = [stroke(1, [0, 0, 9, 9, 500, 800, 99, 0, 700, -300, 200, 50]), dot(2, { tool: 'pencil' })];
    const [first, second] = [fakeContext(), fakeContext()];
    renderStrokes(first, strokes, VIEW);
    renderStrokes(second, structuredClone(strokes), VIEW);
    expect(second.painted).toEqual(first.painted);
  });
});

describe('renderPaper', () => {
  const paint = (paper: Paper, box: Box) => {
    const ctx = fakeContext();
    renderPaper(ctx, paper, box, VIEW);
    const [sheet, ...rules] = ctx.painted;
    expect(sheet).toMatchObject({ kind: 'fillRect', colour: PAPER_COLOUR, alpha: 1 });
    for (const rule of rules) {
      expect(rule).toMatchObject({ colour: RULE_COLOUR, alpha: 1, transform: [1.5, 0, 0, 1.5, 30, -40] });
    }
    return { sheet: sheet.shapes[0], rects: rules.flatMap(r => r.shapes), dots: rules.flatMap(r => r.arcs) };
  };

  it('is one opaque sheet when plain', () => {
    expect(paint('plain', { x: 10, y: 20, w: 30, h: 40 })).toEqual({ sheet: [10, 20, 30, 40], rects: [], dots: [] });
  });

  it('rules lines every 40 units from 80 down', () => {
    const { rects } = paint('ruled', PAGE);
    expect(rects).toHaveLength(34);
    expect(rects[0]).toEqual([0, 79.5, 1000, 1]);
    expect(rects[33]).toEqual([0, 1399.5, 1000, 1]);
    expect(paint('ruled', { x: 100, y: 100, w: 300, h: 100 }).rects).toEqual([
      [100, 119.5, 300, 1],
      [100, 159.5, 300, 1],
      [100, 199.5, 300, 0.5],
    ]);
  });

  it('draws a grid both ways', () => {
    const { rects } = paint('grid', PAGE);
    expect(rects.filter(([, , w]) => w === 1)).toHaveLength(24);
    expect(rects.filter(([, , , h]) => h === 1)).toHaveLength(35);
    const inside = paint('grid', { x: 100, y: 10, w: 100, h: 50 }).rects;
    expect(inside).toEqual([
      [100, 39.5, 100, 1],
      [119.5, 10, 1, 50],
      [159.5, 10, 1, 50],
      [199.5, 10, 0.5, 50],
    ]);
  });

  it('draws whole dots only', () => {
    expect(paint('dots', PAGE).dots).toHaveLength(24 * 35);
    expect(paint('dots', { x: 40, y: 0, w: 100, h: 100 }).dots).toEqual([
      [80, 40, 1.2],
      [120, 40, 1.2],
      [80, 80, 1.2],
      [120, 80, 1.2],
    ]);
  });

  it('stops at the edge of the page', () => {
    const { sheet, rects } = paint('ruled', { x: -500, y: -500, w: 3000, h: 3000 });
    expect(sheet).toEqual([0, 0, 1000, 1414]);
    expect(rects).toHaveLength(34);
    expect(rects[0]).toEqual([0, 79.5, 1000, 1]);
    const ctx = fakeContext();
    renderPaper(ctx, 'ruled', { x: 2000, y: 0, w: 10, h: 10 }, VIEW);
    expect(ctx.painted).toEqual([]);
  });
});

describe('renderDrawing', () => {
  it('draws the paper beneath the ink', () => {
    const ctx = fakeContext();
    const drawing = drawingOf([stroke(1, [10, 10, 255, 0])], { page: { w: 1000, h: 1414, paper: 'ruled' } });
    renderDrawing(ctx, drawing, PAGE, VIEW);
    expect(ctx.painted[0].colour).toBe(PAPER_COLOUR);
    expect(ctx.painted.at(-1)!.colour).toBe('#1a1a1a');
    expect(ctx.painted).toHaveLength(36);
  });
});

describe('inkBox', () => {
  it('gives an empty drawing a strip at the top', () => {
    expect(inkBox(drawingOf([]))).toEqual({ x: 0, y: 0, w: 1000, h: 300 });
  });

  it('surrounds a dot by the margin', () => {
    expect(inkBox(drawingOf([stroke(1, [5000, 6000, 255, 0])]))).toEqual({ x: 475, y: 575, w: 50, h: 50 });
  });

  it('stays on the page', () => {
    const corners = drawingOf([stroke(1, [0, 14140, 255, 0]), stroke(2, [10000, 0, 255, 0])]);
    expect(inkBox(corners)).toEqual({ x: 0, y: 0, w: 1000, h: 1414 });
  });

  it('holds a curve that swings outside its points', () => {
    const bend = stroke(1, [1000, 1000, 255, 0, 8000, 0, 255, 0, 0, 8000, 255, 0]);
    const furthest = Math.max(...centreLine(bend).map(s => s.x + s.w / 2));
    const { x, w } = strokeBounds(bend);
    expect(furthest).toBeGreaterThan(x + w + 240);
    const box = inkBox(drawingOf([bend]));
    expect(box.x + box.w).toBeCloseTo(Math.min(1000, furthest / 10 + 24), 9);
  });
});

describe('drawing only what can be seen', () => {
  const G = uuid(0x99);
  const line = (id: number, y: number, more = {}) => stroke(id, [1000, y * 10, 255, 0, 1000, 0, 255, 0], more);
  const top: Box = { x: 0, y: 0, w: 1000, h: 200 };

  it('skips the strokes outside the box, and keeps one whose width reaches in', () => {
    const ctx = fakeContext();
    renderStrokes(ctx, [line(1, 100), line(2, 500), line(3, 210, { width: 300, colour: '#00ff00' })], VIEW, top);
    expect(ctx.painted.map(p => p.colour)).toEqual(['#1a1a1a', '#00ff00']);
  });

  it('keeps one whose curve swings into the box between its points', () => {
    const swing = stroke(1, [1000, 2100, 255, 0, 4000, 0, 255, 0, 300, 3000, 255, 0]);
    expect(Math.min(...centreLine(swing).map(s => s.y))).toBeLessThan(1900);
    const ctx = fakeContext();
    renderStrokes(ctx, [swing], VIEW, top);
    expect(ctx.painted).toHaveLength(1);
  });

  it('fills the whole of a shade group if any of it is inside', () => {
    const shade = { tool: 'shade', opacity: 40, group: G };
    const ctx = fakeContext();
    renderStrokes(ctx, [line(1, 100, shade), line(2, 900, shade)], VIEW, top);
    expect(ctx.painted.map(p => p.shapes.length)).toEqual([2]);
  });

  it('gives a pencil the tone of its whole group', () => {
    const pencil = { tool: 'pencil', group: G };
    const strokes = [line(1, 100, pencil), stroke(2, [1000, 9000, 1, 0], pencil)];
    const [all, some] = [fakeContext(), fakeContext()];
    renderStrokes(all, strokes, VIEW);
    renderStrokes(some, strokes, VIEW, top);
    expect(some.painted[0]).toEqual(all.painted[0]);
  });

  it('clips to the page, wherever the view has it', () => {
    const ctx = fakeContext();
    ctx.save();
    clipToPage(ctx, VIEW);
    expect(ctx.clips).toEqual([{ transform: [1.5, 0, 0, 1.5, 30, -40], shapes: [[0, 0, 1000, 1414]] }]);
    ctx.restore();
  });
});

describe('renderCost', () => {
  const cost = (...strokes: Stroke[]) => renderCost(drawingOf(strokes));

  it('is nothing for an empty drawing, and little for a dot', () => {
    expect(cost()).toBe(0);
    expect(cost(stroke(1, [10, 10, 128, 0]))).toBeLessThan(20);
  });

  it('is far below what may be edited for a drawing that is heavy to make', () => {
    expect(cost(...handwritten(3000, 60))).toBeLessThan(MOST_RENDER_COST / 4);
  });

  it('is over it for small files that open into huge outlines', () => {
    expect(cost(spanning(20_000))).toBeGreaterThan(MOST_RENDER_COST);
    expect(cost(...Array.from({ length: 20 }, (_, i) => spanning(20_000, 'shade', i + 1)))).toBeGreaterThan(MOST_RENDER_COST);
  });

  it('counts the round joins of a wide stroke that shakes in one place', () => {
    const shaking = Array.from({ length: 20_000 }, (_, i) => [i === 0 ? 5000 : i % 2 ? 3 : -3, i === 0 ? 5000 : 0, 128, 0]).flat();
    expect(cost(stroke(1, shaking, { tool: 'shade', width: 2000 }))).toBeGreaterThan(MOST_RENDER_COST);
    expect(cost(stroke(1, shaking, { width: 2 }))).toBeLessThan(MOST_RENDER_COST);
  });

  it('is more for shading that is filled as one than for the same strokes apart', () => {
    const together = [1, 2, 3].map(id => spanning(500, 'shade', id));
    const apart = together.map(({ group: _group, ...rest }) => rest);
    expect(cost(...together)).toBeGreaterThan(2 * cost(...apart));
  });

  it('goes by the pieces that the curve is cut into', () => {
    const one = spanning(50);
    const pieces = centreLine(one).length;
    expect(cost(one)).toBeGreaterThan(pieces);
    expect(cost(one)).toBeLessThan(1.5 * pieces);
  });
});
