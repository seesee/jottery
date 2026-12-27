import { describe, it, expect, vi } from 'vitest';
import { ERASER_RADIUS, HOLD_TO_STRAIGHTEN_MS, LIMITS, absolutePoints, openInput, renderStrokes, validateDrawing } from './index';
import type { Drawing, InkPointer, Stroke, ToolChoice } from './index';
import { fakeContext } from './fakeContext';
import { checkedSession, drawingOf, idsFrom, spanning, stroke, uuid } from './testSession';

/** One pixel is one unit, so a pointer at 10 is at 100 in the drawing. */
const VIEW = { scale: 1, dx: 0, dy: 0 };
const CANVAS = { width: 1000, height: 800 };

type Pointer = Partial<InkPointer> & { x: number; y: number };
const pointer = (type: InkPointer['type'], id: number, buttons: number) => (p: Pointer): InkPointer => ({
  id, type, buttons, pressure: 0.5, tiltX: 0, tiltY: 0, time: 0, ...p,
});
const pen = pointer('pen', 1, 1);
const mouse = pointer('mouse', 2, 1);
const finger = pointer('touch', 10, 1);
const thumb = pointer('touch', 11, 1);

function setUp(drawing: Drawing = drawingOf([]), tool: ToolChoice = 'pen', view = VIEW, canvas = CANVAS) {
  const session = checkedSession(drawing, idsFrom(0x100000));
  const onChange = vi.fn();
  const onRefused = vi.fn();
  const input = openInput(session, view, canvas, onChange, onRefused);
  input.setTool(tool);
  onChange.mockClear();
  /** Down at the first place, along the rest, up at the last; 10 ms apart. */
  const drag = (as: typeof pen, places: [number, number][], more: Partial<InkPointer> = {}, from = 0) => {
    const at = (i: number) => as({ x: places[i][0], y: places[i][1], time: from + i * 10, ...more });
    input.down(at(0));
    for (let i = 1; i < places.length; i++) input.move(at(i));
    input.up(at(places.length - 1));
  };
  return { session, input, onChange, onRefused, drag, strokes: () => session.drawing().strokes };
}

const at = (s: Stroke) => {
  const points = absolutePoints(s);
  return Array.from({ length: points.length / 4 }, (_, i) => [points[i * 4], points[i * 4 + 1]]);
};
/** A horizontal line from x = 100 to 300 units. */
const line = (id: number, y: number, more = {}) => stroke(id, [1000, y * 10, 128, 0, 2000, 0, 128, 0], more);

describe('drawing', () => {
  it('starts with the pen, nothing selected and no finger drawing', () => {
    const { input } = setUp();
    expect(input.state).toMatchObject({
      tool: 'pen', fingerDraws: false, view: VIEW, selection: [], preview: null, lassoPath: [],
    });
  });

  it('turns pixels into places on the page, by the view', () => {
    const { drag, strokes } = setUp(drawingOf([]), 'pen', { scale: 2, dx: 100, dy: -50 });
    drag(pen, [[300, 150], [320, 150]]);
    expect(at(strokes()[0])).toEqual([[1000, 1000], [1100, 1000]]);
  });

  it.each(['pen', 'pencil', 'shade'] as const)('draws with the %s and its style', tool => {
    const { input, drag, strokes, session } = setUp(drawingOf([]), tool);
    input.setStyle(tool, { colour: '#123456', width: 77, opacity: 33 });
    drag(pen, [[10, 10], [20, 20], [30, 10]]);
    expect(strokes()).toHaveLength(1);
    expect(strokes()[0]).toMatchObject({ tool, colour: '#123456', width: 77, opacity: 33 });
    session.undo();
    expect(session.canUndo).toBe(false);
  });

  it('stores pressure and tilt', () => {
    const { input, strokes } = setUp();
    input.down(pen({ x: 10, y: 10, pressure: 0 }));
    input.move(pen({ x: 20, y: 10, pressure: 0.5, tiltX: 30, tiltY: -40 }));
    input.move(pen({ x: 30, y: 10, pressure: 1, tiltX: 80, tiltY: 80 }));
    // Browsers report no pressure as the pen lifts: that isn't a light touch
    input.up(pen({ x: 40, y: 10, pressure: 0, buttons: 0 }));
    expect(absolutePoints(strokes()[0])).toEqual([
      100, 100, 1, 0,
      200, 100, 128, 50,
      300, 100, 255, 90,
      400, 100, 255, 90,
    ]);
  });

  it('gives a mouse a middling pressure, and draws with its main button only', () => {
    const { drag, strokes } = setUp();
    drag(mouse, [[10, 10], [20, 10]], { pressure: 0.9 });
    drag(mouse, [[10, 50], [20, 50]], { buttons: 2 });
    expect(strokes().map(s => s.pts)).toEqual([[100, 100, 128, 0, 100, 0, 128, 0]]);
  });

  it('makes a dot of a tap', () => {
    const { drag, strokes } = setUp();
    drag(pen, [[10, 10]]);
    expect(at(strokes()[0])).toEqual([[100, 100]]);
  });

  it('shows the stroke as it is drawn: a valid stroke, new each time it changes', () => {
    const { input, strokes, onChange } = setUp();
    input.down(pen({ x: 10, y: 10 }));
    const first = input.state.preview!;
    expect(at(first)).toEqual([[100, 100]]);
    expect(input.state.preview).toBe(first);
    input.move(pen({ x: 20, y: 10 }));
    const second = input.state.preview!;
    expect(at(second)).toEqual([[100, 100], [200, 100]]);
    expect(at(first)).toHaveLength(1);
    expect(validateDrawing(drawingOf([second])).kind).toBe('drawing');
    expect(strokes()).toHaveLength(0);
    expect(onChange).toHaveBeenCalledTimes(2);
    input.up(pen({ x: 20, y: 10 }));
    expect(input.state.preview).toBeNull();
    expect(onChange).toHaveBeenCalledTimes(3);
    expect(strokes()[0].pts).toEqual(second.pts);
  });

  it('throws a cancelled stroke away', () => {
    const { input, session, onChange } = setUp();
    input.down(pen({ x: 10, y: 10 }));
    input.move(pen({ x: 20, y: 10 }));
    onChange.mockClear();
    input.cancel(pen({ x: 20, y: 10 }));
    expect([input.state.preview, session.dirty, session.canUndo]).toEqual([null, false, false]);
    expect(onChange).toHaveBeenCalledTimes(1);
    input.move(pen({ x: 30, y: 10 }));
    input.up(pen({ x: 30, y: 10 }));
    expect(session.dirty).toBe(false);
  });

  it('ignores a hovering pointer, and a second one while the first draws', () => {
    const { input, strokes, onChange } = setUp();
    input.move(pen({ x: 5, y: 5 }));
    input.up(pen({ x: 5, y: 5 }));
    expect(onChange).not.toHaveBeenCalled();
    input.down(pen({ x: 10, y: 10 }));
    input.down(mouse({ x: 500, y: 500 }));
    input.move(mouse({ x: 600, y: 500 }));
    input.up(mouse({ x: 600, y: 500 }));
    input.up(pen({ x: 20, y: 10 }));
    expect(strokes().map(at)).toEqual([[[100, 100], [200, 100]]]);
  });

  it.each([['the same pen', 1], ['another', 7]])(
    'keeps a stroke whose lifting was never seen when %s comes down',
    (_, id) => {
      const { input, strokes, session } = setUp();
      input.down(pen({ x: 10, y: 10 }));
      input.move(pen({ x: 20, y: 10 }));
      input.down(pen({ id, x: 50, y: 50 }));
      input.up(pen({ id, x: 60, y: 50 }));
      expect(strokes().map(at)).toEqual([[[100, 100], [200, 100]], [[500, 500], [600, 500]]]);
      session.undo();
      expect(strokes()).toHaveLength(1);
    }
  );

  it.each([['pen', pen], ['mouse', mouse]] as const)(
    'ends a stroke when the %s turns out to have lifted, without going to where it hovers',
    (_, as) => {
      const { input, strokes, drag } = setUp();
      input.down(as({ x: 10, y: 10 }));
      input.move(as({ x: 20, y: 10 }));
      input.move(as({ x: 90, y: 90, buttons: 0, time: 1000 }));
      input.move(as({ x: 95, y: 90, buttons: 0, time: 1010 }));
      expect(strokes().map(at)).toEqual([[[100, 100], [200, 100]]]);
      expect(input.state.preview).toBeNull();
      input.up(as({ x: 95, y: 90, buttons: 0, time: 1020 }));
      drag(as, [[50, 50]], {}, 2000);
      expect(strokes()).toHaveLength(2);
    }
  );

  it('throws away what a mouse was drawing when a pen comes down', () => {
    const { input, strokes } = setUp();
    input.down(mouse({ x: 10, y: 10 }));
    input.move(mouse({ x: 20, y: 10 }));
    input.down(pen({ x: 50, y: 50 }));
    input.up(pen({ x: 60, y: 50 }));
    expect(strokes().map(at)).toEqual([[[500, 500], [600, 500]]]);
  });

  it('stands in for a pressure or tilt that is not a number', () => {
    const { input, strokes } = setUp();
    input.down(pen({ x: 10, y: 10, pressure: NaN }));
    input.move(pen({ x: 20, y: 10, pressure: Infinity, tiltX: NaN, tiltY: 40 }));
    input.up(pen({ x: 20, y: 10 }));
    expect(absolutePoints(strokes()[0])).toEqual([100, 100, 128, 0, 200, 100, 128, 0]);
  });

  it('passes over a position that is not a number', () => {
    const { input, strokes, onChange, onRefused } = setUp();
    input.down(pen({ x: NaN, y: 10 }));
    expect(onChange).not.toHaveBeenCalled();
    input.down(pen({ x: 10, y: 10 }));
    input.move(pen({ x: 15, y: NaN }));
    input.move(pen({ x: 20, y: 10 }));
    input.up(pen({ x: NaN, y: NaN }));
    expect(strokes().map(at)).toEqual([[[100, 100], [200, 100]]]);
    expect(onRefused).not.toHaveBeenCalled();
  });

  it('keeps the tool a stroke began with', () => {
    const { input, strokes } = setUp();
    input.down(pen({ x: 10, y: 10 }));
    input.setTool('shade');
    input.up(pen({ x: 20, y: 10 }));
    expect(strokes()[0].tool).toBe('pen');
  });

  it('says when a setting changes, and only then', () => {
    const { input, onChange } = setUp();
    input.setTool('pen');
    input.setFingerDraws(false);
    expect(onChange).not.toHaveBeenCalled();
    input.setTool('pencil');
    input.setFingerDraws(true);
    input.setStyle('pencil', { colour: '#000000', width: 5, opacity: 50 });
    expect(onChange).toHaveBeenCalledTimes(3);
    expect(input.state.styles.pencil).toEqual({ colour: '#000000', width: 5, opacity: 50 });
  });

  it('takes only a style that can be stored', () => {
    const { input, onChange } = setUp();
    const before = { ...input.state.styles.pen };
    const good = { colour: '#00ff00', width: 5, opacity: 50 };
    for (const bad of [{ colour: 'red' }, { width: 0.4 }, { width: 2001 }, { width: NaN }, { opacity: 0 }, { opacity: 101 }]) {
      expect(input.setStyle('pen', { ...good, ...bad })).toBe(false);
    }
    expect(input.state.styles.pen).toEqual(before);
    expect(onChange).not.toHaveBeenCalled();
    expect(input.setStyle('pen', { colour: '#ABCDEF', width: 5.4, opacity: 49.6 })).toBe(true);
    expect(input.state.styles.pen).toEqual({ colour: '#abcdef', width: 5, opacity: 50 });
  });
});

