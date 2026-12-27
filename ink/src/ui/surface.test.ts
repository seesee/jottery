import { afterEach, describe, expect, it, vi } from 'vitest';
import { HOLD_TO_STRAIGHTEN_MS, PAPER_COLOUR, absolutePoints } from '../index';
import type { Stroke } from '../index';
import { drawingOf, stroke, uuid } from '../testSession';
import { browserClock } from './clock';
import { pointerEvent, resizeTo, setUpSurface } from './testClock';

afterEach(() => {
  document.body.replaceChildren();
});

const at = (s: Stroke) => {
  const points = absolutePoints(s);
  return Array.from({ length: points.length / 4 }, (_, i) => [points[i * 4], points[i * 4 + 1]]);
};
/** From x = 100 to 300 units, so 50 to 150 CSS pixels. */
const line = (id: number, y: number, more = {}) => stroke(id, [1000, y * 10, 128, 0, 2000, 0, 128, 0], more);
const touch = (pointerId = 10) => ({ pointerType: 'touch', pointerId });
const mouse = { pointerType: 'mouse', pointerId: 2 };

/** Over the middle. happy-dom's wheel events have no modifiers of their own. */
function wheel(init: WheelEventInit, modifier?: 'ctrlKey' | 'metaKey'): WheelEvent {
  const event = new WheelEvent('wheel', { cancelable: true, ...init });
  Object.defineProperties(event, { clientX: { value: 250 }, clientY: { value: 200 } });
  if (modifier) Object.defineProperty(event, modifier, { value: true });
  return event;
}

describe('mounting', () => {
  it('makes two canvases with as many pixels as the screen has there', () => {
    const { host, baseCanvas, topCanvas } = setUpSurface();
    expect(host.querySelectorAll('canvas')).toHaveLength(2);
    for (const { width, height } of [baseCanvas, topCanvas]) expect([width, height]).toEqual([1000, 800]);
  });

  it.each([[1.5, 750], [8, 1500]])('with a ratio of %d makes them %d wide', (pixelRatio, width) => {
    expect(setUpSurface({ pixelRatio }).baseCanvas.width).toBe(width);
  });

  it('takes the ratio of the window if it is given none', () => {
    vi.spyOn(window, 'devicePixelRatio', 'get').mockReturnValue(2.5);
    expect(setUpSurface({ pixelRatio: undefined }).baseCanvas.width).toBe(1250);
    vi.restoreAllMocks();
  });

  it('shows the drawing at once, fitted to the width, and then rests', () => {
    const onChange = vi.fn();
    const { base, surface, clock } = setUpSurface({ drawing: drawingOf([line(1, 100)]) }, onChange);
    expect(surface.input.state.view).toEqual({ scale: 1, dx: 0, dy: 0 });
    expect(base.painted.map(p => p.colour)).toEqual([PAPER_COLOUR, '#1a1a1a']);
    expect([clock.frames, clock.timeouts, onChange.mock.calls.length]).toEqual([0, 0, 0]);
  });

  it('draws nothing outside the page, nor any stroke that is out of sight', () => {
    const { base } = setUpSurface({ drawing: drawingOf([line(1, 100), line(2, 1300)]) });
    expect(base.clips).toEqual([{ transform: [1, 0, 0, 1, 0, 0], shapes: [[0, 0, 1000, 1414]] }]);
    expect(base.painted.map(p => p.kind)).toEqual(['fillRect', 'fill']);
    expect(base.depth).toBe(0);
  });

  it('still takes strokes where the browser gives no context to draw on', () => {
    const { drag, strokes } = setUpSurface({ context: () => null });
    drag([[10, 10], [20, 10]]);
    expect(strokes()).toHaveLength(1);
  });
});

