/**
 * Turns what pens, fingers and mice do into changes to a drawing and to the view
 * of it. It touches no page and reads no clock: the caller passes on its pointer
 * events, with their times, and draws again when `onChange` says so.
 *
 * Pointers are in device pixels. Everything inside is in tenths of a unit, as
 * strokes are.
 */
import { LIMITS, MAX_PRESSURE, MAX_TILT, MAX_X, MAX_Y, PAGE_HEIGHT, PAGE_WIDTH, POINT_SIZE } from './format';
import type { Drawing, Stroke, Tool } from './format';
import { shapePoints, sharpen, straighten } from './geometry';
import type { ShapeKind } from './geometry';
import { reachOf, strokesInLasso, strokesNearSegment } from './hit';
import { SAMPLE_ID, storablePoints, storableStyle, toPts } from './points';
import type { ToolStyle } from './points';
import type { Box, View } from './render';
import type { Session } from './session';

export type ToolChoice = 'pen' | 'pencil' | 'shade' | 'eraser' | 'area-eraser' | 'lasso' | ShapeKind;

export type { ToolStyle } from './points';

export interface InkPointer {
  id: number;
  type: 'pen' | 'touch' | 'mouse';
  /** Device pixels, relative to the canvas. */
  x: number;
  y: number;
  /** 0 to 1, as Pointer Events report it. */
  pressure: number;
  /** Degrees, as Pointer Events report them. */
  tiltX: number;
  tiltY: number;
  /** 32 is a pen's eraser end, 2 its barrel button. */
  buttons: number;
  /** Milliseconds, from the event. */
  time: number;
}

/** Why something had no effect: the drawing is full, or it would have left the page. */
export type Refusal = 'limit' | 'page-edge';

export interface InputState {
  tool: ToolChoice;
  styles: Record<Tool, ToolStyle>;
  /** Whether one finger draws, and two pan and zoom. */
  fingerDraws: boolean;
  view: View;
  /** The ids of the strokes the lasso took. */
  selection: string[];
  /**
   * The stroke being drawn, which the drawing doesn't have yet. It is stored as
   * several if it has more points than one may.
   */
  preview: Stroke | null;
  /** Flat x, y in tenths of a unit, while lassoing. */
  lassoPath: number[];
  /** Flat x, y in device pixels, while erasing by area. It erases only on lifting. */
  eraserPath: number[];
  /** Whether a pointer is drawing, erasing, selecting or dragging, not only panning. */
  active: boolean;
  /** Why the last thing refused was, until the drawing next changes. */
  refusal: Refusal | null;
  /** How many there have been, to tell a second one for the same reason. */
  refusals: number;
}

export interface Input {
  /** Always the current state: the same object, with new values in it. Read only. */
  readonly state: InputState;
  setTool(tool: ToolChoice): void;
  /** Returns false, and changes nothing, if a stroke can't have this style. */
  setStyle(tool: Tool, style: ToolStyle): boolean;
  setFingerDraws(on: boolean): void;
  down(p: InkPointer): void;
  move(p: InkPointer): void;
  up(p: InkPointer): void;
  cancel(p: InkPointer): void;
  /**
   * Ends whatever is going on, keeping a stroke being drawn, and forgets every
   * pointer. Call it before saving when the app is locked or goes to the
   * background, as the pointers' lifting may never be seen.
   */
  reset(): void;
  /** At x, y in device pixels. Zooms about there, or pans by the deltas. */
  wheel(x: number, y: number, deltaX: number, deltaY: number, zoom: boolean): void;
  /**
   * Call it when the canvas has a new size, in device pixels, whether or not the
   * object given to `openInput` has it: this one is read from now on. What was in
   * the middle stays there. A canvas that had no size until now is fitted to the page.
   */
  resize(canvas: { width: number; height: number; pixelRatio?: number }): void;
  /** The whole width of the page, from its top. Like `zoomAt`, not during a gesture. */
  fit(): void;
  /** About x, y in device pixels. */
  zoomAt(x: number, y: number, factor: number): void;
  /** Ids that aren't in the drawing are left out. */
  setSelection(ids: string[]): void;
  clearSelection(): void;
  /** The box around the selection's ink, in units. A lasso drag from a corner resizes. */
  selectionBox(): Box | null;
  /**
   * About a place in tenths of a unit, such as the corner opposite the one being
   * dragged. For one undo step, put `session.begin()` and `commit()` around it.
   */
  resizeSelection(anchorX: number, anchorY: number, factor: number): boolean;
  /** In tenths of a unit. These five return false if nothing changed. */
  moveSelection(dx: number, dy: number): boolean;
  /** About the middle of the selection, and never down to a point. */
  scaleSelection(factor: number): boolean;
  recolourSelection(colour: string): boolean;
  /** Puts copies a little to one side, and selects them. */
  duplicateSelection(): boolean;
  deleteSelection(): boolean;
}

