/**
 * The shapes strokes make. All coordinates are in tenths of a unit. "Flat
 * points" are four numbers a point: x, y, pressure, tilt, with every position
 * absolute.
 */
import { MAX_X, MAX_Y, POINT_SIZE, absolutePoints } from './format';
import type { Stroke } from './format';
import { distanceToSegment, widthAt } from './points';

export { widthAt } from './points';

/** A point on a stroke's centre line, and the full width there. Not rounded. */
export interface Sample {
  x: number;
  y: number;
  w: number;
}

export type ShapeKind = 'line' | 'arrow' | 'rectangle' | 'ellipse';

/** How far an arc's corners may leave its sides from the true circle. */
const ARC_TOLERANCE = 0.25;

/** One sample for each stored position: points in the same place count as the widest. */
function storedSamples(stroke: Stroke): Sample[] {
  const points = absolutePoints(stroke);
  const samples: Sample[] = [];
  for (let i = 0; i < points.length; i += POINT_SIZE) {
    const sample = { x: points[i], y: points[i + 1], w: widthAt(stroke, points[i + 2], points[i + 3]) };
    const last = samples.at(-1);
    if (last && last.x === sample.x && last.y === sample.y) last.w = Math.max(last.w, sample.w);
    else samples.push(sample);
  }
  return samples;
}

interface XY {
  x: number;
  y: number;
}

/** The spline needs a point beyond each end: the next one mirrored in the end. */
const mirror = <T extends XY>(end: T, next: XY): T => ({ ...end, x: 2 * end.x - next.x, y: 2 * end.y - next.y });
const gap = (a: XY, b: XY) => Math.sqrt(Math.hypot(b.x - a.x, b.y - a.y));

/** The spline from p1 to p2 as a Bézier curve, and how many straight pieces it takes. */
function segment(p0: XY, p1: XY, p2: XY, p3: XY) {
  const [before, during, after] = [gap(p0, p1), gap(p1, p2), gap(p2, p3)];
  // Its two control points, from the spline's tangents at either end
  const control = (axis: 'x' | 'y'): [number, number] => {
    const slope = (p2[axis] - p1[axis]) / during;
    const start = (p1[axis] - p0[axis]) / before - (p2[axis] - p0[axis]) / (before + during) + slope;
    const end = slope - (p3[axis] - p1[axis]) / (during + after) + (p3[axis] - p2[axis]) / after;
    return [p1[axis] + (start * during) / 3, p2[axis] - (end * during) / 3];
  };
  const [x1, x2] = control('x');
  const [y1, y2] = control('y');

  // A Bézier strays from `steps` chords, equal in time, by at most 1.5 times
  // its longest leg over steps squared
  const leg = Math.max(
    Math.hypot(x1 - p1.x, y1 - p1.y),
    Math.hypot(x2 - x1, y2 - y1),
    Math.hypot(p2.x - x2, p2.y - y2)
  );
  return { x1, y1, x2, y2, steps: Math.ceil(Math.sqrt(1.5 * leg)) };
}

/** Calls `visit` for each part of the spline between two points. */
function eachSegment(points: Sample[], visit: (from: Sample, to: Sample, curve: ReturnType<typeof segment>) => void): void {
  for (let i = 1; i < points.length; i++) {
    const p1 = points[i - 1];
    const p2 = points[i];
    visit(p1, p2, segment(points[i - 2] ?? mirror(p1, p2), p1, p2, points[i + 1] ?? mirror(p2, p1)));
  }
}

/** Kept by stroke, which is never changed. */
const pieces = new WeakMap<Stroke, number>();

/**
 * About how many pieces of curve a stroke's outline has to go round, without making it.
 * Its round ends and joins count by their corners, two of which take as long as a piece:
 * a wide stroke that shakes in one place is nearly all joins.
 */
export function strokePieces(stroke: Stroke): number {
  let count = pieces.get(stroke);
  if (count === undefined) {
    const points = storedSamples(stroke);
    const arc = ({ w }: Sample, angle: number) => angle / arcStep(w / 2) / 2;
    let heading: number | null = null;
    count = 1 + arc(points[0], Math.PI) + arc(points[points.length - 1], Math.PI);
    eachSegment(points, (from, to, { steps }) => {
      count! += steps;
      const next = Math.atan2(to.y - from.y, to.x - from.x);
      const turn = heading === null ? 0 : Math.abs(next - heading);
      count! += arc(from, Math.min(turn, 2 * Math.PI - turn));
      heading = next;
    });
    pieces.set(stroke, count);
  }
  return count;
}

/** Over this, a stroke is cut into fewer pieces, and loses some smoothness. */
const MOST_PIECES = 500_000;
/** No segment takes more: the longest leg is little over the page's diagonal. */
const MOST_STEPS = 200;