describe('drawing', () => {
  it('adds a stroke where the pen went, and draws the drawing again once', () => {
    const { base, top, clock, fire, strokes } = setUpSurface();
    const before = base.cleared;
    fire('pointerdown', 10, 10);
    fire('pointermove', 20, 10, { time: 10 });
    fire('pointermove', 30, 10, { time: 20 });
    expect(clock.frames).toBe(1);
    clock.runFrame();
    expect(base.cleared).toBe(before);
    expect(top.painted).toHaveLength(1);
    expect(top.clips).toHaveLength(1);
    fire('pointerup', 30, 10, { time: 30, buttons: 0 });
    expect(strokes().map(at)).toEqual([[[200, 200], [400, 200], [600, 200]]]);
    const paintedOnTop = top.painted.length;
    clock.runFrame();
    expect(base.cleared).toBe(before + 1);
    expect(top.painted).toHaveLength(paintedOnTop);
    expect(top.cleared).toBe(2);
    expect([clock.frames, clock.timeouts]).toEqual([0, 0]);
  });

  it('counts from the corner of the canvas, wherever that is and however it is scaled', () => {
    const { topCanvas, drag, strokes } = setUpSurface();
    vi.spyOn(topCanvas, 'getBoundingClientRect').mockReturnValue(new DOMRect(100, 50, 250, 200));
    drag([[110, 60], [120, 60]]);
    expect(at(strokes()[0])).toEqual([[400, 400], [800, 400]]);
  });

  it('uses every position the browser put together in one event', () => {
    const { fire, strokes } = setUpSurface();
    fire('pointerdown', 10, 10);
    const coalesced = [[15, 12], [20, 8], [25, 10]].map(([x, y], i) =>
      // Some browsers leave these out of the events inside
      pointerEvent('pointermove', x, y, { time: 2 + i, pointerId: 0, pointerType: '', buttons: 0 })
    );
    fire('pointermove', 25, 10, { time: 10, coalesced });
    fire('pointerup', 25, 10, { time: 20, buttons: 0 });
    expect(at(strokes()[0])).toEqual([[200, 200], [300, 240], [400, 160], [500, 200]]);
  });

  it('works where the browser puts none together', () => {
    const { topCanvas, fire, strokes } = setUpSurface();
    fire('pointerdown', 10, 10);
    const move = pointerEvent('pointermove', 20, 10);
    Object.defineProperty(move, 'getCoalescedEvents', { value: undefined });
    topCanvas.dispatchEvent(move);
    fire('pointerup', 20, 10, { buttons: 0 });
    expect(at(strokes()[0])).toEqual([[200, 200], [400, 200]]);
  });

  it('shows shading as it will lie: beneath the ink', () => {
    const { topCanvas, surface, fire, clock } = setUpSurface();
    surface.input.setTool('shade');
    fire('pointerdown', 10, 10);
    fire('pointermove', 20, 10);
    clock.runFrame();
    expect(topCanvas.classList.contains('ink-beneath')).toBe(true);
    fire('pointerup', 20, 10, { buttons: 0 });
    clock.runFrame();
    expect(topCanvas.classList.contains('ink-beneath')).toBe(false);
  });

  it('shows the lasso, the selection with its corners, and the area eraser', () => {
    const { top, surface, fire, clock } = setUpSurface({ drawing: drawingOf([line(1, 100)]) });
    const shown = () => {
      top.painted.length = 0;
      clock.runFrame();
      return top.painted.map(p => p.kind);
    };
    surface.input.setTool('lasso');
    fire('pointerdown', 20, 20);
    fire('pointermove', 200, 20);
    expect(shown()).toEqual(['stroke']);
    expect(top.painted[0].shapes[0].slice(0, 4)).toEqual([40, 40, 400, 40]);
    fire('pointermove', 200, 90);
    fire('pointermove', 20, 90);
    fire('pointerup', 20, 90, { buttons: 0 });
    expect(shown()).toEqual(['stroke', 'fill', 'stroke']);
    expect(top.painted[0].shapes).toEqual([[99, 99, 202, 2]]);
    expect(top.painted[1].shapes).toHaveLength(4);
    surface.input.clearSelection();
    expect(shown()).toEqual([]);
    surface.input.setTool('area-eraser');
    fire('pointerdown', 20, 20);
    expect(shown()).toEqual(['stroke']);
    expect(top.depth).toBe(0);
  });
});

