/**
 * The controls over the canvas. Every word comes from the host, in `labels`, and
 * the looks from ink.css. The toolbar keeps no state of its own but which popover
 * is open: `refresh` shows what the session and the input say.
 */
import { PAPERS } from '../format';
import type { Paper, Tool } from '../format';
import type { ShapeKind } from '../geometry';
import type { ToolChoice } from '../input';
import { icon } from './icons';
import type { IconName } from './icons';
import { DEFAULT_STYLES, INK_PALETTE, OPACITY_PRESETS, OPACITY_RANGE, WIDTH_PRESETS, WIDTH_RANGES } from './palette';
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
}

export interface ToolbarOptions {
  labels: ToolbarLabels;
  /** Whether the device has no pointer but fingers, as far as is known. They then draw from the start. */
  touchOnly: boolean;
  /** Only the zoom and Cancel, for a surface that is `readOnly` too. */
  readOnly?: boolean;
  onDone(): void;
  /** Also when Escape is pressed and there is nothing else for it to close. */
  onCancel(): void;
}

export interface Toolbar {
  /** Call it from the surface's `onChange`. */
  refresh(): void;
  destroy(): void;
}

const TOOLS: [ToolChoice, IconName & keyof ToolbarLabels][] = [
  ['pen', 'pen'],
  ['pencil', 'pencil'],
  ['shade', 'shade'],
  ['eraser', 'eraser'],
  ['area-eraser', 'areaEraser'],
  ['lasso', 'lasso'],
];
const SHAPES: ShapeKind[] = ['line', 'arrow', 'rectangle', 'ellipse'];
const TOOL_KEYS: Record<string, ToolChoice> = { p: 'pen', n: 'pencil', h: 'shade', e: 'eraser', l: 'lasso' };
const PRESETS = [0, 1, 2];
const COLOUR = /^#[0-9a-f]{6}$/i;
const ZOOM_STEP = 1.25;
const TENTHS = 10;

