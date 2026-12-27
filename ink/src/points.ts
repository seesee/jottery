/**
 * What the engine's modules share about points. "Flat points" are four numbers
 * a point (x, y, pressure, tilt) with every position absolute, as
 * `absolutePoints` gives them.
 */
import { MAX_PRESSURE, MAX_TILT, MAX_X, MAX_Y, POINT_SIZE, isStroke } from './format';
import type { Stroke, Tool } from './format';

/** The nearest whole number from 0 to `max`. Adding 0 turns -0 into 0. */
function whole(value: number, max: number): number {
  return Math.min(max, Math.max(0, Math.round(value))) + 0;
}

/**
 * Flat points as they can be stored: whole numbers, on the page, and none in the
 * same place as the one before. A pen that presses harder without moving
 * reports such points; the firmest is the one kept, or a dot would be as faint
 * as the pen's first touch.
 */
export function storablePoints(points: number[]): number[] {
  const kept: number[] = [];
  for (let i = 0; i < points.length; i += POINT_SIZE) {
    const x = whole(points[i], MAX_X);
    const y = whole(points[i + 1], MAX_Y);
    const pressure = whole(points[i + 2], MAX_PRESSURE);
    const tilt = whole(points[i + 3], MAX_TILT);
    const last = kept.length - POINT_SIZE;
    if (last < 0 || kept[last] !== x || kept[last + 1] !== y) {
      kept.push(x, y, pressure, tilt);
    } else if (pressure > kept[last + 2]) {
      kept[last + 2] = pressure;
      kept[last + 3] = tilt;
    }
  }
  return kept;
}

/** The reverse of `absolutePoints`: flat points as a stroke's `pts`. */
export function toPts(points: number[]): number[] {
  const pts = points.slice();
  for (let i = pts.length - POINT_SIZE; i >= POINT_SIZE; i -= POINT_SIZE) {
    pts[i] -= pts[i - POINT_SIZE];
    pts[i + 1] -= pts[i + 1 - POINT_SIZE];
  }
  return pts;
}

/** Any valid id, for a stroke that is not in a drawing. */
export const SAMPLE_ID = '00000000-0000-4000-8000-000000000000';

/** How a stroke looks: width in tenths of a unit, opacity in per cent. */
export interface ToolStyle {
  colour: string;
  width: number;
  opacity: number;
}

/** The style as it can be stored, or null if it is out of range. */
export function storableStyle(tool: Tool, { colour, width, opacity }: ToolStyle): ToolStyle | null {
  const style = { colour: colour.toLowerCase(), width: Math.round(width), opacity: Math.round(opacity) };
  return isStroke({ id: SAMPLE_ID, tool, ...style, pts: [0, 0, 0, 0] }) ? style : null;
}

/** The width a stroke is drawn at a point, in the units of `stroke.width`. */
export function widthAt(stroke: Pick<Stroke, 'tool' | 'width'>, pressure: number, tilt: number): number {
  switch (stroke.tool) {
    case 'pen':
      return stroke.width * (0.35 + (0.65 * pressure) / MAX_PRESSURE);
    case 'pencil':
      return stroke.width * 0.6 * (1 + tilt / MAX_TILT);
    case 'shade':
      return stroke.width * (1 + tilt / MAX_TILT);
  }
}

export function distanceToSegment(
  px: number, py: number,
  x0: number, y0: number, x1: number, y1: number
): number {
  const dx = x1 - x0;
  const dy = y1 - y0;
  const square = dx * dx + dy * dy;
  const t = square === 0 ? 0 : Math.min(1, Math.max(0, ((px - x0) * dx + (py - y0) * dy) / square));
  return Math.hypot(px - x0 - t * dx, py - y0 - t * dy);
}
