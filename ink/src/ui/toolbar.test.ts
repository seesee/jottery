import { afterEach, describe, expect, it, vi } from 'vitest';
import { LIMITS } from '../index';
import type { Tool, ToolChoice } from '../index';
import { drawingOf, stroke, uuid } from '../testSession';
import type { SurfaceOptions } from './surface';
import { pointerEvent, resizeTo, setUpSurface } from './testClock';
import { DEFAULT_STYLES, INK_PALETTE, OPACITY_PRESETS, WIDTH_PRESETS, handleInkKey, mountToolbar } from './index';
import type { ToolbarLabels, ToolbarOptions } from './index';

const NAMES = [
  'pen', 'pencil', 'shade', 'eraser', 'areaEraser', 'lasso', 'line', 'arrow', 'rectangle', 'ellipse', 'shapes',
  'colour', 'customColour', 'width', 'opacity', 'paper', 'plain', 'ruled', 'grid', 'dots', 'undo', 'redo',
  'fingerDraws', 'fit', 'zoomIn', 'zoomOut', 'duplicate', 'deleteSelection', 'done', 'cancel', 'drawingFull', 'pageEdge',
  'style', 'more', 'hue', 'saturationBrightness', 'saturation', 'brightness',
] as const satisfies readonly (keyof ToolbarLabels)[];
/** Without a letter, so that any letter found is one the toolbar made up. */
const L = Object.fromEntries(NAMES.map((name, i) => [name, `«${i + 1}»`])) as unknown as ToolbarLabels & { style: string; more: string };

afterEach(() => {
  document.body.replaceChildren();
});

const line = (id: number, y: number, more = {}) => stroke(id, [1000, y * 10, 128, 0, 2000, 0, 128, 0], more);

function setUp(options: Partial<ToolbarOptions> = {}, surfaceOptions: Partial<SurfaceOptions> = {}, width = 1000) {
  let refresh = () => {};
  const all = setUpSurface(surfaceOptions, () => refresh());
  const host = document.createElement('div');
  document.body.append(host);
  resizeTo(host, width, 100);
  const onDone = vi.fn();
  const onCancel = vi.fn();
  const toolbar = mountToolbar(host, all.surface, { labels: L, touchOnly: false, onDone, onCancel, ...options });
  refresh = toolbar.refresh;

  const isShown = (node: Element) => !node.closest('[hidden]');
  const controls = () => [...host.querySelectorAll<HTMLElement>('button, input')].filter(isShown);
  const nameOf = (node: Element) => node.getAttribute('aria-label') ?? node.textContent ?? '';
  const find = (name: string, kind = 'button') => controls().find(node => nameOf(node) === name && node.matches(kind));
  const get = (name: string, kind = 'button') => {
    const node = find(name, kind);
    if (!node) throw new Error(`No ${kind} ${name}`);
    return node;
  };
  const click = (name: string) => get(name).click();
  const pressed = (name: string) => get(name).getAttribute('aria-pressed');
  const slide = (name: string, value: number) => {
    const slider = get(name, 'input[type=range]') as HTMLInputElement;
    slider.value = String(value);
    slider.dispatchEvent(new Event('input', { bubbles: true }));
  };
  const key = (name: string, init: KeyboardEventInit = {}, target: Element = all.surface.element) => {
    const event = new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true, ...init });
    target.dispatchEvent(event);
    return event;
  };
  return { ...all, toolbarHost: host, toolbar, onDone, onCancel, controls, nameOf, find, get, click, pressed, slide, key };
}

const swatch = (i: number) => `${L.colour} ${i + 1}`;
const widthOf = (width: number) => `${L.width} ${width / 10}`;
const opacityOf = (opacity: number) => `${L.opacity} ${opacity}%`;

describe('names', () => {
  it('has one for every control, all from the labels', () => {
    const { toolbarHost, click, surface, nameOf } = setUp({ touchOnly: true }, { drawing: drawingOf([line(1, 100)]) });
    click(L.shade);
    surface.input.setSelection([uuid(1)]);
    const all = [...toolbarHost.querySelectorAll('button, input')];
    expect(all.length).toBeGreaterThan(30);
    for (const node of all) {
      expect(nameOf(node).trim()).not.toBe('');
      expect(node.matches('button[type=button], input[type=range], input[type=text]')).toBe(true);
    }
    const said: (string | null)[] = [toolbarHost.textContent];
    for (const node of toolbarHost.querySelectorAll('*')) {
      for (const name of ['aria-label', 'title', 'placeholder', 'aria-description', 'aria-valuetext', 'alt']) {
        said.push(node.getAttribute(name));
      }
    }
    expect(said.filter(text => text && /\p{L}/u.test(text))).toEqual([]);
    for (const icon of toolbarHost.querySelectorAll('svg')) expect(icon.getAttribute('aria-hidden')).toBe('true');
  });

  it('uses every label somewhere', () => {
    const html = [1000, 400].map(width => setUp({ touchOnly: true }, {}, width).toolbarHost.innerHTML).join();
    const announced = [L.drawingFull, L.pageEdge];
    for (const label of Object.values(L)) if (!announced.includes(label)) expect(html).toContain(label);
  });
});

describe('tools', () => {
  it.each([
    ['pen', L.pen], ['pencil', L.pencil], ['shade', L.shade], ['eraser', L.eraser], ['area-eraser', L.areaEraser], ['lasso', L.lasso],
  ] as [ToolChoice, string][])('chooses the %s', (tool, name) => {
    const { surface, click, pressed } = setUp();
    surface.input.setTool('line');
    expect(pressed(name)).toBe('false');
    click(name);
    expect(surface.input.state.tool).toBe(tool);
    expect(pressed(name)).toBe('true');
    expect([L.pen, L.pencil, L.shade, L.eraser, L.areaEraser, L.lasso].filter(other => pressed(other) === 'true')).toEqual([name]);
  });

  it('has the shapes behind one button, which shows that one is in use', () => {
    const { surface, click, pressed, get, find } = setUp();
    expect(find(L.arrow)).toBeUndefined();
    expect(get(L.shapes).getAttribute('aria-expanded')).toBe('false');
    click(L.shapes);
    expect(get(L.shapes).getAttribute('aria-expanded')).toBe('true');
    for (const name of [L.line, L.arrow, L.rectangle, L.ellipse]) expect(find(name)).toBeDefined();
    click(L.arrow);
    expect(surface.input.state.tool).toBe('arrow');
    expect(find(L.arrow)).toBeUndefined();
    expect(pressed(L.shapes)).toBe('true');
    click(L.shapes);
    expect(pressed(L.arrow)).toBe('true');
    // Anywhere else closes it
    document.body.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    expect(find(L.arrow)).toBeUndefined();
  });

  it('keeps a popover inside the toolbar', () => {
    const { get, toolbarHost } = setUp();
    const popover = toolbarHost.querySelector(`[aria-label="${L.line}"]`)!.closest('.ink-popover')!;
    toolbarHost.firstElementChild!.getBoundingClientRect = () => new DOMRect(0, 0, 300, 50);
    popover.getBoundingClientRect = () => new DOMRect(200, 50, 180, 50);
    get(L.shapes).click();
    expect(popover.classList.contains('ink-popover-end')).toBe(true);
  });
});

