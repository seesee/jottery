/**
 * The colour picker: a square of saturation and brightness, and a slider for the hue.
 * It isn't an `<input type="color">`, which is another thing in every browser, nor is
 * the hue an `<input type="range">`: WebKit on iOS moves one only by its thumb, so a
 * press elsewhere on the rainbow would do nothing.
 */
import { toHex, toHsv } from './colour';
import type { Hsv } from './colour';

export interface PickerOptions {
  labels: { hue: string; saturationBrightness: string; saturation: string; brightness: string };
  /** Writes a percentage, with its sign. */
  percent(value: number): string;
  /** As it moves, with `#rrggbb`. Also if that is still the same colour. */
  onInput(colour: string): void;
  /** When a drag, or a run of keys on one control, is over, however it ended. */
  onEnd(): void;
}

export interface Picker {
  readonly element: HTMLElement;
  readonly square: HTMLElement;
  /** Shows a colour from elsewhere. What the picker itself has set last it shows already. */
  show(colour: string): void;
  /** Ends a drag or a run of keys that is going on, and keeps what it did. */
  end(): void;
  /** Ends only a run of keys: call it when anything is pressed. */
  endKeys(): void;
}

/** The menu; and touches, or an iPad may take the pen for handwriting. Pointer events come all the same. */
const REFUSED = ['contextmenu', 'touchstart', 'touchmove'];
const LAST_HUE = 359;
const STEP = 1;
const BIG_STEP = 10;

const clamp = (value: number, most: number) => Math.min(most, Math.max(0, value));
const percentOf = (part: number) => Math.round(part * 100);

/** How far a key moves something, across and up, or null if it isn't one that does. */
function stepOf(event: KeyboardEvent): [number, number] | null {
  if (event.ctrlKey || event.metaKey || event.altKey) return null;
  const by = event.shiftKey ? BIG_STEP : STEP;
  switch (event.key) {
    case 'ArrowRight': return [by, 0];
    case 'ArrowLeft': return [-by, 0];
    case 'ArrowUp': return [0, by];
    case 'ArrowDown': return [0, -by];
    case 'PageUp': return [0, BIG_STEP];
    case 'PageDown': return [0, -BIG_STEP];
    case 'Home': return [-Infinity, 0];
    case 'End': return [Infinity, 0];
    default: return null;
  }
}

export function createPicker(doc: Document, { labels, percent, onInput, onEnd }: PickerOptions): Picker {
  /** More than the colour says: a grey has no hue, and black no saturation either. */
  let hsv: Hsv = { h: 0, s: 0, v: 0 };
  let shown = toHex(hsv);
  /** The pointer that is dragging. */
  let held: number | null = null;
  /** Whether keys have moved something since it got the focus. */
  let isStepping = false;

  function render(): void {
    const { h, s, v } = hsv;
    square.element.style.setProperty('--ink-hue', `hsl(${h}, 100%, 50%)`);
    square.moveThumb(s, 1 - v, toHex(hsv));
    square.say(percentOf(s), `${labels.saturation} ${percent(percentOf(s))}, ${labels.brightness} ${percent(percentOf(v))}`);
    const degrees = Math.min(LAST_HUE, Math.round(h));
    hue.moveThumb(degrees / LAST_HUE, 0.5, toHex({ h, s: 1, v: 1 }));
    hue.say(degrees, `${degrees}°`);
  }

  function set(change: Partial<Hsv>): void {
    hsv = { ...hsv, ...change };
    shown = toHex(hsv);
    onInput(shown);
    // Even if the colour is still the same
    render();
  }

  function end(): void {
    if (held === null && !isStepping) return;
    held = null;
    isStepping = false;
    onEnd();
  }

  function endKeys(): void {
    if (isStepping) end();
  }

  /**
   * Something with a thumb, that is dragged or moved with the keys. `place` is told where
   * it was pressed, as parts of its width and height, and `move` how far a key moves it.
   */
  function slider(name: string, className: string, most: number, place: (x: number, y: number) => void, move: (across: number, up: number) => void) {
    const element = doc.createElement('div');
    const thumb = doc.createElement('div');
    thumb.className = 'ink-thumb';
    element.className = className;
    element.append(thumb);
    element.tabIndex = 0;
    element.setAttribute('role', 'slider');
    element.setAttribute('aria-label', name);
    element.setAttribute('aria-valuemin', '0');
    element.setAttribute('aria-valuemax', String(most));

    const follow = (event: PointerEvent) => {
      const { left, top, width, height } = element.getBoundingClientRect();
      if (width > 0 && height > 0) place(clamp((event.clientX - left) / width, 1), clamp((event.clientY - top) / height, 1));
    };
    element.addEventListener('pointerdown', event => {
      // Or the browser would select text, and move the focus elsewhere
      event.preventDefault();
      // With Ctrl, a Mac asks for the menu
      if (held !== null || event.button !== 0 || (event.pointerType === 'mouse' && event.ctrlKey)) return;
      element.focus({ preventScroll: true });
      held = event.pointerId;
      try {
        element.setPointerCapture(held);
      } catch {
        // It has gone already, or was never a real one
      }
      follow(event);
    });
    element.addEventListener('pointermove', event => {
      if (event.pointerId !== held) return;
      // It lifted unseen, and now only hovers
      if (event.pointerType !== 'touch' && event.buttons === 0) end();
      else follow(event);
    });
    for (const type of REFUSED) element.addEventListener(type, event => event.preventDefault(), { passive: false });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture'] as const) {
      element.addEventListener(type, event => {
        if (event.pointerId === held) end();
      });
    }
    element.addEventListener('keydown', event => {
      const step = stepOf(event);
      if (!step) {
        // Such as those for undo. Shift only makes the next step bigger
        if (event.key !== 'Shift') endKeys();
        return;
      }
      // The page and the panel would scroll
      event.preventDefault();
      event.stopPropagation();
      if (held !== null) return;
      isStepping = true;
      move(...step);
    });
    element.addEventListener('blur', endKeys);

    return {
      element,
      moveThumb(x: number, y: number, colour: string) {
        thumb.style.left = `${x * 100}%`;
        thumb.style.top = `${y * 100}%`;
        thumb.style.backgroundColor = colour;
      },
      say(value: number, text: string) {
        element.setAttribute('aria-valuenow', String(value));
        element.setAttribute('aria-valuetext', text);
      },
    };
  }

  const square = slider(
    labels.saturationBrightness,
    'ink-square',
    100,
    (x, y) => set({ s: x, v: 1 - y }),
    // From what is said, so that a step always changes it
    (across, up) => set({
      ...(across === 0 ? {} : { s: clamp(percentOf(hsv.s) + across, 100) / 100 }),
      ...(up === 0 ? {} : { v: clamp(percentOf(hsv.v) + up, 100) / 100 }),
    })
  );
  const hue = slider(
    labels.hue,
    'ink-hue',
    LAST_HUE,
    x => set({ h: Math.round(x * LAST_HUE) }),
    (across, up) => set({ h: clamp(Math.round(hsv.h) + across + up, LAST_HUE) })
  );

  const element = doc.createElement('div');
  element.className = 'ink-picker';
  element.append(square.element, hue.element);
  render();

  return {
    element,
    square: square.element,
    show(colour) {
      if (colour === shown) return;
      const { h, s, v } = toHsv(colour);
      hsv = { h: s === 0 ? hsv.h : h, s, v };
      shown = colour;
      render();
    },
    end,
    endKeys,
  };
}
