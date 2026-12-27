/**
 * What a drawing is: its types, its limits, and the check that decides whether
 * a value read from a file is one. docs/ink-format.md describes the format.
 *
 * Everything here may be handed hostile input. Anything outside the limits is
 * "not a drawing", never an error.
 */

export const INK_CHUNK = 'joIK';
/** The latest version known here: the chunk's first byte, and `v` in its JSON. */
export const INK_VERSION = 1;
/** The page, in units. */
export const PAGE_WIDTH = 1000;
export const PAGE_HEIGHT = 1414;

export const LIMITS = {
  /** The JSON, decompressed. */
  payloadBytes: 8 * 1024 * 1024,
  strokes: 20_000,
  pointsPerStroke: 20_000,
  /** In the whole drawing. The payload limit binds too. */
  points: 500_000,
};

/**
 * How deep objects and lists may nest, counting the drawing itself. Without a
 * limit, a file could be a drawing or not depending on the reader's stack.
 */
const MAX_DEPTH = 64;

/** Numbers per point in `pts`: x, y, pressure, tilt. */
export const POINT_SIZE = 4;
/** Coordinates are in tenths of a unit. */
export const MAX_X = PAGE_WIDTH * 10;
export const MAX_Y = PAGE_HEIGHT * 10;
export const MAX_PRESSURE = 255;
export const MAX_TILT = 90;
export const MAX_WIDTH = 2000;

export const PAPERS = ['plain', 'ruled', 'grid', 'dots'] as const;
const TOOLS = ['pen', 'pencil', 'shade'] as const;

export type Paper = (typeof PAPERS)[number];
export type Tool = (typeof TOOLS)[number];

export interface Stroke {
  /** UUID v4, in lower case, used once in a drawing. */
  id: string;
  tool: Tool;
  /** `#rrggbb`, in lower case. */
  colour: string;
  /** Nominal width in tenths of a unit, 1 to 2000. */
  width: number;
  /** Per cent, 1 to 100. */
  opacity: number;
  /**
   * Four numbers a point: x and y in tenths of a unit from the top left,
   * pressure 0 to 255 (128 if not known), tilt 0 (upright) to 90 degrees. The
   * first point's x and y are absolute; every later point's are the change from
   * the point before.
   */
  pts: number[];
  /**
   * A UUID, in lower case, shared by strokes that were drawn as one: the pieces
   * the eraser left, or the parts of one too long to store whole. See
   * "Rendering" in docs/ink-format.md. A stroke without it stands alone.
   */
  group?: string;
  /**
   * Fields this version doesn't know are kept on save, unless `pts` changes:
   * then drop them, as one may describe the old points.
   */
  [unknown: string]: unknown;
}

export interface Drawing {
  v: 1;
  page: { w: 1000; h: 1414; paper: Paper; [unknown: string]: unknown };
  /** In drawing order. */
  strokes: Stroke[];
  /** The id of the attachment this was edited from, in lower case. */
  parent: string | null;
  [unknown: string]: unknown;
}

/** Compression, passed in so that this directory needs no library. */
export interface InkCodec {
  /** Compresses to a zlib stream. */
  deflate(data: Uint8Array): Uint8Array;
  /**
   * Decompresses a zlib stream. Returns null if it is corrupt or holds more
   * than `maxBytes`, and must stop decompressing at that point.
   */
  inflate(data: Uint8Array, maxBytes: number): Uint8Array | null;
}

export type InkRead =
  | { kind: 'drawing'; drawing: Drawing }
  /** Made by a later version: show the picture, don't offer editing. */
  | { kind: 'newer'; v: number }
  /** A plain picture, or anything malformed. */
  | { kind: 'none' };

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const COLOUR = /^#[0-9a-f]{6}$/;

/** Names that could reach a prototype if the drawing were merged or assigned. */
const UNSAFE_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

type JsonObject = Record<string, unknown>;

function isObject(value: unknown): value is JsonObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isIntegerIn(value: unknown, min: number, max: number): value is number {
  return Number.isSafeInteger(value) && (value as number) >= min && (value as number) <= max;
}

function matches(value: unknown, pattern: RegExp): boolean {
  return typeof value === 'string' && pattern.test(value);
}

function isPage(value: unknown): boolean {
  return (
    isObject(value) &&
    value.w === PAGE_WIDTH &&
    value.h === PAGE_HEIGHT &&
    (PAPERS as readonly unknown[]).includes(value.paper)
  );
}