describe('a very long stroke', () => {
  /** Every place differs from the one before. */
  const place = (i: number) => ({ x: 100 + (i % 700), y: 100 + Math.floor(i / 700) * 2, time: i });
  const scrawl = (input: ReturnType<typeof setUp>['input'], count: number) => {
    input.down(pen(place(0)));
    for (let i = 1; i < count; i++) input.move(pen(place(i)));
    input.up(pen(place(count - 1)));
  };
  const long = (id: number, count: number) =>
    stroke(id, [0, 0, 1, 0, ...Array.from({ length: count - 1 }, (_, i) => [i % 2 ? -1 : 1, 0, 1, 0]).flat()]);

  it.each([[20_000, 1], [20_002, 2], [45_000, 3]])('of %i points becomes %i joined strokes in one step', (count, pieces) => {
    const { input, strokes, session, onRefused } = setUp();
    scrawl(input, count);
    expect(strokes()).toHaveLength(pieces);
    const places = strokes().map(at);
    // Each begins where the one before ended
    for (let i = 1; i < pieces; i++) expect(places[i].shift()).toEqual(places[i - 1].at(-1));
    expect(places.flat()).toEqual(Array.from({ length: count }, (_, i) => [place(i).x * 10, place(i).y * 10]));
    expect(onRefused).not.toHaveBeenCalled();
    session.undo();
    expect(strokes()).toHaveLength(0);
    expect(session.canUndo).toBe(false);
  });

  it('of shade is one even fill', () => {
    const { input, strokes } = setUp(drawingOf([]), 'shade');
    scrawl(input, 45_000);
    scrawl(input, 10);
    expect(new Set(strokes().slice(0, 3).map(s => s.group)).size).toBe(1);
    expect('group' in strokes()[3]).toBe(false);
    const ctx = fakeContext();
    renderStrokes(ctx, strokes(), VIEW);
    expect(ctx.painted.map(p => p.shapes.length)).toEqual([3, 1]);
  });

  it('is refused whole when only part of it would fit', () => {
    const count = LIMITS.points / LIMITS.pointsPerStroke - 2;
    const drawing = drawingOf(Array.from({ length: count }, (_, i) => long(i + 1, LIMITS.pointsPerStroke)));
    const { input, strokes, session, onRefused } = setUp(drawing);
    scrawl(input, 45_000);
    expect(strokes()).toHaveLength(count);
    expect([session.dirty, session.canUndo]).toEqual([false, false]);
    expect(onRefused.mock.calls).toEqual([['limit']]);
  });
});