describe('styles', () => {
  it('begin as the defaults, and each tool keeps its own', () => {
    const { surface, click, pressed, slide } = setUp();
    expect(surface.input.state.styles).toEqual(DEFAULT_STYLES);
    click(swatch(2));
    click(widthOf(WIDTH_PRESETS.pen[2]));
    click(L.pencil);
    expect(pressed(swatch(1))).toBe('true');
    click(swatch(5));
    slide(L.width, 33);
    click(L.pen);
    expect(surface.input.state.styles).toMatchObject({
      pen: { colour: INK_PALETTE[2], width: 48, opacity: 100 },
      pencil: { colour: INK_PALETTE[5], width: 33, opacity: 80 },
      shade: DEFAULT_STYLES.shade,
    });
    expect([pressed(swatch(2)), pressed(swatch(5)), pressed(widthOf(48))]).toEqual(['true', 'false', 'true']);
  });

  it('has a slider that follows the tool', () => {
    const { get, click } = setUp();
    const slider = () => get(L.width, 'input') as HTMLInputElement;
    expect(slider().value).toBe('24');
    click(L.shade);
    expect(slider().value).toBe('200');
    for (const tool of ['pen', 'pencil', 'shade'] as Tool[]) {
      click(L[tool as 'pen']);
      for (const width of WIDTH_PRESETS[tool]) {
        expect(width).toBeGreaterThanOrEqual(Number(slider().min));
        expect(width).toBeLessThanOrEqual(Number(slider().max));
      }
    }
  });

  it('offers opacity for shade only', () => {
    const { surface, find, click, slide, pressed } = setUp();
    for (const tool of [L.pen, L.pencil, L.eraser, L.lasso]) {
      click(tool);
      expect(find(L.opacity, 'input')).toBeUndefined();
      expect(find(opacityOf(OPACITY_PRESETS.shade[0]))).toBeUndefined();
    }
    click(L.shade);
    click(opacityOf(20));
    expect(pressed(opacityOf(20))).toBe('true');
    expect(surface.input.state.styles.shade.opacity).toBe(20);
    slide(L.opacity, 42);
    expect(surface.input.state.styles.shade.opacity).toBe(42);
  });

  it('offers a shape the style of the pen, and an eraser none', () => {
    const { surface, find, click } = setUp();
    surface.input.setTool('rectangle');
    click(swatch(3));
    expect(surface.input.state.styles.pen.colour).toBe(INK_PALETTE[3]);
    for (const tool of [L.eraser, L.areaEraser, L.lasso]) {
      click(tool);
      expect([find(swatch(0)), find(L.width, 'input')]).toEqual([undefined, undefined]);
    }
  });
});

describe('a colour of one\'s own', () => {
  const open = () => {
    const all = setUp();
    all.click(L.customColour);
    const field = all.get(L.customColour, 'input') as HTMLInputElement;
    const enter = (value: string) => {
      field.value = value;
      field.dispatchEvent(new Event('input', { bubbles: true }));
      field.dispatchEvent(new Event('change', { bubbles: true }));
    };
    return { ...all, field, enter };
  };

  it('is taken if it is one', () => {
    const { surface, field, enter, pressed } = open();
    expect(document.activeElement).toBe(field);
    expect(field.value).toBe('#1a1a1a');
    enter('#AbCdEf');
    expect(surface.input.state.styles.pen.colour).toBe('#abcdef');
    expect(field.getAttribute('aria-invalid')).toBe('false');
    expect(pressed(L.customColour)).toBe('true');
    expect(pressed(swatch(0))).toBe('false');
  });

  it('is refused, and marked, if it is none', () => {
    const { surface, field, enter } = open();
    for (const bad of ['red', '#abc', '#12345g', '', '#1234567', 'x#123456']) {
      enter(bad);
      expect(field.getAttribute('aria-invalid')).toBe('true');
    }
    expect(surface.input.state.styles.pen).toEqual(DEFAULT_STYLES.pen);
    enter('#123456');
    expect(field.getAttribute('aria-invalid')).toBe('false');
  });

  it('is not marked while it is being typed', () => {
    const { field } = open();
    field.value = '#12';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    expect(field.getAttribute('aria-invalid')).toBe('false');
  });

  it('has its keys to itself, and closes with Enter or Escape', () => {
    const { surface, field, key, find, click, get, onCancel } = open();
    for (const name of ['e', 'Backspace', 'Delete']) expect(key(name, {}, field).defaultPrevented).toBe(false);
    expect(surface.input.state.tool).toBe('pen');
    key('Enter', {}, field);
    expect(find(L.customColour, 'input')).toBeUndefined();
    expect(document.activeElement).toBe(get(L.customColour));
    click(L.customColour);
    key('Escape', {}, field);
    expect(find(L.customColour, 'input')).toBeUndefined();
    expect(onCancel).not.toHaveBeenCalled();
  });
});