describe('holding still at the end of a rough line', () => {
  const rough: [number, number][] = [[50, 50], [100, 51], [150, 49], [200, 51], [250, 50]];

  it('repeats the last move, with its buttons, and straightens the line', () => {
    const { surface, clock, fire } = setUpSurface();
    const move = vi.spyOn(surface.input, 'move');
    rough.forEach(([x, y], i) => fire(i ? 'pointermove' : 'pointerdown', x, y, { time: i * 100 }));
    clock.advance(HOLD_TO_STRAIGHTEN_MS - 1);
    expect(at(surface.input.state.preview!)).toHaveLength(5);
    clock.runFrame();
    clock.advance(1);
    expect(move.mock.lastCall![0]).toMatchObject({ x: 500, y: 100, buttons: 1, time: 400 + HOLD_TO_STRAIGHTEN_MS });
    expect(at(surface.input.state.preview!)).toEqual([[1000, 1000], [5000, 1000]]);
    expect([clock.frames, clock.timeouts]).toEqual([1, 0]);
    const calls = move.mock.calls.length;
    clock.advance(10_000);
    expect(move.mock.calls.length).toBe(calls);
  });

  it('waits again after each move, and not at all once the pen is up', () => {
    const { clock, fire, strokes } = setUpSurface();
    rough.forEach(([x, y], i) => {
      clock.advance(300);
      fire(i ? 'pointermove' : 'pointerdown', x, y, { time: i * 300 });
    });
    fire('pointerup', 250, 50, { time: 1300, buttons: 0 });
    expect(clock.timeouts).toBe(0);
    expect(at(strokes()[0])).toHaveLength(5);
  });

  it('is only for what is drawn by hand', () => {
    const { surface, clock, fire } = setUpSurface();
    surface.input.setTool('eraser');
    fire('pointerdown', 10, 10);
    fire('pointermove', 20, 10);
    expect(clock.timeouts).toBe(0);
    fire('pointerup', 20, 10, { buttons: 0 });
    surface.input.setTool('pen');
    fire('pointermove', 30, 10, { buttons: 0 });
    fire('pointerdown', 10, 10, touch());
    fire('pointermove', 30, 10, touch());
    expect(clock.timeouts).toBe(0);
  });
});

describe('fingers', () => {
  it('add nothing while a pen draws', () => {
    const { surface, fire, strokes } = setUpSurface();
    surface.input.setFingerDraws(true);
    fire('pointerdown', 10, 10);
    fire('pointerdown', 100, 100, touch());
    fire('pointermove', 150, 150, touch());
    fire('pointermove', 20, 10);
    fire('pointerup', 150, 150, { ...touch(), buttons: 0 });
    fire('pointerup', 20, 10, { buttons: 0 });
    expect(strokes().map(at)).toEqual([[[200, 200], [400, 200]]]);
    expect(surface.input.state.view).toEqual({ scale: 1, dx: 0, dy: 0 });
  });

  it('stop drawing at the first sign of a pen, but may be asked to again', () => {
    const { surface, fire } = setUpSurface();
    surface.input.setFingerDraws(true);
    fire('pointermove', 10, 10, mouse);
    expect(surface.input.state.fingerDraws).toBe(true);
    fire('pointermove', 10, 10, { buttons: 0 });
    expect(surface.input.state.fingerDraws).toBe(false);
    surface.input.setFingerDraws(true);
    fire('pointerdown', 10, 10);
    expect(surface.input.state.fingerDraws).toBe(true);
  });

  it('are noticed, once', () => {
    const onChange = vi.fn();
    const { surface, drag } = setUpSurface({}, onChange);
    expect(surface.touchSeen).toBe(false);
    drag([[10, 10]], touch());
    drag([[10, 10]], touch());
    expect(surface.touchSeen).toBe(true);
    expect(onChange).toHaveBeenCalledTimes(1);
  });
});

describe('only looking', () => {
  it.each([['pen', {}], ['mouse', mouse], ['finger', touch()]])('pans with a %s, and adds nothing', (_, as) => {
    const { surface, drag, strokes, base, clock } = setUpSurface({ readOnly: true });
    drag([[100, 100], [90, 80]], as);
    expect(strokes()).toEqual([]);
    expect(surface.session.dirty).toBe(false);
    expect(surface.input.state.view).toEqual({ scale: 1, dx: -20, dy: -40 });
    const before = base.cleared;
    clock.runFrame();
    expect(base.cleared).toBe(before + 1);
    expect(clock.timeouts).toBe(0);
  });

  it('still zooms by pinch and wheel', () => {
    const { surface, fire, topCanvas } = setUpSurface({ readOnly: true });
    fire('pointerdown', 100, 100, touch(10));
    fire('pointerdown', 200, 100, touch(11));
    fire('pointermove', 300, 100, touch(11));
    expect(surface.input.state.view.scale).toBe(2);
    topCanvas.dispatchEvent(wheel({ deltaY: 20 }, 'ctrlKey'));
    expect(surface.input.state.view.scale).toBeLessThan(2);
  });
});

