/**
 * A test helper: a 2D context that draws nothing and records what it was asked
 * to draw, as there is no canvas in the tests. Not exported from index.ts.
 */
import type { Context2D } from './render';

type Transform = [number, number, number, number, number, number];

/** Something painted, with the style and transform at the time. */
export interface Painted {
  kind: 'fill' | 'stroke' | 'fillRect';
  colour: string;
  alpha: number;
  transform: Transform;
  /** Flat x, y for each path, or x, y, w, h for a rectangle. Not transformed. */
  shapes: number[][];
  arcs: [x: number, y: number, r: number][];
}

export interface FakeContext extends Context2D {
  painted: Painted[];
  /** Every `clip`, with the rectangles it was given. */
  clips: { transform: Transform; shapes: number[][] }[];
  /** How many times something was cleared. */
  readonly cleared: number;
  /** How many `save`s have no `restore` yet. */
  readonly depth: number;
}

export function fakeContext(): FakeContext {
  const painted: Painted[] = [];
  const clips: FakeContext['clips'] = [];
  let cleared = 0;
  const saved: (Pick<Context2D, 'fillStyle' | 'strokeStyle' | 'lineWidth' | 'lineCap' | 'lineJoin' | 'globalAlpha'> & { transform: Transform })[] = [];
  let transform: Transform = [1, 0, 0, 1, 0, 0];
  let shapes: number[][] = [];
  let arcs: Painted['arcs'] = [];

  const paint = (kind: Painted['kind'], colour: string, what = shapes) => {
    painted.push({
      kind,
      colour,
      alpha: context.globalAlpha,
      transform,
      shapes: what.map(shape => shape.slice()),
      arcs: kind === 'fillRect' ? [] : arcs.slice(),
    });
  };

  const context: FakeContext = {
    painted,
    clips,
    get cleared() {
      return cleared;
    },
    get depth() {
      return saved.length;
    },
    fillStyle: '#000000',
    strokeStyle: '#000000',
    lineWidth: 1,
    lineCap: 'butt',
    lineJoin: 'miter',
    globalAlpha: 1,
    save() {
      const { fillStyle, strokeStyle, lineWidth, lineCap, lineJoin, globalAlpha } = context;
      saved.push({ fillStyle, strokeStyle, lineWidth, lineCap, lineJoin, globalAlpha, transform });
    },
    restore() {
      const state = saved.pop();
      if (!state) return;
      transform = state.transform;
      const { fillStyle, strokeStyle, lineWidth, lineCap, lineJoin, globalAlpha } = state;
      Object.assign(context, { fillStyle, strokeStyle, lineWidth, lineCap, lineJoin, globalAlpha });
    },
    setTransform(...next) {
      transform = next;
    },
    beginPath() {
      shapes = [];
      arcs = [];
    },
    moveTo(x, y) {
      shapes.push([x, y]);
    },
    lineTo(x, y) {
      shapes.at(-1)?.push(x, y);
    },
    closePath() {},
    rect(x, y, w, h) {
      shapes.push([x, y, w, h]);
    },
    clip() {
      clips.push({ transform, shapes: shapes.map(shape => shape.slice()) });
    },
    arc(x, y, r) {
      arcs.push([x, y, r]);
    },
    fill: () => paint('fill', context.fillStyle),
    stroke: () => paint('stroke', context.strokeStyle),
    clearRect() {
      cleared++;
    },
    fillRect: (x, y, w, h) => paint('fillRect', context.fillStyle, [[x, y, w, h]]),
  };
  return context;
}