describe('a change that would pass a limit', () => {
  it('is reported: a stroke that would make the drawing too slow to show', () => {
    const { drag, session, onRefused } = setUp(drawingOf([spanning(20_000)]));
    drag(pen, [[200, 50], [210, 150]]);
    expect(session.dirty).toBe(false);
    expect(onRefused.mock.calls).toEqual([['limit']]);
  });

  const crowded = (tool: ToolChoice, room = 0) => {
    const dots = Array.from({ length: LIMITS.strokes - 1 - room }, (_, i) => stroke(i + 1, [9000, 14000, 128, 0]));
    return setUp(drawingOf([...dots, line(0xfffff, 100)]), tool);
  };

  it.each(['pen', 'rectangle', 'area-eraser'] as const)('is reported: %s', tool => {
    const { drag, session, onRefused } = crowded(tool);
    drag(pen, [[200, 50], [210, 150]]);
    expect(session.dirty).toBe(false);
    expect(onRefused.mock.calls).toEqual([['limit']]);
  });

  it('is reported: a copy', () => {
    const { input, drag, session, onRefused } = crowded('lasso');
    drag(pen, [[50, 50], [350, 50], [350, 150], [50, 150]]);
    expect(input.duplicateSelection()).toBe(false);
    expect(session.dirty).toBe(false);
    expect(onRefused.mock.calls).toEqual([['limit']]);
  });

  it('is not what any other refusal is', () => {
    const { input, drag, onRefused } = crowded('lasso', 5);
    drag(pen, [[50, 50], [350, 50], [350, 150], [50, 150]]);
    input.moveSelection(-5000, 0);
    input.setTool('area-eraser');
    drag(pen, [[500, 500]]);
    input.setTool('rectangle');
    drag(pen, [[500, 500]]);
    expect(onRefused).not.toHaveBeenCalled();
  });

  it('needs nobody to listen', () => {
    const { session } = crowded('pen');
    const input = openInput(session, VIEW, CANVAS, () => {});
    input.down(pen({ x: 10, y: 10 }));
    expect(() => input.up(pen({ x: 10, y: 10 }))).not.toThrow();
  });
});

describe('fingers', () => {
  it('pan with one', () => {
    const { input, drag, strokes, onChange } = setUp();
    drag(finger, [[500, 500], [470, 450], [440, 400]]);
    expect(input.state.view).toEqual({ scale: 1, dx: -60, dy: -100 });
    expect(strokes()).toHaveLength(0);
    expect(onChange).toHaveBeenCalled();
  });

  it('zoom with two, keeping the page beneath them', () => {
    const { input } = setUp();
    input.down(finger({ x: 400, y: 400 }));
    input.down(thumb({ x: 600, y: 400 }));
    input.move(finger({ x: 300, y: 400 }));
    input.move(thumb({ x: 700, y: 400 }));
    const { scale, dx, dy } = input.state.view;
    expect(scale).toBeCloseTo(2, 9);
    expect([400 * scale + dx, 400 * scale + dy].map(Math.round)).toEqual([300, 400]);
    expect([600 * scale + dx, 400 * scale + dy].map(Math.round)).toEqual([700, 400]);
    // The one that stays goes on panning, from where it is
    input.up(thumb({ x: 700, y: 400 }));
    input.move(finger({ x: 310, y: 400 }));
    expect(input.state.view.dx).toBeCloseTo(dx + 10, 9);
    expect(input.state.view.scale).toBe(scale);
  });

  it('zoom between a quarter and eight times the width of the canvas', () => {
    const canvas = { width: 500, height: 800 };
    const { input } = setUp(drawingOf([]), 'pen', { scale: 0.5, dx: 0, dy: 0 }, canvas);
    const pinch = (from: number, to: number) => {
      input.down(finger({ x: 0, y: 400 }));
      input.down(thumb({ x: from, y: 400 }));
      input.move(thumb({ x: to, y: 400 }));
      input.up(thumb({ x: to, y: 400 }));
      input.up(finger({ x: 0, y: 400 }));
    };
    pinch(10, 500);
    expect(input.state.view.scale).toBe(4);
    pinch(500, 1);
    pinch(500, 1);
    expect(input.state.view.scale).toBe(0.125);
  });

  it.each([[5000, 0], [-5000, 0], [0, 5000], [0, -5000]])('never lose the page: %i, %i', (x, y) => {
    const { input, drag } = setUp();
    drag(finger, [[0, 0], [x, y]]);
    const { scale, dx, dy } = input.state.view;
    expect(dx).toBeLessThan(CANVAS.width);
    expect(dx + 1000 * scale).toBeGreaterThan(0);
    expect(dy).toBeLessThan(CANVAS.height);
    expect(dy + 1414 * scale).toBeGreaterThan(0);
  });

  it('draw with one when asked to, at a middling pressure', () => {
    const { input, drag, strokes } = setUp();
    input.setFingerDraws(true);
    drag(finger, [[10, 10], [20, 10]], { pressure: 0 });
    expect(strokes()[0].pts).toEqual([100, 100, 128, 0, 100, 0, 128, 0]);
    expect(input.state.view).toEqual(VIEW);
  });

  it('stop drawing when a second one lands, and pan instead', () => {
    const { input, session } = setUp();
    input.setFingerDraws(true);
    input.down(finger({ x: 100, y: 100 }));
    input.move(finger({ x: 150, y: 100 }));
    input.down(thumb({ x: 250, y: 100 }));
    expect(input.state.preview).toBeNull();
    input.move(finger({ x: 150, y: 130 }));
    input.move(thumb({ x: 250, y: 130 }));
    expect(input.state.view.dy).toBeCloseTo(30, 0);
    // The finger left behind neither draws nor pans
    input.up(thumb({ x: 250, y: 130 }));
    const { view } = input.state;
    input.move(finger({ x: 400, y: 400 }));
    input.up(finger({ x: 400, y: 400 }));
    expect(input.state.view).toEqual(view);
    expect([session.dirty, session.canUndo]).toEqual([false, false]);
  });
});

describe('a palm on the screen (Review Focus 3)', () => {
  it('does nothing while a pen draws, nor for half a second after', () => {
    const { input, strokes, onChange } = setUp();
    input.setFingerDraws(true);
    input.down(pen({ x: 10, y: 10, time: 1000 }));
    onChange.mockClear();
    input.down(finger({ x: 600, y: 600, time: 1010 }));
    input.move(finger({ x: 610, y: 620, time: 1020 }));
    input.down(thumb({ x: 700, y: 600, time: 1020 }));
    expect(onChange).not.toHaveBeenCalled();
    input.move(pen({ x: 20, y: 10, time: 1030 }));
    input.up(thumb({ x: 700, y: 600, time: 1035 }));
    input.up(pen({ x: 30, y: 10, time: 1040 }));
    // Still resting, long after: it came down with the pen, so it never counts
    input.move(finger({ x: 650, y: 650, time: 1100 }));
    input.move(finger({ x: 700, y: 700, time: 5000 }));
    input.up(finger({ x: 700, y: 700, time: 5010 }));

    expect(strokes().map(at)).toEqual([[[100, 100], [200, 100], [300, 100]]]);
    expect(input.state.view).toEqual(VIEW);
  });

  it('is ignored until 500 ms after the pen lifts or is cancelled', () => {
    for (const end of ['up', 'cancel'] as const) {
      const { input, drag } = setUp();
      input.down(pen({ x: 10, y: 10, time: 0 }));
      input[end](pen({ x: 10, y: 10, time: 100 }));
      drag(finger, [[100, 100], [100, 150]], {}, 570);
      expect(input.state.view.dy).toBe(0);
      drag(finger, [[100, 100], [100, 150]], {}, 600);
      expect(input.state.view.dy).toBe(50);
    }
  });

  it('is not guessed at when the clock of the events goes back', () => {
    const { input, drag } = setUp();
    drag(pen, [[10, 10]], {}, 100_000);
    drag(finger, [[100, 100], [100, 150]], {}, 50);
    expect(input.state.view.dy).toBe(50);
  });

  it('that came down just before the pen leaves no stroke and stops panning', () => {
    for (const fingerDraws of [false, true]) {
      const { input, strokes } = setUp();
      input.setFingerDraws(fingerDraws);
      input.down(finger({ x: 600, y: 600, time: 0 }));
      input.move(finger({ x: 605, y: 600, time: 10 }));
      const { view } = input.state;
      input.down(pen({ x: 100, y: 100, time: 20 }));
      input.move(finger({ x: 700, y: 700, time: 30 }));
      input.move(pen({ x: 120, y: 100, time: 40 }));
      input.up(finger({ x: 700, y: 700, time: 50 }));
      input.up(pen({ x: 130, y: 100, time: 60 }));
      // The page stays where the pen came down on it
      expect(input.state.view).toEqual(view);
      expect(strokes()).toHaveLength(1);
      const x = Math.round((100 - view.dx) * 10);
      expect(at(strokes()[0])).toEqual([[x, 1000], [x + 200, 1000], [x + 300, 1000]]);
    }
  });

  it('puts back what a finger was erasing when the pen comes down', () => {
    const { input, strokes, session } = setUp(drawingOf([line(1, 100)]), 'eraser');
    input.setFingerDraws(true);
    input.down(finger({ x: 200, y: 100 }));
    expect(strokes()).toHaveLength(0);
    input.down(pen({ x: 500, y: 500 }));
    input.up(pen({ x: 500, y: 500 }));
    expect(strokes()).toHaveLength(1);
    expect(session.canUndo).toBe(false);
  });
});

