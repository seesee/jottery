/**
 * Drawing canvas bundle for iOS WKWebView.
 *
 * The page reads, shows and writes drawings with the engine in `ink/`. Swift hands it the
 * bytes of a file, asks for the file to save, and decides where that goes. The messages
 * are described in ../bridge.ts.
 *
 * Swift calls the bridge through evaluateJavaScript, which fails on a function that
 * throws or returns a promise, so none here does either.
 */

import {
  DrawingTooLargeError,
  MAX_DRAWING_BYTES,
  MOST_RENDER_COST,
  PAGE_WIDTH,
  exportDrawing,
  newDrawing,
  readInk,
  renderCost,
} from '../../../ink/src';
import type { Drawing, Paper, Tool, ToolChoice } from '../../../ink/src';
import { browserClock, handleInkKey, mountSurface, mountToolbar } from '../../../ink/src/ui';
import type { Surface, Toolbar, ToolbarLabels } from '../../../ink/src/ui';
import '../../../ink/src/ui/ink.css';
// The web client's own, so that there is one of each. Neither imports any more of the app
import { inkCodec } from '../../../src/lib/utils/inkCodec';
import { rasteriseInBrowser } from '../../../src/lib/utils/inkRaster';
import { postToSwift } from '../bridge';
import type { DrawingKind, OpenDrawingRequest, SaveRequest, StoredAnswer, SwitchToolRequest } from '../bridge';
import './draw.css';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
/** No client writes a drawing near this size, so a longer file isn't worth decoding. */
const MOST_BASE64 = 8 * MAX_DRAWING_BYTES * (4 / 3);
/** How many bytes become characters at once: each is an argument, and those are limited. */
const BASE64_STEP = 0x8000;

const TEXT_LABELS = [
  'pen', 'pencil', 'shade', 'eraser', 'areaEraser', 'lasso', 'line', 'arrow', 'rectangle', 'ellipse', 'shapes',
  'colour', 'customColour', 'width', 'opacity', 'paper', 'plain', 'ruled', 'grid', 'dots', 'undo', 'redo',
  'fingerDraws', 'fit', 'zoomIn', 'zoomOut', 'duplicate', 'deleteSelection', 'done', 'cancel', 'drawingFull',
  'pageEdge', 'style', 'more', 'hue', 'saturationBrightness', 'saturation', 'brightness',
] as const satisfies readonly (keyof ToolbarLabels)[];
const PAPERS = ['plain', 'ruled', 'grid', 'dots'] as const satisfies readonly Paper[];
const TOOLS = [
  'pen', 'pencil', 'shade', 'eraser', 'area-eraser', 'lasso', 'line', 'arrow', 'rectangle', 'ellipse',
] as const satisfies readonly ToolChoice[];
const STYLED = ['pen', 'pencil', 'shade'] as const satisfies readonly Tool[];
/** In the order of the palette */
const COLOURS = ['black', 'grey', 'red', 'orange', 'yellow', 'green', 'blue', 'purple'];

interface Canvas {
  readonly surface: Surface;
  readonly toolbar: Toolbar;
  layout(): void;
  save(reason: SaveRequest['reason']): void;
  stored(parentId: unknown): void;
  storeFailed(): void;
  /** Whether something would be lost if it went now */
  isUnsaved(): boolean;
  /** Runs it once nothing is being drawn. */
  whenIdle(run: () => void): void;
  /** Tells Swift what is in the user's hand, if it doesn't know */
  tellTools(): void;
  /** The Pencil's double tap or squeeze. */
  switchTool(to: unknown): void;
  destroy(): void;
}

const toolbarHost = document.getElementById('toolbar')!;
const surfaceHost = document.getElementById('canvas')!;

/** What was opened last. It has no canvas if it can't be edited. */
let current: { token: string; canvas: Canvas | null } | null = null;
/** What the last `tools` said */
let toldTools = '';

// ---- What Swift sends ----

/** The bytes, or null if this isn't base64 or is far too long */
function fromBase64(text: unknown): Uint8Array | null {
  if (typeof text !== 'string' || text.length > MOST_BASE64) return null;
  try {
    const binary = atob(text);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
    return bytes;
  } catch {
    return null;
  }
}

function toBase64(bytes: Uint8Array): string {
  let binary = '';
  for (let i = 0; i < bytes.length; i += BASE64_STEP) {
    binary += String.fromCharCode(...bytes.subarray(i, i + BASE64_STEP));
  }
  return btoa(binary);
}

