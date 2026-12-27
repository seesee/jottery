/** Test helpers: a clock that goes only when told to, and a surface to draw on. Not part of a build. */
import { fakeContext } from '../fakeContext';
import type { FakeContext } from '../fakeContext';
import { drawingOf, idsFrom } from '../testSession';
import type { Clock } from './clock';
import { mountSurface } from './surface';
import type { SurfaceOptions } from './surface';

export interface TestClock extends Clock {
  /** Runs the frames asked for so far, not any they ask for in turn. */
  runFrame(): void;
  advance(ms: number): void;
  readonly frames: number;
  readonly timeouts: number;
}

export function testClock(): TestClock {
  let time = 0;
  let nextId = 1;
  let frames = new Map<number, () => void>();
  const timeouts = new Map<number, { at: number; run: () => void }>();
  return {
    now: () => time,
    frame(run) {
      frames.set(nextId, run);
      return nextId++;
    },
    cancelFrame: id => void frames.delete(id),
    timeout(run, ms) {
      timeouts.set(nextId, { at: time + ms, run });
      return nextId++;
    },
    cancelTimeout: id => void timeouts.delete(id),
    runFrame() {
      const due = frames;
      frames = new Map();
      for (const run of due.values()) run();
    },
    advance(ms) {
      time += ms;
      for (const [id, { at, run }] of [...timeouts]) {
        if (at > time) continue;
        timeouts.delete(id);
        run();
      }
    },
    get frames() {
      return frames.size;
    },
    get timeouts() {
      return timeouts.size;
    },
  };
}

type Init = PointerEventInit & { time?: number; coalesced?: PointerEvent[] };

export function pointerEvent(type: string, x: number, y: number, { time = 0, coalesced, ...init }: Init = {}): PointerEvent {
  const event = new PointerEvent(type, {
    bubbles: true, cancelable: true, clientX: x, clientY: y, pointerId: 1, pointerType: 'pen', pressure: 0.5, buttons: 1, ...init,
  });
  Object.defineProperty(event, 'timeStamp', { value: time });
  if (coalesced) event.getCoalescedEvents = () => coalesced;
  return event;
}

export function resizeTo(host: HTMLElement, width: number, height: number): void {
  for (const [key, value] of Object.entries({ clientWidth: width, clientHeight: height })) {
    Object.defineProperty(host, key, { value, configurable: true });
  }
}

/** A surface of 500 by 400 with two pixels to each: one pixel of its canvases is one unit. */
export function setUpSurface(options: Partial<SurfaceOptions> = {}, onChange: () => void = () => {}, [width, height] = [500, 400]) {
  const host = document.createElement('div');
  document.body.append(host);
  resizeTo(host, width, height);
  const clock = testClock();
  const contexts = new Map<HTMLCanvasElement, FakeContext>();
  const surface = mountSurface(host, {
    drawing: drawingOf([]),
    newId: idsFrom(0x100000),
    clock,
    pixelRatio: 2,
    context(canvas) {
      const context = fakeContext();
      contexts.set(canvas, context);
      return context;
    },
    onChange,
    ...options,
  });
  const [baseCanvas, topCanvas] = [...host.querySelectorAll('canvas')];
  const [base, top] = [contexts.get(baseCanvas)!, contexts.get(topCanvas)!];
  /** At CSS pixels, so half as many as units. */
  const fire = (type: string, x: number, y: number, init?: Init) => {
    const event = pointerEvent(type, x, y, init);
    topCanvas.dispatchEvent(event);
    return event;
  };
  const drag = (places: [number, number][], init: Init = {}, from = 0) => {
    places.forEach(([x, y], i) => fire(i === 0 ? 'pointerdown' : 'pointermove', x, y, { time: from + i * 10, ...init }));
    const [x, y] = places[places.length - 1];
    fire('pointerup', x, y, { time: from + places.length * 10, ...init, buttons: 0 });
  };
  return { host, clock, surface, baseCanvas, topCanvas, base, top, fire, drag, strokes: () => surface.session.drawing().strokes };
}