describe('a drawing that is only looked at', () => {
  it('cannot be changed by any path', () => {
    const { surface, drag, strokes } = setUpSurface({ readOnly: true, drawing: drawingOf([line(1, 100)]) });
    const { session, input } = surface;
    expect(surface.readOnly).toBe(true);
    const before = session.drawing();
    input.setFingerDraws(true);
    expect(input.state.fingerDraws).toBe(false);
    for (const tool of ['pen', 'eraser', 'area-eraser', 'lasso', 'line'] as const) {
      input.setTool(tool);
      for (const as of [{}, mouse, touch()]) drag([[40, 40], [160, 50], [160, 60]], as);
    }
    // Straight to the input, past the surface
    const p = { id: 1, type: 'pen', x: 100, y: 100, pressure: 1, tiltX: 0, tiltY: 0, buttons: 1, time: 0 } as const;
    for (const tool of ['pen', 'eraser', 'area-eraser'] as const) {
      input.setTool(tool);
      input.down(p);
      input.move({ ...p, x: 200 });
      input.up({ ...p, x: 200 });
    }
    input.setSelection([uuid(1)]);
    expect(input.state.selection).toEqual([]);
    input.moveSelection(10, 10);
    input.scaleSelection(2);
    input.resizeSelection(0, 0, 2);
    input.recolourSelection('#ff0000');
    input.duplicateSelection();
    input.deleteSelection();
    const m = { a: 1, b: 0, c: 0, d: 1, e: 5, f: 5 };
    session.begin();
    session.addStroke({ tool: 'pen', colour: '#000000', width: 9, opacity: 100, points: [1, 1, 1, 1] });
    session.eraseStrokes([uuid(1)]);
    session.eraseArea([1000, 1000], 100);
    session.transform([uuid(1)], m);
    session.recolour([uuid(1)], '#ff0000');
    session.duplicate([uuid(1)], 5, 5);
    session.setPaper('grid');
    session.commit();
    session.rollback();
    session.undo();
    session.redo();
    expect(session.drawing()).toBe(before);
    expect(strokes()).toHaveLength(1);
    expect([session.dirty, session.canUndo, session.canRedo, session.refusedByLimit]).toEqual([false, false, false, false]);
  });

  it('is not so by default', () => {
    expect(setUpSurface().surface.readOnly).toBe(false);
  });
});

describe('a trackpad pinch in Safari', () => {
  const gesture = (type: string, scale?: number) =>
    Object.assign(new Event(type, { cancelable: true }), { scale, clientX: 250, clientY: 200 });

  it('zooms about its place, from where it began', () => {
    const { surface, topCanvas } = setUpSurface();
    const events = [gesture('gesturestart', 1), gesture('gesturechange', 1.5), gesture('gesturechange', 2), gesture('gestureend', 2)];
    for (const event of events) topCanvas.dispatchEvent(event);
    expect(events.every(event => event.defaultPrevented)).toBe(true);
    expect(surface.input.state.view.scale).toBeCloseTo(2, 9);
    expect(surface.input.state.view.dx).toBeCloseTo(-500, 9);
    topCanvas.dispatchEvent(gesture('gesturestart', 1));
    topCanvas.dispatchEvent(gesture('gesturechange', 0.5));
    expect(surface.input.state.view.scale).toBeCloseTo(1, 9);
  });

  it('does nothing twice when the fingers are on the screen, nor without a scale', () => {
    const { surface, topCanvas, fire } = setUpSurface();
    topCanvas.dispatchEvent(gesture('gesturestart'));
    topCanvas.dispatchEvent(gesture('gesturechange'));
    fire('pointerdown', 10, 10, touch());
    topCanvas.dispatchEvent(gesture('gesturestart', 1));
    topCanvas.dispatchEvent(gesture('gesturechange', 2));
    expect(surface.input.state.view.scale).toBe(1);
  });
});