/** A file's drawing, if it can be edited. Otherwise Swift shows the file as a picture. */
function read(base64: string | null, paper: unknown): { kind: DrawingKind; drawing?: Drawing } {
  if (base64 === null) return { kind: 'new', drawing: newDrawing(PAPERS.find(known => known === paper) ?? 'plain', null) };
  const bytes = fromBase64(base64);
  if (!bytes) return { kind: 'plain' };
  const ink = readInk(bytes, inkCodec);
  if (ink.kind === 'newer') return { kind: 'newer' };
  if (ink.kind === 'none') return { kind: 'plain' };
  return renderCost(ink.drawing) > MOST_RENDER_COST ? { kind: 'tooDetailed' } : { kind: 'drawing', drawing: ink.drawing };
}

/** The words by name. One that is missing shows its own name, as i18n does. */
function reader(labels: unknown): (key: string) => string {
  const given = Object(labels) as Record<string, unknown>;
  return key => {
    const text = Object.hasOwn(given, key) ? given[key] : undefined;
    return typeof text === 'string' ? text : key;
  };
}

function toolbarLabels(text: (key: string) => string): ToolbarLabels {
  const texts = Object.fromEntries(TEXT_LABELS.map(key => [key, text(key)]));
  return {
    ...(texts as Record<(typeof TEXT_LABELS)[number], string>),
    colourNames: COLOURS.map(name => text(`colourNames.${name}`)),
  };
}

/** In lower case, or null. A drawing with a `parent` that isn't an id can't be saved. */
function idOf(value: unknown): string | null {
  return typeof value === 'string' && UUID.test(value) ? value.toLowerCase() : null;
}

/** Swift also has names such as en_GB, which Intl refuses */
function languageOf(locale: unknown): string | undefined {
  try {
    return Intl.getCanonicalLocales(String(locale).replace(/_/g, '-'))[0];
  } catch {
    return undefined;
  }
}

function numberFormat(language: string | undefined): (value: number, kind: 'width' | 'percent') => string {
  const width = new Intl.NumberFormat(language, { maximumFractionDigits: 1 });
  const percent = new Intl.NumberFormat(language, { style: 'percent' });
  return (value, kind) => (kind === 'percent' ? percent.format(value / 100) : width.format(value));
}

const isEraser = (tool: ToolChoice) => tool === 'eraser' || tool === 'area-eraser';

function applyTheme(dark: boolean): void {
  document.documentElement.classList.toggle('dark', dark === true);
}

/** Takes up the tools that another page was left with. What isn't a tool or a style is passed over. */
function takeUp(carry: unknown, { input }: Surface): void {
  const { tool, styles, fingerDraws } = Object(carry) as Record<string, unknown>;
  for (const name of STYLED) {
    const { colour, width, opacity } = Object(Object(styles)[name]) as Record<string, unknown>;
    if (typeof colour === 'string' && typeof width === 'number' && typeof opacity === 'number') {
      input.setStyle(name, { colour, width, opacity });
    }
  }
  const known = TOOLS.find(name => name === tool);
  if (known) input.setTool(known);
  if (typeof fingerDraws === 'boolean') input.setFingerDraws(fingerDraws);
}

// ---- The canvas ----