function arePoints(value: unknown): value is number[] {
  if (!Array.isArray(value) || value.length === 0 || value.length % POINT_SIZE !== 0) return false;
  if (value.length / POINT_SIZE > LIMITS.pointsPerStroke) return false;

  let x = 0;
  let y = 0;
  for (let i = 0; i < value.length; i += POINT_SIZE) {
    if (!Number.isSafeInteger(value[i]) || !Number.isSafeInteger(value[i + 1])) return false;
    x += value[i];
    y += value[i + 1];
    if (x < 0 || x > MAX_X || y < 0 || y > MAX_Y) return false;
    if (!isIntegerIn(value[i + 2], 0, MAX_PRESSURE) || !isIntegerIn(value[i + 3], 0, MAX_TILT)) return false;
  }
  return true;
}

export function isStroke(value: unknown): value is Stroke {
  return (
    isObject(value) &&
    matches(value.id, UUID_V4) &&
    (TOOLS as readonly unknown[]).includes(value.tool) &&
    matches(value.colour, COLOUR) &&
    isIntegerIn(value.width, 1, MAX_WIDTH) &&
    isIntegerIn(value.opacity, 1, 100) &&
    arePoints(value.pts) &&
    (value.group === undefined || matches(value.group, UUID))
  );
}

/** Copies own keys only, without the unsafe ones. Throws if nested too deep. */
function safeCopy(value: unknown, depth = 1): unknown {
  if (typeof value !== 'object' || value === null) return value;
  if (depth > MAX_DEPTH) throw new RangeError('Nested too deep');
  if (Array.isArray(value)) return value.map(item => safeCopy(item, depth + 1));

  const copy: JsonObject = {};
  for (const [key, item] of Object.entries(value)) {
    if (!UNSAFE_KEYS.has(key)) copy[key] = safeCopy(item, depth + 1);
  }
  return copy;
}

/**
 * Decides what a parsed payload is. The drawing returned is a copy, with its ids
 * in lower case: their case has no meaning, and writers write lower case.
 */
export function validateDrawing(value: unknown): InkRead {
  if (!isObject(value) || !isIntegerIn(value.v, 1, Number.MAX_SAFE_INTEGER)) return { kind: 'none' };
  if (value.v > INK_VERSION) return { kind: 'newer', v: value.v };

  if (!isPage(value.page)) return { kind: 'none' };
  if (value.parent !== null && !matches(value.parent, UUID)) return { kind: 'none' };
  if (!Array.isArray(value.strokes) || value.strokes.length > LIMITS.strokes) return { kind: 'none' };

  const ids = new Set<string>();
  let points = 0;
  for (const stroke of value.strokes as unknown[]) {
    if (!isStroke(stroke)) return { kind: 'none' };
    points += stroke.pts.length / POINT_SIZE;
    if (points > LIMITS.points) return { kind: 'none' };
    ids.add(stroke.id.toLowerCase());
  }

  if (ids.size !== value.strokes.length) return { kind: 'none' };

  let drawing: Drawing;
  try {
    drawing = safeCopy(value) as Drawing;
  } catch {
    return { kind: 'none' };
  }
  drawing.parent = drawing.parent?.toLowerCase() ?? null;
  for (const stroke of drawing.strokes) {
    stroke.id = stroke.id.toLowerCase();
    if (stroke.group !== undefined) stroke.group = stroke.group.toLowerCase();
  }
  return { kind: 'drawing', drawing };
}

export function newDrawing(paper: Paper, parent: string | null): Drawing {
  return { v: INK_VERSION, page: { w: PAGE_WIDTH, h: PAGE_HEIGHT, paper }, strokes: [], parent };
}

/** A stroke's points with the deltas undone, still four numbers a point. */
export function absolutePoints(stroke: Stroke): number[] {
  const points = stroke.pts.slice();
  for (let i = POINT_SIZE; i < points.length; i += POINT_SIZE) {
    points[i] += points[i - POINT_SIZE];
    points[i + 1] += points[i + 1 - POINT_SIZE];
  }
  return points;
}

/** A hint that a file may be a drawing. Only its chunk makes it one. */
export function isInkFilename(name: string): boolean {
  return /\.ink\.png$/i.test(name);
}