describe('the wheel and the menu', () => {
  it('scrolls by as many pixels as the page would, and never the page', () => {
    const { surface, topCanvas } = setUpSurface();
    const event = wheel({ deltaX: 10, deltaY: 30 });
    topCanvas.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
    expect(surface.input.state.view).toEqual({ scale: 1, dx: -20, dy: -60 });
    topCanvas.dispatchEvent(wheel({ deltaY: 3, deltaMode: 1 }));
    expect(surface.input.state.view.dy).toBe(-60 - 3 * 16 * 2);
  });

  it.each(['ctrlKey', 'metaKey'] as const)('zooms about the pointer with %s', key => {
    const { surface, topCanvas } = setUpSurface();
    topCanvas.dispatchEvent(wheel({ deltaY: -10 }, key));
    const { scale, dx } = surface.input.state.view;
    expect(scale).toBeCloseTo(Math.exp(0.1), 9);
    expect((500 - dx) / scale).toBeCloseTo(500, 6);
  });

  it('leaves no dot where the menu is asked for with Ctrl', () => {
    const { fire, strokes } = setUpSurface();
    const place = { ...mouse, button: 0 };
    fire('pointerdown', 10, 10, { ...place, ctrlKey: true });
    fire('pointerup', 10, 10, { ...place, ctrlKey: true, buttons: 0 });
    expect(strokes()).toHaveLength(0);
    fire('pointerdown', 10, 10, place);
    fire('pointerup', 10, 10, { ...place, buttons: 0 });
    expect(strokes()).toHaveLength(1);
  });

  it.each(['touchstart', 'touchmove'])('keeps the system from taking the pen for writing: %s', type => {
    const { topCanvas } = setUpSurface();
    const event = new Event(type, { cancelable: true });
    topCanvas.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
  });

  it('has no menu', () => {
    const { topCanvas } = setUpSurface();
    const event = new Event('contextmenu', { cancelable: true });
    topCanvas.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
  });
});

describe('pointers that are lost', () => {
  const begin = (as = {}) => {
    const all = setUpSurface();
    all.surface.input.setFingerDraws(true);
    if (!('pointerType' in as)) all.fire('pointermove', 0, 0, { buttons: 0 });
    all.fire('pointerdown', 10, 10, as);
    all.fire('pointermove', 20, 10, as);
    return all;
  };

  it.each(['pointercancel', 'lostpointercapture'])('keep what a pen or a mouse drew: %s', type => {
    for (const as of [{}, mouse]) {
      const { fire, strokes, surface, clock } = begin(as);
      fire(type, 20, 10, { ...as, buttons: 0 });
      expect(strokes()).toHaveLength(1);
      expect([surface.input.state.active, clock.timeouts]).toEqual([false, 0]);
    }
  });

  it.each(['pointercancel', 'lostpointercapture'])('keep what a finger drew where there is no pen: %s', type => {
    const { fire, strokes, surface } = begin(touch());
    fire(type, 20, 10, { ...touch(), buttons: 0 });
    expect(strokes().map(at)).toEqual([[[200, 200], [400, 200]]]);
    expect(surface.input.state.active).toBe(false);
  });

  it('throw away what a finger drew where there is a pen, as it was a palm', () => {
    const { surface, fire, strokes } = setUpSurface();
    fire('pointermove', 0, 0, { buttons: 0 });
    surface.input.setFingerDraws(true);
    fire('pointerdown', 10, 10, touch());
    fire('pointermove', 20, 10, touch());
    fire('pointercancel', 20, 10, { ...touch(), buttons: 0 });
    expect(strokes()).toHaveLength(0);
    expect(surface.input.state.active).toBe(false);
  });

  it('leave a finger that draws alone when another is lost', () => {
    const { fire, strokes, surface } = begin(touch());
    fire('pointerdown', 100, 100, touch(11));
    fire('pointercancel', 100, 100, { ...touch(11), buttons: 0 });
    expect(strokes()).toHaveLength(0);
    // Two fingers pan, and the first goes on doing so
    fire('pointercancel', 20, 10, { ...touch(), buttons: 0 });
    expect([strokes().length, surface.input.state.active]).toEqual([0, false]);
  });

  it('mean nothing after the pointer has lifted, or if they were not drawing', () => {
    const { fire, strokes, surface } = begin();
    fire('pointercancel', 100, 100, { ...touch(), buttons: 0 });
    fire('lostpointercapture', 100, 100, { ...mouse, buttons: 0 });
    expect(surface.input.state.active).toBe(true);
    fire('pointerup', 20, 10, { buttons: 0 });
    fire('pointerdown', 50, 50);
    fire('lostpointercapture', 50, 50, { pointerId: 99 });
    expect(surface.input.state.active).toBe(true);
    expect(strokes()).toHaveLength(1);
  });

  it('keep the stroke when the window loses the focus', () => {
    const { strokes, surface, clock } = begin();
    window.dispatchEvent(new Event('blur'));
    expect(strokes()).toHaveLength(1);
    expect([surface.input.state.active, clock.timeouts]).toEqual([false, 0]);
  });

  it('are held on to where the browser can, and drawing goes on where it cannot', () => {
    const { topCanvas, fire, strokes } = setUpSurface();
    const capture = vi.fn(() => {
      throw new Error('No such pointer');
    });
    topCanvas.setPointerCapture = capture;
    fire('pointerdown', 10, 10);
    fire('pointerup', 20, 10, { buttons: 0 });
    expect(capture).toHaveBeenCalledWith(1);
    expect(strokes()).toHaveLength(1);
  });
});

