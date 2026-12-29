/**
 * The controls over the canvas. Every word comes from the host, in `labels`, and
 * the looks from ink.css. The toolbar keeps no state of its own but which popover
 * is open, and the picker's hue: `refresh` shows what the session and the input say.
 */
import { PAPERS } from '../format';
import type { Drawing, Tool } from '../format';
import type { ShapeKind } from '../geometry';
import type { ToolChoice } from '../input';
import { icon } from './icons';
import type { IconName } from './icons';
import { DEFAULT_STYLES, INK_PALETTE, OPACITY_PRESETS, OPACITY_RANGE, WIDTH_PRESETS, WIDTH_RANGES } from './palette';
import { createPicker } from './picker';
import type { Surface } from './surface';

/** Everything the toolbar shows or announces, translated. */
export interface ToolbarLabels {
  pen: string;
  pencil: string;
  shade: string;
  eraser: string;
  areaEraser: string;
  lasso: string;
  line: string;
  arrow: string;
  rectangle: string;
  ellipse: string;
  shapes: string;
  colour: string;
  customColour: string;
  hue: string;
  /** The square of the colour picker. What it is set to is said with the two after it. */
  saturationBrightness: string;
  saturation: string;
  brightness: string;
  width: string;
  opacity: string;
  paper: string;
  plain: string;
  ruled: string;
  grid: string;
  dots: string;
  undo: string;
  redo: string;
  fingerDraws: string;
  fit: string;
  zoomIn: string;
  zoomOut: string;
  duplicate: string;
  deleteSelection: string;
  done: string;
  cancel: string;
  drawingFull: string;
  pageEdge: string;
  /** For the button that opens colour, width and opacity on a small screen. By default `colour`. */
  style?: string;
  /** For the one that opens paper, zoom and the like there. By default `paper`. */
  more?: string;
  /** What the colours of INK_PALETTE are called, in its order. By default `colour` and a number. */
  colourNames?: readonly string[];
}

export interface ToolbarOptions {
  labels: ToolbarLabels;
  /** Whether the device has no pointer but fingers, as far as is known. They then draw from the start. */
  touchOnly: boolean;
  /** Only the zoom and Cancel. Always so for a surface that is `readOnly`, whatever this says. */
  readOnly?: boolean;
  /** Leaves out the buttons Done and Cancel, for a host that saves by itself. Escape still calls `onCancel`. */
  hideDoneCancel?: boolean;
  /** Writes a width in units, such as 2.4, or a percentage, with its sign. By default as in English. */
  formatNumber?: (value: number, kind: 'width' | 'percent') => string;
  onDone(): void;
  /** Also when Escape is pressed and there is nothing else for it to close. */
  onCancel(): void;
}

export interface Toolbar {
  /** Call it from the surface's `onChange`. */
  refresh(): void;
  destroy(): void;
  readonly readOnly: boolean;
  /** Closes what is open, if anything is, and gives its button the focus. Returns whether anything was. */
  closePopover(): boolean;
  /** As if Cancel were pressed. */
  cancel(): void;
}

const TOOLS: [ToolChoice, 'pen' | 'pencil' | 'shade' | 'eraser' | 'areaEraser' | 'lasso'][] = [
  ['pen', 'pen'],
  ['pencil', 'pencil'],
  ['shade', 'shade'],
  ['eraser', 'eraser'],
  ['area-eraser', 'areaEraser'],
  ['lasso', 'lasso'],
];
const SHAPES: ShapeKind[] = ['line', 'arrow', 'rectangle', 'ellipse'];
const TOOL_KEYS: Record<string, ToolChoice> = { p: 'pen', n: 'pencil', h: 'shade', e: 'eraser', l: 'lasso' };
/** Under this many CSS pixels the host is a small screen. */
const NARROW = 640;
/** A narrower one than this has hardly room for a tool beside all that has to stay in sight. */
const TIGHT = 360;
type Room = 'wide' | 'narrow' | 'tight';
/** How long a refusal can be read. */
const REFUSAL_MS = 4000;
const PRESETS = [0, 1, 2];
const COLOUR = /^#[0-9a-f]{6}$/i;
const ZOOM_STEP = 1.25;
const TENTHS = 10;
/** Between a panel and the bottom of the window, in CSS pixels. */
const PANEL_MARGIN = 8;
/** A panel is never made lower than this. */
const LEAST_PANEL = 160;

