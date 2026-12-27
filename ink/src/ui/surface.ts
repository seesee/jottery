/**
 * The canvas: it passes on what pens, fingers and mice do to the engine, and shows
 * the drawing. It has no controls and no text of its own: see toolbar.ts. Its
 * looks are in ink.css, which the host has to load.
 */
import type { Drawing } from '../format';
import { ERASER_RADIUS, HOLD_TO_STRAIGHTEN_MS, openInput } from '../input';
import type { InkPointer, Input } from '../input';
import { PAPER_COLOUR, clipToPage, renderPaper, renderStrokes } from '../render';
import type { Context2D, View } from '../render';
import { openSession } from '../session';
import type { Session } from '../session';
import type { Clock } from './clock';

export interface SurfaceOptions {
  drawing: Drawing;
  newId: () => string;
  clock: Clock;
  /** By default the canvas's own. For tests, which have none. */
  context?: (canvas: HTMLCanvasElement) => Context2D | null;
  /** Device pixels to a CSS pixel. By default the window's. Never more than 3. */
  pixelRatio?: number;
  /** Any pointer pans and zooms, and nothing can change the drawing, through `session` and `input` either. */
  readOnly?: boolean;
  /** What a screen reader calls the canvas, translated. Without one it is passed over. */
  label?: string;
  /**
   * The drawing, what can be undone, the tool, its style, the selection, the size,
   * or whether something is going on has changed, or something was refused. Not called while a stroke grows or
   * the view moves.
   */
  onChange(): void;
  /**
   * A pen, a mouse or a finger that draws has written on below the page, and has lifted.
   * The stroke is there, up to the edge. For a host that has another page to go on with.
   */
  onOverflow?: (edge: 'bottom') => void;
}

export interface Surface {
  readonly session: Session;
  readonly input: Input;
  /** What it put in the host. It takes the focus when it is touched. */
  readonly element: HTMLElement;
  /** Of the canvas, in device pixels, as `input` counts. */
  readonly size: { readonly width: number; readonly height: number; readonly pixelRatio: number };
  /** The clock it was given. */
  readonly clock: Clock;
  readonly readOnly: boolean;
  /** Whether a finger has ever touched it. */
  readonly touchSeen: boolean;
  /** Call it when the host has a new size. */
  layout(): void;
  /** Call it after changing the drawing through `session`, to show it. */
  refresh(): void;
  /** Ends whatever is going on, keeping a stroke in progress. Call it before reading the drawing to save. */
  finish(): void;
  /** Finishes, then removes it. What `session` holds can still be read. */
  destroy(): void;
}

const MAX_PIXEL_RATIO = 3;
/** Pixels in a canvas. iOS shows nothing on one that has many more. */
const MAX_AREA = 16_000_000;
/** What browsers scroll for a line, in CSS pixels. */
const WHEEL_LINE = 16;
const REFUSED = ['contextmenu', 'touchstart', 'touchmove'];
const GESTURES = ['gesturestart', 'gesturechange', 'gestureend'];
const TENTHS = 10;
/** In CSS pixels: lines over the drawing, and half a side of the selection's corners. */
const LINE_WIDTH = 1.5;
const HALF_CORNER = 4;
const ERASER_ALPHA = 0.25;

/** What Safari sends for a pinch on a trackpad. Other browsers send a wheel event with Ctrl. */
type GestureLike = Event & { scale?: number; clientX?: number; clientY?: number };

/** The session, but it refuses every change. */
function locked(session: Session): Session {
  const refuse = () => false;
  const ignore = () => {};
  return {
    drawing: session.drawing,
    dirty: false,
    refusedByLimit: false,
    canUndo: false,
    canRedo: false,
    addStroke: () => null,
    newGroup: session.newGroup,
    eraseStrokes: refuse,
    eraseArea: refuse,
    transform: refuse,
    recolour: refuse,
    duplicate: () => [],
    setPaper: refuse,
    undo: refuse,
    redo: refuse,
    begin: ignore,
    commit: ignore,
    rollback: ignore,
  };
}

