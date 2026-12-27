import { afterEach, describe, it, expect, vi } from 'vitest';
import { deflateSync } from 'node:zlib';
import pako from 'pako';
import { LIMITS, newDrawing, readInk, writeInk } from '../../../ink/src';
import { pngChunk, testPng } from '../../../ink/src/testPng';
import { inkCodec } from './inkCodec';

/** 64 MB of zeros. Node's own zlib makes it far faster than pako would. */
const BOMB = new Uint8Array(deflateSync(new Uint8Array(64 * 1024 * 1024)));

/** Counts what pako really decompresses, including output that is thrown away. */
function countInflated(): () => number {
  let produced = 0;
  const push = pako.Inflate.prototype.push;
  vi.spyOn(pako.Inflate.prototype, 'push').mockImplementation(function (
    this: pako.Inflate,
    ...args: Parameters<typeof push>
  ) {
    try {
      return push.apply(this, args);
    } finally {
      produced = (this as unknown as { strm: { total_out: number } }).strm.total_out;
    }
  });
  return () => produced;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('inkCodec', () => {
  it('round trips, over more than one block of output', () => {
    const data = Uint8Array.from({ length: 200_000 }, (_, i) => (i * i) % 251);

    expect(inkCodec.inflate(inkCodec.deflate(data), data.length)).toEqual(data);
    expect(inkCodec.inflate(inkCodec.deflate(new Uint8Array()), 0)).toEqual(new Uint8Array());
  });

  it('returns null one byte past the limit', () => {
    const data = new Uint8Array(1000).fill(7);

    expect(inkCodec.inflate(inkCodec.deflate(data), 999)).toBeNull();
  });

  it('stops decompressing a bomb at the limit', () => {
    const produced = countInflated();

    expect(inkCodec.inflate(BOMB, LIMITS.payloadBytes)).toBeNull();

    expect(produced()).toBeGreaterThan(LIMITS.payloadBytes);
    expect(produced()).toBeLessThanOrEqual(LIMITS.payloadBytes + 64 * 1024);
  });

  it('returns null for anything but a whole zlib stream', () => {
    const whole = inkCodec.deflate(new Uint8Array(1000).fill(7));
    const damaged = whole.slice();
    damaged[damaged.length - 1] ^= 1;

    expect(inkCodec.inflate(new Uint8Array(), 1000)).toBeNull();
    expect(inkCodec.inflate(new TextEncoder().encode('not compressed'), 1000)).toBeNull();
    expect(inkCodec.inflate(whole.slice(0, -1), 1000)).toBeNull();
    expect(inkCodec.inflate(damaged, 1000)).toBeNull();
    expect(inkCodec.inflate(pako.gzip(new Uint8Array(10)), 1000)).toBeNull();
    expect(inkCodec.inflate(pako.deflateRaw(new Uint8Array(10)), 1000)).toBeNull();
  });

  it('reads and writes a drawing', () => {
    const drawing = newDrawing('ruled', null);

    expect(readInk(writeInk(testPng(inkCodec), drawing, inkCodec), inkCodec)).toEqual({
      kind: 'drawing',
      drawing,
    });
    expect(readInk(testPng(inkCodec, { before: [pngChunk('joIK', BOMB)] }), inkCodec)).toEqual({
      kind: 'none',
    });
  });
});
