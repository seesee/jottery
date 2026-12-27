/**
 * The canvas that `ink/` asks its caller for. Apart from inkService, as only a browser
 * has one.
 */
import type { Context2D, Rasterise } from '../../../ink/src';

export const rasteriseInBrowser: Rasterise = async (widthPx, heightPx, paint) => {
  const canvas = document.createElement('canvas');
  canvas.width = widthPx;
  canvas.height = heightPx;
  const context = canvas.getContext('2d');
  if (!context) throw new Error('This browser could not make a canvas for the drawing');
  paint(context as Context2D);

  const png = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, 'image/png'));
  // Safari counts a canvas until it is collected, and allows only so many pixels
  canvas.width = 0;
  if (!png) throw new Error('This browser could not make a picture of the drawing');
  return new Uint8Array(await png.arrayBuffer());
};