describe('the colour picker', () => {
  /** With a square of 200 by 100 and a hue slider of 359, so that a pixel is a degree. */
  const setUpPicker = (options: Parameters<typeof setUp>[0] = {}, surfaceOptions: Parameters<typeof setUp>[1] = {}, width = 1000) => {
    const all = setUp(options, surfaceOptions, width);
    const { toolbarHost, get } = all;
    const picker = toolbarHost.querySelector<HTMLElement>('.ink-picker')!;
    const slider = (name: string) => toolbarHost.querySelector<HTMLElement>(`[role=slider][aria-label="${name}"]`)!;
    const [square, hue] = [slider(L.saturationBrightness), slider(L.hue)];
    square.getBoundingClientRect = () => new DOMRect(100, 100, 200, 100);
    hue.getBoundingClientRect = () => new DOMRect(100, 220, 359, 44);
    const point = (target: Element, type: string, x: number, y: number, init = {}) => {
      const event = pointerEvent(type, x, y, init);
      target.dispatchEvent(event);
      return event;
    };
    const dragOn = (target: Element, places: [number, number][]) => {
      places.forEach(([x, y], i) => point(target, i === 0 ? 'pointerdown' : 'pointermove', x, y));
      const [x, y] = places[places.length - 1];
      point(target, 'pointerup', x, y, { buttons: 0 });
    };
    const field = () => get(L.customColour, 'input') as HTMLInputElement;
    const type = (value: string) => {
      field().value = value;
      field().dispatchEvent(new Event('input', { bubbles: true }));
    };
    const isOpen = () => !picker.closest('[hidden]');
    const thumb = (target: Element) => {
      const { left, top } = target.querySelector<HTMLElement>('.ink-thumb')!.style;
      return [left, top].map(value => Math.round(parseFloat(value)));
    };
    const penColour = () => all.surface.input.state.styles.pen.colour;
    return { ...all, picker, square, hue, point, dragOn, field, type, isOpen, thumb, penColour };
  };
  const opened = (...args: Parameters<typeof setUpPicker>) => {
    const all = setUpPicker(...args);
    all.click(L.customColour);
    return all;
  };
  const valueOf = (slider: Element) => Number(slider.getAttribute('aria-valuenow'));
  const said = (s: number, v: number) => `${L.saturation} ${s}%, ${L.brightness} ${v}%`;

  it('opens with the field, showing the colour in use', () => {
    const { click, isOpen, square, hue, thumb } = setUpPicker();
    expect(isOpen()).toBe(false);
    click(swatch(2));
    click(L.customColour);
    expect(isOpen()).toBe(true);
    // #c62828
    expect(thumb(square)).toEqual([80, 22]);
    expect(square.getAttribute('aria-valuetext')).toBe(said(80, 78));
    expect(valueOf(hue)).toBe(0);
  });

  it('sets the colour as the square is dragged, and writes it in the field', () => {
    const { square, point, penColour, field, type, thumb, pressed, get } = opened();
    type('#ff0000');
    point(square, 'pointerdown', 300, 100);
    expect(penColour()).toBe('#ff0000');
    point(square, 'pointermove', 200, 150);
    expect([penColour(), field().value]).toEqual(['#804040', '#804040']);
    expect(thumb(square)).toEqual([50, 50]);
    expect([pressed(L.customColour), get(L.customColour).style.backgroundColor]).toEqual(['true', '#804040']);
    // Beyond its edges, too
    point(square, 'pointermove', 900, -50);
    expect(penColour()).toBe('#ff0000');
    point(square, 'pointermove', 100, 150);
    point(square, 'pointerup', 100, 150, { buttons: 0 });
    expect(penColour()).toBe('#808080');
    point(square, 'pointermove', 300, 100);
    expect(penColour()).toBe('#808080');
  });

  it('sets the hue on its slider, wherever that is pressed', () => {
    const { hue, dragOn, type, penColour, field, thumb } = opened();
    type('#ff0000');
    dragOn(hue, [[220, 240]]);
    expect([penColour(), field().value, valueOf(hue)]).toEqual(['#00ff00', '#00ff00', 120]);
    dragOn(hue, [[220, 240], [340, 500]]);
    expect([penColour(), valueOf(hue), thumb(hue)[0]]).toEqual(['#0000ff', 240, 67]);
    dragOn(hue, [[220, 240], [9999, 240]]);
    expect(valueOf(hue)).toBe(359);
  });

  it('follows what is typed, and nothing that is no colour', () => {
    const { square, hue, type, thumb } = opened();
    type('#4080ff');
    expect([thumb(square), valueOf(hue)]).toEqual([[75, 0], 220]);
    type('#408');
    expect([thumb(square), valueOf(hue)]).toEqual([[75, 0], 220]);
  });

  it('keeps the hue where the colour has none', () => {
    const { square, hue, dragOn, type, penColour, thumb } = opened();
    type('#0000ff');
    dragOn(square, [[100, 150]]);
    expect([penColour(), valueOf(hue)]).toEqual(['#808080', 240]);
    dragOn(square, [[250, 200]]);
    // Black, but the thumb stays where it was put
    expect([penColour(), valueOf(hue), thumb(square)]).toEqual(['#000000', 240, [75, 100]]);
    dragOn(square, [[100, 100]]);
    expect([penColour(), valueOf(hue)]).toEqual(['#ffffff', 240]);
    // The slider moves though the colour stays white
    dragOn(hue, [[220, 240]]);
    expect([penColour(), valueOf(hue)]).toEqual(['#ffffff', 120]);
    dragOn(square, [[300, 100]]);
    expect(penColour()).toBe('#00ff00');
    type('#777777');
    expect(valueOf(hue)).toBe(120);
  });

  it('shows a colour that was set elsewhere', () => {
    const { hue, dragOn, surface, click } = opened({}, { drawing: drawingOf([line(1, 100, { colour: '#00ff00' })]) });
    dragOn(hue, [[340, 240]]);
    click(L.pencil);
    click(L.customColour);
    // #5b6570
    expect(valueOf(hue)).toBe(211);
    surface.input.setSelection([uuid(1)]);
    expect(valueOf(hue)).toBe(120);
  });

  it('is moved with the keys', () => {
    const { square, hue, key, type, thumb } = opened();
    type('#804040');
    expect(square.tabIndex).toBe(0);
    expect(hue.tabIndex).toBe(0);
    const steps: [string, boolean, number, number][] = [
      ['ArrowRight', false, 51, 50], ['ArrowUp', false, 51, 51], ['ArrowLeft', false, 50, 51], ['ArrowDown', false, 50, 50],
      ['ArrowRight', true, 60, 50], ['ArrowUp', true, 60, 60], ['ArrowLeft', true, 50, 60], ['ArrowDown', true, 50, 50],
      ['PageUp', false, 50, 60], ['PageDown', false, 50, 50], ['Home', false, 0, 50], ['ArrowLeft', false, 0, 50], ['End', false, 100, 50],
    ];
    for (const [name, shiftKey, s, v] of steps) {
      expect(key(name, { shiftKey }, square).defaultPrevented).toBe(true);
      expect(square.getAttribute('aria-valuetext')).toBe(said(s, v));
      expect(valueOf(square)).toBe(s);
      expect(thumb(square)).toEqual([s, 100 - v]);
    }
    for (const [name, shiftKey, h] of [
      ['ArrowRight', false, 1], ['ArrowUp', false, 2], ['ArrowLeft', false, 1], ['ArrowDown', false, 0], ['ArrowLeft', false, 0],
      ['ArrowRight', true, 10], ['End', false, 359], ['ArrowUp', false, 359], ['PageDown', false, 349], ['Home', false, 0],
    ] as [string, boolean, number][]) {
      key(name, { shiftKey }, hue);
      expect([valueOf(hue), hue.getAttribute('aria-valuetext')]).toEqual([h, `${h}°`]);
    }
    // Those of the system and the browser are theirs
    for (const init of [{ ctrlKey: true }, { metaKey: true }, { altKey: true }]) {
      expect(key('ArrowRight', init, hue).defaultPrevented).toBe(false);
    }
    expect(valueOf(hue)).toBe(0);
  });

  it('closes with Enter or Escape, and gives its button the focus', () => {
    const { square, hue, key, click, isOpen, get, onCancel } = opened();
    for (const [name, target] of [['Enter', square], ['Escape', hue], ['Enter', hue], ['Escape', square]] as const) {
      target.focus();
      key(name, {}, target);
      expect([isOpen(), document.activeElement === get(L.customColour)]).toEqual([false, true]);
      click(L.customColour);
    }
    expect(onCancel).not.toHaveBeenCalled();
  });

  it('is pressed without closing it or drawing, and with one pointer at a time', () => {
    const { square, hue, picker, point, isOpen, strokes, penColour, type } = opened({ touchOnly: true });
    type('#ff0000');
    for (const target of [square, hue, picker]) {
      for (const pointerType of ['mouse', 'touch', 'pen']) {
        point(target, 'pointerdown', 300, 100, { pointerType });
        point(target, 'pointermove', 300, 110, { pointerType });
        point(target, 'pointerup', 300, 110, { pointerType, buttons: 0 });
      }
    }
    expect([isOpen(), strokes()]).toEqual([true, []]);

    type('#ff0000');
    point(square, 'pointerdown', 300, 100, { pointerId: 1 });
    expect(document.activeElement).toBe(square);
    point(square, 'pointerdown', 100, 200, { pointerId: 2 });
    point(square, 'pointermove', 100, 200, { pointerId: 2 });
    point(square, 'pointerup', 100, 200, { pointerId: 2 });
    expect(penColour()).toBe('#ff0000');
    point(square, 'pointermove', 100, 100, { pointerId: 1 });
    expect(penColour()).toBe('#ffffff');
    point(square, 'pointerup', 100, 100, { pointerId: 1, buttons: 0 });
    // The other buttons of a mouse do nothing, nor does what asks for the menu on a Mac
    for (const init of [{ button: 2, buttons: 2 }, { ctrlKey: true }]) {
      point(square, 'pointerdown', 300, 100, { pointerType: 'mouse', ...init });
      point(square, 'pointermove', 300, 100, { pointerType: 'mouse', ...init });
      expect(penColour()).toBe('#ffffff');
    }
  });

  it('lets go of a pointer that lifted unseen, and only hovers now', () => {
    const { square, point, penColour } = opened();
    for (const pointerType of ['mouse', 'pen']) {
      point(square, 'pointerdown', 300, 100, { pointerType });
      const before = penColour();
      point(square, 'pointermove', 100, 100, { pointerType, buttons: 0 });
      point(square, 'pointermove', 100, 100, { pointerType });
      expect(penColour()).toBe(before);
    }
  });

  it.each(['contextmenu', 'touchstart', 'touchmove'])('keeps the system from acting on a press of its own: %s', type => {
    const { square, hue } = opened();
    for (const target of [square, hue]) {
      const event = new Event(type, { bubbles: true, cancelable: true });
      target.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
    }
  });

  it('keeps its keys from the page', () => {
    const { square, hue, key } = opened();
    const heard = vi.fn();
    document.addEventListener('keydown', heard);
    try {
      for (const target of [square, hue]) for (const name of ['ArrowUp', 'ArrowRight', 'Home', 'PageDown']) key(name, {}, target);
      expect(heard).not.toHaveBeenCalled();
    } finally {
      document.removeEventListener('keydown', heard);
    }
  });

  it.each([true, false])('has the focus from the start where a keyboard would come up over it: %s', isCoarse => {
    const asked = vi.spyOn(window, 'matchMedia').mockImplementation(query => ({ matches: isCoarse && query === '(pointer: coarse)' }) as MediaQueryList);
    try {
      const { square, field } = opened();
      expect(document.activeElement).toBe(isCoarse ? square : field());
    } finally {
      asked.mockRestore();
    }
  });

  it('holds on to the pointer', () => {
    const { square, point } = opened();
    square.setPointerCapture = vi.fn();
    point(square, 'pointerdown', 300, 100, { pointerId: 7 });
    expect(square.setPointerCapture).toHaveBeenCalledWith(7);
  });

  describe('with a selection', () => {
    const selected = (width = 1000) => {
      const all = setUpPicker({}, { drawing: drawingOf([line(1, 100, { colour: '#ff0000' }), line(2, 200)]) }, width);
      all.click(L.lasso);
      all.surface.input.setSelection([uuid(1), uuid(2)]);
      if (width < 640) all.click(L.style);
      all.click(L.customColour);
      return { ...all, colours: () => all.strokes().map(({ colour }) => colour) };
    };

    it.each([1000, 320])('recolours it in one undo step for each drag, %d wide', width => {
      const { square, hue, dragOn, colours, surface } = selected(width);
      dragOn(square, [[300, 100], [250, 120], [200, 150], [300, 100]]);
      const first = colours();
      expect(first[0]).toBe(first[1]);
      dragOn(hue, [[110, 240], [150, 240], [220, 240]]);
      expect(colours()).toEqual(['#00ff00', '#00ff00']);
      expect(surface.session.undo()).toBe(true);
      expect(colours()).toEqual(first);
      expect(surface.session.undo()).toBe(true);
      expect(colours()).toEqual(['#ff0000', '#1a1a1a']);
      expect(surface.session.canUndo).toBe(false);
      surface.session.redo();
      expect(colours()).toEqual(first);
    });

    it('can be undone as soon as the pointer lifts', () => {
      const { square, dragOn, get } = selected();
      dragOn(square, [[300, 100], [200, 150]]);
      expect((get(L.undo) as HTMLButtonElement).disabled).toBe(false);
    });

    /** Whether what was done can be undone, and nothing is left open that another step would run into. */
    const expectEnded = ({ surface: { session }, colours }: ReturnType<typeof selected>) => {
      expect(session.canUndo).toBe(true);
      expect(() => session.begin()).not.toThrow();
      session.commit();
      session.undo();
      expect([colours(), session.canUndo]).toEqual([['#ff0000', '#1a1a1a'], false]);
    };
    type Selected = ReturnType<typeof selected>;
    const turn = ({ toolbarHost, host, surface }: Selected, width: number) => {
      resizeTo(toolbarHost, width, 50);
      resizeTo(host, width, 400);
      surface.layout();
    };
    const exits: [string, number, (all: Selected) => void][] = [
      ['the pointer is cancelled', 1000, ({ square, point }) => point(square, 'pointercancel', 200, 150, { buttons: 0 })],
      ['the pointer is captured by something else', 1000, ({ square, point }) => point(square, 'lostpointercapture', 200, 150)],
      ['the pointer lifted unseen', 1000, ({ square, point }) => point(square, 'pointermove', 200, 150, { buttons: 0 })],
      ['the toolbar goes', 1000, ({ toolbar }) => toolbar.destroy()],
      ['a large screen becomes a small one', 1000, all => turn(all, 320)],
      ['a small screen becomes a large one', 320, all => turn(all, 1000)],
      ['the picker is hidden', 320, ({ click }) => click(L.customColour)],
      ['the panel closes', 1000, ({ toolbar }) => toolbar.closePopover()],
    ];

    it.each(exits)('ends a drag when %s', (_, width, exit) => {
      const all = selected(width);
      all.point(all.square, 'pointerdown', 300, 100);
      all.point(all.square, 'pointermove', 200, 150);
      expect(all.surface.session.canUndo).toBe(false);
      exit(all);
      expectEnded(all);
    });

    const keyExits: typeof exits = [
      ...exits.slice(3),
      ['the focus goes elsewhere', 1000, ({ field }) => field().focus()],
      ['another key is pressed', 1000, ({ square, key }) => key('Meta', { metaKey: true }, square)],
      ['Escape closes the picker', 1000, ({ square, key }) => key('Escape', {}, square)],
      ['something is pressed', 320, ({ get }) => get(swatch(1)).dispatchEvent(pointerEvent('pointerdown', 0, 0))],
    ];

    it.each(keyExits)('makes a run of keys one step, which ends when %s', (_, width, exit) => {
      const all = selected(width);
      all.square.focus();
      for (let i = 0; i < 10; i++) {
        all.key(i % 2 ? 'ArrowDown' : 'ArrowLeft', { repeat: i > 5 }, all.square);
        // A step to be bigger with Shift is one of the run
        all.key('Shift', { shiftKey: true }, all.square);
      }
      expect(all.surface.session.canUndo).toBe(false);
      exit(all);
      expectEnded(all);
    });

    it('makes one step of the keys, and another of the drag after them', () => {
      const { square, key, dragOn, surface, colours } = selected();
      square.focus();
      key('ArrowDown', {}, square);
      key('ArrowDown', {}, square);
      const first = colours();
      dragOn(square, [[200, 150]]);
      surface.session.undo();
      expect(colours()).toEqual(first);
      surface.session.undo();
      expect(colours()).toEqual(['#ff0000', '#1a1a1a']);
    });

    it('can undo a run of keys with the button and with the keys', () => {
      const { square, key, get, click, colours } = selected();
      square.focus();
      key('ArrowDown', {}, square);
      expect((get(L.undo) as HTMLButtonElement).disabled).toBe(false);
      click(L.undo);
      expect(colours()).toEqual(['#ff0000', '#1a1a1a']);
      square.focus();
      key('ArrowDown', {}, square);
      key('Meta', { metaKey: true }, square);
      key('z', { metaKey: true }, square);
      expect(colours()).toEqual(['#ff0000', '#1a1a1a']);
    });

    it('adds no step for a drag that ends where it began, or a press that changes nothing', () => {
      const { square, dragOn, surface, colours, point } = selected();
      surface.input.setSelection([uuid(1)]);
      const { session } = surface;
      dragOn(square, [[300, 100]]);
      expect(session.canUndo).toBe(false);
      dragOn(square, [[300, 100], [200, 150]]);
      session.undo();
      surface.refresh();
      const before = session.drawing();
      point(square, 'pointerdown', 300, 100);
      point(square, 'pointermove', 200, 150);
      point(square, 'pointermove', 300, 100);
      point(square, 'pointerup', 300, 100, { buttons: 0 });
      expect(colours()).toEqual(['#ff0000', '#1a1a1a']);
      // As if it had never been: what was undone can be done again, and nothing is unsaved
      expect([session.canUndo, session.canRedo, session.drawing() === before]).toEqual([false, true, true]);
    });

    it('leaves alone what a pen on the canvas is moving', () => {
      const { square, key, fire, click, surface, strokes, colours } = selected();
      key('Escape', {}, square);
      const at = strokes()[0].pts[0];
      fire('pointerdown', 75, 50);
      click(L.customColour);
      key('ArrowDown', {}, square);
      expect(colours()).toEqual(['#ff0000', '#1a1a1a']);
      fire('pointermove', 85, 60);
      fire('pointerup', 85, 60, { buttons: 0 });
      expect(strokes()[0].pts[0]).not.toBe(at);
      expect(surface.session.undo()).toBe(true);
      expect([strokes()[0].pts[0], surface.session.canUndo]).toEqual([at, false]);
    });

    it('ends the step when the picker closes under the pointer, and lets go of it', () => {
      const { square, point, key, colours, surface, click, isOpen, drag } = selected();
      point(square, 'pointerdown', 300, 100);
      point(square, 'pointermove', 200, 150);
      const before = colours();
      key('Escape', {}, square);
      expect([isOpen(), surface.session.canUndo]).toEqual([false, true]);
      point(square, 'pointermove', 300, 100);
      expect(colours()).toEqual(before);
      // Nor does a pen on the canvas meet a step that is still open
      click(L.customColour);
      point(square, 'pointerdown', 300, 100);
      surface.input.setTool('pen');
      expect(() => drag([[10, 10], [20, 10]])).not.toThrow();
      expect(colours()).toHaveLength(3);
    });
  });

  it('is shown and hidden in the panel of a small screen, under the swatches', () => {
    const { click, get, isOpen, find, field, square, dragOn, type, penColour, key } = setUpPicker({}, {}, 320);
    click(L.style);
    expect([isOpen(), get(L.customColour).getAttribute('aria-expanded')]).toEqual([false, 'false']);
    expect(field()).toBeDefined();
    get(L.customColour).focus();
    click(L.customColour);
    expect([isOpen(), get(L.customColour).getAttribute('aria-expanded')]).toEqual([true, 'true']);
    // Not the field, which would bring up the keyboard over the picker
    expect(document.activeElement).toBe(get(L.customColour));
    expect(find(swatch(0))!.compareDocumentPosition(square) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    type('#ff0000');
    dragOn(square, [[200, 150]]);
    expect([penColour(), field().value]).toEqual(['#804040', '#804040']);
    click(L.customColour);
    expect([isOpen(), find(swatch(0)) !== undefined]).toEqual([false, true]);
    click(L.customColour);
    key('Escape', {}, square);
    expect([isOpen(), find(swatch(0))]).toEqual([false, undefined]);
  });

  it('is behind its button again when a small screen becomes a large one', () => {
    const { toolbarHost, host, surface, click, isOpen } = setUpPicker({}, {}, 320);
    const resize = (width: number) => {
      resizeTo(toolbarHost, width, 50);
      resizeTo(host, width, 400);
      surface.layout();
    };
    resize(1000);
    expect(isOpen()).toBe(false);
    click(L.customColour);
    expect(isOpen()).toBe(true);
    resize(320);
    click(L.style);
    expect(isOpen()).toBe(false);
  });

  it('keeps a panel no taller than what is left of the window', () => {
    const { click, picker, toolbar } = setUpPicker({}, {}, 320);
    const panel = picker.closest<HTMLElement>('.ink-popover')!;
    panel.getBoundingClientRect = () => new DOMRect(0, 60, 300, 500);
    const height = window.innerHeight;
    click(L.style);
    expect(panel.style.getPropertyValue('--ink-tallest')).toBe(`${height - 68}px`);
    try {
      window.innerHeight = 375;
      toolbar.refresh();
      expect(panel.style.getPropertyValue('--ink-tallest')).toBe('307px');
    } finally {
      window.innerHeight = height;
    }
  });
});

describe('words and numbers of the host\'s', () => {
  it('name the colours, as far as it names them', () => {
    const { find } = setUp({ labels: { ...L, colourNames: ['«ink»', '«slate»'] } });
    expect([find('«ink»'), find('«slate»'), find(swatch(2)), find(swatch(0))].map(Boolean)).toEqual([true, true, true, false]);
  });

  it('write the numbers', () => {
    const formatNumber = (value: number, kind: 'width' | 'percent') => `${kind}:${String(value).replace('.', ',')}`;
    const { get, click } = setUp({ formatNumber });
    click(L.shade);
    expect(get(`${L.width} width:12`)).toBeDefined();
    expect(get(`${L.opacity} percent:20`).textContent).toBe('percent:20');
    click(L.pen);
    expect(get(L.width, 'input').getAttribute('aria-valuetext')).toBe('width:2,4');
  });
});

describe('the rows', () => {
  const every: ToolChoice[] = ['pen', 'pencil', 'shade', 'eraser', 'area-eraser', 'lasso', 'line', 'ellipse'];
  /** The parts that have a height, and those of the row, by name. */
  const rows = (host: HTMLElement) =>
    [...host.firstElementChild!.children].filter(node => !node.closest('[hidden]') && !node.matches('.ink-popover, .ink-live')).map(node => node.className);
  const inRow = (host: HTMLElement) => host.querySelectorAll('.ink-scroll button:not([hidden] *), .ink-scroll input').length;

  it.each([[1000, ['ink-scroll', 'ink-strip', 'ink-end']], [400, ['ink-scroll', 'ink-end']]])(
    'are the same for every tool, and with a selection: %d wide',
    (width, expected) => {
      const { surface, toolbarHost } = setUp({}, { drawing: drawingOf([line(1, 100)]) }, width);
      const count = inRow(toolbarHost);
      for (const tool of every) {
        surface.input.setTool(tool);
        expect([rows(toolbarHost), inRow(toolbarHost)]).toEqual([expected, count]);
        surface.input.setSelection([uuid(1)]);
        expect([rows(toolbarHost), inRow(toolbarHost)]).toEqual([expected, count]);
        surface.input.clearSelection();
      }
    }
  );

  it('have what goes with the tool in a strip of its own where there is room', () => {
    const { get, find, surface } = setUp();
    for (const name of [swatch(0), widthOf(24)]) expect(get(name).closest('.ink-strip')).not.toBeNull();
    expect([find(L.style), find(L.more)]).toEqual([undefined, undefined]);
    for (const name of [L.pen, L.paper, L.undo, L.fit]) expect(get(name).closest('.ink-scroll')).not.toBeNull();
    surface.input.setTool('eraser');
    expect(find(swatch(0))).toBeUndefined();
  });

  it('have it behind two buttons where there is not', () => {
    const { get, find, click, controls, nameOf, surface, toolbarHost, key } = setUp({ touchOnly: true }, {}, 639);
    expect(controls().map(nameOf)).toEqual([
      L.style, L.pen, L.pencil, L.shade, L.eraser, L.areaEraser, L.lasso, L.shapes, L.undo, L.redo, L.more, L.done, L.cancel,
    ]);
    click(L.shade);
    click(L.style);
    const colour = get(swatch(3));
    expect(colour.closest('.ink-popover')).not.toBeNull();
    colour.click();
    click(opacityOf(50));
    expect(surface.input.state.styles.shade).toMatchObject({ colour: INK_PALETTE[3], opacity: 50 });
    // Still open, and with no popover inside the popover
    click(L.customColour);
    expect(get(L.customColour, 'input').closest('.ink-popover')).toBe(colour.closest('.ink-popover'));
    expect(find(swatch(0))).toBeDefined();
    key('Escape');
    expect(find(swatch(0))).toBeUndefined();
    click(L.more);
    for (const name of [L.plain, L.grid, L.fit, L.zoomIn, L.zoomOut, L.fingerDraws]) expect(get(name).closest('.ink-popover')).not.toBeNull();
    click(L.grid);
    expect(surface.session.drawing().page.paper).toBe('grid');
    expect(toolbarHost.firstElementChild!.querySelectorAll('.ink-popover:not([hidden])')).toHaveLength(0);
  });

  it('have the actions on a selection behind the button for the style', () => {
    const { get, click, surface, strokes } = setUp({}, { drawing: drawingOf([line(1, 100)]) }, 400);
    click(L.lasso);
    expect((get(L.style) as HTMLButtonElement).disabled).toBe(true);
    surface.input.setSelection([uuid(1)]);
    click(L.style);
    click(L.duplicate);
    expect(strokes()).toHaveLength(2);
    click(L.deleteSelection);
    // Nothing is selected any more, so there is nothing to open it for
    expect((get(L.style) as HTMLButtonElement).disabled).toBe(true);
    expect(get(L.style).getAttribute('aria-expanded')).toBe('false');
  });

  it('keep undo, redo and what opens the rest beside Done where the row may scroll out of sight', () => {
    const { get, toolbarHost, host, surface } = setUp({}, {}, 360);
    for (const name of [L.undo, L.redo, L.more]) expect(get(name).closest('.ink-end')).not.toBeNull();
    resizeTo(toolbarHost, 1000, 50);
    resizeTo(host, 1000, 400);
    surface.layout();
    for (const name of [L.undo, L.redo]) expect(get(name).closest('.ink-scroll')).not.toBeNull();
  });

  it('have redo with the rest where there is hardly room for the tools', () => {
    const { get, find, click, toolbarHost, host, surface, strokes, controls, nameOf } = setUp({}, { drawing: drawingOf([line(1, 100)]) }, 359);
    for (const name of [L.undo, L.more]) expect(get(name).closest('.ink-end')).not.toBeNull();
    expect(find(L.redo)).toBeUndefined();
    surface.session.eraseStrokes([uuid(1)]);
    surface.refresh();
    click(L.undo);
    expect(strokes()).toHaveLength(1);
    click(L.more);
    click(L.redo);
    expect(strokes()).toHaveLength(0);

    // A phone that is turned gets it back, in its place
    resizeTo(toolbarHost, 640 - 1, 50);
    resizeTo(host, 640 - 1, 400);
    surface.layout();
    expect(controls().map(nameOf).slice(-5)).toEqual([L.undo, L.redo, L.more, L.done, L.cancel]);
  });

  it('fade at the ends where there is more to scroll to', () => {
    const { toolbarHost, toolbar } = setUp({}, {}, 320);
    const row = toolbarHost.querySelector('.ink-scroll')!;
    const fades = () => ['ink-more-before', 'ink-more-after'].map(name => row.classList.contains(name));
    const scrollTo = (scrollLeft: number) => {
      row.scrollLeft = scrollLeft;
      row.dispatchEvent(new Event('scroll'));
      return fades();
    };
    toolbar.refresh();
    expect(fades()).toEqual([false, false]);

    for (const [key, value] of Object.entries({ clientWidth: 130, scrollWidth: 400 })) {
      Object.defineProperty(row, key, { value, configurable: true });
    }
    toolbar.refresh();
    expect(fades()).toEqual([false, true]);
    expect(scrollTo(100)).toEqual([true, true]);
    // Not to the pixel: a browser may stop at a fraction of one
    expect(scrollTo(269.5)).toEqual([true, false]);
  });

  it('follow the host when it gets another width', () => {
    const { host, toolbarHost, surface, find, get } = setUp();
    get(swatch(1)).focus();
    resizeTo(toolbarHost, 320, 50);
    resizeTo(host, 320, 400);
    surface.layout();
    expect([find(L.style), find(L.fit)].map(Boolean)).toEqual([true, false]);
    // What had the focus is out of sight
    expect(document.activeElement).toBe(surface.element);
    resizeTo(toolbarHost, 640, 50);
    resizeTo(host, 640, 400);
    surface.layout();
    expect([find(L.style), find(L.fit), find(swatch(0))].map(Boolean)).toEqual([false, true, true]);
  });

  it('need no words for the two buttons', () => {
    const { style: _style, more: _more, ...rest } = L;
    const { controls, nameOf } = setUp({ labels: rest }, {}, 400);
    const names = controls().map(nameOf);
    expect([names[0], names.at(-3)]).toEqual([L.colour, L.paper]);
  });

  it('end with Cancel, so that a dialog can keep the focus inside', () => {
    for (const width of [1000, 400]) {
      const all = [...setUp({}, {}, width).toolbarHost.querySelectorAll('button, input')];
      expect(all.at(-1)!.getAttribute('aria-label')).toBe(L.cancel);
      expect(all[0].closest('[hidden]')).toBeNull();
    }
  });
});

describe('a popover', () => {
  it('closes when its button goes, or with another tool', () => {
    const { surface, click, find } = setUp();
    click(L.customColour);
    surface.input.setTool('eraser');
    expect(find(L.customColour, 'input')).toBeUndefined();
    surface.input.setTool('pen');
    expect(find(L.customColour, 'input')).toBeUndefined();
    click(L.paper);
    surface.input.setTool('shade');
    expect(find(L.dots)).toBeUndefined();
  });
});

describe('undo, redo and paper', () => {
  it('can be used when there is something to undo', () => {
    const { get, click, drag, strokes, clock, base } = setUp();
    const off = () => [L.undo, L.redo].map(name => (get(name) as HTMLButtonElement).disabled);
    expect(off()).toEqual([true, true]);
    drag([[10, 10], [20, 10]]);
    expect(off()).toEqual([false, true]);
    clock.runFrame();
    const before = base.cleared;
    click(L.undo);
    expect(strokes()).toHaveLength(0);
    clock.runFrame();
    expect(base.cleared).toBe(before + 1);
    expect(off()).toEqual([true, false]);
    click(L.redo);
    expect(strokes()).toHaveLength(1);
  });

  it('gives the focus to the canvas when the button that has it is no use any more', () => {
    const { get, drag, surface } = setUp();
    drag([[10, 10], [20, 10]]);
    get(L.undo).focus();
    get(L.undo).click();
    expect(document.activeElement).toBe(surface.element);
  });

  it('sets the paper, but not under a stroke', () => {
    const { surface, click, get, find, pressed, fire } = setUp();
    click(L.paper);
    expect(pressed(L.plain)).toBe('true');
    click(L.grid);
    expect(surface.session.drawing().page.paper).toBe('grid');
    click(L.paper);
    fire('pointerdown', 10, 10);
    expect((get(L.paper) as HTMLButtonElement).disabled).toBe(true);
    expect(find(L.dots)).toBeUndefined();
    fire('pointerup', 10, 10, { buttons: 0 });
    expect((get(L.paper) as HTMLButtonElement).disabled).toBe(false);
  });
});

describe('the view', () => {
  it('zooms about the middle, and fits', () => {
    const { surface, click } = setUp();
    click(L.zoomIn);
    const { scale, dx } = surface.input.state.view;
    expect(scale).toBe(1.25);
    expect((500 - dx) / scale).toBe(500);
    click(L.zoomOut);
    click(L.zoomOut);
    expect(surface.input.state.view.scale).toBeCloseTo(0.8, 9);
    click(L.fit);
    expect(surface.input.state.view).toEqual({ scale: 1, dx: 0, dy: 0 });
  });
});

describe('drawing with a finger', () => {
  it('is on from the start where there is only touch', () => {
    const { surface, pressed, click, fire } = setUp({ touchOnly: true });
    expect([surface.input.state.fingerDraws, pressed(L.fingerDraws)]).toEqual([true, 'true']);
    click(L.fingerDraws);
    expect([surface.input.state.fingerDraws, pressed(L.fingerDraws)]).toEqual([false, 'false']);
    click(L.fingerDraws);
    fire('pointermove', 10, 10, { buttons: 0 });
    expect(pressed(L.fingerDraws)).toBe('false');
  });

  it('is offered elsewhere once a finger is seen', () => {
    const { surface, find, pressed, drag } = setUp();
    expect(find(L.fingerDraws)).toBeUndefined();
    drag([[10, 10]], { pointerType: 'touch' });
    expect(surface.input.state.fingerDraws).toBe(false);
    expect(pressed(L.fingerDraws)).toBe('false');
  });
});

describe('with a selection', () => {
  const selected = () => {
    const all = setUp({}, { drawing: drawingOf([line(1, 100), line(2, 200, { colour: INK_PALETTE[2] })]) });
    all.click(L.lasso);
    all.surface.input.setSelection([uuid(1)]);
    return all;
  };

  it('offers what can be done with it, and nothing without', () => {
    const { surface, find, get, click, strokes } = selected();
    click(L.duplicate);
    expect(strokes()).toHaveLength(3);
    click(L.deleteSelection);
    expect(strokes()).toHaveLength(2);
    for (const name of [L.duplicate, L.deleteSelection, swatch(0)]) expect(find(name)).toBeUndefined();
    surface.input.setSelection([uuid(1)]);
    expect(get(L.duplicate)).toBeDefined();
  });

  it('recolours it, and leaves the tools alone', () => {
    const { surface, click, pressed, strokes, get } = selected();
    expect(pressed(swatch(0))).toBe('true');
    click(swatch(4));
    expect(strokes()[0].colour).toBe(INK_PALETTE[4]);
    expect(pressed(swatch(4))).toBe('true');
    click(L.customColour);
    const field = get(L.customColour, 'input') as HTMLInputElement;
    field.value = '#123456';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    expect(strokes()[0].colour).toBe('#123456');
    expect(surface.input.state.styles).toEqual(DEFAULT_STYLES);
  });

  it('shows no colour as the one in use if there are several', () => {
    const { surface, pressed } = selected();
    surface.input.setSelection([uuid(1), uuid(2)]);
    expect([pressed(swatch(0)), pressed(swatch(2)), pressed(L.customColour)]).toEqual(['false', 'false', 'false']);
  });
});

describe('keys', () => {
  const heard = vi.fn();
  document.addEventListener('keydown', heard);

  it('choose tools, and go no further than the toolbar or the canvas', () => {
    const { surface, key, toolbarHost } = setUp();
    heard.mockClear();
    for (const [name, tool] of [['n', 'pencil'], ['H', 'shade'], ['e', 'eraser'], ['l', 'lasso'], ['p', 'pen']]) {
      const event = key(name, {}, name === 'e' ? toolbarHost.firstElementChild! : undefined);
      expect([surface.input.state.tool, event.defaultPrevented]).toEqual([tool, true]);
    }
    expect(heard).not.toHaveBeenCalled();
    for (const init of [{ ctrlKey: true }, { metaKey: true }, { altKey: true }]) key('n', init);
    key('q');
    expect(surface.input.state.tool).toBe('pen');
    expect(heard).toHaveBeenCalledTimes(4);
  });

  it('undo and redo, on any system', () => {
    const { key, drag, strokes } = setUp();
    drag([[10, 10], [20, 10]]);
    heard.mockClear();
    for (const [undo, redo] of [
      [{ key: 'z', ctrlKey: true }, { key: 'Z', ctrlKey: true, shiftKey: true }],
      [{ key: 'z', metaKey: true }, { key: 'z', metaKey: true, shiftKey: true }],
      [{ key: 'z', ctrlKey: true }, { key: 'y', ctrlKey: true }],
    ]) {
      key(undo.key, undo);
      expect(strokes()).toHaveLength(0);
      key(redo.key, redo);
      expect(strokes()).toHaveLength(1);
    }
    // The page has a use for these too, even when there is nothing left to do here
    key('y', { ctrlKey: true });
    expect(heard).not.toHaveBeenCalled();
  });

  it.each(['Delete', 'Backspace'])('delete the selection with %s, which never reaches the page', name => {
    const { surface, key, strokes } = setUp({}, { drawing: drawingOf([line(1, 100)]) });
    heard.mockClear();
    key(name);
    expect(strokes()).toHaveLength(1);
    surface.input.setSelection([uuid(1)]);
    key(name);
    expect(strokes()).toHaveLength(0);
    expect(heard).not.toHaveBeenCalled();
  });

  it('close with Escape one thing at a time', () => {
    const { surface, key, click, find, onCancel } = setUp({}, { drawing: drawingOf([line(1, 100)]) });
    heard.mockClear();
    surface.input.setSelection([uuid(1)]);
    click(L.shapes);
    key('Escape');
    expect([find(L.line), surface.input.state.selection.length]).toEqual([undefined, 1]);
    key('Escape');
    expect([surface.input.state.selection.length, onCancel.mock.calls.length]).toEqual([0, 0]);
    key('Escape');
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(heard).not.toHaveBeenCalled();
  });

  it('work from anywhere the host asks for it', () => {
    const { surface, toolbar, toolbarHost, host, click, find, get, onCancel } = setUp({}, { drawing: drawingOf([line(1, 100)]) });
    const dialog = document.createElement('div');
    const outside = document.createElement('button');
    dialog.append(outside, toolbarHost, host);
    document.body.append(dialog);
    const answers: boolean[] = [];
    dialog.addEventListener('keydown', event => answers.push(handleInkKey(event, surface, toolbar)));
    const press = (key: string, target: Element = outside, init = {}) => {
      answers.length = 0;
      heard.mockClear();
      target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }));
      return [answers, heard.mock.calls.length];
    };
    outside.focus();
    expect(press('e')).toEqual([[true], 0]);
    expect(surface.input.state.tool).toBe('eraser');
    surface.input.setSelection([uuid(1)]);
    expect(press('Delete')).toEqual([[true], 0]);
    expect(press('z', outside, { ctrlKey: true })).toEqual([[true], 0]);
    expect(surface.session.drawing().strokes).toHaveLength(1);
    expect(press('q')).toEqual([[false], 1]);
    // From inside, the toolbar has it already
    expect(press('p', surface.element)).toEqual([[], 0]);
    click(L.customColour);
    expect(press('e', get(L.customColour, 'input'))).toEqual([[false], 1]);
    expect(surface.input.state.tool).toBe('pen');
    expect(press('Escape')).toEqual([[true], 0]);
    expect(find(L.customColour, 'input')).toBeUndefined();
    press('Escape');
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('have somewhere to go in a browser that gives a pressed button no focus', () => {
    const { toolbarHost, surface, fire } = setUp();
    expect((toolbarHost.firstElementChild as HTMLElement).tabIndex).toBe(-1);
    fire('pointerdown', 10, 10);
    expect(document.activeElement).toBe(surface.element);
  });

  it('are heard once where the canvas is inside the host of the toolbar', () => {
    const all = setUpSurface();
    const onCancel = vi.fn();
    mountToolbar(all.host, all.surface, { labels: L, touchOnly: false, onDone() {}, onCancel });
    all.surface.element.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });
});

