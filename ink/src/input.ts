/**
 * Turns what pens, fingers and mice do into changes to a drawing and to the view
 * of it. It touches no page and reads no clock: the caller passes on its pointer
 * events, with their times, and draws again when `onChange` says so.
 *
 * Pointers are in device pixels. Everything inside is in tenths of a unit, as
 * strokes are.
 */
import { MAX_PRESSURE, MAX_TILT, MAX_X, MAX_Y, PAGE_HEIGHT, PAGE_WIDTH } from './format';
import type { Stroke, Tool } from './format';
import { shapePoints, sharpen, straighten } from './geometry';
import type { ShapeKind } from './geometry';
import { reachOf, strokeBounds, strokesInLasso, strokesNearSegment } from './hit';
import { storablePoints, toPts } from './points';
import type { View } from './render';
import type { Session } from './session';

export type ToolChoice = 'pen' | 'pencil' | 'shade' | 'eraser' | 'area-eraser' | 'lasso' | ShapeKind;

/** As a stroke has them: width in tenths of a unit, opacity in per cent. */
export interface ToolStyle {
  colour: string;
  width: number;
  opacity: number;
}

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

export interface InputState {
  tool: ToolChoice;
  styles: Record<Tool, ToolStyle>;
  /** Whether one finger draws, and two pan and zoom. */
  fingerDraws: boolean;
  view: View;
  /** The ids of the strokes the lasso took. */
  selection: string[];
  /** The stroke being drawn, which the drawing doesn't have yet. */
  preview: Stroke | null;
  /** Flat x, y in tenths of a unit, while lassoing. */
  lassoPath: number[];
}