/** How long to pause at the end of a rough shape for it to snap clean. */
export const HOLD_TO_STRAIGHTEN_MS = 450;
/** How far both erasers reach, in tenths of a unit. */
export const ERASER_RADIUS = 100;

/**
 * How far a pausing pointer may stray, as a part of the canvas's width, and the
 * least that is, in device pixels. No hand is quite still, and how much it
 * trembles on the screen has nothing to do with the zoom.
 */
const HOLD_SHARE = 0.004;
const HOLD_LEAST = 3;
/** How many times that far a pointer has to go for a shape to turn back into what was drawn. */
const LEAVE_FACTOR = 3;
/** How long after a pen lifts a touch is still taken for a palm. */
const PALM_MS = 500;
/** The zoom, as a multiple of the scale at which the page fills the canvas's width. */
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 8;
/** How much of the canvas, each way, the page always covers. */
const KEEP_IN_VIEW = 0.1;
/** How far to put a copy from its original, in tenths of a unit. */
const COPY_OFFSET = 100;
/** How far from a corner of the selection a pointer takes hold of it, in CSS pixels. */
const CORNER_REACH = 22;
/** Within the box, the same as a part of its shorter side: the rest is for moving it. */
const CORNER_SHARE = 0.25;
/** How far below the page a stroke has to go to be more than a slip, in tenths of a unit. */
const OVERFLOW = 400;
const BARREL_BUTTON = 2;
const ERASER_END = 32;
const UNKNOWN_PRESSURE = 128;
const TENTHS = 10;

/** What a pointer is doing between coming down and lifting. */
interface Gesture {
  pointer: number;
  type: InkPointer['type'];
  /** `lifting` if this is the pointer's last position, when it reports no pressure. */
  move(p: InkPointer, lifting: boolean): void;
  /** Returns true if a limit kept it from having any effect. */
  end(): boolean;
  cancel(): void;
  preview?(): Stroke | null;
  /** Whether it is writing that went on below the page. */
  overflows?(): boolean;
}

const isPlaced = (p: InkPointer) => Number.isFinite(p.x) && Number.isFinite(p.y);
const isUsable = (view: View) => view.scale > 0 && [view.scale, view.dx, view.dy].every(Number.isFinite);

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

/**
 * `canvas` is read whenever it matters, so its size may change; `resize` also moves
 * the view to suit. `pixelRatio` is how many of its pixels make a CSS pixel.
 * `onRefused` is called when something the user did had no effect because the drawing
 * is full. `state.refusal` tells that too, and has other reasons. `onOverflow` is
 * called as a pointer lifts that wrote on below the page: the stroke ends at its edge.
 */