/**
 * The curve a stroke is drawn along: a centripetal Catmull-Rom spline through
 * its points, as samples whose straight joins stay within a tenth of a unit of
 * the curve, or nearly so in a stroke that would take over MOST_PIECES. How many depends on the bend a segment could have, not its length: a
 * valid drawing can hold thousands of segments as long as the page. The width
 * changes evenly between points.
 *
 * The spline needs a point beyond each end: the second point mirrored in the
 * first, and likewise at the other end. That makes two points a straight line.
 */
export function centreLine(stroke: Stroke): Sample[] {
  const points = storedSamples(stroke);
  if (points.length === 1) return points;

  let scale = 1;
  if (points.length * MOST_STEPS > MOST_PIECES) scale = Math.min(1, MOST_PIECES / strokePieces(stroke));
  const samples = [points[0]];

  eachSegment(points, (p1, p2, { x1, y1, x2, y2, steps: wanted }) => {
    const steps = Math.ceil(wanted * scale);
    for (let n = 1; n < steps; n++) {
      const t = n / steps;
      const s = 1 - t;
      const [b0, b1, b2, b3] = [s * s * s, 3 * s * s * t, 3 * s * t * t, t * t * t];
      samples.push({
        x: b0 * p1.x + b1 * x1 + b2 * x2 + b3 * p2.x,
        y: b0 * p1.y + b1 * y1 + b2 * y2 + b3 * p2.y,
        w: p1.w + (p2.w - p1.w) * t,
      });
    }
    samples.push(p2);
  });
  return samples;
}

/** The angle between the corners of a many-sided circle of this radius. */
function arcStep(radius: number): number {
  return Math.min(Math.PI / 8, 2 * Math.acos(1 - ARC_TOLERANCE / Math.max(radius, ARC_TOLERANCE)));
}

/** Adds the points of an arc, with both its ends. */
function pushArc(out: number[], { x, y, w }: Sample, from: number, sweep: number): void {
  const steps = Math.max(1, Math.ceil(Math.abs(sweep) / arcStep(w / 2)));
  for (let n = 0; n <= steps; n++) {
    const angle = from + (sweep * n) / steps;
    out.push(x + (w / 2) * Math.cos(angle), y + (w / 2) * Math.sin(angle));
  }
}

/**
 * The edge of a stroke as one closed polygon (flat x, y), with round caps and
 * joins. Fill it with the non-zero rule, a canvas's default.
 *
 * It runs up one side of the samples and back down the other. At a turn too
 * sharp for its width, the outer side follows an arc and the inner side goes
 * through the sample itself. The polygon is then a chain of boxes and wedges that
 * all wind the same way, so where the stroke overlaps itself the turns add up
 * and never cancel out into a hole.
 */
export function outline(samples: Sample[]): number[] {
  const line = samples.filter((s, i) => i === 0 || s.x !== samples[i - 1].x || s.y !== samples[i - 1].y);
  if (line.length === 0) return [];

  const ahead: number[] = [];
  if (line.length === 1) {
    // The way every other outline winds, or two filled together would cancel out
    pushArc(ahead, line[0], 0, -2 * Math.PI);
    // The last point is the first again
    return ahead.slice(0, -2);
  }

  const back: number[] = [];
  const right = Math.PI / 2;
  const heading = (i: number) => Math.atan2(line[i + 1].y - line[i].y, line[i + 1].x - line[i].x);
  const length = (i: number) => Math.hypot(line[i + 1].x - line[i].x, line[i + 1].y - line[i].y);

  let angle = heading(0);
  let from = length(0);
  pushArc(ahead, line[0], angle - right, -Math.PI);
  for (let i = 1; i < line.length - 1; i++) {
    const sample = line[i];
    const next = heading(i);
    const to = length(i);
    let turn = next - angle;
    if (turn > Math.PI) turn -= 2 * Math.PI;
    if (turn < -Math.PI) turn += 2 * Math.PI;

    if ((sample.w / 2) * Math.tan(Math.abs(turn) / 2) <= Math.min(from, to) / 2) {
      const middle = angle + turn / 2;
      const dx = (sample.w / 2) * Math.sin(middle);
      const dy = (sample.w / 2) * Math.cos(middle);
      ahead.push(sample.x - dx, sample.y + dy);
      back.push(sample.x + dx, sample.y - dy);
    } else {
      const [inner, outer, side] = turn > 0 ? [ahead, back, right] : [back, ahead, -right];
      pushArc(outer, sample, angle - side, turn);
      const radius = sample.w / 2;
      inner.push(
        sample.x + radius * Math.cos(angle + side), sample.y + radius * Math.sin(angle + side),
        sample.x, sample.y,
        sample.x + radius * Math.cos(next + side), sample.y + radius * Math.sin(next + side)
      );
    }
    angle = next;
    from = to;
  }
  pushArc(ahead, line[line.length - 1], angle + right, -Math.PI);
  for (let i = back.length - 2; i >= 0; i -= 2) ahead.push(back[i], back[i + 1]);
  return ahead;
}

