/**
 * Editing a drawing, with undo. All coordinates are in tenths of a unit.
 *
 * Strokes and drawings are never changed once made, only replaced. So each undo
 * step is a drawing that shares every stroke it didn't touch with its
 * neighbours, and `drawing()` can hand out the current one without copying it.
 */
import { LIMITS, MAX_WIDTH, MAX_X, MAX_Y, PAPERS, POINT_SIZE, UUID_V4, absolutePoints, isStroke, validateDrawing } from './format';
import type { Drawing, Paper, Stroke, Tool } from './format';
import { reachOf } from './hit';
import { MOST_RENDER_COST, renderCost } from './render';
import { SAMPLE_ID, distanceToSegment, storablePoints, storableStyle, toPts, widthAt } from './points';

/** x' = a·x + c·y + e, y' = b·x + d·y + f */
export interface Affine {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

export interface NewStroke {
  tool: Tool;
  colour: string;
  width: number;
  opacity: number;
  /** Flat and absolute: x, y, pressure, tilt. */
  points: number[];
  /** For the parts of one stroke: an id from `newGroup`. */
  group?: string;
}

/**
 * Operations return whether they changed the drawing. One that would break a
 * limit, leave the page or change nothing is refused: `drawing()` stays the same
 * object, and there is no undo step.
 */
export interface Session {
  /** Always valid; a new object after every change. Never change it. */
  drawing(): Drawing;
  /** Whether it differs from the drawing it was opened with. */
  readonly dirty: boolean;
  /** Whether the last operation was refused because it would break a limit. */
  readonly refusedByLimit: boolean;
  /** The new stroke's id, or null if it is refused. */
  addStroke(stroke: NewStroke): string | null;
  /** An id for `addStroke`, to add several strokes that are drawn as one. */
  newGroup(): string;
  eraseStrokes(ids: string[]): boolean;
  /**
   * Clears the ink within `radius` of the path (flat x, y) and splits the strokes
   * there. A stroke is cut right across wherever the path touches its ink. Its
   * pieces share a group, so that shading stays even where they overlap.
   */
  eraseArea(path: number[], radius: number): boolean;
  /** Refused, too, if the matrix isn't finite or would flatten the strokes. */
  transform(ids: string[], m: Affine): boolean;
  recolour(ids: string[], colour: string): boolean;
  /** Puts copies on top, moved by dx and dy, in groups of their own. Returns their ids. */
  duplicate(ids: string[], dx: number, dy: number): string[];
  setPaper(paper: Paper): boolean;
  undo(): boolean;
  redo(): boolean;
  readonly canUndo: boolean;
  readonly canRedo: boolean;
  /**
   * Makes every change until `commit` one undo step, for a gesture that changes
   * the drawing as it moves. Nothing can be undone or redone until it ends.
   */
  begin(): void;
  commit(): void;
  /** Ends the group as if it had never begun: redo is as it was, too. */
  rollback(): void;
}

/** When erasing, how finely a line is walked to find where it enters the path. */
const WALK = 10;
const COLOUR_ONLY = /^#[0-9a-f]{6}$/;
/** The JSON of a parent id, less that of null: room for one to be set on saving. */
const PARENT_BYTES = 34;

const encoder = new TextEncoder();
const jsonBytes = (value: unknown) => encoder.encode(JSON.stringify(value)).length;

/** Kept by stroke object, so that an operation measures only the strokes it makes. */
const strokeBytes = new WeakMap<Stroke, number>();

function bytesOf(stroke: Stroke): number {
  let bytes = strokeBytes.get(stroke);
  if (bytes === undefined) {
    bytes = jsonBytes(stroke);
    strokeBytes.set(stroke, bytes);
  }
  return bytes;
}

/** How long the drawing's JSON is, with room to set `parent`. */
function payloadBytes(drawing: Drawing): number {
  let bytes = jsonBytes({ ...drawing, strokes: [] }) + (drawing.parent === null ? PARENT_BYTES : 0);
  // One more for the comma
  for (const stroke of drawing.strokes) bytes += bytesOf(stroke) + 1;
  return bytes;
}

/**
 * Whether the drawing keeps to LIMITS, given that each of its strokes is valid, and
 * doesn't take too long to show.
 */
function fits(next: Drawing, before: Drawing): boolean {
  if (next.strokes.length > LIMITS.strokes) return false;
  let points = 0;
  for (const stroke of next.strokes) points += stroke.pts.length / POINT_SIZE;
  if (points > LIMITS.points) return false;
  // A drawing opened close to a limit, or over it, may still be made smaller
  const isAllowed = (measure: (drawing: Drawing) => number, most: number) => {
    const size = measure(next);
    return size <= most || size <= measure(before);
  };
  return isAllowed(payloadBytes, LIMITS.payloadBytes) && isAllowed(renderCost, MOST_RENDER_COST);
}

/**
 * What is left of a stroke once its points near the path are gone, as flat points
 * for each piece, or null if none are. A point goes if the path comes within
 * `radius` of the ink there, not of the point: the new ends are round, and would
 * otherwise grow back over what was erased. Where the path crosses between two
 * points, the line between them is cut at the edge: the ends of a straightened
 * line may be a page apart.
 */
function cut(stroke: Stroke, path: number[], radius: number): number[][] | null {
  const points = absolutePoints(stroke);
  const last = path.length - 2;
  const furthest = radius + reachOf(stroke).half;
  /** The parts of the path that could reach a box. A path of one point is one part. */
  const partsNear = (x0: number, y0: number, x1: number, y1: number): number[] => {
    const parts: number[] = [];
    for (let i = 0; i < Math.max(last, 1); i += 2) {
      const j = Math.min(i + 2, last);
      if (
        Math.max(path[i], path[j]) + furthest >= Math.min(x0, x1) &&
        Math.min(path[i], path[j]) - furthest <= Math.max(x0, x1) &&
        Math.max(path[i + 1], path[j + 1]) + furthest >= Math.min(y0, y1) &&
        Math.min(path[i + 1], path[j + 1]) - furthest <= Math.max(y0, y1)
      ) {
        parts.push(i);
      }
    }
    return parts;
  };
  const isErased = ([x, y, pressure, tilt]: number[], parts: number[]) => {
    const within = radius + widthAt(stroke, pressure, tilt) / 2;
    return parts.some(i => {
      const j = Math.min(i + 2, last);
      return distanceToSegment(x, y, path[i], path[i + 1], path[j], path[j + 1]) <= within;
    });
  };

  const pieces: number[][] = [];
  let piece: number[] = [];
  let changed = false;
  const endPiece = () => {
    if (piece.length > 0) pieces.push(piece);
    piece = [];
  };

  const step = Math.min(WALK, Math.max(1, radius / 2));
  let wasErased = false;
  for (let i = 0; i < points.length; i += POINT_SIZE) {
    const point = points.slice(i, i + POINT_SIZE);
    const [x, y] = point;
    if (i > 0) {
      const from = points.slice(i - POINT_SIZE, i);
      const parts = partsNear(from[0], from[1], x, y);
      const steps = parts.length > 0 ? Math.ceil(Math.hypot(x - from[0], y - from[1]) / step) : 0;
      /** The last point walked that was clear of the path, if not stored yet. */
      let clear: number[] | null = null;
      for (let n = 1; n < steps; n++) {
        // Rounded before it is tested, so that no stored point is in the path
        const at = from.map((value, k) => Math.round(value + ((point[k] - value) * n) / steps));
        const erased = isErased(at, parts);
        if (erased && !wasErased) {
          if (clear) piece.push(...clear);
          endPiece();
        } else if (!erased && wasErased) {
          piece.push(...at);
        }
        clear = erased || wasErased ? null : at;
        changed ||= erased;
        wasErased = erased;
      }
      const erased = isErased(point, parts);
      if (erased && !wasErased) {
        if (clear) piece.push(...clear);
        endPiece();
      }
      wasErased = erased;
    } else {
      wasErased = isErased(point, partsNear(x, y, x, y));
    }
    changed ||= wasErased;
    if (!wasErased) piece.push(...point);
  }
  endPiece();
  return changed ? pieces.map(storablePoints) : null;
}

export function openSession(drawing: Drawing, newId: () => string): Session {
  const read = validateDrawing(drawing);
  if (read.kind !== 'drawing') throw new TypeError('Not a valid drawing');

  const opened = read.drawing;
  let current = opened;
  const past: Drawing[] = [];
  let future: Drawing[] = [];
  /** Where the changes that `begin` started are to be undone to. */
  let batch: { current: Drawing; future: Drawing[] } | null = null;
  // Measures every stroke now, not when the first one is added
  payloadBytes(opened);

  /** Every id seen, also of strokes that only an undo would bring back. */
  const used = new Set(opened.strokes.flatMap(({ id, group }) => (group === undefined ? [id] : [id, group])));

  function freshId(): string {
    const id = newId().toLowerCase();
    if (used.has(id) || !UUID_V4.test(id)) throw new TypeError('newId must give a new UUID v4 each time');
    used.add(id);
    return id;
  }

  /** A stroke with only the fields it is given: no unknown ones, and no empty `group`. */
  function build(id: string, style: Omit<NewStroke, 'points'>, pts: number[]): Stroke {
    const { tool, colour, width, opacity, group } = style;
    return { id, tool, colour, width, opacity, pts, ...(group === undefined ? {} : { group }) };
  }

  /** Every operation clears it first. */
  let refusedByLimit = false;

  function change(next: Drawing): boolean {
    refusedByLimit = !fits(next, current);
    if (refusedByLimit) return false;
    // What a group passes through on the way can't be undone to, so it isn't kept
    if (!batch) past.push(current);
    future = [];
    current = next;
    return true;
  }

  const withStrokes = (strokes: Stroke[]): Drawing => ({ ...current, strokes });

  /** Replaces the strokes named with what `edit` makes of them. Null refuses it all. */
  function replace(ids: string[], edit: (stroke: Stroke) => Stroke | null): boolean {
    refusedByLimit = false;
    const wanted = new Set(ids);
    let changed = false;
    const strokes: Stroke[] = [];
    for (const stroke of current.strokes) {
      const next = wanted.has(stroke.id) ? edit(stroke) : stroke;
      if (!next) return false;
      changed ||= next !== stroke;
      strokes.push(next);
    }
    return changed && change(withStrokes(strokes));
  }

  /** The stroke's points moved, or null if one would leave the page. */
  function moved(stroke: Stroke, m: Affine): number[] | null {
    const points = absolutePoints(stroke);
    for (let i = 0; i < points.length; i += POINT_SIZE) {
      // Adding 0 turns -0 into 0
      const x = Math.round(m.a * points[i] + m.c * points[i + 1] + m.e) + 0;
      const y = Math.round(m.b * points[i] + m.d * points[i + 1] + m.f) + 0;
      if (!(x >= 0 && x <= MAX_X && y >= 0 && y <= MAX_Y)) return null;
      points[i] = x;
      points[i + 1] = y;
    }
    return points;
  }

  return {
    drawing: () => current,
    get refusedByLimit() {
      return refusedByLimit;
    },
    get dirty() {
      return current !== opened;
    },
    get canUndo() {
      return !batch && past.length > 0;
    },
    get canRedo() {
      return !batch && future.length > 0;
    },

    addStroke({ tool, colour, width, opacity, points, group }) {
      refusedByLimit = false;
      if (points.length === 0 || points.length % POINT_SIZE !== 0 || !points.every(Number.isFinite)) return null;
      const style = storableStyle(tool, { colour, width, opacity });
      if (!style) return null;
      const first = build(SAMPLE_ID, { tool, ...style, group: group?.toLowerCase() }, [0, 0, 0, 0]);
      if (!isStroke(first)) return null;
      const kept = storablePoints(points);
      if (kept.length / POINT_SIZE > LIMITS.pointsPerStroke || current.strokes.length >= LIMITS.strokes) {
        refusedByLimit = true;
        return null;
      }
      const stroke = build(freshId(), first, toPts(kept));
      return change(withStrokes([...current.strokes, stroke])) ? stroke.id : null;
    },

    newGroup: freshId,

    eraseStrokes(ids) {
      refusedByLimit = false;
      const wanted = new Set(ids);
      const strokes = current.strokes.filter(stroke => !wanted.has(stroke.id));
      return strokes.length < current.strokes.length && change(withStrokes(strokes));
    },

    eraseArea(path, radius) {
      refusedByLimit = false;
      if (path.length < 2 || path.length % 2 !== 0 || !path.every(Number.isFinite) || !(radius >= 0)) return false;
      let [minX, minY, maxX, maxY] = [Infinity, Infinity, -Infinity, -Infinity];
      for (let i = 0; i < path.length; i += 2) {
        minX = Math.min(minX, path[i]);
        maxX = Math.max(maxX, path[i]);
        minY = Math.min(minY, path[i + 1]);
        maxY = Math.max(maxY, path[i + 1]);
      }

      let changed = false;
      const strokes: Stroke[] = [];
      for (const stroke of current.strokes) {
        const reach = reachOf(stroke);
        const within = radius + reach.half;
        const missed =
          reach.maxX < minX - within || reach.minX > maxX + within ||
          reach.maxY < minY - within || reach.minY > maxY + within;
        const pieces = missed ? null : cut(stroke, path, radius);
        if (!pieces) {
          strokes.push(stroke);
          continue;
        }
        changed = true;
        if (pieces.some(piece => piece.length / POINT_SIZE > LIMITS.pointsPerStroke)) {
          refusedByLimit = true;
          return false;
        }
        const style = pieces.length > 0 ? { ...stroke, group: stroke.group ?? freshId() } : stroke;
        for (const piece of pieces) strokes.push(build(freshId(), style, toPts(piece)));
      }
      return changed && change(withStrokes(strokes));
    },

    transform(ids, m) {
      refusedByLimit = false;
      const scale = Math.sqrt(Math.abs(m.a * m.d - m.b * m.c));
      // Zero would flatten the strokes, which no later transform could undo
      if (!Object.values(m).every(Number.isFinite) || !(scale > 0 && scale < Infinity)) return false;
      return replace(ids, stroke => {
        const points = moved(stroke, m);
        if (!points) return null;
        const width = Math.min(MAX_WIDTH, Math.max(1, Math.round(stroke.width * scale)));
        const pts = toPts(points);
        if (width === stroke.width && pts.every((value, i) => value === stroke.pts[i])) return stroke;
        return build(stroke.id, { ...stroke, width }, pts);
      });
    },

    recolour(ids, colour) {
      refusedByLimit = false;
      const lower = colour.toLowerCase();
      if (!COLOUR_ONLY.test(lower)) return false;
      return replace(ids, stroke => (stroke.colour === lower ? stroke : { ...stroke, colour: lower }));
    },

    duplicate(ids, dx, dy) {
      const wanted = new Set(ids);
      const originals = current.strokes.filter(stroke => wanted.has(stroke.id));
      refusedByLimit = current.strokes.length + originals.length > LIMITS.strokes;
      if (originals.length === 0 || refusedByLimit) return [];
      // Rounded first, so that every point moves by the same amount
      const by: Affine = { a: 1, b: 0, c: 0, d: 1, e: Math.round(dx), f: Math.round(dy) };
      const copies: Stroke[] = [];
      const groups = new Map<string, string>();
      for (const stroke of originals) {
        const points = moved(stroke, by);
        if (!points) return [];
        const { group } = stroke;
        if (group !== undefined && !groups.has(group)) groups.set(group, freshId());
        const style = group === undefined ? stroke : { ...stroke, group: groups.get(group) };
        copies.push(build(freshId(), style, toPts(points)));
      }
      return change(withStrokes([...current.strokes, ...copies])) ? copies.map(copy => copy.id) : [];
    },

    setPaper(paper) {
      refusedByLimit = false;
      if (!PAPERS.includes(paper) || paper === current.page.paper) return false;
      return change({ ...current, page: { ...current.page, paper } });
    },

    undo() {
      if (batch || past.length === 0) return false;
      future.push(current);
      current = past.pop()!;
      return true;
    },

    redo() {
      if (batch || future.length === 0) return false;
      past.push(current);
      current = future.pop()!;
      return true;
    },

    begin() {
      if (batch) throw new Error('A group is already open');
      batch = { current, future };
    },

    commit() {
      if (!batch) return;
      if (current !== batch.current) past.push(batch.current);
      batch = null;
    },

    rollback() {
      if (!batch) return;
      ({ current, future } = batch);
      batch = null;
    },
  };
}