export function mountToolbar(host: HTMLElement, surface: Surface, options: ToolbarOptions): Toolbar {
  const doc = host.ownerDocument;
  const { labels, readOnly = false } = options;
  const { session, input } = surface;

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

  // --- Popovers: a button, and what it opens just below. One at a time

  let open: { close(): void; owner: HTMLElement; holder: HTMLElement } | null = null;

  function popover(owner: HTMLButtonElement, content: Node[], onOpen: () => void = () => {}): HTMLElement {
    const panel = make('div', 'ink-popover', ...content);
    const holder = make('div', 'ink-holder', owner, panel);
    panel.hidden = true;
    owner.setAttribute('aria-expanded', 'false');
    const close = () => {
      panel.hidden = true;
      owner.setAttribute('aria-expanded', 'false');
      open = null;
    };
    owner.addEventListener('click', () => {
      const wasOpen = !panel.hidden;
      open?.close();
      if (wasOpen) return;
      panel.hidden = false;
      owner.setAttribute('aria-expanded', 'true');
      open = { close, owner, holder };
      panel.classList.remove('ink-popover-end');
      const isOutside = panel.getBoundingClientRect().right > root.getBoundingClientRect().right;
      panel.classList.toggle('ink-popover-end', isOutside);
      onOpen();
    });
    return holder;
  }

  /** Closes the popover, and puts the focus where it was opened from. */
  function closePopover(): boolean {
    if (!open) return false;
    const { owner, close } = open;
    close();
    owner.focus();
    return true;
  }

  const onPressElsewhere = (event: Event) => {
    if (open && !event.composedPath().includes(open.holder)) open.close();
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

  function undo(): void {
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

  // --- The controls, in order

  function toolControls(): Node[] {
    const tools = TOOLS.map(([tool, name]) => {
      const element = iconButton(name, labels[name], () => input.setTool(tool));
      press(element, () => input.state.tool === tool);
      return element;
    });
    const shapes = SHAPES.map(shape => {
      const element = iconButton(shape, labels[shape], () => {
        input.setTool(shape);
        closePopover();
      });
      press(element, () => input.state.tool === shape);
      return element;
    });
    const opener = iconButton('shapes', labels.shapes, () => {});
    press(opener, () => isShape(input.state.tool));
    return [group(null, ...tools, popover(opener, shapes))];
  }

  function colourControls(): Node[] {
    const swatches = INK_PALETTE.map((value, i) => {
      // By number: the colours have no names of their own
      const element = button(`${labels.colour} ${i + 1}`, 'ink-swatch', () => setColour(value));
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

    const isCustom = (value: string | null) => value !== null && !(INK_PALETTE as readonly string[]).includes(value);
    const opener = button(labels.customColour, 'ink-swatch ink-custom', () => {}, icon(doc, 'custom'));
    press(opener, () => isCustom(colour()));
    updates.push(() => {
      const value = colour();
      opener.style.backgroundColor = isCustom(value) ? value! : '';
    });
    const custom = popover(opener, [field], () => {
      field.value = colour() ?? '';
      mark(true);
      field.focus();
      field.select();
    });

    const all = group(labels.colour, ...swatches, custom);
    updates.push(() => {
      all.hidden = !hasSelection() && styled() === null;
    });
    return [all];
  }

  function styleControls(): Node[] {
    const widths = PRESETS.map(i => {
      const element = button('', `ink-width-${i + 1}`, () => setStyle({ width: WIDTH_PRESETS[styled() ?? 'pen'][i] }), make('span', 'ink-dot'));
      updates.push(() => setName(element, `${labels.width} ${WIDTH_PRESETS[styled() ?? 'pen'][i] / TENTHS}`));
      press(element, () => input.state.styles[styled() ?? 'pen'].width === WIDTH_PRESETS[styled() ?? 'pen'][i]);
      return element;
    });
    const width = slider(labels.width, value => setStyle({ width: value }));
    const widthGroup = group(labels.width, ...widths, width);

    const opacities = OPACITY_PRESETS.shade.map(value => {
      const text = `${value}%`;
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
      width.value = String(input.state.styles[tool].width);
      width.setAttribute('aria-valuetext', String(input.state.styles[tool].width / TENTHS));
      opacity.value = String(input.state.styles.shade.opacity);
      opacity.setAttribute('aria-valuetext', `${input.state.styles.shade.opacity}%`);
    });
    return [widthGroup, opacityGroup];
  }

  function selectionControls(): Node[] {
    const all = group(
      null,
      iconButton('duplicate', labels.duplicate, () => input.duplicateSelection()),
      iconButton('delete', labels.deleteSelection, () => input.deleteSelection())
    );
    updates.push(() => {
      all.hidden = !hasSelection();
    });
    return [all];
  }

  function pageControls(): Node[] {
    const setPaper = (paper: Paper) => {
      if (!input.state.active && session.setPaper(paper)) surface.refresh();
      closePopover();
      refresh();
    };
    const papers = PAPERS.map(paper => {
      const element = iconButton(paper, labels[paper], () => setPaper(paper));
      press(element, () => session.drawing().page.paper === paper);
      return element;
    });
    const opener = iconButton('paper', labels.paper, () => {});
    const undoButton = iconButton('undo', labels.undo, undo);
    const redoButton = iconButton('redo', labels.redo, redo);
    updates.push(() => {
      // Changing it would become part of the stroke, or be undone with it
      for (const element of [opener, ...papers]) element.disabled = input.state.active;
      undoButton.disabled = !session.canUndo;
      redoButton.disabled = !session.canRedo;
    });
    return [group(null, popover(opener, papers), undoButton, redoButton)];
  }

  function viewControls(): Node[] {
    return [
      group(
        null,
        iconButton('fit', labels.fit, () => input.fit()),
        iconButton('zoomOut', labels.zoomOut, () => zoom(1 / ZOOM_STEP)),
        iconButton('zoomIn', labels.zoomIn, () => zoom(ZOOM_STEP))
      ),
    ];
  }

  function fingerControl(): Node {
    const element = iconButton('finger', labels.fingerDraws, () => input.setFingerDraws(!input.state.fingerDraws));
    press(element, () => input.state.fingerDraws);
    updates.push(() => {
      element.hidden = !options.touchOnly && !surface.touchSeen;
    });
    return element;
  }

  function endControls(): Node {
    const cancel = make('button', 'ink-button ink-text', doc.createTextNode(labels.cancel));
    cancel.type = 'button';
    cancel.addEventListener('click', () => options.onCancel());
    const all = make('div', 'ink-group ink-end', cancel);
    if (!readOnly) {
      const done = make('button', 'ink-button ink-text ink-done', doc.createTextNode(labels.done));
      done.type = 'button';
      done.addEventListener('click', () => options.onDone());
      all.prepend(done);
    }
    return all;
  }

  /** Says why something had no effect. Always there, or it would not be announced. */
  function liveRegion(): Node {
    const region = make('div', 'ink-live');
    region.setAttribute('role', 'status');
    region.setAttribute('aria-live', 'polite');
    updates.push(() => {
      const { refusal } = input.state;
      const text = refusal === null ? '' : refusal === 'limit' ? labels.drawingFull : labels.pageEdge;
      if (region.textContent !== text) region.textContent = text;
    });
    return region;
  }

  function refresh(): void {
    for (const update of updates) update();
    // A control that can't be used any more would lose the focus, and the shortcuts with it
    const focused = doc.activeElement;
    if (focused && root.contains(focused) && (focused.matches(':disabled') || focused.closest('[hidden]'))) {
      surface.element.focus({ preventScroll: true });
    }
  }

  // --- Keys

  /** The page has shortcuts of its own, which must not act on what lies beneath. */
  function handled(event: Event): void {
    event.preventDefault();
    event.stopPropagation();
  }

  function onKey(event: KeyboardEvent): void {
    // The host may hold the surface, and hears it again then
    if (event.defaultPrevented || event.isComposing) return;
    const target = event.target as Element;
    if (event.key === 'Escape') {
      handled(event);
      if (closePopover()) return;
      if (hasSelection()) input.clearSelection();
      else options.onCancel();
      return;
    }
    // What is typed is the field's own
    if (target.matches('input:not([type=range]), textarea, select, [contenteditable]')) return;

    const key = event.key.toLowerCase();
    if (event.altKey) return;
    if (event.ctrlKey || event.metaKey) {
      const isRedo = (key === 'z' && event.shiftKey) || (key === 'y' && event.ctrlKey && !event.metaKey);
      if (key !== 'z' && !isRedo) return;
      handled(event);
      if (readOnly) return;
      if (isRedo) redo();
      else undo();
    } else if (key === 'delete' || key === 'backspace') {
      // Even with nothing selected: the page might delete the note
      handled(event);
      if (!readOnly) input.deleteSelection();
    } else if (Object.hasOwn(TOOL_KEYS, key) && !readOnly) {
      handled(event);
      input.setTool(TOOL_KEYS[key]);
    }
  }

  // --- Putting it together

  const root = make('div', 'ink-toolbar');
  if (readOnly) {
    root.append(...viewControls(), endControls());
  } else {
    for (const tool of Object.keys(DEFAULT_STYLES) as Tool[]) input.setStyle(tool, DEFAULT_STYLES[tool]);
    if (options.touchOnly) input.setFingerDraws(true);
    root.append(
      ...toolControls(), ...colourControls(), ...styleControls(), ...selectionControls(),
      ...pageControls(), ...viewControls(), fingerControl(), endControls(), liveRegion()
    );
  }
  host.append(root);
  host.addEventListener('keydown', onKey);
  surface.element.addEventListener('keydown', onKey);
  doc.addEventListener('pointerdown', onPressElsewhere, true);
  refresh();

  return {
    refresh,
    destroy() {
      host.removeEventListener('keydown', onKey);
      surface.element.removeEventListener('keydown', onKey);
      doc.removeEventListener('pointerdown', onPressElsewhere, true);
      updates.length = 0;
      root.remove();
    },
  };
}