describe('reset', () => {
  it('keeps the stroke being drawn, as when the app is locked', () => {
    const { input, strokes, onChange } = setUp();
    input.down(pen({ x: 10, y: 10 }));
    input.move(pen({ x: 20, y: 10 }));
    onChange.mockClear();
    input.reset();
    expect(strokes().map(at)).toEqual([[[100, 100], [200, 100]]]);
    expect(input.state.preview).toBeNull();
    expect(onChange).toHaveBeenCalledTimes(1);
    input.move(pen({ x: 30, y: 10 }));
    input.up(pen({ x: 30, y: 10 }));
    expect(strokes()).toHaveLength(1);
  });

  it('keeps what an eraser or a drag has done so far, as one step', () => {
    const { input, strokes, session } = setUp(drawingOf([line(1, 100)]), 'eraser');
    input.down(pen({ x: 200, y: 100 }));
    input.reset();
    expect(strokes()).toHaveLength(0);
    expect(session.undo()).toBe(true);
    expect(strokes()).toHaveLength(1);
  });

  it('lets a finger draw again after one whose lifting was lost', () => {
    const { input, drag, strokes } = setUp();
    input.setFingerDraws(true);
    input.down(finger({ x: 10, y: 10 }));
    input.down(thumb({ x: 50, y: 10 }));
    input.up(finger({ x: 10, y: 10 }));
    const third = pointer('touch', 12, 1);
    drag(third, [[10, 10], [20, 10]]);
    expect(strokes()).toHaveLength(0);
    input.reset();
    drag(third, [[10, 10], [20, 10]]);
    expect(strokes()).toHaveLength(1);
  });

  it('stops a pan, and does nothing when nothing is going on', () => {
    const { input, onChange } = setUp();
    input.reset();
    expect(onChange).not.toHaveBeenCalled();
    input.down(finger({ x: 10, y: 10 }));
    input.reset();
    input.move(finger({ x: 90, y: 90 }));
    expect(input.state.view).toEqual(VIEW);
  });
});

describe('erasing', () => {
  const three = () => drawingOf([line(1, 100), line(2, 200), line(3, 600)]);

  it('removes strokes as it passes, as one step to undo', () => {
    const { input, strokes, session } = setUp(three(), 'eraser');
    input.down(pen({ x: 200, y: 50 }));
    expect(strokes()).toHaveLength(3);
    input.move(pen({ x: 200, y: 100 }));
    expect(strokes().map(s => s.id)).toEqual([uuid(2), uuid(3)]);
    // Fast enough to jump over the second
    input.move(pen({ x: 200, y: 400 }));
    expect(strokes().map(s => s.id)).toEqual([uuid(3)]);
    input.up(pen({ x: 200, y: 400 }));
    session.undo();
    expect(strokes()).toHaveLength(3);
    expect(session.canUndo).toBe(false);
  });

  it('reaches as far as its radius', () => {
    const { drag, strokes } = setUp(three(), 'eraser');
    // Each line is 2 units wide
    drag(pen, [[200, 100 - ERASER_RADIUS / 10 - 1.1]]);
    expect(strokes()).toHaveLength(3);
    drag(pen, [[200, 100 - ERASER_RADIUS / 10 - 0.9]]);
    expect(strokes()).toHaveLength(2);
  });

  it('puts everything back when cancelled, and keeps what could be redone', () => {
    const { input, strokes, session } = setUp(three(), 'eraser');
    session.eraseStrokes([uuid(3)]);
    session.undo();
    input.down(pen({ x: 200, y: 100 }));
    input.cancel(pen({ x: 200, y: 100 }));
    expect(strokes()).toHaveLength(3);
    expect([session.canUndo, session.canRedo]).toEqual([false, true]);
  });

  it('adds no step when it touches nothing', () => {
    const { drag, session } = setUp(three(), 'eraser');
    drag(pen, [[800, 100], [800, 700]]);
    expect(session.canUndo).toBe(false);
  });

  it.each([['its eraser end', 32], ['its barrel button', 2], ['both', 34]])(
    'by the stroke with a pen held by %s, whatever the tool',
    (_, buttons) => {
      for (const tool of ['pen', 'lasso', 'rectangle', 'area-eraser'] as const) {
        const { drag, strokes, input } = setUp(three(), tool);
        drag(pen, [[200, 50], [200, 150]], { buttons });
        expect(strokes().map(s => s.id)).toEqual([uuid(2), uuid(3)]);
        expect(input.state.tool).toBe(tool);
      }
    }
  );

  it('by area: splits strokes along the whole path, once, on lifting', () => {
    const { input, strokes, session } = setUp(three(), 'area-eraser');
    input.down(pen({ x: 200, y: 50 }));
    input.move(pen({ x: 200, y: 250 }));
    expect(strokes()).toHaveLength(3);
    input.up(pen({ x: 200, y: 250 }));
    expect(strokes()).toHaveLength(5);
    session.undo();
    expect(strokes()).toHaveLength(3);
    expect(session.canUndo).toBe(false);
    input.down(pen({ x: 200, y: 50 }));
    input.move(pen({ x: 200, y: 250 }));
    input.cancel(pen({ x: 200, y: 250 }));
    expect(strokes()).toHaveLength(3);
  });
});

describe('shapes', () => {
  it.each([['line', 2], ['ellipse', 65]] as const)('draws a %s from corner to corner', (tool, count) => {
    const { input, strokes } = setUp(drawingOf([]), tool);
    input.setStyle('pen', { colour: '#00ff00', width: 40, opacity: 70 });
    input.down(pen({ x: 100, y: 100 }));
    expect(input.state.preview).toBeNull();
    input.move(pen({ x: 150, y: 150 }));
    expect(at(input.state.preview!)).toHaveLength(count);
    input.move(pen({ x: 300, y: 200 }));
    const shown = input.state.preview!;
    input.up(pen({ x: 300, y: 200 }));
    expect(strokes()).toHaveLength(1);
    expect(strokes()[0]).toMatchObject({ tool: 'pen', colour: '#00ff00', width: 40, opacity: 70, pts: shown.pts });
  });

  it.each(['rectangle', 'arrow'] as const)('draws a %s with its corners kept sharp', tool => {
    const { drag, strokes } = setUp(drawingOf([]), tool);
    drag(pen, [[100, 100], [300, 200]]);
    const points = at(strokes()[0]).map(String);
    for (const corner of [[1000, 1000], [3000, 2000]]) expect(points).toContain(String(corner));
    // Held by a point beside each corner
    expect(points.length).toBeGreaterThan(12);
  });

  it('draws nothing for a tap or when cancelled', () => {
    const { drag, input, session } = setUp(drawingOf([]), 'arrow');
    drag(pen, [[100, 100]]);
    input.down(pen({ x: 100, y: 100 }));
    input.move(pen({ x: 300, y: 100 }));
    input.cancel(pen({ x: 300, y: 100 }));
    expect([session.dirty, input.state.preview]).toEqual([false, null]);
  });
});

