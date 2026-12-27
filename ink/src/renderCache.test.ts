import { beforeEach, describe, expect, it, vi } from 'vitest';
import { centreLine, outline } from './geometry';
import { SAMPLE_ID } from './points';
import { renderStrokes } from './render';
import { fakeContext } from './fakeContext';
import { stroke, uuid } from './testSession';

// The real ones, but counted
vi.mock('./geometry', { spy: true });

const line = (id: number, more = {}) => stroke(id, [1000, 100 * id, 128, 0, 2000, 0, 128, 0], more);
const calls = () => [vi.mocked(centreLine).mock.calls.length, vi.mocked(outline).mock.calls.length];

beforeEach(() => {
  vi.clearAllMocks();
});

describe('the outline of a stroke', () => {
  it('is worked out once, however the view moves', () => {
    const group = uuid(0x99);
    const strokes = [line(1), line(2, { tool: 'shade', group }), line(3, { tool: 'shade', group })];
    const [first, second] = [fakeContext(), fakeContext()];
    renderStrokes(first, strokes, { scale: 1, dx: 0, dy: 0 });
    expect(calls()).toEqual([3, 3]);
    renderStrokes(second, strokes.slice(), { scale: 2, dx: 5, dy: 6 }, { x: 0, y: 0, w: 1000, h: 1000 });
    expect(calls()).toEqual([3, 3]);
    expect(second.painted.map(p => p.shapes)).toEqual(first.painted.map(p => p.shapes));
    expect(second.painted.map(p => p.shapes.length)).toEqual([2, 1]);
  });

  it('is worked out for a new stroke in the place of an old one', () => {
    renderStrokes(fakeContext(), [line(1)], { scale: 1, dx: 0, dy: 0 });
    renderStrokes(fakeContext(), [line(1, { width: 90 })], { scale: 1, dx: 0, dy: 0 });
    expect(calls()).toEqual([2, 2]);
  });

  it('is not kept for a stroke in progress, which is another object each frame', () => {
    const preview = { ...line(1), id: SAMPLE_ID };
    for (let i = 0; i < 2; i++) renderStrokes(fakeContext(), [preview], { scale: 1, dx: 0, dy: 0 });
    expect(calls()).toEqual([2, 2]);
  });
});
