/**
 * Test helpers: a tiny PNG built by hand, and a codec made from Node's own zlib
 * so that these tests need nothing outside this directory. Not exported from
 * index.ts, and never part of a build.
 */
import { deflateSync, inflateSync } from 'node:zlib';
import type { InkCodec } from './format';
import { crc32 } from './png';

export const nodeCodec: InkCodec = {
  deflate: data => new Uint8Array(deflateSync(data)),
  inflate(data, maxBytes) {
    try {
      return new Uint8Array(inflateSync(data, { maxOutputLength: maxBytes }));
    } catch {
      return null;
    }
  },
};

export const SIGNATURE = Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a);

export function concat(...parts: Uint8Array[]): Uint8Array {
  return Uint8Array.from(parts.flatMap(part => [...part]));
}

/** One PNG chunk: length, type, data, CRC-32 of type and data. */
export function pngChunk(type: string, data: Uint8Array = new Uint8Array()): Uint8Array {
  const chunk = new Uint8Array(12 + data.length);
  const view = new DataView(chunk.buffer);
  view.setUint32(0, data.length);
  chunk.set([...type].map(letter => letter.charCodeAt(0)), 4);
  chunk.set(data, 8);
  view.setUint32(8 + data.length, crc32(chunk.subarray(4, 8 + data.length)));
  return chunk;
}

/** A 1×1 grey PNG, with any extra chunks before or after its IDAT. */
export function testPng(
  codec: InkCodec,
  extra: { before?: Uint8Array[]; after?: Uint8Array[] } = {}
): Uint8Array {
  return concat(
    SIGNATURE,
    // Width 1, height 1, 8 bits, greyscale, default compression, filter and interlace
    pngChunk('IHDR', Uint8Array.of(0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0)),
    ...(extra.before ?? []),
    pngChunk('IDAT', codec.deflate(Uint8Array.of(0, 0x80))),
    ...(extra.after ?? []),
    pngChunk('IEND')
  );
}

export interface FoundChunk {
  type: string;
  bytes: Uint8Array;
}

/** Every chunk of a well-formed PNG, in order. */
export function listChunks(png: Uint8Array): FoundChunk[] {
  const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
  const found: FoundChunk[] = [];
  for (let at = SIGNATURE.length; at < png.length; ) {
    const end = at + 12 + view.getUint32(at);
    found.push({ type: String.fromCharCode(...png.subarray(at + 4, at + 8)), bytes: png.slice(at, end) });
    at = end;
  }
  return found;
}