export interface Input {
  /** Always the current state: the same object, with new values in it. Read only. */
  readonly state: InputState;
  setTool(tool: ToolChoice): void;
  setStyle(tool: Tool, style: ToolStyle): void;
  setFingerDraws(on: boolean): void;
  down(p: InkPointer): void;
  move(p: InkPointer): void;
  up(p: InkPointer): void;
  cancel(p: InkPointer): void;
  /** At x, y in device pixels. Zooms about there, or pans by the deltas. */
  wheel(x: number, y: number, deltaX: number, deltaY: number, zoom: boolean): void;
  /** In tenths of a unit. These five return false if nothing changed. */
  moveSelection(dx: number, dy: number): boolean;
  /** About the middle of the selection. */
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

/** A pointer that moves less than this, in tenths of a unit, is pausing. */
const HOLD_DISTANCE = 6;
/** How long after a pen lifts a touch is still taken for a palm. */
const PALM_MS = 500;
/** The zoom, as a multiple of the scale at which the page fills the canvas's width. */
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 8;
/** How much of the canvas, each way, the page always covers. */
const KEEP_IN_VIEW = 0.1;
/** How far to put a copy from its original, in tenths of a unit. */
const COPY_OFFSET = 100;
const BARREL_BUTTON = 2;
const ERASER_END = 32;
const UNKNOWN_PRESSURE = 128;
const TENTHS = 10;
/** The preview is not in the drawing, so its id only has to be a valid one. */
const PREVIEW_ID = '00000000-0000-4000-8000-000000000000';

/** What a pointer is doing between coming down and lifting. */
interface Gesture {
  pointer: number;
  type: InkPointer['type'];
  /** `lifting` if this is the pointer's last position, when it reports no pressure. */
  move(p: InkPointer, lifting: boolean): void;
  end(): void;
  cancel(): void;
  preview?(): Stroke | null;
}

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

export function openInput(
  session: Session,
  view: View,
  canvas: { width: number; height: number },
  onChange: () => void
): Input {
  let tool: ToolChoice = 'pen';
  let fingerDraws = false;
  let selection: string[] = [];
  let lassoPath: number[] = [];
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

  function show(scale: number, dx: number, dy: number): void {
    const stay = (d: number, page: number, room: number) => {
      const least = Math.min(KEEP_IN_VIEW * room, page * scale);
      return clamp(d, least - page * scale, room - least);
    };
    view = { scale, dx: stay(dx, PAGE_WIDTH, canvas.width), dy: stay(dy, PAGE_HEIGHT, canvas.height) };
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

  function selectionBox(): { x0: number; y0: number; x1: number; y1: number } {
    const box = { x0: Infinity, y0: Infinity, x1: -Infinity, y1: -Infinity };
    for (const { x, y, w, h } of selectedStrokes().map(strokeBounds)) {
      box.x0 = Math.min(box.x0, x);
      box.y0 = Math.min(box.y0, y);
      box.x1 = Math.max(box.x1, x + w);
      box.y1 = Math.max(box.y1, y + h);
    }
    return box;
  }

  /** A gesture has a group open, which another change must not join. */
  function changeSelection(change: (ids: string[]) => boolean): boolean {
    const ids = selected();
    if (gesture || ids.length === 0 || !change(ids)) return false;
    onChange();
    return true;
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
          if (pts.length > 0) shown = { id: PREVIEW_ID, tool: inkTool, ...style, pts };
        }
        return shown;
      },
    };
  }

  function draw(p: InkPointer, inkTool: Tool): Gesture {
    const style = { ...styles[inkTool] };
    const points: number[] = [];
    let clean: number[] | null = null;
    /** Where and since when the pointer has paused, and whether that was looked at. */
    let pause = { x: pageX(p), y: pageY(p), since: p.time, tried: false };
    const preview = lazyPreview(inkTool, style, () => clean ?? points);

    const add = (at: InkPointer, lifting: boolean) => {
      const x = pageX(at);
      const y = pageY(at);
      if (lifting && points.length > 0) {
        points.push(x, y, ...points.slice(-2));
      } else if (at.type === 'pen') {
        const pressure = clamp(Math.round(at.pressure * MAX_PRESSURE), 1, MAX_PRESSURE);
        points.push(x, y, pressure, Math.round(Math.min(MAX_TILT, Math.hypot(at.tiltX, at.tiltY))));
      } else {
        points.push(x, y, UNKNOWN_PRESSURE, 0);
      }
    };
    add(p, false);

    return {
      pointer: p.id,
      type: p.type,
      move(at, lifting) {
        // Once it has snapped, it stays as it is until the pointer lifts
        if (clean) return;
        add(at, lifting);
        preview.changed();
        const [x, y] = [pageX(at), pageY(at)];
        if (Math.hypot(x - pause.x, y - pause.y) >= HOLD_DISTANCE) {
          pause = { x, y, since: at.time, tried: false };
        } else if (!pause.tried && at.time - pause.since >= HOLD_TO_STRAIGHTEN_MS) {
          pause.tried = true;
          const shape = straighten(points);
          if (shape) clean = shape.kind === 'rectangle' ? sharpen(shape.points) : shape.points;
        }
      },
      end() {
        session.addStroke({ tool: inkTool, ...style, points: clean ?? points });
      },
      cancel() {},
      preview: preview.get,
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
      end() {
        session.addStroke({ tool: 'pen', ...style, points });
      },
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
      end: () => session.commit(),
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
    const path = extend([], p);
    return {
      pointer: p.id,
      type: p.type,
      move: at => void extend(path, at),
      end: () => void session.eraseArea(path, ERASER_RADIUS),
      cancel() {},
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
      },
      cancel: () => void (lassoPath = []),
    };
  }

  /** Moves the strokes themselves as the pointer moves, in one undo step. */
  function dragSelection(p: InkPointer): Gesture {
    const ids = [...selected()];
    const [startX, startY] = [pageX(p), pageY(p)];
    const reaches = selectedStrokes().map(reachOf);
    const least = (of: (reach: (typeof reaches)[number]) => number) =>
      reaches.reduce((min, reach) => Math.min(min, of(reach)), Infinity);
    // As far as the page's edges, where the strokes stop
    const [left, top] = [least(r => r.minX), least(r => r.minY)];
    const [right, bottom] = [least(r => MAX_X - r.maxX), least(r => MAX_Y - r.maxY)];
    let [movedX, movedY] = [0, 0];
    session.begin();
    return {
      pointer: p.id,
      type: p.type,
      move(at) {
        const dx = Math.round(clamp(pageX(at) - startX, -left, right));
        const dy = Math.round(clamp(pageY(at) - startY, -top, bottom));
        // By whole tenths from the last place, so nothing is lost to rounding
        if (session.transform(ids, { a: 1, b: 0, c: 0, d: 1, e: dx - movedX, f: dy - movedY })) {
          [movedX, movedY] = [dx, dy];
        }
      },
      end() {
        if (movedX === 0 && movedY === 0) session.rollback();
        else session.commit();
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
        const { x0, y0, x1, y1 } = selectionBox();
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
    if ((gesture && gesture.type !== 'touch') || p.time - penLiftedAt < PALM_MS) return;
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
    if (view.scale !== old.scale || view.dx !== old.dx || view.dy !== old.dy) onChange();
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
    },

    setTool(next) {
      if (next === tool) return;
      tool = next;
      selection = [];
      onChange();
    },
    setStyle(which, style) {
      styles[which] = { ...style };
      onChange();
    },
    setFingerDraws(on) {
      if (on === fingerDraws) return;
      fingerDraws = on;
      onChange();
    },

    down(p) {
      if (p.type === 'touch') {
        touchDown(p);
        return;
      }
      if (p.type === 'pen') {
        // Whatever a palm began just before, or a pen whose lifting was never seen
        drop();
        touches.clear();
      } else if (gesture || (p.buttons !== 0 && !(p.buttons & 1))) {
        return;
      }
      gesture = start(p);
      onChange();
    },

    move(p) {
      if (gesture?.pointer === p.id) {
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
      const ending = gesture;
      ending.move(p, true);
      gesture = null;
      ending.end();
      onChange();
    },

    cancel(p) {
      gone(p);
      if (gesture?.pointer !== p.id) return;
      drop();
      onChange();
    },

    wheel(x, y, deltaX, deltaY, isZoom) {
      // The page must not move under a stroke
      if (gesture) return;
      // A mouse's wheel turns in large steps and a trackpad's pinch in small ones
      if (isZoom) zoom(Math.exp(-clamp(deltaY, -25, 25) / 100), { x, y }, { x, y });
      else show(view.scale, view.dx - deltaX, view.dy - deltaY);
      onChange();
    },

    moveSelection: (dx, dy) => changeSelection(ids => session.transform(ids, { a: 1, b: 0, c: 0, d: 1, e: dx, f: dy })),

    scaleSelection(factor) {
      if (!(factor > 0)) return false;
      return changeSelection(ids => {
        const { x0, y0, x1, y1 } = selectionBox();
        const [e, f] = [((x0 + x1) / 2) * (1 - factor), ((y0 + y1) / 2) * (1 - factor)];
        return session.transform(ids, { a: factor, b: 0, c: 0, d: factor, e, f });
      });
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
        }
        return false;
      }),

    deleteSelection: () =>
      changeSelection(ids => {
        selection = [];
        return session.eraseStrokes(ids);
      }),
  };
}