describe('hold to straighten', () => {
  /** Draws a rough line to (300, 103), the last move at 200 ms. */
  const rough = (input: ReturnType<typeof setUp>['input'], as = pen) => {
    input.down(as({ x: 100, y: 100, time: 0 }));
    for (let i = 1; i <= 20; i++) input.move(as({ x: 100 + i * 10, y: 100 + (i % 2) * 3, time: i * 10 }));
    input.move(as({ x: 300, y: 103, time: 200 }));
  };
  const clean = [[1000, 1000], [3000, 1000]];

  it.each(['pen', 'pencil', 'shade'] as const)('snaps the preview after a pause with the %s, and stores it', tool => {
    const { input, strokes } = setUp(drawingOf([]), tool);
    rough(input);
    input.move(pen({ x: 300.2, y: 103, time: 200 + HOLD_TO_STRAIGHTEN_MS - 1 }));
    expect(at(input.state.preview!).length).toBeGreaterThan(20);
    input.move(pen({ x: 300.2, y: 103, time: 200 + HOLD_TO_STRAIGHTEN_MS }));
    expect(at(input.state.preview!)).toHaveLength(2);
    input.up(pen({ x: 300.2, y: 103, time: 700 }));
    expect(at(strokes()[0])).toEqual(clean);
  });

  it('snaps on lifting, when a still pointer sent nothing in between', () => {
    const { input, strokes } = setUp();
    rough(input, mouse);
    input.up(mouse({ x: 300, y: 103, time: 650 }));
    expect(at(strokes()[0])).toEqual(clean);
  });

  it('leaves a stroke that did not pause, or that moved on', () => {
    const { input, strokes } = setUp();
    rough(input);
    input.up(pen({ x: 300, y: 103, time: 649 }));
    expect(at(strokes()[0]).length).toBeGreaterThan(20);
    rough(input);
    // Slow, but never in one place for long enough
    for (let i = 1; i <= 10; i++) input.move(pen({ x: 300 + i * 6, y: 103, time: 200 + i * 400 }));
    input.up(pen({ x: 360, y: 103, time: 4300 }));
    expect(at(strokes()[1]).length).toBeGreaterThan(20);
  });

  describe.each([0.5, 1, 4])('at a zoom of %s', scale => {
    const zoomed = () => setUp(drawingOf([]), 'pen', { scale, dx: 0, dy: 0 });
    const isSnapped = (input: ReturnType<typeof setUp>['input']) => at(input.state.preview!).length === 2;

    it.each([1, 2])('allows for a hand that trembles by %i px', size => {
      const { input } = zoomed();
      rough(input);
      for (let i = 0; i <= 60; i++) {
        const [x, y] = [[size, 0], [0, -size], [-size, 0], [0, size]][i % 4];
        input.move(pen({ x: 300 + x, y: 100 + y, time: 210 + i * 10 }));
      }
      expect(isSnapped(input)).toBe(true);
    });

    it('does not take a slow, steady stroke for a pause', () => {
      const { input } = zoomed();
      rough(input);
      for (let i = 1; i <= 60; i++) input.move(pen({ x: 300 + i * 6, y: 103, time: 200 + i * 100 }));
      expect(isSnapped(input)).toBe(false);
    });
  });

  it('allows for more on a canvas with more pixels', () => {
    for (const [width, snaps] of [[500, false], [2500, true]] as const) {
      const { input } = setUp(drawingOf([]), 'pen', VIEW, { width, height: 800 });
      rough(input);
      // 5 px from where it stopped, and back
      for (let i = 0; i <= 60; i++) input.move(pen({ x: 300 + (i % 2) * 5, y: 100, time: 210 + i * 10 }));
      expect(at(input.state.preview!).length === 2).toBe(snaps);
    }
  });

  /** Goes from corner to corner in steps of 10 px, resting 480 ms at each on the way. */
  const withPauses = (input: ReturnType<typeof setUp>['input'], corners: [number, number][]) => {
    let time = 0;
    input.down(pen({ x: corners[0][0], y: corners[0][1], time }));
    corners.slice(1).forEach(([x1, y1], side) => {
      const [x0, y0] = corners[side];
      const steps = Math.max(Math.abs(x1 - x0), Math.abs(y1 - y0)) / 10;
      for (let i = 1; i <= steps; i++) {
        time += 10;
        input.move(pen({ x: x0 + ((x1 - x0) * i) / steps, y: y0 + ((y1 - y0) * i) / steps, time }));
      }
      if (side === corners.length - 2) return;
      time += 480;
      input.move(pen({ x: x1 + 1, y: y1, time }));
    });
    const [x, y] = corners.at(-1)!;
    input.up(pen({ x, y, time: time + 10 }));
  };

  it.each([
    ['an L', [[100, 100], [300, 100], [300, 300]]],
    ['a rectangle', [[100, 100], [300, 100], [300, 250], [100, 250], [100, 110]]],
  ] as [string, [number, number][]][])('keeps all the ink of %s with a rest at each corner', (_, corners) => {
    const { input, strokes } = setUp();
    withPauses(input, corners);
    expect(strokes()).toHaveLength(1);
    const places = at(strokes()[0]).map(String);
    for (const [x, y] of corners) expect(places).toContain(String([x * 10, y * 10]));
    // With what was drawn between them, and while it had snapped
    expect(places.length).toBeGreaterThan(35);
  });

  it('goes back to the raw stroke once the pointer leaves, and not before', () => {
    const { input } = setUp();
    rough(input);
    input.move(pen({ x: 300, y: 100, time: 700 }));
    const isSnapped = () => at(input.state.preview!).length === 2;
    expect(isSnapped()).toBe(true);
    // Three times the 4 px allowed for a pause
    input.move(pen({ x: 312, y: 100, time: 710 }));
    expect(isSnapped()).toBe(true);
    input.move(pen({ x: 313, y: 100, time: 720 }));
    expect(isSnapped()).toBe(false);
    expect(at(input.state.preview!).slice(-2)).toEqual([[3120, 1000], [3130, 1000]]);
  });

  it('leaves a stroke that is no shape', () => {
    const { input, strokes } = setUp();
    input.down(pen({ x: 100, y: 100, time: 0 }));
    input.move(pen({ x: 300, y: 100, time: 10 }));
    input.move(pen({ x: 300, y: 300, time: 20 }));
    input.move(pen({ x: 300, y: 300, time: 900 }));
    input.up(pen({ x: 300, y: 300, time: 1000 }));
    expect(at(strokes()[0])).toEqual([[1000, 1000], [3000, 1000], [3000, 3000]]);
  });

  it('makes a rectangle with sharp corners', () => {
    const { input, strokes } = setUp();
    const corners = [[100, 100], [300, 102], [302, 250], [101, 251], [100, 105]];
    corners.forEach(([x, y], i) => (i ? input.move : input.down)(pen({ x, y, time: i * 10 })));
    input.up(pen({ x: 100, y: 105, time: 600 }));
    expect(at(strokes()[0]).length).toBeGreaterThan(12);
    expect(at(strokes()[0])).toContainEqual([3020, 2510]);
  });
});