export function openInput(
  session: Session,
  view: View,
  canvas: { width: number; height: number; pixelRatio?: number },
  onChange: () => void,
  onRefused?: (reason: 'limit') => void,
  onOverflow?: (edge: 'bottom') => void
): Input {
  if (!isUsable(view)) view = { scale: 1, dx: 0, dy: 0 };
  let tool: ToolChoice = 'pen';
  let fingerDraws = false;
  let selection: string[] = [];
  let lassoPath: number[] = [];
  /** In tenths of a unit. */
  let eraserPath: number[] = [];
  /** The size the view was last made for. */
  let sized = { width: canvas.width, height: canvas.height };
  const styles: Record<Tool, ToolStyle> = {
    pen: { colour: '#1a1a1a', width: 30, opacity: 100 },
    pencil: { colour: '#1a1a1a', width: 30, opacity: 90 },
    shade: { colour: '#ffd54a', width: 200, opacity: 40 },
  };

  let gesture: Gesture | null = null;
  let penLiftedAt = -Infinity;
  /** The fingers that count, where they last were. A palm never gets in. */
  const touches = new Map<number, { x: number; y: number }>();

  const pageX = (p: { x: number }) => ((p.x - view.dx) / view.scale) * TENTHS;
  const pageY = (p: { y: number }) => ((p.y - view.dy) / view.scale) * TENTHS;

  // --- The view

  /** Keeps the same object if nothing changes, as when the canvas has no size yet. */
  function show(scale: number, dx: number, dy: number): void {
    if (!(canvas.width > 0 && canvas.height > 0)) return;
    const stay = (d: number, page: number, room: number) => {
      const least = Math.min(KEEP_IN_VIEW * room, page * scale);
      return clamp(d, least - page * scale, room - least);
    };
    const next = { scale, dx: stay(dx, PAGE_WIDTH, canvas.width), dy: stay(dy, PAGE_HEIGHT, canvas.height) };
    if (isUsable(next) && (next.scale !== view.scale || next.dx !== view.dx || next.dy !== view.dy)) view = next;
  }

  /** Zooms by `factor`, taking what was at `from` on the canvas to `to`. */
  function zoom(factor: number, from: { x: number; y: number }, to: { x: number; y: number }): void {
    const fit = canvas.width / PAGE_WIDTH;
    const scale = clamp(view.scale * factor, MIN_ZOOM * fit, MAX_ZOOM * fit);
    const by = scale / view.scale;
    show(scale, to.x - (from.x - view.dx) * by, to.y - (from.y - view.dy) * by);
  }

  /** The middle of the first two fingers, and how far apart they are. */
  function grip(): { x: number; y: number; spread: number } {
    const [a, b = a] = [...touches.values()];
    return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, spread: Math.hypot(b.x - a.x, b.y - a.y) };
  }

  // --- What was refused

  let refusal: { reason: Refusal; drawing: Drawing } | null = null;
  let refusals = 0;
  function refuse(reason: Refusal): void {
    refusals++;
    refusal = { reason, drawing: session.drawing() };
  }

  // --- The selection

  /** The drawing the selection was last checked against. */
  let checked = session.drawing();
  /** Without any strokes that an eraser or an undo has since taken away. */
  function selected(): string[] {
    if (checked !== session.drawing()) {
      checked = session.drawing();
      if (selection.length > 0) {
        const there = new Set(checked.strokes.map(stroke => stroke.id));
        if (!selection.every(id => there.has(id))) selection = selection.filter(id => there.has(id));
      }
    }
    return selection;
  }

  function selectedStrokes(): Stroke[] {
    const ids = new Set(selected());
    return ids.size === 0 ? [] : session.drawing().strokes.filter(stroke => ids.has(stroke.id));
  }

  /** The box around the strokes, or only around their points. */
  function boxAround(strokes: Stroke[], what: 'ink' | 'points') {
    const box = { x0: Infinity, y0: Infinity, x1: -Infinity, y1: -Infinity };
    for (const { minX, minY, maxX, maxY, half } of strokes.map(reachOf)) {
      const edge = what === 'ink' ? half : 0;
      box.x0 = Math.min(box.x0, minX - edge);
      box.y0 = Math.min(box.y0, minY - edge);
      box.x1 = Math.max(box.x1, maxX + edge);
      box.y1 = Math.max(box.y1, maxY + edge);
    }
    return box;
  }

  /** A gesture has a group open, which another change must not join. */
  function changeSelection(change: (ids: string[]) => boolean): boolean {
    const ids = selected();
    if (gesture || ids.length === 0) return false;
    leavesPage = false;
    if (change(ids)) {
      onChange();
      return true;
    }
    if (session.refusedByLimit) {
      refuse('limit');
      onChange();
      onRefused?.('limit');
    } else if (leavesPage) {
      refuse('page-edge');
      onChange();
    }
    return false;
  }

  /** Set by a change to the selection that the edge of the page prevented. */
  let leavesPage = false;

  /** Scales the points by `factor`, then moves them, and says whether they changed. */
  function transformSelection(ids: string[], factor: number, dx: number, dy: number): boolean {
    if (session.transform(ids, { a: factor, b: 0, c: 0, d: factor, e: dx, f: dy })) return true;
    const { x0, y0, x1, y1 } = boxAround(selectedStrokes(), 'points');
    leavesPage =
      Math.round(x0 * factor + dx) < 0 || Math.round(x1 * factor + dx) > MAX_X ||
      Math.round(y0 * factor + dy) < 0 || Math.round(y1 * factor + dy) > MAX_Y;
    return false;
  }

  /**
   * Under a tenth, every point would round to the same place. Dots have none to
   * lose: only their width changes.
   */
  function leastFactor(): number {
    const { x0, y0, x1, y1 } = boxAround(selectedStrokes(), 'points');
    const extent = Math.max(x1 - x0, y1 - y0);
    return extent > 0 ? 1 / extent : 0;
  }

  function resizeAbout(x: number, y: number, factor: number): boolean {
    if (!(factor > 0)) return false;
    return changeSelection(ids =>
      factor >= leastFactor() && transformSelection(ids, factor, x * (1 - factor), y * (1 - factor))
    );
  }

  /** Ends the gesture and keeps what it did. `lifted` unless something else than its pointer ended it. */
  function finish(lifted = false): void {
    const ending = gesture;
    gesture = null;
    const refused = ending?.end();
    // First, so that whoever is told of a change finds it
    if (refused) refuse('limit');
    onChange();
    if (refused) onRefused?.('limit');
    else if (lifted && ending?.overflows?.()) onOverflow?.('bottom');
  }

  /**
   * Stores a stroke as one undo step, or not at all. One with more points than a
   * stroke may have becomes several, each starting where the last one ends: a
   * long scrawl must not vanish as the pen lifts. Returns whether a limit
   * prevented it.
   */
  function store(inkTool: Tool, style: ToolStyle, points: number[]): boolean {
    const kept = storablePoints(points);
    const most = LIMITS.pointsPerStroke * POINT_SIZE;
    // So that shading has no darker spot at the joins
    const part = kept.length > most ? { ...style, group: session.newGroup() } : style;
    session.begin();
    for (let from = 0; from < kept.length; from += most - POINT_SIZE) {
      // What is left is only the point that the last piece ended with
      if (from > 0 && from === kept.length - POINT_SIZE) break;
      if (session.addStroke({ tool: inkTool, ...part, points: kept.slice(from, from + most) }) === null) {
        const refused = session.refusedByLimit;
        session.rollback();
        return refused;
      }
    }
    session.commit();
    return false;
  }

  // --- What a pointer can do

  /** A stroke that is worked out only when asked for, so once a frame at most. */
  function lazyPreview(inkTool: Tool, style: ToolStyle, points: () => number[]) {
    let shown: Stroke | null = null;
    return {
      changed: () => (shown = null),
      get(): Stroke | null {
        if (!shown) {
          const pts = toPts(storablePoints(points()));
          if (pts.length > 0) shown = { id: SAMPLE_ID, tool: inkTool, ...style, pts };
        }
        return shown;
      },
    };
  }

  function draw(p: InkPointer, inkTool: Tool): Gesture {
    const style = { ...styles[inkTool] };
    const points: number[] = [];
    /** Before the points are brought back onto the page. */
    let lowest = -Infinity;
    let clean: number[] | null = null;
    /**
     * Where on the canvas and since when the pointer has paused, how long
     * `points` was then, and whether the pause has been looked at.
     */
    let pause = { x: p.x, y: p.y, since: p.time, length: POINT_SIZE, tried: false };
    const preview = lazyPreview(inkTool, style, () => clean ?? points);

    const add = (at: InkPointer, lifting: boolean) => {
      const x = pageX(at);
      const y = pageY(at);
      lowest = Math.max(lowest, y);
      if (lifting && points.length > 0) {
        points.push(x, y, ...points.slice(-2));
      } else if (at.type === 'pen') {
        const pressure = Number.isFinite(at.pressure)
          ? clamp(Math.round(at.pressure * MAX_PRESSURE), 1, MAX_PRESSURE)
          : UNKNOWN_PRESSURE;
        const tilt = Math.hypot(at.tiltX, at.tiltY);
        points.push(x, y, pressure, Number.isFinite(tilt) ? Math.round(Math.min(MAX_TILT, tilt)) : 0);
      } else {
        points.push(x, y, UNKNOWN_PRESSURE, 0);
      }
    };
    add(p, false);

    return {
      pointer: p.id,
      type: p.type,
      move(at, lifting) {
        // Also while it has snapped: the pointer may only have rested at a corner
        add(at, lifting);
        const still = Math.max(HOLD_LEAST, HOLD_SHARE * canvas.width);
        const strayed = Math.hypot(at.x - pause.x, at.y - pause.y);
        if (clean && strayed <= LEAVE_FACTOR * still) return;
        clean = null;
        preview.changed();
        if (strayed > still) {
          pause = { x: at.x, y: at.y, since: at.time, length: points.length, tried: false };
        } else if (!pause.tried && at.time - pause.since >= HOLD_TO_STRAIGHTEN_MS) {
          pause.tried = true;
          // Without the trembling since, which would count as distance travelled
          const shape = straighten(points.slice(0, pause.length));
          if (shape) clean = shape.kind === 'rectangle' ? sharpen(shape.points) : shape.points;
        }
      },
      end: () => store(inkTool, style, clean ?? points),
      cancel() {},
      preview: preview.get,
      overflows: () => lowest > MAX_Y + OVERFLOW,
    };
  }

  /** Shapes are drawn with the pen. */
  function drawShape(p: InkPointer, kind: ShapeKind): Gesture {
    const style = { ...styles.pen };
    const [x0, y0] = [pageX(p), pageY(p)];
    let points: number[] = [];
    const preview = lazyPreview('pen', style, () => points);
    return {
      pointer: p.id,
      type: p.type,
      move(at) {
        const [x1, y1] = [pageX(at), pageY(at)];
        points = x0 === x1 && y0 === y1 ? [] : shapePoints(kind, x0, y0, x1, y1);
        if (kind === 'rectangle' || kind === 'arrow') points = sharpen(points);
        preview.changed();
      },
      end: () => store('pen', style, points),
      cancel() {},
      preview: preview.get,
    };
  }

  function erase(p: InkPointer): Gesture {
    let [x, y] = [pageX(p), pageY(p)];
    const pass = (toX: number, toY: number) => {
      session.eraseStrokes(strokesNearSegment(session.drawing(), x, y, toX, toY, ERASER_RADIUS));
      [x, y] = [toX, toY];
    };
    session.begin();
    pass(x, y);
    return {
      pointer: p.id,
      type: p.type,
      move: at => pass(pageX(at), pageY(at)),
      end() {
        session.commit();
        return false;
      },
      cancel: () => session.rollback(),
    };
  }

  /** Adds a position to a path, unless it is where the path already ends. */
  function extend(path: number[], p: InkPointer): number[] {
    const [x, y] = [pageX(p), pageY(p)];
    if (path.at(-2) !== x || path.at(-1) !== y) path.push(x, y);
    return path;
  }

  function eraseArea(p: InkPointer): Gesture {
    eraserPath = extend([], p);
    return {
      pointer: p.id,
      type: p.type,
      move: at => void extend(eraserPath, at),
      end() {
        const path = eraserPath;
        eraserPath = [];
        return !session.eraseArea(path, ERASER_RADIUS) && session.refusedByLimit;
      },
      cancel: () => void (eraserPath = []),
    };
  }

  function lasso(p: InkPointer): Gesture {
    selection = [];
    lassoPath = extend([], p);
    return {
      pointer: p.id,
      type: p.type,
      move: at => void extend(lassoPath, at),
      end() {
        selection = strokesInLasso(session.drawing(), lassoPath);
        lassoPath = [];
        return false;
      },
      cancel: () => void (lassoPath = []),
    };
  }

  /** Moves the strokes themselves as the pointer moves, in one undo step. */
  function dragSelection(p: InkPointer): Gesture {
    const ids = [...selected()];
    const [startX, startY] = [pageX(p), pageY(p)];
    const box = boxAround(selectedStrokes(), 'points');
    let [movedX, movedY] = [0, 0];
    /** Moving can make the numbers in the file longer. */
    let refused = false;
    session.begin();
    return {
      pointer: p.id,
      type: p.type,
      move(at) {
        // As far as the page's edges, where the strokes stop
        const dx = Math.round(clamp(pageX(at) - startX, -box.x0, MAX_X - box.x1));
        const dy = Math.round(clamp(pageY(at) - startY, -box.y0, MAX_Y - box.y1));
        // By whole tenths from the last place, so nothing is lost to rounding
        if (session.transform(ids, { a: 1, b: 0, c: 0, d: 1, e: dx - movedX, f: dy - movedY })) {
          [movedX, movedY] = [dx, dy];
        }
        refused = session.refusedByLimit;
      },
      end() {
        if (movedX === 0 && movedY === 0) session.rollback();
        else session.commit();
        return refused;
      },
      cancel: () => session.rollback(),
    };
  }

  /** The corner of the selection's box that the pointer takes hold of, if any, and the one opposite. */
  function cornerAt(p: InkPointer): { x: number; y: number; farX: number; farY: number } | null {
    const box = boxAround(selectedStrokes(), 'ink');
    const [x, y] = [pageX(p), pageY(p)];
    const inside = x >= box.x0 && x <= box.x1 && y >= box.y0 && y <= box.y1;
    const reach = Math.min(
      (CORNER_REACH * (canvas.pixelRatio ?? 1) * TENTHS) / view.scale,
      inside ? CORNER_SHARE * Math.min(box.x1 - box.x0, box.y1 - box.y0) : Infinity
    );
    const corner = { x: x < (box.x0 + box.x1) / 2 ? box.x0 : box.x1, y: y < (box.y0 + box.y1) / 2 ? box.y0 : box.y1 };
    if (!(Math.hypot(x - corner.x, y - corner.y) <= reach)) return null;
    return { ...corner, farX: box.x0 + box.x1 - corner.x, farY: box.y0 + box.y1 - corner.y };
  }

  /** Resizes the strokes as the pointer moves, about the opposite corner, in one undo step. */
  function dragCorner(p: InkPointer, { x, y, farX, farY }: { x: number; y: number; farX: number; farY: number }): Gesture {
    const ids = [...selected()];
    const [startX, startY] = [pageX(p), pageY(p)];
    const [armX, armY] = [x - farX, y - farY];
    const arm = armX * armX + armY * armY;
    // How far it can go before a point leaves the page, where it stops
    const points = boxAround(selectedStrokes(), 'points');
    let [least, most] = [leastFactor(), Infinity];
    for (const [far, page, ...ends] of [[farX, MAX_X, points.x0, points.x1], [farY, MAX_Y, points.y0, points.y1]]) {
      for (const end of ends) {
        if (end === far) continue;
        const [a, b] = [-far / (end - far), (page - far) / (end - far)];
        least = Math.max(least, Math.min(a, b));
        most = Math.min(most, Math.max(a, b));
      }
    }
    let factor = 1;
    let refused = false;
    const resize = (by: number) =>
      session.transform(ids, { a: by, b: 0, c: 0, d: by, e: farX * (1 - by), f: farY * (1 - by) });
    session.begin();
    return {
      pointer: p.id,
      type: p.type,
      move(at) {
        const along = ((pageX(at) - startX) * armX + (pageY(at) - startY) * armY) / arm;
        const next = clamp(1 + along, least, most);
        // From the strokes as they were, or each move would round what the last had rounded
        session.rollback();
        session.begin();
        resize(next);
        refused = session.refusedByLimit;
        if (refused) resize(factor);
        else factor = next;
      },
      end() {
        session.commit();
        return refused;
      },
      cancel: () => session.rollback(),
    };
  }

  function start(p: InkPointer): Gesture {
    if (p.type === 'pen' && p.buttons & (ERASER_END | BARREL_BUTTON)) return erase(p);
    switch (tool) {
      case 'pen':
      case 'pencil':
      case 'shade':
        return draw(p, tool);
      case 'eraser':
        return erase(p);
      case 'area-eraser':
        return eraseArea(p);
      case 'lasso': {
        const corner = cornerAt(p);
        if (corner) return dragCorner(p, corner);
        const { x0, y0, x1, y1 } = boxAround(selectedStrokes(), 'ink');
        const [x, y] = [pageX(p), pageY(p)];
        return x >= x0 && x <= x1 && y >= y0 && y <= y1 ? dragSelection(p) : lasso(p);
      }
      default:
        return drawShape(p, tool);
    }
  }

  function drop(): void {
    const dropped = gesture;
    gesture = null;
    dropped?.cancel();
  }

  // --- Pointers

  function touchDown(p: InkPointer): void {
    // A palm, if a pen is down or only just lifted; and a mouse isn't interrupted
    if (gesture && gesture.type !== 'touch') return;
    // Less than nothing if the clock has gone back: then there's no telling
    const since = p.time - penLiftedAt;
    if (since >= 0 && since < PALM_MS) return;
    touches.set(p.id, { x: p.x, y: p.y });
    if (gesture) drop();
    else if (fingerDraws && touches.size === 1) gesture = start(p);
    else return;
    onChange();
  }

  function touchMove(p: InkPointer): void {
    if (!touches.has(p.id)) return;
    const pans = touches.size >= (fingerDraws ? 2 : 1);
    const before = grip();
    touches.set(p.id, { x: p.x, y: p.y });
    if (!pans) return;
    const after = grip();
    const old = view;
    zoom(before.spread > 0 && after.spread > 0 ? after.spread / before.spread : 1, before, after);
    if (view !== old) onChange();
  }

  /** A pointer has gone, by lifting or by being cancelled. */
  function gone(p: InkPointer): void {
    touches.delete(p.id);
    if (p.type === 'pen') penLiftedAt = p.time;
  }

  return {
    state: {
      get tool() {
        return tool;
      },
      styles,
      get fingerDraws() {
        return fingerDraws;
      },
      get view() {
        return view;
      },
      get selection() {
        return selected();
      },
      get preview() {
        return gesture?.preview?.() ?? null;
      },
      get lassoPath() {
        return lassoPath;
      },
      get eraserPath() {
        return eraserPath.map((value, i) => (value / TENTHS) * view.scale + (i % 2 === 0 ? view.dx : view.dy));
      },
      get active() {
        return gesture !== null;
      },
      get refusal() {
        return refusal?.drawing === session.drawing() ? refusal.reason : null;
      },
      get refusals() {
        return refusals;
      },
    },

    setTool(next) {
      if (next === tool) return;
      tool = next;
      selection = [];
      onChange();
    },
    setStyle(which, style) {
      const kept = storableStyle(which, style);
      if (!kept) return false;
      styles[which] = kept;
      onChange();
      return true;
    },
    setFingerDraws(on) {
      if (on === fingerDraws) return;
      fingerDraws = on;
      onChange();
    },

    down(p) {
      if (!isPlaced(p)) return;
      if (p.type === 'touch') {
        touchDown(p);
        return;
      }
      if (p.type === 'pen') {
        // A pen whose lifting was never seen, or whatever a palm began just before
        if (gesture?.type === 'pen') finish();
        else drop();
        touches.clear();
      } else if (gesture || (p.buttons !== 0 && !(p.buttons & 1))) {
        return;
      }
      gesture = start(p);
      onChange();
    },

    move(p) {
      if (!isPlaced(p)) return;
      if (gesture?.pointer === p.id) {
        if (p.type !== 'touch' && p.buttons === 0) {
          // It lifted unseen, and now only hovers: here is not where it lifted
          gone(p);
          finish(true);
          return;
        }
        if (touches.has(p.id)) touches.set(p.id, { x: p.x, y: p.y });
        gesture.move(p, false);
        onChange();
      } else if (p.type === 'touch') {
        touchMove(p);
      }
    },

    up(p) {
      gone(p);
      if (gesture?.pointer !== p.id) return;
      if (isPlaced(p)) gesture.move(p, true);
      finish(true);
    },

    cancel(p) {
      gone(p);
      if (gesture?.pointer !== p.id) return;
      drop();
      onChange();
    },

    reset() {
      touches.clear();
      if (gesture) finish();
    },

    wheel(x, y, deltaX, deltaY, isZoom) {
      // The page must not move under a stroke
      if (gesture) return;
      const old = view;
      // A mouse's wheel turns in large steps and a trackpad's pinch in small ones
      if (isZoom) zoom(Math.exp(-clamp(deltaY, -25, 25) / 100), { x, y }, { x, y });
      else show(view.scale, view.dx - deltaX, view.dy - deltaY);
      if (view !== old) onChange();
    },

    resize(next) {
      const old = view;
      const before = sized;
      canvas = next;
      if (!(next.width > 0 && next.height > 0)) return;
      sized = { width: next.width, height: next.height };
      if (before.width > 0 && before.height > 0) {
        zoom(1, { x: before.width / 2, y: before.height / 2 }, { x: next.width / 2, y: next.height / 2 });
      } else {
        show(next.width / PAGE_WIDTH, 0, 0);
      }
      if (view !== old) onChange();
    },
    fit() {
      if (gesture) return;
      const old = view;
      show(canvas.width / PAGE_WIDTH, 0, 0);
      if (view !== old) onChange();
    },
    zoomAt(x, y, factor) {
      if (gesture || !(factor > 0 && factor < Infinity)) return;
      const old = view;
      zoom(factor, { x, y }, { x, y });
      if (view !== old) onChange();
    },

    setSelection(ids) {
      const there = new Set(session.drawing().strokes.map(stroke => stroke.id));
      const next = ids.filter(id => there.has(id));
      const now = selected();
      if (next.length === now.length && next.every((id, i) => id === now[i])) return;
      selection = next;
      onChange();
    },
    clearSelection() {
      if (selected().length === 0) return;
      selection = [];
      onChange();
    },
    selectionBox() {
      const strokes = selectedStrokes();
      if (strokes.length === 0) return null;
      const { x0, y0, x1, y1 } = boxAround(strokes, 'ink');
      return { x: x0 / TENTHS, y: y0 / TENTHS, w: (x1 - x0) / TENTHS, h: (y1 - y0) / TENTHS };
    },
    resizeSelection: resizeAbout,

    moveSelection: (dx, dy) => changeSelection(ids => transformSelection(ids, 1, dx, dy)),

    scaleSelection(factor) {
      const { x0, y0, x1, y1 } = boxAround(selectedStrokes(), 'ink');
      return resizeAbout((x0 + x1) / 2, (y0 + y1) / 2, factor);
    },

    recolourSelection: colour => changeSelection(ids => session.recolour(ids, colour)),

    duplicateSelection: () =>
      changeSelection(ids => {
        // Down and to the right, or whichever way there is room
        for (const [x, y] of [[1, 1], [-1, 1], [1, -1], [-1, -1]]) {
          const copies = session.duplicate(ids, x * COPY_OFFSET, y * COPY_OFFSET);
          if (copies.length > 0) {
            selection = copies;
            return true;
          }
          if (session.refusedByLimit) return false;
        }
        // The strokes are there, and there is room for them in the file
        leavesPage = true;
        return false;
      }),

    deleteSelection: () =>
      changeSelection(ids => {
        selection = [];
        return session.eraseStrokes(ids);
      }),
  };
}
