import { describe, it, expect } from 'vitest';
import { strokeBounds, strokesInLasso, strokesNear } from './index';
import { strokesNearSegment } from './hit';
import { drawingOf, stroke, uuid } from './testSession';

const line = (id: number, x0: number, y0: number, x1: number, y1: number, more = {}) =>
  stroke(id, [x0, y0, 128, 0, x1 - x0, y1 - y0, 128, 0], more);

describe('strokeBounds', () => {
  it('surrounds the points by half the width', () => {
    expect(strokeBounds(line(1, 300, 200, 100, 500))).toEqual({ x: 90, y: 190, w: 220, h: 320 });
  });

  it('gives a dot its width', () => {
    expect(strokeBounds(stroke(1, [50, 60, 0, 0]))).toEqual({ x: 40, y: 50, w: 20, h: 20 });
  });

  it('allows for a tilted shade stroke being wider than its nominal width', () => {
    const shade = stroke(1, [500, 500, 128, 90], { tool: 'shade', width: 100 });
    expect(strokeBounds(shade)).toEqual({ x: 400, y: 400, w: 200, h: 200 });
  });
});

describe('strokesNear', () => {
  const drawing = drawingOf([
    line(3, 0, 1000, 5000, 1000),
    line(1, 0, 1100, 5000, 1100),
    stroke(2, [8000, 8000, 128, 0]),
  ]);

  it('finds strokes between their points, in drawing order', () => {
    expect(strokesNear(drawing, 2500, 1050, 45)).toEqual([uuid(3), uuid(1)]);
  });

  it('counts from the edge of the ink, not its centre', () => {
    expect(strokesNear(drawing, 2500, 960, 30)).toEqual([uuid(3)]);
    expect(strokesNear(drawing, 2500, 960, 29)).toEqual([]);
  });

  it('finds a dot', () => {
    expect(strokesNear(drawing, 8020, 8000, 10)).toEqual([uuid(2)]);
    expect(strokesNear(drawing, 8021, 8000, 10)).toEqual([]);
  });

  it('finds what lies between two positions of a fast pointer', () => {
    expect(strokesNearSegment(drawing, 2000, 0, 2000, 3000, 10)).toEqual([uuid(3), uuid(1)]);
    expect(strokesNearSegment(drawing, 6000, 0, 6000, 3000, 10)).toEqual([]);
  });
});

describe('strokesInLasso', () => {
  const square = [0, 0, 1000, 0, 1000, 1000, 0, 1000];

  it('takes a stroke when at least half its points are inside', () => {
    const drawing = drawingOf([
      line(1, 100, 100, 900, 900),
      line(2, 500, 500, 2000, 500),
      stroke(3, [500, 500, 128, 0, 1500, 0, 128, 0, 100, 0, 128, 0]),
      line(4, 3000, 3000, 4000, 4000),
    ]);
    expect(strokesInLasso(drawing, square)).toEqual([uuid(1), uuid(2)]);
  });

  it('follows a polygon that isn\'t convex', () => {
    const notched = [0, 0, 1000, 0, 1000, 1000, 500, 100, 0, 1000];
    const drawing = drawingOf([stroke(1, [500, 800, 128, 0]), stroke(2, [100, 300, 128, 0])]);
    expect(strokesInLasso(drawing, notched)).toEqual([uuid(2)]);
  });

  it('finds nothing with fewer than three corners', () => {
    const drawing = drawingOf([line(1, 0, 0, 10, 10)]);
    expect(strokesInLasso(drawing, [])).toEqual([]);
    expect(strokesInLasso(drawing, [0, 0, 1000, 1000])).toEqual([]);
  });
});