describe('the lasso', () => {
  const two = () => drawingOf([line(1, 100, { extra: 1 }), line(2, 300)]);
  const around: [number, number][] = [[50, 50], [350, 50], [350, 150], [50, 150]];

  it('shows its path, then selects what is inside', () => {
    const { input, session } = setUp(two(), 'lasso');
    input.down(pen({ x: 50, y: 50 }));
    input.move(pen({ x: 350, y: 50 }));
    expect(input.state.lassoPath).toEqual([500, 500, 3500, 500]);
    input.move(pen({ x: 350, y: 150 }));
    input.move(pen({ x: 50, y: 150 }));
    input.up(pen({ x: 50, y: 150 }));
    expect(input.state).toMatchObject({ lassoPath: [], selection: [uuid(1)], preview: null });
    expect(session.dirty).toBe(false);
  });

  it('drags the selection, live, as one step', () => {
    const { input, drag, session, strokes } = setUp(two(), 'lasso');
    drag(pen, around);
    input.down(pen({ x: 200, y: 100 }));
    input.move(pen({ x: 210, y: 110 }));
    expect(at(strokes()[0])).toEqual([[1100, 1100], [3100, 1100]]);
    input.move(pen({ x: 220, y: 95 }));
    input.up(pen({ x: 220, y: 95 }));
    expect(at(strokes()[0])).toEqual([[1200, 950], [3200, 950]]);
    expect(input.state.selection).toEqual([uuid(1)]);
    session.undo();
    expect(strokes()).toEqual(two().strokes);
    expect(session.canUndo).toBe(false);
  });

  it('stops the selection at the edge of the page', () => {
    const { input, drag, strokes } = setUp(two(), 'lasso');
    drag(pen, around);
    input.down(pen({ x: 200, y: 100 }));
    input.up(pen({ x: -500, y: 120 }));
    expect(at(strokes()[0])).toEqual([[0, 1200], [2000, 1200]]);
  });

  it('puts the selection back when the drag is cancelled or goes nowhere', () => {
    const { input, drag, session, strokes } = setUp(two(), 'lasso');
    drag(pen, around);
    const before = session.drawing();
    input.down(pen({ x: 200, y: 100 }));
    input.move(pen({ x: 210, y: 110 }));
    input.cancel(pen({ x: 210, y: 110 }));
    drag(pen, [[200, 100], [210, 100], [200, 100]]);
    expect(session.drawing()).toBe(before);
    expect(strokes()[0].extra).toBe(1);
    expect(input.state.selection).toEqual([uuid(1)]);
  });

  it('clears the selection when it starts outside', () => {
    const { input, drag } = setUp(two(), 'lasso');
    drag(pen, around);
    input.down(pen({ x: 800, y: 700 }));
    expect(input.state.selection).toEqual([]);
    input.cancel(pen({ x: 800, y: 700 }));
    expect(input.state.lassoPath).toEqual([]);
  });

  it('forgets the selection with another tool, and strokes that are gone', () => {
    const { input, drag, session } = setUp(two(), 'lasso');
    drag(pen, around);
    session.eraseStrokes([uuid(1)]);
    expect(input.state.selection).toEqual([]);
    expect(input.deleteSelection()).toBe(false);
    session.undo();
    drag(pen, around);
    expect(input.state.selection).toEqual([uuid(1)]);
    input.setTool('pen');
    expect(input.state.selection).toEqual([]);
  });
});

describe('changing the selection', () => {
  const selected = () => {
    const all = setUp(drawingOf([line(1, 100), line(2, 300)]), 'lasso');
    all.drag(pen, [[50, 50], [350, 50], [350, 150], [50, 150]]);
    all.onChange.mockClear();
    return all;
  };
  type Input = ReturnType<typeof selected>['input'];
  const changes: [string, (input: Input) => boolean, (first: Stroke, count: number) => void][] = [
    ['moves', i => i.moveSelection(10, -20), s => expect(at(s)).toEqual([[1010, 980], [3010, 980]])],
    ['scales about its middle', i => i.scaleSelection(1.5), s => {
      expect(at(s)).toEqual([[500, 1000], [3500, 1000]]);
      expect(s.width).toBe(30);
    }],
    ['recolours', i => i.recolourSelection('#ff0000'), s => expect(s.colour).toBe('#ff0000')],
    ['duplicates', i => i.duplicateSelection(), (_, count) => expect(count).toBe(3)],
    ['deletes', i => i.deleteSelection(), (s, count) => {
      expect(count).toBe(1);
      expect(s.id).toBe(uuid(2));
    }],
  ];

  it.each(changes)('%s, as one step', (_, change, check) => {
    const { input, strokes, session, onChange } = selected();
    expect(change(input)).toBe(true);
    check(strokes()[0], strokes().length);
    expect(onChange).toHaveBeenCalledTimes(1);
    session.undo();
    expect(strokes()).toEqual([line(1, 100), line(2, 300)]);
    expect(session.canUndo).toBe(false);
  });

  it.each(changes)('does nothing with nothing selected: %s', (_, change) => {
    const { input, session, onChange } = setUp(drawingOf([line(1, 100)]), 'lasso');
    expect(change(input)).toBe(false);
    expect([session.canUndo, onChange.mock.calls.length]).toEqual([false, 0]);
  });

  it('selects the copies, which can be seen beside the originals', () => {
    const { input, strokes } = selected();
    input.duplicateSelection();
    expect(input.state.selection).toEqual([strokes()[2].id]);
    expect(at(strokes()[2])).not.toEqual(at(strokes()[0]));
  });

  it('finds room for a copy in the far corner of the page', () => {
    const corner = stroke(1, [9990, 14130, 128, 0, 10, 10, 128, 0]);
    const { input, drag, strokes } = setUp(drawingOf([corner]), 'lasso');
    drag(pen, [[990, 1400], [1010, 1400], [1010, 1420], [990, 1420]]);
    expect(input.duplicateSelection()).toBe(true);
    expect(at(strokes()[1])[0]).toEqual([9890, 14030]);
  });

  it('never shrinks the selection to a point', () => {
    const { input, strokes } = selected();
    expect(input.scaleSelection(0.0004)).toBe(false);
    for (let i = 0; i < 50; i++) input.scaleSelection(0.5);
    const [from, to] = at(strokes()[0]);
    expect(to[0]).toBeGreaterThan(from[0]);
  });

  it('resizes a dot, which has no extent of its own', () => {
    const { input, drag, strokes } = setUp(drawingOf([stroke(1, [1000, 1000, 128, 0])]), 'lasso');
    drag(pen, [[50, 50], [350, 50], [350, 150], [50, 150]]);
    expect(input.scaleSelection(0.5)).toBe(true);
    expect(strokes()[0].width).toBe(10);
  });

  it('refuses what would leave the page or make no sense, and any change mid-gesture', () => {
    const { input, session } = selected();
    expect(input.moveSelection(-5000, 0)).toBe(false);
    expect(input.scaleSelection(50)).toBe(false);
    for (const factor of [0, -1, NaN]) expect(input.scaleSelection(factor)).toBe(false);
    input.down(pen({ x: 200, y: 100 }));
    expect(input.deleteSelection()).toBe(false);
    input.up(pen({ x: 200, y: 100 }));
    expect(session.dirty).toBe(false);
  });
});