describe('what was refused', () => {
  const live = (host: HTMLElement) => host.querySelector('[aria-live=polite]')!;

  it('is announced: the edge of the page, until something works', () => {
    const { surface, toolbarHost } = setUp({}, { drawing: drawingOf([line(1, 100)]) });
    expect(live(toolbarHost).textContent).toBe('');
    surface.input.setSelection([uuid(1)]);
    surface.input.moveSelection(-9999, 0);
    expect(live(toolbarHost).textContent).toBe(L.pageEdge);
    surface.input.moveSelection(10, 0);
    expect(live(toolbarHost).textContent).toBe('');
  });

  it('goes after four seconds, and is announced again if it happens again', () => {
    const { surface, toolbarHost, toolbar, clock } = setUp({}, { drawing: drawingOf([line(1, 100)]) });
    const region = live(toolbarHost);
    surface.input.setSelection([uuid(1)]);
    surface.input.moveSelection(-9999, 0);
    const first = region.firstChild;
    clock.advance(3000);
    surface.input.moveSelection(-9999, 0);
    // Something new, or it would not be read out
    expect([region.textContent, region.firstChild === first]).toEqual([L.pageEdge, false]);
    clock.advance(3999);
    toolbar.refresh();
    expect(region.textContent).toBe(L.pageEdge);
    clock.advance(1);
    expect(region.textContent).toBe('');
    toolbar.refresh();
    expect([region.textContent, clock.timeouts]).toEqual(['', 0]);
    surface.input.moveSelection(-9999, 0);
    expect(region.textContent).toBe(L.pageEdge);
    toolbar.destroy();
    expect(clock.timeouts).toBe(0);
  });

  it('is announced: a full drawing', () => {
    const { points } = LIMITS;
    LIMITS.points = 2;
    try {
      const { toolbarHost, drag } = setUp({}, { drawing: drawingOf([line(1, 100)]) });
      drag([[10, 10], [20, 10]]);
      expect(live(toolbarHost).textContent).toBe(L.drawingFull);
    } finally {
      LIMITS.points = points;
    }
  });
});