describe('moving the view', () => {
  it('draws once in a frame, however many events there were', () => {
    const { base, clock, fire, topCanvas } = setUpSurface();
    const before = base.cleared;
    fire('pointerdown', 100, 100, touch(10));
    fire('pointerdown', 200, 100, touch(11));
    for (let i = 0; i < 9; i++) {
      fire('pointermove', 210 + i, 100 + i, touch(11));
      topCanvas.dispatchEvent(wheel({ deltaY: 5 }));
    }
    expect([base.cleared, clock.frames]).toEqual([before, 1]);
    clock.runFrame();
    expect([base.cleared, clock.frames]).toEqual([before + 1, 0]);
  });
});

describe('what the host is told', () => {
  it('is each refusal, also one for the same reason', () => {
    const onChange = vi.fn();
    const { surface: { input } } = setUpSurface({ drawing: drawingOf([line(1, 100)]) }, onChange);
    input.setSelection([uuid(1)]);
    input.moveSelection(-9999, 0);
    onChange.mockClear();
    input.moveSelection(-9999, 0);
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(input.state.refusals).toBe(2);
  });

  it('is a new size', () => {
    const onChange = vi.fn();
    const { host, surface } = setUpSurface({}, onChange);
    resizeTo(host, 300, 600);
    surface.layout();
    expect(onChange).toHaveBeenCalled();
  });

  it('is nothing while a stroke only grows', () => {
    const onChange = vi.fn();
    const { fire, surface } = setUpSurface({}, onChange);
    fire('pointerdown', 10, 10);
    const calls = onChange.mock.calls.length;
    for (let i = 0; i < 20; i++) fire('pointermove', 20 + i, 10);
    surface.input.zoomAt(0, 0, 1);
    expect(onChange.mock.calls.length).toBe(calls);
    fire('pointerup', 40, 10, { buttons: 0 });
    expect(onChange.mock.calls.length).toBe(calls + 1);
  });

  it('is a tool, a style, a selection and a refusal', () => {
    const onChange = vi.fn();
    const { surface: { input } } = setUpSurface({ drawing: drawingOf([line(1, 100)]) }, onChange);
    input.setTool('lasso');
    input.setStyle('pen', { colour: '#ff0000', width: 20, opacity: 100 });
    input.setSelection([uuid(1)]);
    input.moveSelection(-9999, 0);
    expect(onChange).toHaveBeenCalledTimes(4);
  });

  it('is also what was done to the session, after a refresh, which draws it', () => {
    const onChange = vi.fn();
    const { surface, base, clock, drag } = setUpSurface({}, onChange);
    drag([[10, 10], [20, 10]]);
    clock.runFrame();
    onChange.mockClear();
    base.painted.length = 0;
    surface.session.undo();
    surface.refresh();
    expect(onChange).toHaveBeenCalledTimes(1);
    clock.runFrame();
    expect(base.painted).toHaveLength(1);
  });
});