export function mountSurface(host: HTMLElement, options: SurfaceOptions): Surface {
  const doc = host.ownerDocument;
  const { clock, readOnly = false } = options;
  const contextOf = options.context ?? ((canvas: HTMLCanvasElement) => canvas.getContext('2d') as Context2D | null);

  const element = doc.createElement('div');
  element.className = readOnly ? 'ink-surface ink-read-only' : 'ink-surface';
  // So that shortcuts work after drawing, without being a stop for the Tab key
  element.tabIndex = -1;
  if (options.label) {
    element.setAttribute('role', 'img');
    element.setAttribute('aria-label', options.label);
  }
  const makeCanvas = (name: string) => {
    const canvas = doc.createElement('canvas');
    canvas.className = `ink-canvas ${name}`;
    element.append(canvas);
    return canvas;
  };
  const baseCanvas = makeCanvas('ink-base');
  const topCanvas = makeCanvas('ink-top');
  const base = contextOf(baseCanvas);
  const top = contextOf(topCanvas);

  /** As the host is now. */
  function measure() {
    const { clientWidth, clientHeight } = host;
    const wanted = Math.min(MAX_PIXEL_RATIO, options.pixelRatio ?? doc.defaultView?.devicePixelRatio ?? 1);
    const most = Math.sqrt(MAX_AREA / Math.max(1, clientWidth * clientHeight));
    const pixelRatio = Math.min(wanted, most);
    const whole = most < wanted ? Math.floor : Math.round;
    return { width: whole(clientWidth * pixelRatio), height: whole(clientHeight * pixelRatio), pixelRatio };
  }

  let size = measure();
  const opened = openSession(options.drawing, options.newId);
  // What is only looked at has no other way in than these two
  const session = readOnly ? locked(opened) : opened;
  let ready = false;
  const unlocked = openInput(session, { scale: 1, dx: 0, dy: 0 }, size, () => changed(), undefined, edge => options.onOverflow?.(edge));
  const input: Input = readOnly ? { ...unlocked, setFingerDraws() {}, setSelection() {} } : unlocked;
  input.fit();
  let touchSeen = false;

  // --- Showing it

  /** What the base canvas shows. Null if it has to be drawn again anyway. */
  let shown: { drawing: Drawing; view: View } | null = null;
  let topIsEmpty = true;
  let frame: number | null = null;

  function paintBase(ctx: Context2D, drawing: Drawing, view: View): void {
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, size.width, size.height);
    const seen = {
      x: -view.dx / view.scale,
      y: -view.dy / view.scale,
      w: size.width / view.scale,
      h: size.height / view.scale,
    };
    ctx.save();
    clipToPage(ctx, view);
    renderPaper(ctx, drawing.page.paper, seen, view);
    // All of them in one call, so every group is whole
    renderStrokes(ctx, drawing.strokes, view, seen);
    ctx.restore();
  }

  /** What isn't in the drawing: the stroke in progress, and the marks of the tools. */
  function paintTop(ctx: Context2D): void {
    const { view, preview, lassoPath, eraserPath } = input.state;
    const box = input.selectionBox();
    const isEmpty = !preview && !box && lassoPath.length === 0 && eraserPath.length === 0;
    // The stylesheet has it blend with the ink as if it lay beneath
    topCanvas.classList.toggle('ink-beneath', preview?.tool === 'shade');
    if (isEmpty && topIsEmpty) return;
    topIsEmpty = isEmpty;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, size.width, size.height);
    if (isEmpty) return;

    if (preview) {
      ctx.save();
      clipToPage(ctx, view);
      renderStrokes(ctx, [preview], view);
      ctx.restore();
    }

    ctx.save();
    // The marks take their colour from the stylesheet
    ctx.strokeStyle = doc.defaultView?.getComputedStyle(topCanvas).color ?? '';
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';
    ctx.lineWidth = LINE_WIDTH * size.pixelRatio;
    const trace = (path: number[]) => {
      ctx.beginPath();
      ctx.moveTo(path[0], path[1]);
      // A single point leaves a mark only if a line goes somewhere, if only there
      if (path.length === 2) ctx.lineTo(path[0], path[1]);
      for (let i = 2; i < path.length; i += 2) ctx.lineTo(path[i], path[i + 1]);
    };
    if (lassoPath.length > 0) {
      trace(lassoPath.map((value, i) => (value / TENTHS) * view.scale + (i % 2 === 0 ? view.dx : view.dy)));
      ctx.closePath();
      ctx.stroke();
    }
    if (eraserPath.length > 0) {
      ctx.save();
      ctx.globalAlpha = ERASER_ALPHA;
      ctx.lineWidth = ((2 * ERASER_RADIUS) / TENTHS) * view.scale;
      trace(eraserPath);
      ctx.stroke();
      ctx.restore();
    }
    if (box) {
      const [x, y] = [box.x * view.scale + view.dx, box.y * view.scale + view.dy];
      const [w, h] = [box.w * view.scale, box.h * view.scale];
      ctx.beginPath();
      ctx.rect(x, y, w, h);
      ctx.stroke();
      const half = HALF_CORNER * size.pixelRatio;
      ctx.beginPath();
      for (const [cx, cy] of [[x, y], [x + w, y], [x, y + h], [x + w, y + h]]) {
        ctx.rect(cx - half, cy - half, 2 * half, 2 * half);
      }
      ctx.fillStyle = PAPER_COLOUR;
      ctx.fill();
      ctx.stroke();
    }
    ctx.restore();
  }

  function paint(): void {
    if (frame !== null) clock.cancelFrame(frame);
    frame = null;
    if (!(size.width > 0 && size.height > 0)) return;
    const drawing = session.drawing();
    const { view } = input.state;
    if (shown?.drawing !== drawing || shown.view !== view) {
      shown = { drawing, view };
      if (base) paintBase(base, drawing, view);
    }
    if (top) paintTop(top);
  }

  /** What the host hears about: anything here that differs from the last time. */
  function facts(): unknown[] {
    const { tool, styles, fingerDraws, selection, active, refusal, refusals } = input.state;
    return [
      session.drawing(), session.dirty, session.canUndo, session.canRedo,
      tool, styles.pen, styles.pencil, styles.shade, fingerDraws, selection, active, refusal, refusals, touchSeen,
      size,
    ];
  }
  let told = facts();

  /** How much finer the screen has become since the view was made for it. */
  let finer = 1;
  /** Keeps things as large as they look, once no gesture holds the page still. */
  function makeUpForScreen(): void {
    if (finer === 1 || input.state.active) return;
    const by = finer;
    finer = 1;
    input.zoomAt(size.width / 2, size.height / 2, by);
  }

  function changed(): void {
    if (!ready) return;
    makeUpForScreen();
    frame ??= clock.frame(paint);
    const now = facts();
    if (now.every((fact, i) => fact === told[i])) return;
    told = now;
    options.onChange();
  }

  function layout(): void {
    if (!ready) return;
    const next = measure();
    if (next.width === size.width && next.height === size.height && next.pixelRatio === size.pixelRatio) return;
    finer *= next.pixelRatio / size.pixelRatio;
    size = next;
    fitCanvases();
    input.resize(size);
    changed();
    // Now, as a canvas is blank once it has a new size
    paint();
  }

  /** Which clears them, even if the size is the same. */
  function fitCanvases(): void {
    for (const canvas of [baseCanvas, topCanvas]) {
      canvas.width = size.width;
      canvas.height = size.height;
    }
    shown = null;
    topIsEmpty = true;
  }

  // --- Pointers

  /** Those that are down here. */
  const down = new Set<number>();
  /** The pen or mouse that draws. Its stroke is kept if it is lost. */
  let drawer: number | null = null;
  /** The finger that draws, if fingers do. */
  let finger: number | null = null;
  let penSeen = false;

  const typeOf = ({ pointerType }: PointerEvent): InkPointer['type'] =>
    pointerType === 'pen' || pointerType === 'touch' ? pointerType : 'mouse';

  /** Turns places in the window into places on the canvas, which a host may show scaled. */
  function placer(): (at: { clientX: number; clientY: number }) => { x: number; y: number } {
    const { left, top: above, width, height } = topCanvas.getBoundingClientRect();
    const [across, along] = [
      width > 0 ? size.width / width : size.pixelRatio,
      height > 0 ? size.height / height : size.pixelRatio,
    ];
    return ({ clientX, clientY }) => ({ x: (clientX - left) * across, y: (clientY - above) * along });
  }

  /**
   * The event as the engine wants it. Those that the browser put together in
   * `event` may lack an id, type, buttons or time.
   */
  function pointersOf(event: PointerEvent, parts: PointerEvent[] = [event]): InkPointer[] {
    const place = placer();
    const type = typeOf(event);
    return parts.map(part => ({
      id: event.pointerId,
      // To the engine a finger that doesn't draw is one that pans
      type: readOnly ? 'touch' : type,
      ...place(part),
      pressure: part.pressure,
      tiltX: part.tiltX,
      tiltY: part.tiltY,
      buttons: event.buttons,
      time: part.timeStamp || event.timeStamp,
    }));
  }

  let hold: number | null = null;
  function stopHold(): void {
    if (hold !== null) clock.cancelTimeout(hold);
    hold = null;
  }

  /** A pointer held still sends no events, so the engine would not see it pause. */
  function startHold(last: InkPointer): void {
    stopHold();
    const { active, tool } = input.state;
    if (!active || !(last.id === drawer || last.type === 'touch') || !['pen', 'pencil', 'shade'].includes(tool)) return;
    hold = clock.timeout(() => {
      hold = null;
      input.move({ ...last, time: last.time + HOLD_TO_STRAIGHTEN_MS });
    }, HOLD_TO_STRAIGHTEN_MS);
  }

  function notice(event: PointerEvent): void {
    const type = typeOf(event);
    if (type === 'pen' && !penSeen) {
      penSeen = true;
      input.setFingerDraws(false);
    }
    if (type === 'touch' && !touchSeen) {
      touchSeen = true;
      changed();
    }
  }

  function onDown(event: PointerEvent): void {
    // Or the browser would select text, and move the focus elsewhere
    event.preventDefault();
    element.focus({ preventScroll: true });
    notice(event);
    // On a Mac this asks for the menu
    if (typeOf(event) === 'mouse' && event.button === 0 && event.ctrlKey) return;
    try {
      topCanvas.setPointerCapture(event.pointerId);
    } catch {
      // It has gone already, or was never a real one. It draws all the same
    }
    down.add(event.pointerId);
    const [p] = pointersOf(event);
    if (p.type === 'pen' || (p.type === 'mouse' && !input.state.active)) {
      stopHold();
      drawer = p.id;
    }
    const wasActive = input.state.active;
    input.down(p);
    if (p.type === 'touch') finger = !wasActive && input.state.active ? p.id : null;
  }

  function onMove(event: PointerEvent): void {
    notice(event);
    const parts = typeof event.getCoalescedEvents === 'function' ? event.getCoalescedEvents() : [];
    const pointers = pointersOf(event, parts.length > 0 ? parts : [event]);
    for (const p of pointers) input.move(p);
    // Not for a palm that shifts while the pen rests
    if (down.has(event.pointerId) && (event.pointerId === drawer || drawer === null)) startHold(pointers[pointers.length - 1]);
  }

  /** Forgets a pointer. Returns false if it was none that is down. */
  function leave(event: PointerEvent): boolean {
    if (!down.delete(event.pointerId)) return false;
    if (event.pointerId === drawer || drawer === null) stopHold();
    return true;
  }

  function onUp(event: PointerEvent): void {
    if (!leave(event)) return;
    if (event.pointerId === drawer) drawer = null;
    input.up(pointersOf(event)[0]);
  }

  /**
   * Its lifting will not be seen. What it drew is kept: a call or an alert ends a
   * touch like this. But where there is a pen, a finger that is lost was a palm.
   */
  function onLost(event: PointerEvent): void {
    // After it has lifted this says nothing new
    if (!leave(event)) return;
    if (event.pointerId === drawer) {
      drawer = null;
      input.reset();
    } else if (event.pointerId === finger && !penSeen && input.state.active) {
      input.reset();
    } else {
      input.cancel(pointersOf(event)[0]);
    }
  }

  function finish(): void {
    stopHold();
    down.clear();
    drawer = null;
    finger = null;
    input.reset();
  }

  function onWheel(event: WheelEvent): void {
    event.preventDefault();
    const isZoom = event.ctrlKey || event.metaKey;
    const step = event.deltaMode === 1 ? WHEEL_LINE : event.deltaMode === 2 ? host.clientHeight : 1;
    // Zooming goes by how far the wheel turned, not by pixels
    const by = isZoom ? step : step * size.pixelRatio;
    const { x, y } = placer()(event);
    input.wheel(x, y, event.deltaX * by, event.deltaY * by, isZoom);
  }

  /** How far the pinch had gone at the last event. */
  let pinched = 1;
  function onGesture(event: GestureLike): void {
    event.preventDefault();
    const { scale, clientX, clientY } = event;
    // Fingers on the screen itself are pointers, too, and zoom as such
    if (typeof scale !== 'number' || !(scale > 0) || clientX === undefined || clientY === undefined || down.size > 0) return;
    if (event.type !== 'gesturestart') {
      const { x, y } = placer()({ clientX, clientY });
      input.zoomAt(x, y, scale / pinched);
    }
    pinched = scale;
  }

  /** The menu; and touches, or an iPad may take the pen for handwriting. Pointer events come all the same. */
  const refuse = (event: Event) => event.preventDefault();
  const view = doc.defaultView;

  topCanvas.addEventListener('pointerdown', onDown);
  topCanvas.addEventListener('pointermove', onMove);
  topCanvas.addEventListener('pointerup', onUp);
  topCanvas.addEventListener('pointercancel', onLost);
  topCanvas.addEventListener('lostpointercapture', onLost);
  // Not passive, or they could not keep the page from scrolling
  const active = { passive: false };
  topCanvas.addEventListener('wheel', onWheel, active);
  for (const type of REFUSED) topCanvas.addEventListener(type, refuse, active);
  for (const type of GESTURES) topCanvas.addEventListener(type, onGesture, active);
  view?.addEventListener('blur', finish);

  fitCanvases();
  host.append(element);
  ready = true;
  paint();

  return {
    session,
    input,
    element,
    get size() {
      return size;
    },
    clock,
    readOnly,
    get touchSeen() {
      return touchSeen;
    },
    layout,
    refresh: changed,
    finish,
    destroy() {
      // First, so that nobody is told
      ready = false;
      finish();
      if (frame !== null) clock.cancelFrame(frame);
      frame = null;
      topCanvas.removeEventListener('pointerdown', onDown);
      topCanvas.removeEventListener('pointermove', onMove);
      topCanvas.removeEventListener('pointerup', onUp);
      topCanvas.removeEventListener('pointercancel', onLost);
      topCanvas.removeEventListener('lostpointercapture', onLost);
      topCanvas.removeEventListener('wheel', onWheel);
      for (const type of REFUSED) topCanvas.removeEventListener(type, refuse);
      for (const type of GESTURES) topCanvas.removeEventListener(type, onGesture);
      view?.removeEventListener('blur', finish);
      element.remove();
      // Or iOS keeps their memory for a while
      for (const canvas of [baseCanvas, topCanvas]) canvas.width = canvas.height = 0;
    },
  };
}
