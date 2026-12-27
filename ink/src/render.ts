/**
 * Drawing a drawing. The rules are in docs/ink-format.md, under "Rendering":
 * change them there too, as every client's pictures must look the same.
 *
 * Paths are in units, and the view's transform makes them device pixels.
 */
import { MAX_PRESSURE, PAGE_HEIGHT, PAGE_WIDTH, POINT_SIZE } from './format';
import type { Drawing, Paper, Stroke } from './format';
import { centreLine, outline, strokePieces } from './geometry';
import { strokeBounds } from './hit';
import { SAMPLE_ID } from './points';

/** The part of CanvasRenderingContext2D the engine uses. */
export interface Context2D {
  save(): void;
  restore(): void;
  setTransform(a: number, b: number, c: number, d: number, e: number, f: number): void;
  beginPath(): void;
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  closePath(): void;
  arc(x: number, y: number, r: number, a0: number, a1: number): void;
  rect(x: number, y: number, w: number, h: number): void;
  clip(): void;
  fill(): void;
  stroke(): void;
  fillRect(x: number, y: number, w: number, h: number): void;
  clearRect(x: number, y: number, w: number, h: number): void;
  fillStyle: string;
  strokeStyle: string;
  lineWidth: number;
  lineCap: 'butt' | 'round' | 'square';
  lineJoin: 'bevel' | 'miter' | 'round';
  globalAlpha: number;
}

/** Device pixels = units × scale + d. */
export interface View {
  scale: number;
  dx: number;
  dy: number;
}

/** In units. */
export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

export const PAPER_COLOUR = '#ffffff';
export const RULE_COLOUR = '#c9d4e3';

/** Between lines, and between dots. */
const RULE_GAP = 40;
const FIRST_RULE = 80;
const LINE_WIDTH = 1;
const DOT_RADIUS = 1.2;
/** Around the ink in an exported picture. */
const MARGIN = 24;
/** What an empty drawing shows: a strip across the top of the page. */
const EMPTY_BOX: Box = { x: 0, y: 0, w: PAGE_WIDTH, h: 300 };
/** Strokes are in tenths of a unit. */
const TENTHS = 10;

function useView(ctx: Context2D, view: View): void {
  ctx.setTransform(view.scale, 0, 0, view.scale, view.dx, view.dy);
}

/** Lets nothing be drawn outside the page until the caller's `restore()`. Call it after `save()`. */
export function clipToPage(ctx: Context2D, view: View): void {
  useView(ctx, view);
  ctx.beginPath();
  ctx.rect(0, 0, PAGE_WIDTH, PAGE_HEIGHT);
  ctx.clip();
}

/** The multiples of the gap from `first` that are on the page. */
function rules(first: number, end: number): number[] {
  const at: number[] = [];
  for (let value = first; value < end; value += RULE_GAP) at.push(value);
  return at;
}

/** The paper of the part of the page inside `box`. */
export function renderPaper(ctx: Context2D, paper: Paper, box: Box, view: View): void {
  const left = Math.max(0, box.x);
  const top = Math.max(0, box.y);
  const right = Math.min(PAGE_WIDTH, box.x + box.w);
  const bottom = Math.min(PAGE_HEIGHT, box.y + box.h);
  if (left >= right || top >= bottom) return;

  ctx.save();
  useView(ctx, view);
  ctx.globalAlpha = 1;
  ctx.fillStyle = PAPER_COLOUR;
  ctx.fillRect(left, top, right - left, bottom - top);
  ctx.fillStyle = RULE_COLOUR;

  // Lines are filled, not stroked, so that they can be cut off at the box
  const from = (at: number, start: number) => Math.max(start, at - LINE_WIDTH / 2);
  const to = (at: number, end: number) => Math.min(end, at + LINE_WIDTH / 2);
  if (paper === 'ruled' || paper === 'grid') {
    for (const y of rules(paper === 'ruled' ? FIRST_RULE : RULE_GAP, PAGE_HEIGHT)) {
      const height = to(y, bottom) - from(y, top);
      if (height > 0) ctx.fillRect(left, from(y, top), right - left, height);
    }
  }
  if (paper === 'grid') {
    for (const x of rules(RULE_GAP, PAGE_WIDTH)) {
      const width = to(x, right) - from(x, left);
      if (width > 0) ctx.fillRect(from(x, left), top, width, bottom - top);
    }
  }
  if (paper === 'dots') {
    ctx.beginPath();
    for (const y of rules(RULE_GAP, PAGE_HEIGHT)) {
      if (y - DOT_RADIUS < top || y + DOT_RADIUS > bottom) continue;
      for (const x of rules(RULE_GAP, PAGE_WIDTH)) {
        if (x - DOT_RADIUS < left || x + DOT_RADIUS > right) continue;
        // Or a line would join it to the dot before
        ctx.moveTo(x + DOT_RADIUS, y);
        ctx.arc(x, y, DOT_RADIUS, 0, 2 * Math.PI);
      }
    }
    ctx.fill();
  }
  ctx.restore();
}