/** Whether nothing differs but the objects that say it. What only recolours a stroke shares its points. */
function isSame(a: Drawing, b: Drawing): boolean {
  if (a.page !== b.page || a.strokes.length !== b.strokes.length) return false;
  return a.strokes.every((stroke, i) => {
    const other = b.strokes[i];
    return stroke === other || (stroke.id === other.id && stroke.pts === other.pts && stroke.colour === other.colour);
  });
}

/** The page has shortcuts of its own, which must not act on what lies beneath. */
function handled(event: Event): void {
  event.preventDefault();
  event.stopPropagation();
}

/**
 * Does what a key means for the drawing, and returns whether it meant anything. The
 * toolbar listens on its host and on the surface. A dialog around them can call this
 * from a listener of its own, for keys pressed while the focus is elsewhere in it.
 */
export function handleInkKey(event: KeyboardEvent, surface: Surface, toolbar: Toolbar): boolean {
  // Whoever had it first has done it
  if (event.defaultPrevented || event.isComposing) return false;
  const { session, input } = surface;
  if (event.key === 'Escape') {
    handled(event);
    if (toolbar.closePopover()) return true;
    if (input.state.selection.length > 0) input.clearSelection();
    else toolbar.cancel();
    return true;
  }
  // What is typed is the field's own
  const target = event.target as Partial<Element> | null;
  if (target?.matches?.('input:not([type=range]), textarea, select, [contenteditable]')) return false;

  const key = event.key.toLowerCase();
  if (event.altKey) return false;
  if (event.ctrlKey || event.metaKey) {
    const isRedo = (key === 'z' && event.shiftKey) || (key === 'y' && event.ctrlKey && !event.metaKey);
    if (key !== 'z' && !isRedo) return false;
    handled(event);
    if (toolbar.readOnly) return true;
    if (isRedo ? session.redo() : session.undo()) surface.refresh();
    toolbar.refresh();
    return true;
  }
  if (key === 'delete' || key === 'backspace') {
    // Even with nothing selected: the page might delete the note
    handled(event);
    if (!toolbar.readOnly) input.deleteSelection();
    return true;
  }
  if (toolbar.readOnly || !Object.hasOwn(TOOL_KEYS, key)) return false;
  handled(event);
  input.setTool(TOOL_KEYS[key]);
  return true;
}

