/**
 * Reads and writes the ink chunk of a PNG. The pixels are never decoded.
 */
import { INK_CHUNK, INK_VERSION, LIMITS, validateDrawing } from './format';
import type { Drawing, InkCodec, InkRead } from './format';

const SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
/** A chunk's length, type and CRC, which surround its data. */
const CHUNK_OVERHEAD = 12;

const CRC_TABLE = Uint32Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let bit = 0; bit < 8; bit++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c;
});

/** CRC-32 as PNG uses it. */
export function crc32(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i++) crc = CRC_TABLE[(crc ^ data[i]) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

interface Chunk {
  type: string;
  start: number;
  /** Where the next chunk starts. */
  end: number;
}

function hasSignature(png: Uint8Array): boolean {
  return SIGNATURE.every((byte, i) => png[i] === byte);
}

function uint32(bytes: Uint8Array, at: number): number {
  return ((bytes[at] << 24) | (bytes[at + 1] << 16) | (bytes[at + 2] << 8) | bytes[at + 3]) >>> 0;
}

/** The chunk that starts at `start`, or null if it doesn't fit in the file. */
function chunkAt(png: Uint8Array, start: number): Chunk | null {
  if (start + CHUNK_OVERHEAD > png.length) return null;
  const end = start + CHUNK_OVERHEAD + uint32(png, start);
  if (end > png.length) return null;
  return { type: String.fromCharCode(...png.subarray(start + 4, start + 8)), start, end };
}

/** The same, or null if its CRC is wrong too. */
function soundChunkAt(png: Uint8Array, start: number): Chunk | null {
  const chunk = chunkAt(png, start);
  if (!chunk) return null;
  const crcAt = chunk.end - 4;
  return crc32(png.subarray(start + 4, crcAt)) === uint32(png, crcAt) ? chunk : null;
}

/** The data of the one ink chunk, if the file has exactly one, before IDAT. */
function findInk(png: Uint8Array): Uint8Array | null {
  if (!hasSignature(png)) return null;

  let ink: Chunk | null = null;
  let chunk = soundChunkAt(png, SIGNATURE.length);
  if (chunk?.type !== 'IHDR') return null;
  while (chunk && chunk.type !== 'IDAT') {
    if (chunk.type === 'IEND') return null;
    if (chunk.type === INK_CHUNK) {
      if (ink) return null;
      ink = chunk;
    }
    chunk = soundChunkAt(png, chunk.end);
  }
  if (!chunk || !ink) return null;

  // Past the first IDAT all that matters is that there is no other ink chunk.
  // Whether the rest of the picture is sound is for the image decoder to say.
  while (chunk && chunk.type !== 'IEND') {
    if (chunk.type === INK_CHUNK) return null;
    chunk = chunkAt(png, chunk.end);
  }
  return png.subarray(ink.start + 8, ink.end - 4);
}

/** Finds the drawing in a PNG. Never throws, whatever the bytes. */
export function readInk(png: Uint8Array, codec: InkCodec): InkRead {
  try {
    const data = findInk(png);
    // The first byte is the version. A later one may have other limits, or
    // another layout, so nothing after the byte is looked at.
    const version = data?.[0];
    if (!data || !version) return { kind: 'none' };
    if (version > INK_VERSION) return { kind: 'newer', v: version };

    const payload = codec.inflate(data.subarray(1), LIMITS.payloadBytes);
    if (!payload || payload.length > LIMITS.payloadBytes) return { kind: 'none' };
    const read = validateDrawing(JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(payload)));
    // The JSON has to agree with the byte
    return read.kind === 'drawing' && read.drawing.v === version ? read : { kind: 'none' };
  } catch {
    return { kind: 'none' };
  }
}

function concat(parts: Uint8Array[]): Uint8Array {
  const whole = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
  let at = 0;
  for (const part of parts) {
    whole.set(part, at);
    at += part.length;
  }
  return whole;
}

function makeChunk(type: string, data: Uint8Array): Uint8Array {
  const chunk = new Uint8Array(CHUNK_OVERHEAD + data.length);
  const view = new DataView(chunk.buffer);
  view.setUint32(0, data.length);
  for (let i = 0; i < 4; i++) chunk[4 + i] = type.charCodeAt(i);
  chunk.set(data, 8);
  view.setUint32(8 + data.length, crc32(chunk.subarray(4, 8 + data.length)));
  return chunk;
}

/** The drawing as `readInk` will want it. Throws rather than lose the strokes. */
function encodeDrawing(drawing: Drawing): Uint8Array {
  const checked = validateDrawing(drawing);
  if (checked.kind !== 'drawing') throw new TypeError('Not a valid drawing');
  const payload = new TextEncoder().encode(JSON.stringify(checked.drawing));
  if (payload.length > LIMITS.payloadBytes) throw new RangeError('The drawing is too large to store');
  return payload;
}

/**
 * Returns the PNG with the drawing in it, in place of any it already held. Every
 * other chunk is copied as it is; anything after IEND is dropped.
 *
 * Throws a TypeError if `png` isn't a whole PNG with an IDAT or `drawing` isn't
 * valid, and a RangeError if the drawing's JSON passes `LIMITS.payloadBytes`:
 * a file written from either would open as a plain picture, its strokes lost.
 */
export function writeInk(png: Uint8Array, drawing: Drawing, codec: InkCodec): Uint8Array {
  if (!hasSignature(png)) throw new TypeError('Not a PNG');
  return insertInk(png, inkChunk(drawing, codec));
}

/** The whole chunk for a drawing. Throws as `writeInk` does. */
export function inkChunk(drawing: Drawing, codec: InkCodec): Uint8Array {
  const payload = codec.deflate(encodeDrawing(drawing));
  return makeChunk(INK_CHUNK, concat([Uint8Array.of(drawing.v), payload]));
}

/** `writeInk` with a chunk already made, to put the same one in several pictures. */
export function insertInk(png: Uint8Array, ink: Uint8Array): Uint8Array {
  if (!hasSignature(png)) throw new TypeError('Not a PNG');
  const parts = [png.subarray(0, SIGNATURE.length)];
  let at = SIGNATURE.length;
  let type = '';
  let hasPixels = false;
  while (type !== 'IEND') {
    const chunk = soundChunkAt(png, at);
    if (!chunk || (type === '' && chunk.type !== 'IHDR')) throw new TypeError('Not a PNG');
    type = chunk.type;
    at = chunk.end;
    if (type === INK_CHUNK) continue;
    if (type === 'IDAT' && !hasPixels) {
      parts.push(ink);
      hasPixels = true;
    }
    parts.push(png.subarray(chunk.start, chunk.end));
  }
  if (!hasPixels) throw new TypeError('A PNG with no IDAT');

  return concat(parts);
}