/**
 * Strokes that are filled as one shape, in the place of the first: the shade
 * strokes of a group, as long as they look alike. Every other stroke is alone.
 */
function fillsOf(strokes: Stroke[]): Stroke[][] {
  const fills: Stroke[][] = [];
  const shared = new Map<string, Stroke[]>();
  for (const stroke of strokes) {
    const { tool, group, colour, opacity } = stroke;
    const key = tool === 'shade' && group !== undefined ? `${group} ${colour} ${opacity}` : null;
    const fill = key === null ? undefined : shared.get(key);
    if (fill) {
      fill.push(stroke);
      continue;
    }
    const first = [stroke];
    fills.push(first);
    if (key !== null) shared.set(key, first);
  }
  return fills;
}

const isShade = (stroke: Stroke) => stroke.tool === 'shade';

/** How many pieces filled as one take twice as long as they would apart. */
const SLOW_FILL = 83_000;

/**
 * About how long a drawing takes to show, in pieces of curve, without working out any
 * outline. A shape that crosses itself takes a canvas time by the square of its size, so
 * each fill counts for more the larger it is.
 */
export function renderCost(drawing: Drawing): number {
  let cost = 0;
  for (const fill of [...fillsOf(drawing.strokes.filter(isShade)), ...drawing.strokes.filter(s => !isShade(s)).map(s => [s])]) {
    const pieces = fill.reduce((sum, stroke) => sum + strokePieces(stroke), 0);
    cost += pieces * (1 + pieces / SLOW_FILL);
  }
  return cost;
}

/**
 * The most a drawing may cost and still be edited. The limits of the format bound a file,
 * not what it unfolds to: one of a kilobyte can take seconds a frame. One over this is
 * shown by its pixels. It was measured: such a drawing opens within a second on a laptop.
 */
export const MOST_RENDER_COST = 3_000_000;

/** The box around a stroke's curve, in tenths. Kept, as strokes are never changed. */
const curves = new WeakMap<Stroke, Box>();

function curveBounds(stroke: Stroke): Box {
  let box = curves.get(stroke);
  if (!box) {
    let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity];
    for (const { x, y, w } of centreLine(stroke)) {
      x0 = Math.min(x0, x - w / 2);
      y0 = Math.min(y0, y - w / 2);
      x1 = Math.max(x1, x + w / 2);
      y1 = Math.max(y1, y + w / 2);
    }
    box = { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
    curves.set(stroke, box);
  }
  return box;
}

/**
 * How many numbers a generation of outlines may hold: at eight bytes each, 32 MB.
 * Two are kept, so what is drawn often stays, and an endless undo history can't
 * fill the memory of a phone.
 */
const MOST_KEPT = 4_000_000;
let recent = new WeakMap<Stroke, Float64Array>();
let earlier = new WeakMap<Stroke, Float64Array>();
let kept = 0;

/**
 * A stroke's outline as flat x, y in units. Kept by stroke, which is never changed:
 * working them all out again takes longer than a frame, and panning needs them in
 * every one.
 */
function edgeOf(stroke: Stroke): Float64Array {
  const known = recent.get(stroke);
  if (known) return known;
  let edge = earlier.get(stroke);
  if (!edge) {
    edge = new Float64Array(outline(centreLine(stroke)));
    for (let i = 0; i < edge.length; i++) edge[i] /= TENTHS;
  }
  // One in progress is another object each frame
  if (stroke.id === SAMPLE_ID) return edge;
  if (kept > MOST_KEPT) {
    earlier = recent;
    recent = new WeakMap();
    kept = 0;
  }
  recent.set(stroke, edge);
  kept += edge.length;
  return edge;
}