describe('the wheel', () => {
  it('pans, and zooms about the pointer', () => {
    const { input, onChange } = setUp();
    input.wheel(500, 400, 20, 30, false);
    expect(input.state.view).toEqual({ scale: 1, dx: -20, dy: -30 });
    input.wheel(500, 400, 0, -10, true);
    const { scale, dx, dy } = input.state.view;
    expect(scale).toBeGreaterThan(1);
    expect(520 * scale + dx).toBeCloseTo(500, 9);
    expect(430 * scale + dy).toBeCloseTo(400, 9);
    expect(onChange).toHaveBeenCalledTimes(2);
    for (let i = 0; i < 100; i++) input.wheel(0, 0, 0, 500, true);
    expect(input.state.view.scale).toBe(0.25);
  });

  it('comes to no harm on a canvas with no size yet', () => {
    const canvas = { width: 0, height: 0 };
    const { input, drag } = setUp(drawingOf([]), 'pen', VIEW, canvas);
    input.wheel(0, 0, 0, 10, true);
    input.wheel(0, 0, 10, 10, false);
    drag(finger, [[10, 10], [50, 50]]);
    expect(input.state.view).toEqual(VIEW);
    Object.assign(canvas, CANVAS);
    input.wheel(0, 0, NaN, 0, false);
    expect(input.state.view).toEqual(VIEW);
    input.wheel(0, 0, 10, 0, false);
    expect(input.state.view.dx).toBe(-10);
  });

  it('recovers from being opened with a view that is none', () => {
    const { input } = setUp(drawingOf([]), 'pen', { scale: 0, dx: 0, dy: 0 });
    expect(input.state.view).toEqual(VIEW);
  });

  it('waits for a stroke to end', () => {
    const { input } = setUp();
    input.down(mouse({ x: 10, y: 10 }));
    input.wheel(0, 0, 0, 50, false);
    expect(input.state.view).toEqual(VIEW);
  });
});

describe('the view, set from outside', () => {
  /** The place on the page at a place on the canvas, in units. */
  const under = ({ scale, dx, dy }: { scale: number; dx: number; dy: number }, x: number, y: number) =>
    [(x - dx) / scale, (y - dy) / scale];

  it('keeps what is in the middle there when the canvas changes size', () => {
    const { input, onChange } = setUp(drawingOf([]), 'pen', { scale: 2, dx: -300, dy: -500 });
    const middle = under(input.state.view, 500, 400);
    input.resize({ width: 600, height: 1000 });
    expect(input.state.view.scale).toBe(2);
    expect(under(input.state.view, 300, 500)).toEqual(middle);
    expect(onChange).toHaveBeenCalledTimes(1);
    // The new size is the one that counts from now on
    input.fit();
    expect(input.state.view.scale).toBe(0.6);
  });

  it('keeps to the limits of the zoom and of the page when it is resized', () => {
    const { input } = setUp(drawingOf([]), 'pen', { scale: 8, dx: 0, dy: 0 });
    input.resize({ width: 500, height: 400 });
    expect(input.state.view.scale).toBe(4);
    input.wheel(0, 0, -5000, 0, false);
    expect(input.state.view.dx).toBe(450);
    input.resize({ width: 100, height: 400 });
    expect(input.state.view.dx).toBeLessThanOrEqual(90);
  });

  it('fits the page once a canvas that had no size gets one', () => {
    const { input } = setUp(drawingOf([]), 'pen', VIEW, { width: 0, height: 0 });
    input.resize({ width: 500, height: 400 });
    expect(input.state.view).toEqual({ scale: 0.5, dx: 0, dy: 0 });
    input.resize({ width: 0, height: 0 });
    expect(input.state.view).toEqual({ scale: 0.5, dx: 0, dy: 0 });
  });

  it('fits the width of the page, from its top', () => {
    const { input, onChange } = setUp(drawingOf([]), 'pen', { scale: 3, dx: -200, dy: -900 }, { width: 700, height: 300 });
    input.fit();
    expect(input.state.view).toEqual({ scale: 0.7, dx: 0, dy: 0 });
    input.fit();
    expect(onChange).toHaveBeenCalledTimes(1);
  });

  it('zooms about a place, as far as a pinch can', () => {
    const { input } = setUp();
    input.zoomAt(500, 400, 2);
    expect(input.state.view).toEqual({ scale: 2, dx: -500, dy: -400 });
    input.zoomAt(500, 400, 1000);
    expect(input.state.view.scale).toBe(8);
    input.zoomAt(500, 400, 0.0001);
    expect(input.state.view.scale).toBe(0.25);
    const { view } = input.state;
    for (const factor of [0, -1, NaN, Infinity]) input.zoomAt(500, 400, factor);
    expect(input.state.view).toBe(view);
  });

  it('does not move under a stroke, unless the canvas itself changes', () => {
    const { input, strokes } = setUp();
    input.down(pen({ x: 100, y: 100 }));
    input.zoomAt(0, 0, 2);
    input.fit();
    expect(input.state.view).toEqual(VIEW);
    input.resize({ width: 1200, height: 800 });
    expect(input.state.view.dx).toBe(100);
    input.up(pen({ x: 300, y: 100 }));
    expect(at(strokes()[0])).toEqual([[1000, 1000], [2000, 1000]]);
  });
});

describe('a selection set from outside', () => {
  it('takes the strokes there are, and says so once', () => {
    const { input, onChange } = setUp(drawingOf([line(1, 100), line(2, 300)]), 'lasso');
    input.setSelection([uuid(2), uuid(9)]);
    expect(input.state.selection).toEqual([uuid(2)]);
    input.setSelection([uuid(2)]);
    expect(onChange).toHaveBeenCalledTimes(1);
    input.clearSelection();
    input.clearSelection();
    expect(input.state.selection).toEqual([]);
    expect(onChange).toHaveBeenCalledTimes(2);
  });

  it('has a box in units, with the width of the ink', () => {
    const { input, session } = setUp(drawingOf([line(1, 100), line(2, 300)]), 'lasso');
    expect(input.selectionBox()).toBeNull();
    input.setSelection([uuid(1), uuid(2)]);
    expect(input.selectionBox()).toEqual({ x: 99, y: 99, w: 202, h: 202 });
    session.eraseStrokes([uuid(1), uuid(2)]);
    expect(input.selectionBox()).toBeNull();
  });
});

