/** Making the file: the picture of a drawing, with the drawing in it. */
import type { Drawing, InkCodec } from './format';
import { inkChunk, insertInk } from './png';
import { PAPER_COLOUR, inkBox, renderDrawing } from './render';
import type { Context2D } from './render';

/** Makes a canvas of this size, has `paint` draw on it and returns it as a PNG. */
export type Rasterise = (
  widthPx: number,
  heightPx: number,
  paint: (ctx: Context2D) => void
) => Promise<Uint8Array>;

/** The largest file `exportDrawing` makes unless told otherwise. */
export const MAX_DRAWING_BYTES = 2_500_000;

/** Pixels per unit: the first tried, the least tried, and the step between tries. */
const FIRST_SCALE = 2;
const LEAST_SCALE = 0.5;
const SHRINK = 0.8;

/** The drawing can't be saved within the limits, however small its picture. */
export class DrawingTooLargeError extends Error {
  override name = 'DrawingTooLargeError';
}

/**
 * The drawing as a PNG of its ink that carries its strokes. If the file is over
 * `maxBytes`, the picture is made again with fewer pixels; the strokes are always
 * whole. Throws a DrawingTooLargeError if it can't be made to fit.
 */
export async function exportDrawing(
  drawing: Drawing,
  rasterise: Rasterise,
  codec: InkCodec,
  maxBytes: number = MAX_DRAWING_BYTES
): Promise<Uint8Array> {
  let ink: Uint8Array;
  try {
    ink = inkChunk(drawing, codec);
  } catch (error) {
    if (error instanceof RangeError) throw new DrawingTooLargeError('The strokes are too large to store', { cause: error });
    throw error;
  }
  if (ink.length > maxBytes) throw new DrawingTooLargeError(`The strokes alone are over ${maxBytes} bytes`);

  const box = inkBox(drawing);
  for (let scale = FIRST_SCALE; ; scale = Math.max(LEAST_SCALE, scale * SHRINK)) {
    const width = Math.max(1, Math.ceil(box.w * scale));
    const height = Math.max(1, Math.ceil(box.h * scale));
    const picture = await rasterise(width, height, ctx => {
      // The box rarely ends on a whole pixel, and its last ones must be opaque too
      ctx.save();
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.globalAlpha = 1;
      ctx.fillStyle = PAPER_COLOUR;
      ctx.fillRect(0, 0, width, height);
      ctx.restore();
      renderDrawing(ctx, drawing, box, { scale, dx: -box.x * scale, dy: -box.y * scale });
    });

    const file = insertInk(picture, ink);
    if (file.length <= maxBytes) return file;
    if (scale === LEAST_SCALE) throw new DrawingTooLargeError(`The file is over ${maxBytes} bytes at the smallest size`);
  }
}