function mountCanvas(request: OpenDrawingRequest, drawing: Drawing): Canvas {
  const { token, readOnly } = request;
  const isNew = request.bytes === null;
  const isPage = request.isPage === true;
  let parent = idOf(request.parentId);
  const text = reader(request.labels);
  const language = languageOf(request.locale);
  if (language) document.documentElement.lang = language;

  let toolbar: Toolbar | undefined;
  let toldDirty = false;
  let isGone = false;
  let hasOverflown = false;
  let isOpened = false;
  let waiting: (() => void)[] = [];
  const surface = mountSurface(surfaceHost, {
    drawing,
    newId: () => crypto.randomUUID(),
    clock: browserClock(window),
    label: text('canvasLabel'),
    readOnly: readOnly === true,
    onChange: () => {
      rememberTool();
      toolbar?.refresh();
      tellDirty();
      if (isOpened) tellTools();
      runWaiting();
    },
    onOverflow: edge => {
      if (hasOverflown) return;
      hasOverflown = true;
      postToSwift({ type: 'overflow', token, edge });
    },
  });

  /**
   * The tool in the hand, the one before it, and the last one that was an eraser and that
   * wasn't. They go to the next page with the tools, where the same Pencil is still held.
   */
  let held: ToolChoice = surface.input.state.tool;
  let before: ToolChoice | null = null;
  let drawsWith: ToolChoice = isEraser(held) ? 'pen' : held;
  let erasesWith: ToolChoice = isEraser(held) ? held : 'eraser';

  function rememberTool(): void {
    const now = surface.input.state.tool;
    if (now === held) return;
    before = held;
    held = now;
    if (isEraser(now)) erasesWith = now;
    else drawsWith = now;
  }

  /** What the page before remembered, where it makes sense with the tool that is held now. */
  function takeUpMemory(carry: unknown): void {
    const from = Object(carry) as Record<string, unknown>;
    const known = (value: unknown) => TOOLS.find(name => name === value);
    const [was, draws, erases] = [known(from.before), known(from.drawsWith), known(from.erasesWith)];
    before = was !== undefined && was !== held ? was : null;
    drawsWith = isEraser(held) ? (draws !== undefined && !isEraser(draws) ? draws : 'pen') : held;
    erasesWith = isEraser(held) ? held : erases !== undefined && isEraser(erases) ? erases : 'eraser';
  }

  function switchTool(to: unknown): void {
    const { input } = surface;
    // A stroke keeps the tool it was begun with, and nothing is to change under a reader
    if (isGone || readOnly === true || input.state.active) return;
    if (to === 'eraser') input.setTool(isEraser(held) ? drawsWith : erasesWith);
    else if (to === 'previous' && before !== null) input.setTool(before);
  }

  // The session replaces a drawing and never changes it, so another object is another drawing
  /** What Swift has stored, as far as is known */
  let stored: Drawing = surface.session.drawing();
  let hasStored = false;
  /** What each `saved` carried that Swift has yet to say anything about, oldest first */
  const unanswered: Drawing[] = [];
  let last: Promise<void> = Promise.resolve();

  function hasChanges(): boolean {
    const now = surface.session.drawing();
    const isNothing = isNew && !hasStored && now.strokes.length === 0;
    // Even if it is as it was before: Swift may be storing what it was in between
    return unanswered.length > 0 || (now !== stored && !isNothing);
  }

  function tellDirty(): void {
    if (isGone) return;
    // A stroke in progress would be lost, too
    const dirty = hasChanges() || surface.input.state.preview !== null;
    if (dirty === toldDirty) return;
    toldDirty = dirty;
    postToSwift({ type: 'dirty', token, dirty });
  }

  function tellTools(): void {
    isOpened = true;
    if (!isPage || isGone) return;
    const { tool, styles, fingerDraws } = surface.input.state;
    // No `before` until there is one: Swift keeps this as JSON
    const carry = { tool, styles, fingerDraws, drawsWith, erasesWith, ...(before === null ? {} : { before }) };
    const { paper } = surface.session.drawing().page;
    const now = JSON.stringify([carry, paper]);
    if (now === toldTools) return;
    toldTools = now;
    postToSwift({ type: 'tools', token, carry, paper });
  }

  function runWaiting(): void {
    if (surface.input.state.active) return;
    const ready = waiting;
    waiting = [];
    for (const run of ready) run();
  }

  function whenIdle(run: () => void): void {
    waiting.push(run);
    runWaiting();
  }

  async function saveNow(reason: SaveRequest['reason']): Promise<void> {
    if (!hasChanges()) {
      postToSwift({ type: 'unchanged', token, reason });
      return;
    }
    const now = surface.session.drawing();
    try {
      const png = await exportDrawing({ ...now, parent }, rasteriseInBrowser, inkCodec);
      postToSwift({ type: 'saved', token, reason, bytes: toBase64(png), strokes: now.strokes.length });
      unanswered.push(now);
      tellDirty();
    } catch (error) {
      console.error('Failed to save the drawing:', error);
      postToSwift({ type: 'saveFailed', token, reason, error: error instanceof DrawingTooLargeError ? 'tooLarge' : 'failed' });
    }
  }

  function destroy(): void {
    isGone = true;
    waiting = [];
    toolbar?.destroy();
    surface.destroy();
  }

  /** The view that the last layout left. Any other is one the user went to. */
  let shown: unknown = null;

  /**
   * Fits the page again unless the user has moved it: `layout` keeps the middle in
   * place. The insets of the notch come only after the page has opened, and would
   * leave its top under the toolbar.
   */
  function layout(): void {
    const { view } = surface.input.state;
    const isFitted = view.dx === 0 && view.dy === 0 && view.scale === surface.size.width / PAGE_WIDTH;
    const isMoved = view !== shown && !isFitted;
    surface.layout();
    if (isMoved) return;
    surface.input.fit();
    shown = surface.input.state.view;
  }

  try {
    toolbar = mountToolbar(toolbarHost, surface, {
      labels: toolbarLabels(text),
      formatNumber: numberFormat(language),
      touchOnly: request.touchOnly === true,
      hideDoneCancel: isPage,
      onDone: () => postToSwift({ type: 'done', token }),
      onCancel: () => postToSwift({ type: 'cancel', token }),
    });
    takeUp(request.carry, surface);
    takeUpMemory(request.carry);
    toolbar.refresh();
    // The toolbar has just taken some of the height
    layout();
  } catch (error) {
    destroy();
    throw error;
  }

  return {
    surface,
    toolbar,
    layout,
    destroy,
    isUnsaved: () => surface.input.state.active || hasChanges(),
    whenIdle,
    tellTools,
    switchTool,
    // One at a time, so that the answers come in the order of the requests
    save(reason) {
      const start = () => {
        last = last.then(() => saveNow(reason));
      };
      if (reason === 'page') {
        // Whoever writes on isn't to lose the rest of the stroke: the page can wait
        whenIdle(start);
        return;
      }
      // The others can't. This also lets a page's save go that waits, and so comes first
      surface.finish();
      start();
    },
    stored(parentId) {
      const sent = unanswered.shift();
      if (!sent) return;
      // What was drawn since it was sent is still unsaved
      stored = sent;
      hasStored = true;
      parent = idOf(parentId) ?? parent;
      tellDirty();
    },
    storeFailed() {
      if (unanswered.shift()) tellDirty();
    },
  };
}