describe('a new size', () => {
  it('keeps the middle of the page in the middle, and shows it at once', () => {
    const { host, surface, baseCanvas, topCanvas, base, clock } = setUpSurface();
    surface.input.zoomAt(500, 400, 2);
    clock.runFrame();
    const before = base.cleared;
    resizeTo(host, 300, 600);
    surface.layout();
    for (const { width, height } of [baseCanvas, topCanvas]) expect([width, height]).toEqual([600, 1200]);
    const { scale, dx, dy } = surface.input.state.view;
    expect([(300 - dx) / scale, (600 - dy) / scale]).toEqual([500, 400]);
    expect([base.cleared, clock.frames]).toEqual([before + 1, 0]);
    // Nothing to do
    surface.layout();
    expect(base.cleared).toBe(before + 1);
    expect(surface.size).toEqual({ width: 600, height: 1200, pixelRatio: 2 });
  });

  it('keeps things as large as they look when the screen gets finer', () => {
    const ratio = vi.spyOn(window, 'devicePixelRatio', 'get').mockReturnValue(1);
    const { surface } = setUpSurface({ pixelRatio: undefined });
    surface.input.zoomAt(250, 200, 2);
    ratio.mockReturnValue(2);
    surface.layout();
    expect(surface.input.state.view).toEqual({ scale: 2, dx: -500, dy: -400 });
    vi.restoreAllMocks();
  });

  it('waits for the end of a stroke to make up for a finer screen', () => {
    const ratio = vi.spyOn(window, 'devicePixelRatio', 'get').mockReturnValue(1);
    const { surface, fire } = setUpSurface({ pixelRatio: undefined });
    fire('pointerdown', 10, 10);
    fire('pointermove', 20, 10);
    ratio.mockReturnValue(2);
    surface.layout();
    expect(surface.input.state.view.scale).toBe(0.5);
    fire('pointerup', 20, 10, { buttons: 0 });
    expect(surface.input.state.view.scale).toBe(1);
    vi.restoreAllMocks();
  });

  it('has fewer pixels to a pixel where there would be too many in all', () => {
    const { surface, baseCanvas } = setUpSurface({ pixelRatio: 3 }, () => {}, [2560, 1440]);
    expect(baseCanvas.width * baseCanvas.height).toBeLessThanOrEqual(16_000_000);
    expect(baseCanvas.width * baseCanvas.height).toBeGreaterThan(15_900_000);
    expect(surface.size.pixelRatio).toBeCloseTo(baseCanvas.width / 2560, 2);
  });

  it('is fitted when the host had none when it was mounted, and kept while it has none', () => {
    const { host, surface, baseCanvas } = setUpSurface({}, () => {}, [0, 0]);
    resizeTo(host, 200, 200);
    surface.layout();
    expect(baseCanvas.width).toBe(400);
    expect(surface.input.state.view).toEqual({ scale: 0.4, dx: 0, dy: 0 });
    resizeTo(host, 0, 0);
    surface.layout();
    resizeTo(host, 200, 200);
    surface.layout();
    expect(surface.input.state.view).toEqual({ scale: 0.4, dx: 0, dy: 0 });
  });
});

describe('leaving', () => {
  it('finish keeps a stroke in progress', () => {
    const { surface, fire, strokes, clock } = setUpSurface();
    fire('pointerdown', 10, 10);
    fire('pointermove', 20, 10);
    surface.finish();
    expect(strokes().map(at)).toEqual([[[200, 200], [400, 200]]]);
    expect(clock.timeouts).toBe(0);
    fire('pointermove', 30, 10);
    expect(strokes()).toHaveLength(1);
  });

  it('destroy leaves nothing behind', () => {
    const onChange = vi.fn();
    const { host, surface, baseCanvas, topCanvas, fire, drag, strokes, clock } = setUpSurface({}, onChange);
    fire('pointerdown', 10, 10);
    fire('pointermove', 20, 10);
    surface.destroy();
    expect([clock.frames, clock.timeouts, host.childNodes.length]).toEqual([0, 0, 0]);
    onChange.mockClear();
    drag([[30, 30], [40, 40]]);
    const turned = wheel({ deltaY: 10 });
    topCanvas.dispatchEvent(turned);
    window.dispatchEvent(new Event('blur'));
    surface.input.setTool('pencil');
    surface.layout();
    surface.refresh();
    expect(turned.defaultPrevented).toBe(false);
    // The one in progress is ended, and can still be read
    expect(strokes().map(at)).toEqual([[[200, 200], [400, 200]]]);
    expect([topCanvas.width, topCanvas.height, baseCanvas.width, baseCanvas.height]).toEqual([0, 0, 0, 0]);
    expect([clock.frames, clock.timeouts, onChange.mock.calls.length]).toEqual([0, 0, 0]);
    expect(() => surface.destroy()).not.toThrow();
  });
});

describe('browserClock', () => {
  it('is the clock of the window it is given', () => {
    const view = {
      requestAnimationFrame: vi.fn(() => 6),
      cancelAnimationFrame: vi.fn(),
      setTimeout: vi.fn(() => 7),
      clearTimeout: vi.fn(),
    };
    const clock = browserClock(view as unknown as Window);
    const run = vi.fn();
    expect([clock.frame(run), clock.timeout(run, 9)]).toEqual([6, 7]);
    clock.cancelFrame(6);
    clock.cancelTimeout(7);
    expect(view.setTimeout).toHaveBeenCalledWith(run, 9);
    expect(view.cancelAnimationFrame).toHaveBeenCalledWith(6);
    expect(view.clearTimeout).toHaveBeenCalledWith(7);
  });
});

