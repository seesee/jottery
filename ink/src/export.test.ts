import { describe, it, expect, vi } from 'vitest';
import { DrawingTooLargeError, LIMITS, MAX_DRAWING_BYTES, PAPER_COLOUR, exportDrawing, inkBox, readInk } from './index';
import type { Drawing, Rasterise } from './index';
import { fakeContext } from './fakeContext';
import type { FakeContext } from './fakeContext';
import { SIGNATURE, listChunks, nodeCodec, pngChunk } from './testPng';
import { drawingOf, stroke } from './testSession';

/** About 380 × 180 units with its margin. */
const drawing: Drawing = drawingOf(
  [stroke(1, [1000, 1000, 255, 0, 3320, 1320, 255, 0], { kept: 'yes' })],
  { page: { w: 1000, h: 1414, paper: 'grid' }, app: { nested: true } }
);

/** Pretends to make a PNG with `bytesPerPixel` bytes of picture a pixel. */
function rasteriser(bytesPerPixel: number) {
  const sizes: [number, number][] = [];
  const contexts: FakeContext[] = [];
  const rasterise: Rasterise = async (width, height, paint) => {
    sizes.push([width, height]);
    const ctx = fakeContext();
    paint(ctx);
    contexts.push(ctx);
    const header = new Uint8Array(13);
    new DataView(header.buffer).setUint32(0, width);
    new DataView(header.buffer).setUint32(4, height);
    header[8] = 8;
    const parts = [
      SIGNATURE,
      pngChunk('IHDR', header),
      pngChunk('IDAT', new Uint8Array(Math.round(width * height * bytesPerPixel))),
      pngChunk('IEND'),
    ];
    return new Uint8Array(Buffer.concat(parts));
  };
  return { rasterise, sizes, contexts };
}

const inkOf = (png: Uint8Array) => listChunks(png).find(chunk => chunk.type === 'joIK')!.bytes;

describe('exportDrawing', () => {
  it('paints the ink and its margin at 2 pixels a unit', async () => {
    const { rasterise, sizes, contexts } = rasteriser(1);
    const png = await exportDrawing(drawing, rasterise, nodeCodec);
    const box = inkBox(drawing);
    expect(sizes).toEqual([[Math.ceil(box.w * 2), Math.ceil(box.h * 2)]]);
    expect(readInk(png, nodeCodec)).toEqual({ kind: 'drawing', drawing });

    // Every pixel is paper, also one the box only partly covers
    const [sheet, ...rest] = contexts[0].painted;
    expect(sheet).toMatchObject({
      kind: 'fillRect',
      colour: PAPER_COLOUR,
      transform: [1, 0, 0, 1, 0, 0],
      shapes: [[0, 0, ...sizes[0]]],
    });
    for (const { transform } of rest) expect(transform).toEqual([2, 0, 0, 2, -box.x * 2, -box.y * 2]);
    expect(rest.at(-1)!.colour).toBe('#1a1a1a');
  });

  it('allows 2.5 MB', () => {
    expect(MAX_DRAWING_BYTES).toBe(2_500_000);
  });

  it('shrinks the picture until it fits, never the ink (Review Focus 4)', async () => {
    const whole = await exportDrawing(drawing, rasteriser(1).rasterise, nodeCodec);
    const box = inkBox(drawing);
    let tries = 0;
    for (const share of [0.9, 0.6, 0.4, 0.25, 0.15, 0.08]) {
      const { rasterise, sizes } = rasteriser(1);
      const maxBytes = Math.round(whole.length * share);
      const png = await exportDrawing(drawing, rasterise, nodeCodec, maxBytes);
      expect(png.length).toBeLessThanOrEqual(maxBytes);
      expect(inkOf(png)).toEqual(inkOf(whole));
      expect(readInk(png, nodeCodec)).toEqual({ kind: 'drawing', drawing });
      sizes.forEach(([width], n) => expect(width).toBe(Math.ceil(box.w * Math.max(0.5, 2 * 0.8 ** n))));
      expect(sizes.length).toBeGreaterThan(tries);
      tries = sizes.length;
    }
  });

  it('gives up at half a pixel a unit', async () => {
    const { rasterise, sizes } = rasteriser(1);
    await expect(exportDrawing(drawing, rasterise, nodeCodec, 1000)).rejects.toBeInstanceOf(DrawingTooLargeError);
    expect(sizes).toHaveLength(8);
    expect(sizes.at(-1)![0]).toBe(Math.ceil(inkBox(drawing).w / 2));
  });

  it('gives up at once when the ink itself is too large', async () => {
    const huge = drawingOf([stroke(1, [5, 5, 5, 5])], { note: 'x'.repeat(LIMITS.payloadBytes) });
    const { rasterise, sizes } = rasteriser(1);
    await expect(exportDrawing(huge, rasterise, nodeCodec)).rejects.toBeInstanceOf(DrawingTooLargeError);
    expect(sizes).toEqual([]);
  });

  it('makes no picture when the ink leaves no room for one', async () => {
    const { rasterise, sizes } = rasteriser(1);
    const ink = inkOf(await exportDrawing(drawing, rasteriser(1).rasterise, nodeCodec)).length;
    await expect(exportDrawing(drawing, rasterise, nodeCodec, ink - 1)).rejects.toBeInstanceOf(DrawingTooLargeError);
    expect(sizes).toEqual([]);
  });

  it('compresses the ink once, whatever the number of tries', async () => {
    const deflate = vi.fn(nodeCodec.deflate);
    await exportDrawing(drawing, rasteriser(1).rasterise, { ...nodeCodec, deflate }, 50_000);
    expect(deflate).toHaveBeenCalledTimes(1);
  });

  it('passes on any other failure', async () => {
    const failing = vi.fn(async () => { throw new RangeError('no canvas'); });
    await expect(exportDrawing(drawing, failing, nodeCodec)).rejects.not.toBeInstanceOf(DrawingTooLargeError);
    const notPng: Rasterise = async () => new Uint8Array(4);
    await expect(exportDrawing(drawing, notPng, nodeCodec)).rejects.toBeInstanceOf(TypeError);
  });
});