/** Whether any of the stroke's ink could be in the box, which is in units. */
function reaches(stroke: Stroke, clip: Box): boolean {
  const meets = ({ x, y, w, h }: Box) =>
    x <= (clip.x + clip.w) * TENTHS && x + w >= clip.x * TENTHS && y <= (clip.y + clip.h) * TENTHS && y + h >= clip.y * TENTHS;
  // The curve can swing outside its points, but takes longer to measure
  return meets(strokeBounds(stroke)) || meets(curveBounds(stroke));
}

/** The mean pressure of all the points of the pencil strokes in each group. */
function groupPressures(strokes: Stroke[]): Map<string, number> {
  const sums = new Map<string, { pressure: number; points: number }>();
  for (const { tool, group, pts } of strokes) {
    if (tool !== 'pencil' || group === undefined) continue;
    const sum = sums.get(group) ?? { pressure: 0, points: 0 };
    sum.pressure += totalPressure(pts);
    sum.points += pts.length / POINT_SIZE;
    sums.set(group, sum);
  }
  return new Map([...sums].map(([group, { pressure, points }]) => [group, pressure / points]));
}

function totalPressure(pts: number[]): number {
  let pressure = 0;
  for (let i = 2; i < pts.length; i += POINT_SIZE) pressure += pts[i];
  return pressure;
}

/**
 * Shade strokes, then pen and pencil, each in the order given. A stroke is one
 * filled shape, so it is even where it crosses itself, and a second one over it
 * darkens it. Shade strokes of one group count as one stroke here.
 *
 * Give it every stroke of a group at once: a group's shading is one fill, and its
 * pencil strokes share a tone.
 *
 * With `clip`, in units, it passes over what lies wholly outside it. It doesn't cut
 * anything off there.
 */
export function renderStrokes(ctx: Context2D, strokes: Stroke[], view: View, clip?: Box): void {
  const pressures = groupPressures(strokes);
  const alphaOf = ({ tool, group, opacity, pts }: Stroke): number => {
    if (tool !== 'pencil') return opacity / 100;
    const shared = group === undefined ? undefined : pressures.get(group);
    const mean = shared ?? (totalPressure(pts) * POINT_SIZE) / pts.length;
    return (opacity / 100) * (0.55 + (0.45 * mean) / MAX_PRESSURE);
  };

  ctx.save();
  useView(ctx, view);
  for (const fill of [...fillsOf(strokes.filter(isShade)), ...fillsOf(strokes.filter(s => !isShade(s)))]) {
    if (clip && !fill.some(stroke => reaches(stroke, clip))) continue;
    ctx.globalAlpha = alphaOf(fill[0]);
    ctx.fillStyle = fill[0].colour;
    ctx.beginPath();
    for (const stroke of fill) {
      const edge = edgeOf(stroke);
      ctx.moveTo(edge[0], edge[1]);
      for (let i = 2; i < edge.length; i += 2) ctx.lineTo(edge[i], edge[i + 1]);
      ctx.closePath();
    }
    ctx.fill();
  }
  ctx.restore();
}

export function renderDrawing(ctx: Context2D, drawing: Drawing, box: Box, view: View): void {
  renderPaper(ctx, drawing.page.paper, box, view);
  renderStrokes(ctx, drawing.strokes, view);
}

/** The ink and a margin around it, as far as the page goes. Measures every stroke. */
export function inkBox(drawing: Drawing): Box {
  if (drawing.strokes.length === 0) return { ...EMPTY_BOX };

  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity];
  const include = (x0: number, y0: number, x1: number, y1: number) => {
    left = Math.min(left, x0);
    top = Math.min(top, y0);
    right = Math.max(right, x1);
    bottom = Math.max(bottom, y1);
  };
  for (const stroke of drawing.strokes) {
    const { x, y, w, h } = strokeBounds(stroke);
    include(x, y, x + w, y + h);
    // The curve can swing outside its points where they are far apart
    for (const at of centreLine(stroke)) include(at.x - at.w / 2, at.y - at.w / 2, at.x + at.w / 2, at.y + at.w / 2);
  }
  const x = Math.max(0, left / TENTHS - MARGIN);
  const y = Math.max(0, top / TENTHS - MARGIN);
  return {
    x,
    y,
    w: Math.min(PAGE_WIDTH, right / TENTHS + MARGIN) - x,
    h: Math.min(PAGE_HEIGHT, bottom / TENTHS + MARGIN) - y,
  };
}