describe('resizing the selection from a corner', () => {
  const selected = (...strokes: Stroke[]) => {
    const all = setUp(drawingOf(strokes.length > 0 ? strokes : [line(1, 100)]), 'lasso');
    all.input.setSelection(all.strokes().map(s => s.id));
    all.onChange.mockClear();
    return all;
  };

  it('keeps the corner where it is, and is one step for a whole drag', () => {
    const { input, session, strokes } = selected();
    session.begin();
    expect(input.resizeSelection(1000, 1000, 1.5)).toBe(true);
    expect(input.resizeSelection(1000, 1000, 2)).toBe(true);
    session.commit();
    expect(at(strokes()[0])).toEqual([[1000, 1000], [7000, 1000]]);
    expect(strokes()[0].width).toBe(60);
    session.undo();
    expect(strokes()).toEqual([line(1, 100)]);
    expect(session.canUndo).toBe(false);
  });

  it('refuses to leave the page, and says why', () => {
    const { input, session, onChange, onRefused } = selected();
    expect(input.resizeSelection(1000, 1000, 5)).toBe(false);
    expect([input.state.refusal, session.dirty]).toEqual(['page-edge', false]);
    // Whoever shows the refusal has to hear of it
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onRefused).not.toHaveBeenCalled();
  });

  it('refuses a factor that makes no sense, which is nothing to tell the user', () => {
    const { input } = selected();
    for (const factor of [0, -1, NaN, 0.0001]) expect(input.resizeSelection(1000, 1000, factor)).toBe(false);
    expect(input.resizeSelection(NaN, 0, 2)).toBe(false);
    expect(input.state.refusal).toBeNull();
  });

  // The box is 99 to 301 across and 99 to 101 down
  it('is done by dragging a corner of the box, as one step, with no loss on the way', () => {
    const { input, session, strokes } = selected();
    input.down(pen({ x: 303, y: 103 }));
    for (let x = 304; x <= 505; x += 1) input.move(pen({ x, y: 103 + (x - 303) / 101 }));
    input.up(pen({ x: 505, y: 105 }));
    const [from, to] = at(strokes()[0]);
    // Twice as large, but for where in the corner it was taken
    expect(from[0]).toBeCloseTo(1010, -1);
    expect((to[0] - from[0]) / 2000).toBeCloseTo(2, 1);
    expect(strokes()[0].width).toBe(40);
    expect(input.state.selection).toEqual([uuid(1)]);
    session.undo();
    expect(strokes()).toEqual([line(1, 100)]);
    expect(session.canUndo).toBe(false);
  });

  it('puts it back when that drag is cancelled, or ends where it began', () => {
    const { input, session, strokes } = selected();
    input.down(pen({ x: 303, y: 103 }));
    input.move(pen({ x: 400, y: 110 }));
    expect(strokes()).not.toEqual([line(1, 100)]);
    input.cancel(pen({ x: 400, y: 110 }));
    expect(strokes()).toEqual([line(1, 100)]);
    input.down(pen({ x: 303, y: 103 }));
    input.move(pen({ x: 400, y: 110 }));
    input.up(pen({ x: 303, y: 103 }));
    expect([session.dirty, session.canUndo]).toEqual([false, false]);
  });

  it('stops at the edge of the page, and never turns inside out', () => {
    const { input, strokes } = selected();
    input.down(pen({ x: 303, y: 103 }));
    input.move(pen({ x: 5000, y: 200 }));
    expect(at(strokes()[0])[1][0]).toBe(10000);
    input.move(pen({ x: -5000, y: 50 }));
    input.up(pen({ x: -5000, y: 50 }));
    const [from, to] = at(strokes()[0]);
    expect(to[0]).toBeGreaterThan(from[0]);
  });

  it('resizes from each corner about the one opposite', () => {
    const square = stroke(1, [3000, 3000, 128, 0, 1000, 0, 128, 0, 0, 1000, 128, 0]);
    for (const [x, y, still] of [[299, 299, 2], [401, 401, 0]]) {
      const { input, strokes } = selected(square);
      input.down(pen({ x, y }));
      input.move(pen({ x: x + (x - 350) / 2, y: y + (y - 350) / 2 }));
      input.up(pen({ x: x + (x - 350) / 2, y: y + (y - 350) / 2 }));
      const [[fx, fy]] = [at(strokes()[0])[still]];
      expect(Math.hypot(fx - at(square)[still][0], fy - at(square)[still][1])).toBeLessThan(10);
      expect(strokes()[0].width).toBeGreaterThan(20);
    }
  });

  it('leaves room to move something small', () => {
    const { input, strokes } = selected(stroke(1, [1000, 1000, 128, 0], { width: 200 }));
    input.down(pen({ x: 100, y: 100 }));
    input.up(pen({ x: 150, y: 100 }));
    expect(at(strokes()[0])).toEqual([[1500, 1000]]);
    expect(strokes()[0].width).toBe(200);
  });

  it('reaches further on a finer screen', () => {
    const fine = { ...CANVAS, pixelRatio: 3 };
    const { input, strokes } = setUp(drawingOf([line(1, 100)]), 'lasso', VIEW, fine);
    input.setSelection([uuid(1)]);
    input.down(pen({ x: 350, y: 101 }));
    input.up(pen({ x: 450, y: 101 }));
    expect(strokes()[0].width).toBeGreaterThan(20);
  });
});

describe('the path of the area eraser', () => {
  it.each(['up', 'cancel'] as const)('can be seen while it erases, and is gone on %s', end => {
    const { input } = setUp(drawingOf([line(1, 100)]), 'area-eraser', { scale: 2, dx: 10, dy: 20 });
    expect(input.state.eraserPath).toEqual([]);
    input.down(pen({ x: 100, y: 200 }));
    input.move(pen({ x: 140, y: 260 }));
    input.state.eraserPath.forEach((value, i) => expect(value).toBeCloseTo([100, 200, 140, 260][i], 9));
    expect(input.state.eraserPath).toHaveLength(4);
    input[end](pen({ x: 140, y: 260 }));
    expect(input.state.eraserPath).toEqual([]);
  });
});

describe('whether a gesture is going on', () => {
  it('is known for every tool, and is not so while a finger pans', () => {
    for (const tool of ['pen', 'eraser', 'area-eraser', 'lasso', 'line'] as const) {
      const { input } = setUp(drawingOf([]), tool);
      expect(input.state.active).toBe(false);
      input.down(pen({ x: 10, y: 10 }));
      expect(input.state.active).toBe(true);
      input.up(pen({ x: 10, y: 10 }));
      expect(input.state.active).toBe(false);
    }
    const { input } = setUp();
    input.down(finger({ x: 10, y: 10 }));
    expect(input.state.active).toBe(false);
  });
});

describe('the last refusal', () => {
  it('is known before anyone is told, and lasts until the drawing changes', () => {
    const { points } = LIMITS;
    LIMITS.points = 4;
    try {
      const { input, session, onChange } = setUp(drawingOf([line(1, 100)]));
      const seen: unknown[] = [];
      onChange.mockImplementation(() => seen.push(input.state.refusal));
      input.down(pen({ x: 10, y: 10 }));
      input.move(pen({ x: 20, y: 10 }));
      input.move(pen({ x: 30, y: 10 }));
      input.up(pen({ x: 40, y: 10 }));
      expect(seen.at(-1)).toBe('limit');
      input.fit();
      input.setTool('eraser');
      expect(input.state.refusal).toBe('limit');
      session.setPaper('grid');
      expect(input.state.refusal).toBeNull();
    } finally {
      LIMITS.points = points;
    }
  });

  it('is the edge of the page for what would leave it, and nothing else', () => {
    const { input } = setUp(drawingOf([line(1, 100)]), 'lasso');
    input.setSelection([uuid(1)]);
    input.moveSelection(-5000, 0);
    expect(input.state.refusal).toBe('page-edge');
    input.moveSelection(10, 0);
    expect(input.state.refusal).toBeNull();
    input.recolourSelection(line(1, 100).colour);
    input.moveSelection(0, 0);
    expect(input.state.refusal).toBeNull();
    input.scaleSelection(50);
    expect(input.state.refusal).toBe('page-edge');
  });

  it('is the edge of the page for a copy with no room on any side', () => {
    const whole = stroke(1, [0, 0, 128, 0, 10000, 14140, 128, 0]);
    const { input } = setUp(drawingOf([whole]), 'lasso');
    input.setSelection([uuid(1)]);
    expect(input.duplicateSelection()).toBe(false);
    expect(input.state.refusal).toBe('page-edge');
  });
});