const ARROW_ANGLE = (25 * Math.PI) / 180;
const ELLIPSE_POINTS = 64;

/**
 * A shape between two corners, or from one end to the other, as flat points:
 * whole tenths, on the page, at pressure 128 and tilt 0. An arrow points at the
 * second end. Rectangles and arrows need `sharpen` before they are stored.
 */
export function shapePoints(kind: ShapeKind, x0: number, y0: number, x1: number, y1: number): number[] {
  const points: number[] = [];
  const add = (x: number, y: number) => {
    points.push(
      Math.min(MAX_X, Math.max(0, Math.round(x))) + 0,
      Math.min(MAX_Y, Math.max(0, Math.round(y))) + 0,
      128,
      0
    );
  };

  switch (kind) {
    case 'line':
      add(x0, y0);
      add(x1, y1);
      break;
    case 'arrow': {
      const head = Math.min(300, Math.max(60, 0.12 * Math.hypot(x1 - x0, y1 - y0)));
      const back = Math.atan2(y0 - y1, x0 - x1);
      add(x1, y1);
      add(x0, y0);
      for (const angle of [back - ARROW_ANGLE, back + ARROW_ANGLE]) {
        add(x1, y1);
        add(x1 + head * Math.cos(angle), y1 + head * Math.sin(angle));
      }
      break;
    }
    case 'rectangle':
      add(x0, y0);
      add(x1, y0);
      add(x1, y1);
      add(x0, y1);
      add(x0, y0);
      break;
    case 'ellipse':
      for (let i = 0; i <= ELLIPSE_POINTS; i++) {
        const angle = (2 * Math.PI * (i % ELLIPSE_POINTS)) / ELLIPSE_POINTS;
        add((x0 + x1) / 2 + ((x1 - x0) / 2) * Math.cos(angle), (y0 + y1) / 2 + ((y1 - y0) / 2) * Math.sin(angle));
      }
      break;
  }
  return points;
}

/**
 * Where `sharpen` adds points, in tenths from a corner: the first holds the
 * curve to the corner, and the second corrects the side's direction, which the
 * first can only give roughly in whole tenths.
 */
const SHARPEN_AT = [1, 100];

/**
 * Adds points beside each corner, on its sides. A stroke is drawn as a smooth
 * curve through its points, and the format has no mark for a corner, so without
 * these a rectangle's sides would bulge. For shapes with straight sides only.
 */
export function sharpen(points: number[]): number[] {
  const sharp: number[] = [];
  const last = points.length - POINT_SIZE;
  for (let i = 0; i <= last; i += POINT_SIZE) {
    const beside = (j: number, offsets: number[]) => {
      const [dx, dy] = [points[j] - points[i], points[j + 1] - points[i + 1]];
      const side = Math.hypot(dx, dy);
      for (const offset of offsets) {
        if (offset * 2 >= side) continue;
        sharp.push(
          points[i] + Math.round((dx * offset) / side),
          points[i + 1] + Math.round((dy * offset) / side),
          points[i + 2],
          points[i + 3]
        );
      }
    };
    const isCorner = i > 0 && i < last;
    if (isCorner) beside(i - POINT_SIZE, [...SHARPEN_AT].reverse());
    sharp.push(...points.slice(i, i + POINT_SIZE));
    if (isCorner) beside(i + POINT_SIZE, SHARPEN_AT);
  }
  return sharp;
}

/** Strokes shorter than this never straighten. */
const MIN_STRAIGHTEN = 100;
/** How far from the chord a line's points may be, as a part of its length. */
const LINE_TOLERANCE = 0.04;
/** How far apart a closed shape's ends may be, as a part of its box's diagonal. */
const CLOSED_TOLERANCE = 0.15;
/** How far from a closed shape's edge its points may be, as a part of the diagonal. */
const SHAPE_TOLERANCE = 0.08;
/**
 * The same, as a part of the box's shorter side. In a flat box everything is near
 * the edge, and one pass there and back would do for an ellipse.
 */
const FLAT_TOLERANCE = 0.25;
/**
 * The distance travelled, as a multiple of the clean shape's length. Shading goes
 * back and forth over it, so it is far longer.
 */
const MIN_TRAVEL = 0.7;
const MAX_TRAVEL = 1.5;
/**
 * Travel is measured between points at least this far apart, as a part of the
 * chord or the diagonal. A slow hand trembles, and point to point its line would
 * be many times as long.
 */
const TREMOR = 0.04;