describe('ending', () => {
  it('is up to the host', () => {
    const { click, onDone, onCancel } = setUp();
    click(L.done);
    expect([onDone.mock.calls.length, onCancel.mock.calls.length]).toEqual([1, 0]);
    click(L.cancel);
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('is all there is to do when only looking, but for the zoom', () => {
    const { controls, nameOf, key, surface, onCancel, click } = setUp({ readOnly: true, touchOnly: true }, { readOnly: true });
    expect(controls().map(nameOf)).toEqual([L.fit, L.zoomOut, L.zoomIn, L.cancel]);
    key('e');
    expect([surface.input.state.tool, surface.input.state.fingerDraws]).toEqual(['pen', false]);
    click(L.zoomIn);
    expect(surface.input.state.view.scale).toBe(1.25);
    key('Escape');
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('is all there is for a surface that is read only, whatever the toolbar is told', () => {
    for (const readOnly of [undefined, false]) {
      const { controls, nameOf, surface, fire, strokes, key } = setUp({ readOnly, touchOnly: true }, { readOnly: true });
      expect(controls().map(nameOf)).toEqual([L.fit, L.zoomOut, L.zoomIn, L.cancel]);
      expect(surface.input.state.fingerDraws).toBe(false);
      fire('pointerdown', 10, 10, { pointerType: 'touch' });
      fire('pointermove', 50, 50, { pointerType: 'touch' });
      fire('pointerup', 50, 50, { pointerType: 'touch', buttons: 0 });
      for (const name of ['e', 'Delete', 'Backspace']) key(name);
      key('z', { ctrlKey: true });
      expect([strokes().length, surface.session.dirty, surface.input.state.tool]).toEqual([0, false, 'pen']);
    }
  });

  it('can be made stricter than the surface', () => {
    const { controls, nameOf, key, strokes, surface } = setUp({ readOnly: true }, { drawing: drawingOf([line(1, 100)]) });
    expect(controls().map(nameOf)).toEqual([L.fit, L.zoomOut, L.zoomIn, L.cancel]);
    surface.input.setSelection([uuid(1)]);
    key('Delete');
    expect(strokes()).toHaveLength(1);
  });

  it('leaves nothing behind', () => {
    const { toolbarHost, toolbar, key, surface, onCancel } = setUp();
    const own = document.createElement('p');
    toolbarHost.append(own);
    toolbar.destroy();
    expect([...toolbarHost.childNodes]).toEqual([own]);
    key('Escape');
    key('e');
    expect([surface.input.state.tool, onCancel.mock.calls.length]).toEqual(['pen', 0]);
    expect(() => toolbar.refresh()).not.toThrow();
  });

  it('works while the canvas has no size', () => {
    const { host, surface, click } = setUp();
    resizeTo(host, 0, 0);
    surface.layout();
    expect(() => click(L.zoomIn)).not.toThrow();
  });
});

describe('without Done and Cancel', () => {
  it.each([1000, 500, 300])('has neither, but all the rest, at a width of %d', width => {
    const names = (options: Partial<ToolbarOptions>) => {
      const { controls, nameOf } = setUp(options, {}, width);
      return controls().map(nameOf);
    };
    const all = names({});
    expect(all).toEqual(expect.arrayContaining([L.done, L.cancel, L.undo]));
    expect(names({ hideDoneCancel: true })).toEqual(all.filter(name => name !== L.done && name !== L.cancel));
  });

  it('still has the zoom while read only', () => {
    const { controls, nameOf } = setUp({ hideDoneCancel: true }, { readOnly: true });
    expect(controls().map(nameOf)).toEqual([L.fit, L.zoomOut, L.zoomIn]);
  });

  it('still tells of Escape', () => {
    const { key, onCancel } = setUp({ hideDoneCancel: true });
    key('Escape');
    expect(onCancel).toHaveBeenCalledTimes(1);
  });
});