describe('what a screen reader says of it', () => {
  it('is the name the host gives, for a picture', () => {
    const { element } = setUpSurface({ label: 'Drawing canvas' }).surface;
    expect([element.getAttribute('role'), element.getAttribute('aria-label')]).toEqual(['img', 'Drawing canvas']);
  });

  it('is nothing without one', () => {
    const { element } = setUpSurface().surface;
    expect([element.hasAttribute('role'), element.hasAttribute('aria-label')]).toEqual([false, false]);
  });
});

describe('a stroke off the bottom of the page', () => {
  /** Two device pixels to a CSS pixel, and at first one of them to a unit. The page is 1414 high. */
  const setUp = (options: Parameters<typeof setUpSurface>[0] = {}) => {
    const onOverflow = vi.fn();
    const all = setUpSurface({ onOverflow, ...options });
    // Its bottom is now at 300 device pixels, so 150 CSS pixels
    all.surface.input.wheel(0, 0, 0, 1414 - 300, false);
    expect(all.surface.input.state.view).toEqual({ scale: 1, dx: 0, dy: 300 - 1414 });
    return { ...all, onOverflow };
  };

  it.each(['mouse', 'pen'])('a stroke that ends below the page says so once: %s', pointerType => {
    const { fire, strokes, onOverflow } = setUp();
    fire('pointerdown', 50, 100, { pointerType });
    fire('pointermove', 60, 180, { pointerType, time: 10 });
    fire('pointermove', 70, 190, { pointerType, time: 20 });
    expect(onOverflow).not.toHaveBeenCalled();
    fire('pointerup', 70, 190, { pointerType, time: 30, buttons: 0 });
    expect(onOverflow).toHaveBeenCalledExactlyOnceWith('bottom');
    // It stays on this one, as far as that goes
    expect(at(strokes()[0]).at(-1)).toEqual([1400, 14140]);
  });

  it('nor does it matter that the stroke came back', () => {
    const { drag, onOverflow } = setUp();
    drag([[50, 100], [60, 190], [70, 100]]);
    expect(onOverflow).toHaveBeenCalledTimes(1);
  });

  it('a drawing finger says so, a panning one does not', () => {
    const { surface, fire, onOverflow } = setUp();
    const swipe = () => {
      fire('pointerdown', 50, 100, touch());
      fire('pointermove', 60, 190, { ...touch(), time: 10 });
      fire('pointerup', 60, 190, { ...touch(), time: 20, buttons: 0 });
    };
    swipe();
    expect(onOverflow).not.toHaveBeenCalled();
    surface.input.setFingerDraws(true);
    surface.input.wheel(0, 0, 0, 5000, false);
    swipe();
    expect(onOverflow).toHaveBeenCalledTimes(1);
  });

  it('a stroke that stays on the page does not', () => {
    const { drag, onOverflow } = setUp();
    drag([[50, 100], [60, 149]]);
    // Nor one that just slips off: 40 units is 20 CSS pixels here
    drag([[50, 100], [60, 170]]);
    // Nor off another side
    drag([[50, 100], [490, 100]]);
    expect(onOverflow).not.toHaveBeenCalled();
  });

  it('not with a tool that leaves no writing', () => {
    const { surface, drag, onOverflow } = setUp();
    for (const tool of ['eraser', 'area-eraser', 'lasso', 'line'] as const) {
      surface.input.setTool(tool);
      drag([[50, 100], [60, 190]]);
    }
    expect(onOverflow).not.toHaveBeenCalled();
  });

  it('not for a stroke that was ended from outside, as by a save', () => {
    const { surface, fire, strokes, onOverflow } = setUp();
    fire('pointerdown', 50, 100);
    fire('pointermove', 60, 190, { time: 10 });
    surface.finish();
    expect(strokes()).toHaveLength(1);
    expect(onOverflow).not.toHaveBeenCalled();
  });

  it('not while read only', () => {
    const { drag, onOverflow } = setUp({ readOnly: true });
    drag([[50, 100], [60, 190]]);
    expect(onOverflow).not.toHaveBeenCalled();
  });
});
