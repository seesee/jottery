/**
 * The compression that ink/ asks its caller for, made from pako.
 */
import pako from 'pako';
import type { InkCodec } from '../../../ink/src';

/** How much pako decompresses before handing it over, and so the overshoot. */
const CHUNK_BYTES = 64 * 1024;

class TooLarge extends Error {}

export const inkCodec: InkCodec = {
  deflate: data => pako.deflate(data),

  inflate(data, maxBytes) {
    // Naming windowBits stops pako accepting gzip as well as zlib
    const inflator = new pako.Inflate({ chunkSize: CHUNK_BYTES, windowBits: 15 });
    const chunks: Uint8Array[] = [];
    let length = 0;
    // Throwing is the only way to stop pako part-way through its input: a small
    // file can hold gigabytes, so the size can't be checked afterwards.
    inflator.onData = output => {
      const chunk = output as Uint8Array;
      length += chunk.length;
      if (length > maxBytes) throw new TooLarge();
      chunks.push(chunk);
    };

    try {
      // `true` says this is all the input, so a stream cut short is an error
      if (!inflator.push(data, true)) return null;
    } catch (error) {
      if (error instanceof TooLarge) return null;
      throw error;
    }

    const whole = new Uint8Array(length);
    let at = 0;
    for (const chunk of chunks) {
      whole.set(chunk, at);
      at += chunk.length;
    }
    return whole;
  },
};