/** The distance travelled along flat points, passing over those within `least` of the last. */
function travel(points: number[], least: number): number {
  const last = points.length - POINT_SIZE;
  let [x, y, total] = [points[0], points[1], 0];
  for (let i = POINT_SIZE; i <= last; i += POINT_SIZE) {
    const step = Math.hypot(points[i] - x, points[i + 1] - y);
    // The end always counts
    if (step < least && i < last) continue;
    total += step;
    [x, y] = [points[i], points[i + 1]];
  }
  return total;
}

/**
 * The clean shape a rough stroke was meant to be, or null. Flat points in and out.
 *
 * A line is judged by the length from end to end, so a tight spiral, which is
 * long but goes nowhere, isn't one. A closed stroke is
 * compared with the rectangle and the ellipse that fill its box, by the furthest
 * it strays from each, along its sides as well as at its points. Shading, which
 * goes back and forth, is neither.
 *
 * The result has the mean pressure and tilt of the stroke, to look as heavy.
 */
export function straighten(
  points: number[]
): { kind: 'line' | 'rectangle' | 'ellipse'; points: number[] } | null {
  const last = points.length - POINT_SIZE;
  let [minX, minY, maxX, maxY] = [Infinity, Infinity, -Infinity, -Infinity];
  let [pressure, tilt] = [0, 0];
  for (let i = 0; i <= last; i += POINT_SIZE) {
    const [x, y] = [points[i], points[i + 1]];
    minX = Math.min(minX, x);
    maxX = Math.max(maxX, x);
    minY = Math.min(minY, y);
    maxY = Math.max(maxY, y);
    pressure += points[i + 2];
    tilt += points[i + 3];
  }
  if (last < POINT_SIZE || travel(points, 0) < MIN_STRAIGHTEN) return null;

  const make = (kind: 'line' | 'rectangle' | 'ellipse', ...ends: [number, number, number, number]) => {
    const count = points.length / POINT_SIZE;
    const clean = shapePoints(kind, ...ends);
    for (let i = 0; i < clean.length; i += POINT_SIZE) {
      clean[i + 2] = Math.round(pressure / count);
      clean[i + 3] = Math.round(tilt / count);
    }
    return { kind, points: clean };
  };

  const [x0, y0, x1, y1] = [points[0], points[1], points[last], points[last + 1]];
  const chord = Math.hypot(x1 - x0, y1 - y0);
  let furthest = 0;
  for (let i = 0; i <= last; i += POINT_SIZE) {
    furthest = Math.max(furthest, distanceToSegment(points[i], points[i + 1], x0, y0, x1, y1));
  }
  if (furthest <= LINE_TOLERANCE * chord && travel(points, TREMOR * chord) <= MAX_TRAVEL * chord) {
    return make('line', x0, y0, x1, y1);
  }

  const diagonal = Math.hypot(maxX - minX, maxY - minY);
  if (chord > CLOSED_TOLERANCE * diagonal) return null;

  const travelled = travel(points, TREMOR * diagonal);
  /** How far the stroke strays from the shape, or Infinity if it isn't as long. */
  const strays = (kind: 'rectangle' | 'ellipse'): number => {
    const edge = shapePoints(kind, minX, minY, maxX, maxY);
    let around = 0;
    for (let k = POINT_SIZE; k < edge.length; k += POINT_SIZE) {
      around += Math.hypot(edge[k] - edge[k - POINT_SIZE], edge[k + 1] - edge[k - POINT_SIZE + 1]);
    }
    if (travelled < MIN_TRAVEL * around || travelled > MAX_TRAVEL * around) return Infinity;
    let most = 0;
    for (let i = POINT_SIZE; i <= last; i += POINT_SIZE) {
      const [fromX, fromY] = [points[i - POINT_SIZE], points[i - POINT_SIZE + 1]];
      const [dx, dy] = [points[i] - fromX, points[i + 1] - fromY];
      const steps = Math.max(1, Math.ceil((32 * Math.hypot(dx, dy)) / diagonal));
      for (let n = 0; n <= steps; n++) {
        let least = Infinity;
        for (let k = POINT_SIZE; k < edge.length; k += POINT_SIZE) {
          least = Math.min(
            least,
            distanceToSegment(
              fromX + (dx * n) / steps, fromY + (dy * n) / steps,
              edge[k - POINT_SIZE], edge[k - POINT_SIZE + 1], edge[k], edge[k + 1]
            )
          );
        }
        most = Math.max(most, least);
      }
    }
    return most;
  };
  const rectangle = strays('rectangle');
  const ellipse = strays('ellipse');
  const allowed = Math.min(SHAPE_TOLERANCE * diagonal, FLAT_TOLERANCE * Math.min(maxX - minX, maxY - minY));
  if (Math.min(rectangle, ellipse) > allowed) return null;
  return make(ellipse <= rectangle ? 'ellipse' : 'rectangle', minX, minY, maxX, maxY);
}
