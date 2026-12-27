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