export function mountToolbar(host: HTMLElement, surface: Surface, options: ToolbarOptions): Toolbar {
  const doc = host.ownerDocument;
  const { labels } = options;
  const { session, input, clock } = surface;
  const readOnly = surface.readOnly || options.readOnly === true;
  const format = options.formatNumber ?? ((value, kind) => (kind === 'percent' ? `${value}%` : String(value)));
  /** Whether the host is a small screen. Null until it was first looked at. */
  let room: Room | null = null;

  // --- What the controls are made of

  /** Each brings one control up to date. */
  const updates: (() => void)[] = [];

  function make<K extends keyof HTMLElementTagNameMap>(tag: K, className: string, ...children: Node[]): HTMLElementTagNameMap[K] {
    const element = doc.createElement(tag);
    element.className = className;
    element.append(...children);
    return element;
  }

  function setName(element: HTMLElement, name: string): void {
    element.setAttribute('aria-label', name);
    element.title = name;
  }

  function button(name: string, className: string, onClick: () => void, ...children: Node[]): HTMLButtonElement {
    const element = make('button', `ink-button ${className}`, ...children);
    element.type = 'button';
    setName(element, name);
    element.addEventListener('click', onClick);
    return element;
  }

  const iconButton = (name: IconName, label: string, onClick: () => void) => button(label, '', onClick, icon(doc, name));

  /** Shows that a button is the one in use, or isn't. */
  function press(element: HTMLElement, isPressed: () => boolean): void {
    updates.push(() => element.setAttribute('aria-pressed', String(isPressed())));
  }

  function group(name: string | null, ...children: Node[]): HTMLElement {
    const element = make('div', 'ink-group', ...children);
    if (name !== null) {
      element.setAttribute('role', 'group');
      element.setAttribute('aria-label', name);
    }
    return element;
  }

  function slider(name: string, onInput: (value: number) => void): HTMLInputElement {
    const element = make('input', 'ink-slider');
    element.type = 'range';
    element.step = '1';
    setName(element, name);
    element.addEventListener('input', () => onInput(Number(element.value)));
    return element;
  }

  // --- Popovers: a button, and what it opens below. One at a time

  let open: { close(): void; owner: HTMLButtonElement; panel: HTMLElement; tool: ToolChoice } | null = null;

  /** The panel is no child of the button's row, which cuts off what it can't hold. */
  function popover(owner: HTMLButtonElement, panel: HTMLElement, onOpen: () => void): void {
    panel.hidden = true;
    owner.setAttribute('aria-expanded', 'false');
    const close = () => {
      panel.hidden = true;
      owner.setAttribute('aria-expanded', 'false');
      open = null;
      endPicking();
    };
    owner.addEventListener('click', () => {
      const wasOpen = !panel.hidden;
      open?.close();
      if (wasOpen) return;
      panel.hidden = false;
      owner.setAttribute('aria-expanded', 'true');
      open = { close, owner, panel, tool: input.state.tool };
      limitHeight();
      // Below its button, or against the end of the toolbar if it is too wide for that
      const bar = root.getBoundingClientRect();
      panel.style.setProperty('--ink-at', `${owner.getBoundingClientRect().left - bar.left}px`);
      panel.classList.remove('ink-popover-end');
      panel.classList.toggle('ink-popover-end', panel.getBoundingClientRect().right > bar.right);
      onOpen();
    });
  }

  /** What a panel has no room for on a phone held sideways, it scrolls to. */
  function limitHeight(): void {
    const view = doc.defaultView;
    if (!open || !view) return;
    const room = view.innerHeight - open.panel.getBoundingClientRect().top - PANEL_MARGIN;
    open.panel.style.setProperty('--ink-tallest', `${Math.max(LEAST_PANEL, Math.floor(room))}px`);
  }

  const focusFirst = (panel: HTMLElement) => () => panel.querySelector<HTMLElement>('button:not(:disabled)')?.focus();

  /** Not one whose button is gone, nor one opened for another tool. */
  function closeStale(): void {
    if (open && (open.tool !== input.state.tool || open.owner.disabled || open.owner.closest('[hidden]'))) open.close();
  }

  /** Closes the popover, and puts the focus where it was opened from. */
  function closePopover(): boolean {
    if (!open) return false;
    const { owner, close } = open;
    close();
    owner.focus();
    return true;
  }

  const onPress = (event: Event) => {
    endPickingKeys();
    const path = event.composedPath();
    if (open && !path.includes(open.owner) && !path.includes(open.panel)) open.close();
  };

  // --- What the controls do

  const isShape = (tool: ToolChoice): tool is ShapeKind => (SHAPES as ToolChoice[]).includes(tool);

  /** Whose style the controls show: shapes are drawn with the pen. */
  function styled(): Tool | null {
    const { tool } = input.state;
    if (isShape(tool)) return 'pen';
    return tool === 'pen' || tool === 'pencil' || tool === 'shade' ? tool : null;
  }

  const hasSelection = () => input.state.selection.length > 0;

  /** The colour in use: the selection's, if it has only one, or else the tool's. */
  function colour(): string | null {
    if (hasSelection()) {
      const ids = new Set(input.state.selection);
      const colours = new Set(session.drawing().strokes.filter(({ id }) => ids.has(id)).map(stroke => stroke.colour));
      return colours.size === 1 ? [...colours][0] : null;
    }
    const tool = styled();
    return tool && input.state.styles[tool].colour;
  }

  function setStyle(change: { colour?: string; width?: number; opacity?: number }): void {
    const tool = styled();
    if (tool) input.setStyle(tool, { ...input.state.styles[tool], ...change });
  }

  function setColour(value: string): void {
    if (hasSelection()) input.recolourSelection(value);
    else setStyle({ colour: value });
  }

  /** The drawing before the picker began to recolour the selection: what it does is one undo step. */
  let recolouredFrom: Drawing | null = null;

  function beginRecolouring(): void {
    // What is being drawn is a step of its own, and the selection waits for it
    if (recolouredFrom || !hasSelection() || input.state.active) return;
    recolouredFrom = session.drawing();
    session.begin();
  }

  function endRecolouring(): void {
    if (!recolouredFrom) return;
    const from = recolouredFrom;
    recolouredFrom = null;
    // Back at the colours it began with, there is nothing to undo
    if (isSame(from, session.drawing())) session.rollback();
    else session.commit();
    surface.refresh();
    // Only now can it be undone, which the surface doesn't tell
    refresh();
  }

  /** End what goes on in the colour picker, before anything else happens: all of it, or a run of keys. */
  let endPicking = () => {};
  let endPickingKeys = () => {};

  function undo(): void {
    endPicking();
    if (session.undo()) surface.refresh();
    refresh();
  }

  function redo(): void {
    if (session.redo()) surface.refresh();
    refresh();
  }

  function zoom(factor: number): void {
    input.zoomAt(surface.size.width / 2, surface.size.height / 2, factor);
  }

  // --- The controls

  const root = make('div', 'ink-toolbar');
  // Safari gives a pressed button no focus, but what is around it, and so the shortcuts work
  root.tabIndex = -1;
  /** The row that is always there. It scrolls if it has to: it is never two. */
  const bar = make('div', 'ink-scroll');
  /** What goes with the tool or the selection. Always there where there is room, if only empty. */
  const strip = make('div', 'ink-strip');
  const panel = (...children: Node[]) => make('div', 'ink-popover', ...children);

  /** Where a row has more than it shows. It has no scrollbar to tell by. */
  function showEnds(row: HTMLElement): void {
    const { scrollLeft, scrollWidth, clientWidth } = row;
    row.classList.toggle('ink-more-before', scrollLeft >= 1);
    row.classList.toggle('ink-more-after', scrollWidth - clientWidth - scrollLeft >= 1);
  }
  for (const row of [bar, strip]) row.addEventListener('scroll', () => showEnds(row), { passive: true });

  function toolControls() {
    const tools = TOOLS.map(([tool, name]) => {
      const element = iconButton(name, labels[name], () => input.setTool(tool));
      press(element, () => input.state.tool === tool);
      return element;
    });
    const shapes = SHAPES.map(shape => {
      const element = iconButton(shape, labels[shape], () => {
        closePopover();
        input.setTool(shape);
      });
      press(element, () => input.state.tool === shape);
      return element;
    });
    const opener = iconButton('shapes', labels.shapes, () => {});
    press(opener, () => isShape(input.state.tool));
    const shapePanel = panel(...shapes);
    popover(opener, shapePanel, focusFirst(shapePanel));
    return { tools: group(null, ...tools, opener), shapePanel };
  }

  function colourControls() {
    const swatches = INK_PALETTE.map((value, i) => {
      const element = button(labels.colourNames?.[i] ?? `${labels.colour} ${i + 1}`, 'ink-swatch', () => setColour(value));
      element.style.backgroundColor = value;
      press(element, () => colour() === value);
      return element;
    });

    const field = make('input', 'ink-field');
    field.type = 'text';
    field.maxLength = 7;
    field.autocomplete = 'off';
    field.spellcheck = false;
    setName(field, labels.customColour);
    const mark = (isValid: boolean) => field.setAttribute('aria-invalid', String(!isValid));
    const isValid = () => COLOUR.test(field.value.trim());
    const show = () => {
      field.value = colour() ?? '';
      mark(true);
    };
    field.addEventListener('input', () => {
      if (!isValid()) return;
      mark(true);
      setColour(field.value.trim().toLowerCase());
    });
    // Only once it is done, not while it is being typed
    field.addEventListener('change', () => mark(isValid()));
    field.addEventListener('keydown', event => {
      if (event.key !== 'Enter' || event.isComposing) return;
      handled(event);
      mark(isValid());
      if (isValid()) closePopover();
    });
    const picker = createPicker(doc, {
      labels,
      percent: value => format(value, 'percent'),
      onInput(value) {
        beginRecolouring();
        setColour(value);
        field.value = value;
        mark(true);
      },
      onEnd: endRecolouring,
    });
    endPicking = picker.end;
    endPickingKeys = picker.endKeys;
    picker.element.addEventListener('keydown', event => {
      if (event.key !== 'Enter' || event.isComposing) return;
      handled(event);
      closePopover();
    });
    updates.push(() => {
      const value = colour();
      if (value !== null) picker.show(value);
      if (doc.activeElement !== field) show();
    });

    const isCustom = (value: string | null) => value !== null && !(INK_PALETTE as readonly string[]).includes(value);
    /** One where the picker and the field have a popover, and one where they are beside it. */
    const openers = [0, 1].map(() => {
      const opener = button(labels.customColour, 'ink-swatch ink-custom', () => {}, icon(doc, 'custom'));
      press(opener, () => isCustom(colour()));
      updates.push(() => {
        const value = colour();
        opener.style.backgroundColor = isCustom(value) ? value! : '';
      });
      return opener;
    });
    const customPanel = panel();
    customPanel.classList.add('ink-below-strip');
    popover(openers[0], customPanel, () => {
      show();
      // The field would bring up the keyboard of a tablet, over what the picker is for
      if (doc.defaultView?.matchMedia('(pointer: coarse)').matches) {
        picker.square.focus({ preventScroll: true });
        return;
      }
      field.focus();
      field.select();
    });
    const showPicker = (isShown: boolean) => {
      if (!isShown) picker.end();
      picker.element.hidden = !isShown;
      openers[1].setAttribute('aria-expanded', String(isShown));
    };
    openers[1].addEventListener('click', () => {
      const isShown = picker.element.hidden !== false;
      showPicker(isShown);
      if (isShown) picker.element.scrollIntoView?.({ block: 'nearest' });
    });

    const colours = group(labels.colour, ...swatches);
    updates.push(() => {
      colours.hidden = !canColour();
    });
    return { colours, field, picker: picker.element, showPicker, openers, customPanel };
  }

  const canColour = () => hasSelection() || styled() !== null;

  function styleControls() {
    const preset = (i: number) => WIDTH_PRESETS[styled() ?? 'pen'][i];
    const widthOf = () => input.state.styles[styled() ?? 'pen'].width;
    const widths = PRESETS.map(i => {
      const element = button('', `ink-width-${i + 1}`, () => setStyle({ width: preset(i) }), make('span', 'ink-dot'));
      updates.push(() => setName(element, `${labels.width} ${format(preset(i) / TENTHS, 'width')}`));
      press(element, () => widthOf() === preset(i));
      return element;
    });
    const width = slider(labels.width, value => setStyle({ width: value }));
    const widthGroup = group(labels.width, ...widths, width);

    const opacities = OPACITY_PRESETS.shade.map(value => {
      const text = format(value, 'percent');
      const element = button(`${labels.opacity} ${text}`, 'ink-text', () => setStyle({ opacity: value }), doc.createTextNode(text));
      press(element, () => input.state.styles.shade.opacity === value);
      return element;
    });
    const opacity = slider(labels.opacity, value => setStyle({ opacity: value }));
    [opacity.min, opacity.max] = OPACITY_RANGE.map(String);
    const opacityGroup = group(labels.opacity, ...opacities, opacity);

    updates.push(() => {
      const tool = styled();
      widthGroup.hidden = tool === null;
      opacityGroup.hidden = tool !== 'shade';
      if (!tool) return;
      // The range first, as the value has to be in it
      [width.min, width.max] = WIDTH_RANGES[tool].map(String);
      width.value = String(widthOf());
      width.setAttribute('aria-valuetext', format(widthOf() / TENTHS, 'width'));
      opacity.value = String(input.state.styles.shade.opacity);
      opacity.setAttribute('aria-valuetext', format(input.state.styles.shade.opacity, 'percent'));
    });
    return { widthGroup, opacityGroup };
  }

  function selectionControls(): HTMLElement {
    const all = group(
      null,
      iconButton('duplicate', labels.duplicate, () => input.duplicateSelection()),
      iconButton('delete', labels.deleteSelection, () => input.deleteSelection())
    );
    updates.push(() => {
      all.hidden = !hasSelection();
    });
    return all;
  }

  function pageControls() {
    const papers = PAPERS.map(paper => {
      const element = iconButton(paper, labels[paper], () => {
        closePopover();
        if (!input.state.active && session.setPaper(paper)) surface.refresh();
        refresh();
      });
      press(element, () => session.drawing().page.paper === paper);
      return element;
    });
    const opener = iconButton('paper', labels.paper, () => {});
    const undoButton = iconButton('undo', labels.undo, undo);
    const redoButton = iconButton('redo', labels.redo, redo);
    updates.push(() => {
      // Changing it would become part of the stroke, or be undone with it
      for (const element of [opener, ...papers]) element.disabled = input.state.active;
      // The button ends what the picker is doing first
      undoButton.disabled = !session.canUndo && !recolouredFrom;
      redoButton.disabled = !session.canRedo;
    });
    const paperPanel = panel();
    popover(opener, paperPanel, focusFirst(paperPanel));
    return { paper: opener, papers: group(labels.paper, ...papers), paperPanel, history: group(null, undoButton, redoButton), redoButton };
  }

  const viewControls = () =>
    group(
      null,
      iconButton('fit', labels.fit, () => input.fit()),
      iconButton('zoomOut', labels.zoomOut, () => zoom(1 / ZOOM_STEP)),
      iconButton('zoomIn', labels.zoomIn, () => zoom(ZOOM_STEP))
    );

  function fingerControl(): HTMLElement {
    const element = iconButton('finger', labels.fingerDraws, () => input.setFingerDraws(!input.state.fingerDraws));
    press(element, () => input.state.fingerDraws);
    updates.push(() => {
      element.hidden = !options.touchOnly && !surface.touchSeen;
    });
    return element;
  }

  function endControls(): HTMLElement {
    if (options.hideDoneCancel) return make('div', 'ink-end');
    // The word where there is room for it, or else the icon: see ink.css
    const end = (name: 'done' | 'cancel', className: string, onClick: () => void) =>
      button(labels[name], `ink-word ${className}`, onClick, icon(doc, name), make('span', '', doc.createTextNode(labels[name])));
    const cancel = end('cancel', '', () => options.onCancel());
    if (readOnly) return make('div', 'ink-end', cancel);
    return make('div', 'ink-end', end('done', 'ink-done', () => options.onDone()), cancel);
  }

  let silence: number | null = null;
  function stopSilence(): void {
    if (silence !== null) clock.cancelTimeout(silence);
    silence = null;
  }

  /** Says why something had no effect. Always there, or it would not be announced. */
  function liveRegion(): HTMLElement {
    const region = make('div', 'ink-live');
    region.setAttribute('role', 'status');
    region.setAttribute('aria-live', 'polite');
    let said = input.state.refusals;
    const clear = () => {
      stopSilence();
      region.replaceChildren();
    };
    updates.push(() => {
      const { refusal, refusals } = input.state;
      if (refusal === null) {
        if (region.firstChild) clear();
        return;
      }
      if (refusals === said) return;
      said = refusals;
      clear();
      // Another element each time: the same text left in place would not be read out again
      region.append(make('span', '', doc.createTextNode(refusal === 'limit' ? labels.drawingFull : labels.pageEdge)));
      silence = clock.timeout(clear, REFUSAL_MS);
    });
    return region;
  }

  /** Puts together all that changes the drawing, and returns what lays it out for a small screen or not. */
  function build(): (room: Room) => void {
    const { tools, shapePanel } = toolControls();
    const { colours, field, picker, showPicker, openers, customPanel } = colourControls();
    const { widthGroup, opacityGroup } = styleControls();
    const selection = selectionControls();
    const { paper, papers, paperPanel, history, redoButton } = pageControls();
    const redoAlone = group(null);
    const view = viewControls();
    const finger = fingerControl();

    const stylePanel = panel();
    const styleButton = button(labels.style ?? labels.colour, 'ink-swatch', () => {});
    popover(styleButton, stylePanel, focusFirst(stylePanel));
    updates.push(() => {
      styleButton.disabled = !canColour();
      styleButton.style.backgroundColor = colour() ?? '';
    });
    const morePanel = panel();
    const moreButton = iconButton('more', labels.more ?? labels.paper, () => {});
    popover(moreButton, morePanel, focusFirst(morePanel));

    const end = endControls();
    // The end comes last, also after what is hidden: a dialog that keeps the focus
    // inside looks for the last control there is
    root.append(bar, strip, shapePanel, paperPanel, customPanel, stylePanel, morePanel, end, liveRegion());

    return room => {
      const narrow = room !== 'wide';
      open?.close();
      root.classList.toggle('ink-narrow', narrow);
      strip.hidden = narrow;
      openers[0].remove();
      openers[1].remove();
      showPicker(!narrow);
      if (narrow) {
        colours.append(openers[1], field);
        stylePanel.replaceChildren(colours, picker, widthGroup, opacityGroup, selection);
        // With nothing to redo as a rule, it is the one to go where there's no room
        const isTight = room === 'tight';
        (isTight ? redoAlone : history).append(redoButton);
        morePanel.replaceChildren(...(isTight ? [redoAlone] : []), papers, view, finger);
        bar.replaceChildren(styleButton, tools);
        // These have to stay in sight, whatever the row is scrolled to
        end.prepend(moreButton);
        end.prepend(history);
      } else {
        colours.append(openers[0]);
        history.append(redoButton);
        moreButton.remove();
        customPanel.replaceChildren(picker, field);
        strip.replaceChildren(colours, widthGroup, opacityGroup, selection);
        paperPanel.replaceChildren(papers);
        bar.replaceChildren(tools, paper, history, finger, view);
      }
    };
  }

  function refresh(): void {
    const focused = doc.activeElement;
    const hadFocus = focused !== null && root.contains(focused);
    const { clientWidth } = host;
    // A host that isn't shown yet has no width
    const next = clientWidth === 0 || clientWidth >= NARROW ? 'wide' : clientWidth < TIGHT ? 'tight' : 'narrow';
    if (next !== room) {
      room = next;
      arrange(room);
    }
    for (const update of updates) update();
    showEnds(bar);
    showEnds(strip);
    closeStale();
    limitHeight();
    // A control that can't be used any more would lose the focus, and the shortcuts with it
    if (hadFocus && (focused.matches(':disabled') || focused.closest('[hidden]') || !root.contains(doc.activeElement))) {
      surface.element.focus({ preventScroll: true });
    }
  }

  // --- Putting it together

  let arrange: (room: Room) => void;
  if (readOnly) {
    bar.append(viewControls());
    root.append(bar, endControls());
    arrange = room => root.classList.toggle('ink-narrow', room !== 'wide');
  } else {
    for (const tool of Object.keys(DEFAULT_STYLES) as Tool[]) input.setStyle(tool, DEFAULT_STYLES[tool]);
    if (options.touchOnly) input.setFingerDraws(true);
    arrange = build();
  }

  const toolbar: Toolbar = {
    refresh,
    readOnly,
    closePopover,
    cancel: () => options.onCancel(),
    destroy() {
      endPicking();
      stopSilence();
      host.removeEventListener('keydown', onKey);
      surface.element.removeEventListener('keydown', onKey);
      doc.removeEventListener('pointerdown', onPress, true);
      updates.length = 0;
      open = null;
      root.remove();
    },
  };
  const onKey = (event: KeyboardEvent) => void handleInkKey(event, surface, toolbar);

  host.append(root);
  host.addEventListener('keydown', onKey);
  surface.element.addEventListener('keydown', onKey);
  doc.addEventListener('pointerdown', onPress, true);
  refresh();
  return toolbar;
}
