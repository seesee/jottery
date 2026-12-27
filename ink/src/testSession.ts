/**
 * Test helpers for editing. Not exported from index.ts, and never part of a
 * build.
 */
import { expect } from 'vitest';
import { validateDrawing } from './format';
import type { Drawing, Stroke } from './format';
import { openSession } from './session';
import type { Session } from './session';

/** A UUID v4 made from a number. */
export const uuid = (n: number) => `${n.toString(16).padStart(8, '0')}-0000-4000-8000-000000000000`;

/** Ids counted up from `first`, so that a test's ids are always the same. */
export function idsFrom(first: number): () => string {
  let next = first;
  return () => uuid(next++);
}

export function stroke(id: number, pts: number[], more: Record<string, unknown> = {}): Stroke {
  return { id: uuid(id), tool: 'pen', colour: '#1a1a1a', width: 20, opacity: 100, pts, ...more };
}

export function drawingOf(strokes: Stroke[], more: Record<string, unknown> = {}): Drawing {
  return { v: 1, page: { w: 1000, h: 1414, paper: 'plain' }, strokes, parent: null, ...more };
}

/** Points that go from corner to corner of the page and back: small in a file, vast as an outline. */
export function spanning(count: number, tool: 'pen' | 'shade' = 'pen', first = 1): Stroke {
  const points = Array.from({ length: count }, (_, i) => (i % 2 ? [9990 - (i % 300), 14100 - (i % 290)] : [i % 300, i % 290]));
  const pts = points.flatMap(([x, y], i) => [x - (points[i - 1]?.[0] ?? 0), y - (points[i - 1]?.[1] ?? 0), 128, 0]);
  return stroke(first, pts, { tool, ...(tool === 'shade' ? { width: 200, opacity: 40, group: uuid(0xffff) } : {}) });
}

/** The strokes of a long day: as many points as a hand makes, a unit or two apart. */
export function handwritten(strokes: number, points: number): Stroke[] {
  return Array.from({ length: strokes }, (_, k) => {
    const pts = Array.from({ length: points }, (_, i) =>
      i === 0 ? [500 + ((k * 137) % 8000), 500 + ((k * 211) % 12000), 128, 0] : [Math.round(15 * Math.cos(i / 3)) + 4, Math.round(15 * Math.sin(i / 3)), 128, 0]
    );
    return stroke(k + 1, pts.flat());
  });
}

function deepFreeze(value: unknown): void {
  if (typeof value !== 'object' || value === null || Object.isFrozen(value)) return;
  Object.freeze(value);
  Object.values(value).forEach(deepFreeze);
}

/**
 * Opens a session that checks itself: after every call, its drawing must be
 * valid. Each drawing it gives is then frozen, so an operation that changed one
 * already handed out would throw.
 */
export function checkedSession(drawing: Drawing, newId: () => string = idsFrom(0x1000)): Session {
  const session = openSession(drawing, newId);
  return new Proxy(session, {
    get(target, key: keyof Session) {
      const member = target[key];
      if (typeof member !== 'function') return member;
      return (...args: unknown[]) => {
        const result = (member as (...a: unknown[]) => unknown).apply(target, args);
        const now = target.drawing();
        expect(validateDrawing(now).kind).toBe('drawing');
        deepFreeze(now);
        return result;
      };
    },
  });
}