// ---- Bridge API ----

function open(request: OpenDrawingRequest): void {
  const { token } = request;
  if (typeof token !== 'string') return;
  if (request.isPage === true && current?.canvas?.isUnsaved()) {
    current.canvas.whenIdle(() => postToSwift({ type: 'busy', token }));
    return;
  }
  current?.canvas?.destroy();
  current = { token, canvas: null };
  applyTheme(request.dark);

  let kind: DrawingKind = 'plain';
  try {
    const file = read(request.bytes, request.paper);
    if (file.drawing) current.canvas = mountCanvas(request, file.drawing);
    kind = file.kind;
  } catch (error) {
    console.error('Failed to open the drawing:', error);
  }
  postToSwift({ type: 'opened', token, kind });
  current.canvas?.tellTools();
}

function requestSave({ token, reason }: SaveRequest): void {
  if (!current || token !== current.token) return;
  if (current.canvas) current.canvas.save(reason);
  // Nothing on the screen that could be lost, but Swift waits for an answer
  else postToSwift({ type: 'unchanged', token, reason });
}

/** What is open, if it is what Swift means */
const canvasOf = (token: string) => (current && token === current.token ? current.canvas : null);

/** Whatever Swift passes, evaluateJavaScript must not fail */
function guarded<T>(run: (value: T) => void): (value: T) => void {
  return value => {
    try {
      run(value);
    } catch (error) {
      console.error('Bridge call failed:', error);
    }
  };
}

window.bridge = {
  open: guarded(open),
  requestSave: guarded(requestSave),
  stored: guarded(({ token, parentId }: StoredAnswer) => canvasOf(token)?.stored(parentId)),
  storeFailed: guarded(({ token }: { token: string }) => canvasOf(token)?.storeFailed()),
  setTheme: guarded(applyTheme),
  switchTool: guarded((request: SwitchToolRequest) => current?.canvas?.switchTool(Object(request).to)),
};

// ---- Init ----

const layout = () => current?.canvas?.layout();
new ResizeObserver(layout).observe(surfaceHost);

/** The window went to a screen with other pixels, such as an iPad's external one */
function watchPixelRatio(): void {
  window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`).addEventListener(
    'change',
    () => {
      watchPixelRatio();
      layout();
    },
    { once: true },
  );
}
watchPixelRatio();

// A hardware keyboard's shortcuts, while the focus is on neither the canvas nor the toolbar
document.addEventListener('keydown', event => {
  const canvas = current?.canvas;
  if (canvas) handleInkKey(event, canvas.surface, canvas.toolbar);
});

postToSwift({ type: 'ready' });
