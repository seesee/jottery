import { afterEach, describe, expect, it, vi } from 'vitest';
import { LIMITS } from '../index';
import type { Tool, ToolChoice } from '../index';
import { drawingOf, stroke, uuid } from '../testSession';
import type { SurfaceOptions } from './surface';
import { resizeTo, setUpSurface } from './testClock';
import { DEFAULT_STYLES, INK_PALETTE, OPACITY_PRESETS, WIDTH_PRESETS, mountToolbar } from './index';
import type { ToolbarLabels, ToolbarOptions } from './index';

const NAMES = [
  'pen', 'pencil', 'shade', 'eraser', 'areaEraser', 'lasso', 'line', 'arrow', 'rectangle', 'ellipse', 'shapes',
  'colour', 'customColour', 'width', 'opacity', 'paper', 'plain', 'ruled', 'grid', 'dots', 'undo', 'redo',
  'fingerDraws', 'fit', 'zoomIn', 'zoomOut', 'duplicate', 'deleteSelection', 'done', 'cancel', 'drawingFull', 'pageEdge',
] as const satisfies readonly (keyof ToolbarLabels)[];
/** Without a letter, so that any letter found is one the toolbar made up. */
const L = Object.fromEntries(NAMES.map((name, i) => [name, `«${i + 1}»`])) as unknown as ToolbarLabels;

afterEach(() => {
  document.body.replaceChildren();
});

const line = (id: number, y: number, more = {}) => stroke(id, [1000, y * 10, 128, 0, 2000, 0, 128, 0], more);

function setUp(options: Partial<ToolbarOptions> = {}, surfaceOptions: Partial<SurfaceOptions> = {}) {
  let refresh = () => {};
  const all = setUpSurface(surfaceOptions, () => refresh());
  const host = document.createElement('div');
  document.body.append(host);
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
    const { toolbarHost } = setUp({ touchOnly: true });
    const html = toolbarHost.innerHTML;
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
    const popover = get(L.shapes).parentElement!.querySelector('.ink-popover')!;
    toolbarHost.getBoundingClientRect = () => new DOMRect(0, 0, 300, 50);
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
