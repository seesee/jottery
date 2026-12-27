/** Finding strokes by where they are. All coordinates are in tenths of a unit. */
import { POINT_SIZE, absolutePoints } from './format';
import type { Drawing, Stroke } from './format';
import { distanceToSegment, widthAt } from './points';

interface Reach {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
  /** Half the greatest width the stroke has anywhere, and at least half its own. */
  half: number;
}

/**
 * Kept by stroke object, so that a pointer move over thousands of strokes is one
 * comparison each. It holds because strokes are never changed, only replaced.
 */
const reaches = new WeakMap<Stroke, Reach>();

/** The box around a stroke's points, without its width. */
export function reachOf(stroke: Stroke): Reach {
  const known = reaches.get(stroke);
  if (known) return known;

  const { pts } = stroke;
  const reach: Reach = { minX: Infinity, minY: Infinity, maxX: -Infinity, maxY: -Infinity, half: 0 };
  let width = stroke.width;
  let x = 0;
  let y = 0;
  for (let i = 0; i < pts.length; i += POINT_SIZE) {
    x += pts[i];
    y += pts[i + 1];
    reach.minX = Math.min(reach.minX, x);
    reach.minY = Math.min(reach.minY, y);
    reach.maxX = Math.max(reach.maxX, x);
    reach.maxY = Math.max(reach.maxY, y);
    width = Math.max(width, widthAt(stroke, pts[i + 2], pts[i + 3]));
  }
  reach.half = width / 2;
  reaches.set(stroke, reach);
  return reach;
}

/** Includes half the stroke's width: the greatest it has, where tilt widens it. */
export function strokeBounds(stroke: Stroke): { x: number; y: number; w: number; h: number } {
  const { minX, minY, maxX, maxY, half } = reachOf(stroke);
  return { x: minX - half, y: minY - half, w: maxX - minX + 2 * half, h: maxY - minY + 2 * half };
}

/** The distance between two segments: 0 if they cross, else from one of the ends. */
function segmentDistance(
  ax: number, ay: number, bx: number, by: number,
  cx: number, cy: number, dx: number, dy: number
): number {
  const side = (px: number, py: number, qx: number, qy: number, rx: number, ry: number) =>
    Math.sign((qx - px) * (ry - py) - (qy - py) * (rx - px));
  if (
    side(ax, ay, bx, by, cx, cy) * side(ax, ay, bx, by, dx, dy) < 0 &&
    side(cx, cy, dx, dy, ax, ay) * side(cx, cy, dx, dy, bx, by) < 0
  ) {
    return 0;
  }
  return Math.min(
    distanceToSegment(ax, ay, cx, cy, dx, dy),
    distanceToSegment(bx, by, cx, cy, dx, dy),
    distanceToSegment(cx, cy, ax, ay, bx, by),
    distanceToSegment(dx, dy, ax, ay, bx, by)
  );
}

/**
 * The strokes whose ink comes within `radius` of the segment, in drawing order.
 * A pointer that moves fast skips over thin strokes, so an eraser asks about the
 * segment it moved along.
 */
export function strokesNearSegment(
  drawing: Drawing,
  x0: number, y0: number, x1: number, y1: number,
  radius: number
): string[] {
  const near = (stroke: Stroke): boolean => {
    const { minX, minY, maxX, maxY, half } = reachOf(stroke);
    const within = radius + half;
    if (
      Math.max(x0, x1) < minX - within || Math.min(x0, x1) > maxX + within ||
      Math.max(y0, y1) < minY - within || Math.min(y0, y1) > maxY + within
    ) {
      return false;
    }
    const { pts } = stroke;
    let [x, y] = pts;
    if (distanceToSegment(x, y, x0, y0, x1, y1) <= within) return true;
    for (let i = POINT_SIZE; i < pts.length; i += POINT_SIZE) {
      const nextX = x + pts[i];
      const nextY = y + pts[i + 1];
      if (segmentDistance(x, y, nextX, nextY, x0, y0, x1, y1) <= within) return true;
      x = nextX;
      y = nextY;
    }
    return false;
  };
  return drawing.strokes.filter(near).map(stroke => stroke.id);
}

/** The strokes whose ink comes within `radius` of a point, in drawing order. */
export function strokesNear(drawing: Drawing, x: number, y: number, radius: number): string[] {
  return strokesNearSegment(drawing, x, y, x, y, radius);
}

/** Even-odd rule. */
function isInside(polygon: number[], x: number, y: number): boolean {
  let inside = false;
  for (let i = 0, j = polygon.length - 2; i < polygon.length; j = i, i += 2) {
    const [xi, yi, xj, yj] = [polygon[i], polygon[i + 1], polygon[j], polygon[j + 1]];
    if (yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi) + xi) inside = !inside;
  }
  return inside;
}

/** The strokes with at least half their points inside the polygon (flat x, y). */
export function strokesInLasso(drawing: Drawing, polygon: number[]): string[] {
  if (polygon.length < 6) return [];
  let [minX, minY, maxX, maxY] = [Infinity, Infinity, -Infinity, -Infinity];
  for (let i = 0; i < polygon.length; i += 2) {
    minX = Math.min(minX, polygon[i]);
    maxX = Math.max(maxX, polygon[i]);
    minY = Math.min(minY, polygon[i + 1]);
    maxY = Math.max(maxY, polygon[i + 1]);
  }

  const isIn = (stroke: Stroke): boolean => {
    const reach = reachOf(stroke);
    if (reach.maxX < minX || reach.minX > maxX || reach.maxY < minY || reach.minY > maxY) return false;
    const points = absolutePoints(stroke);
    let inside = 0;
    for (let i = 0; i < points.length; i += POINT_SIZE) {
      if (isInside(polygon, points[i], points[i + 1])) inside++;
    }
    return inside * 2 >= points.length / POINT_SIZE;
  };
  return drawing.strokes.filter(isIn).map(stroke => stroke.id);
}
