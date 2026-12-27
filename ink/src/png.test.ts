import { describe, it, expect, vi } from 'vitest';
import { INK_CHUNK, LIMITS, newDrawing, readInk, writeInk } from './index';
import type { Drawing, InkCodec } from './index';
import { crc32 } from './png';
import { concat, listChunks, nodeCodec, pngChunk, SIGNATURE, testPng } from './testPng';

const NONE = { kind: 'none' };

function sample(): Drawing {
  return {
    v: 1,
    page: { w: 1000, h: 1414, paper: 'grid', margin: 40 },
    strokes: [
      {
        id: '11111111-1111-4111-8111-111111111111',
        tool: 'pencil',
        colour: '#336699',
        width: 25,
        opacity: 80,
        pts: [1000, 2000, 128, 10, 15, -20, 140, 12],
        shape: { kind: 'line' },
      },
    ],
    parent: '22222222-2222-4222-8222-222222222222',
    app: ['é', { nested: null }],
  };
}

const text = (value: string) => new TextEncoder().encode(value);
/** An ink chunk: the version byte, then what should be a zlib stream. */
const versioned = (version: number, stream: Uint8Array) =>
  pngChunk(INK_CHUNK, concat(Uint8Array.of(version), stream));
const inkChunk = (value: unknown, version = 1) =>
  versioned(version, nodeCodec.deflate(text(JSON.stringify(value))));
const read = (png: Uint8Array) => readInk(png, nodeCodec);
const types = (png: Uint8Array) => listChunks(png).map(chunk => chunk.type);

describe('crc32', () => {
  it('gives the standard check value', () => {
    expect(crc32(text('123456789'))).toBe(0xcbf43926);
  });
});

describe('writeInk', () => {
  it('round trips a drawing, unknown fields included', () => {
    const written = writeInk(testPng(nodeCodec), sample(), nodeCodec);

    expect(read(written)).toEqual({ kind: 'drawing', drawing: sample() });
  });

  it('writes the version byte, then a zlib stream', () => {
    const chunk = listChunks(writeInk(testPng(nodeCodec), sample(), nodeCodec))[1].bytes;
    const data = chunk.slice(8, -4);

    expect(data[0]).toBe(1);
    const json = nodeCodec.inflate(data.slice(1), LIMITS.payloadBytes);
    expect(JSON.parse(new TextDecoder().decode(json!))).toEqual(sample());
  });

  it('puts the chunk directly before the first IDAT and leaves the others as they were', () => {
    const png = testPng(nodeCodec, {
      before: [pngChunk('gAMA', Uint8Array.of(0, 0, 0xb1, 0x8f)), pngChunk('tEXt', text('a\0b'))],
      after: [pngChunk('IDAT'), pngChunk('tIME', new Uint8Array(7))],
    });

    const written = writeInk(png, sample(), nodeCodec);

    expect(types(written)).toEqual(['IHDR', 'gAMA', 'tEXt', INK_CHUNK, 'IDAT', 'IDAT', 'tIME', 'IEND']);
    expect(listChunks(written).filter(chunk => chunk.type !== INK_CHUNK)).toEqual(listChunks(png));
  });

  it('replaces the chunk of an earlier write', () => {
    const first = writeInk(testPng(nodeCodec), sample(), nodeCodec);

    const second = writeInk(first, newDrawing('dots', null), nodeCodec);

    expect(types(second)).toEqual(['IHDR', INK_CHUNK, 'IDAT', 'IEND']);
    expect(read(second)).toEqual({ kind: 'drawing', drawing: newDrawing('dots', null) });
  });

  it('leaves one chunk where there were several, wherever they were', () => {
    const ink = inkChunk(sample());
    const png = testPng(nodeCodec, { before: [ink, pngChunk('tEXt'), ink], after: [ink] });

    const written = writeInk(png, sample(), nodeCodec);

    expect(types(written)).toEqual(['IHDR', 'tEXt', INK_CHUNK, 'IDAT', 'IEND']);
    expect(read(written).kind).toBe('drawing');
  });

  it('works on a view into a larger buffer', () => {
    const png = testPng(nodeCodec);
    const view = concat(new Uint8Array(5), png, new Uint8Array(5)).subarray(5, 5 + png.length);

    const written = writeInk(view, sample(), nodeCodec);

    expect(written).toEqual(writeInk(png, sample(), nodeCodec));
    expect(read(written).kind).toBe('drawing');
  });

  it('drops anything after IEND', () => {
    const png = testPng(nodeCodec);
    const trailing = concat(png, inkChunk(sample()), text('more'));

    expect(writeInk(trailing, sample(), nodeCodec)).toEqual(writeInk(png, sample(), nodeCodec));
  });

  const ihdr = pngChunk('IHDR', new Uint8Array(13));
  const notPngs: Array<[string, Uint8Array]> = [
    ['nothing', new Uint8Array()],
    ['text', text('not a picture at all')],
    ['only a signature', SIGNATURE],
    ['a PNG with no IDAT', concat(SIGNATURE, ihdr, pngChunk('IEND'))],
    ['a PNG that starts with another chunk', concat(SIGNATURE, pngChunk('IDAT'), pngChunk('IEND'))],
    ['a PNG cut short', testPng(nodeCodec).slice(0, -1)],
  ];

  it.each(notPngs)('refuses %s', (_name, bytes) => {
    expect(() => writeInk(bytes, sample(), nodeCodec)).toThrow(TypeError);
    if (_name !== 'a PNG cut short') expect(read(bytes)).toEqual(NONE);
  });

  it('refuses a drawing that would not be read back', () => {
    const png = testPng(nodeCodec);
    const wrong = sample();
    wrong.strokes[0].width = 0;
    const twins = sample();
    twins.strokes.push(twins.strokes[0]);
    const tooBig = { ...sample(), app: 'x'.repeat(LIMITS.payloadBytes) };

    expect(() => writeInk(png, wrong, nodeCodec)).toThrow(TypeError);
    expect(() => writeInk(png, twins, nodeCodec)).toThrow(TypeError);
    expect(() => writeInk(png, tooBig, nodeCodec)).toThrow(RangeError);
  });
});

describe('readInk', () => {
  const ink = inkChunk(sample());
  const badCrc = ink.slice();
  badCrc[badCrc.length - 1] ^= 1;
  const hugeLength = ink.slice();
  hugeLength.set([0xff, 0xff, 0xff, 0xff]);
  const badHeaderCrc = testPng(nodeCodec, { before: [ink] });
  badHeaderCrc[SIGNATURE.length + 8 + 13] ^= 1;

  const cases: Array<[string, Uint8Array]> = [
    ['a plain picture', testPng(nodeCodec)],
    ['two chunks', testPng(nodeCodec, { before: [ink, ink] })],
    ['a chunk after IDAT', testPng(nodeCodec, { after: [ink] })],
    ['a chunk before IDAT and another after', testPng(nodeCodec, { before: [ink], after: [ink] })],
    ['a bad CRC on the chunk', testPng(nodeCodec, { before: [badCrc] })],
    ['a bad CRC on another chunk', badHeaderCrc],
    ['a length past the end of the file', testPng(nodeCodec, { before: [hugeLength] })],
    ['an empty chunk', testPng(nodeCodec, { before: [pngChunk(INK_CHUNK)] })],
    ['a chunk of only a version', testPng(nodeCodec, { before: [versioned(1, new Uint8Array())] })],
    ['version byte 0', testPng(nodeCodec, { before: [inkChunk(sample(), 0)] })],
    ['version byte 1 over JSON v 2', testPng(nodeCodec, { before: [inkChunk({ ...sample(), v: 2 })] })],
    ['a newer version in two chunks', testPng(nodeCodec, { before: [inkChunk({}, 2), inkChunk({}, 2)] })],
    ['a newer version after IDAT', testPng(nodeCodec, { after: [inkChunk({}, 2)] })],
    ['a payload that is not compressed', testPng(nodeCodec, { before: [versioned(1, text('{"v":1}'))] })],
    [
      'a payload that is not JSON',
      testPng(nodeCodec, { before: [versioned(1, nodeCodec.deflate(text('{"v":')))] }),
    ],
    [
      'a payload that is not UTF-8',
      testPng(nodeCodec, { before: [versioned(1, nodeCodec.deflate(Uint8Array.of(0x22, 0xff, 0x22)))] }),
    ],
    [
      'JSON nested deeper than the stack',
      testPng(nodeCodec, {
        before: [versioned(1, nodeCodec.deflate(text('['.repeat(200_000) + ']'.repeat(200_000))))],
      }),
    ],
  ];

  it.each(cases)('finds no drawing in %s', (_name, png) => {
    expect(read(png)).toEqual(NONE);
  });

  it('ignores what follows IEND, and a last chunk that does not fit', () => {
    const png = writeInk(testPng(nodeCodec), sample(), nodeCodec);
    const iend = pngChunk('IEND').length;

    expect(read(concat(png, ink)).kind).toBe('drawing');
    expect(read(concat(png.slice(0, -iend), ink.slice(0, -1))).kind).toBe('drawing');
    // Another ink chunk counts even with a bad CRC
    expect(read(concat(png.slice(0, -iend), badCrc))).toEqual(NONE);
  });

  it.each([2, 255])('reports version %i as newer without decompressing it', version => {
    const inflate = vi.fn(nodeCodec.inflate);
    const png = testPng(nodeCodec, { before: [versioned(version, text('not zlib'))] });
    const bare = testPng(nodeCodec, { before: [versioned(version, new Uint8Array())] });

    expect(readInk(png, { ...nodeCodec, inflate })).toEqual({ kind: 'newer', v: version });
    expect(readInk(bare, { ...nodeCodec, inflate })).toEqual({ kind: 'newer', v: version });
    expect(inflate).not.toHaveBeenCalled();
  });

  it('never throws on a file cut short, and finds nothing before the first IDAT is whole', () => {
    const png = writeInk(testPng(nodeCodec), sample(), nodeCodec);
    const [, , , iend] = listChunks(png);
    const idatEnd = png.length - iend.bytes.length;

    for (let length = 0; length < png.length; length++) {
      expect(read(png.slice(0, length)).kind).toBe(length < idatEnd ? 'none' : 'drawing');
    }
  });

  it('never throws on a file with any one byte changed', () => {
    const png = writeInk(testPng(nodeCodec), sample(), nodeCodec);

    for (let at = 0; at < png.length; at++) {
      const damaged = png.slice();
      damaged[at] ^= 0xff;
      expect(() => read(damaged)).not.toThrow();
    }
  });

  it('allows the codec the payload limit and no more', () => {
    const asked: number[] = [];
    const codec: InkCodec = {
      ...nodeCodec,
      inflate(data, maxBytes) {
        asked.push(maxBytes);
        return nodeCodec.inflate(data, maxBytes);
      },
    };
    const padded = (length: number) => {
      const json = JSON.stringify(sample());
      const bytes = new Uint8Array(length).fill(0x20);
      bytes.set(text(json));
      return testPng(nodeCodec, { before: [versioned(1, nodeCodec.deflate(bytes))] });
    };

    expect(readInk(padded(LIMITS.payloadBytes), codec).kind).toBe('drawing');
    expect(readInk(padded(LIMITS.payloadBytes + 1), codec)).toEqual(NONE);
    expect(asked).toEqual([LIMITS.payloadBytes, LIMITS.payloadBytes]);
  });

  it('does not trust the codec', () => {
    const png = writeInk(testPng(nodeCodec), sample(), nodeCodec);
    const throws: InkCodec = {
      ...nodeCodec,
      inflate() {
        throw new Error('broken');
      },
    };
    const overruns: InkCodec = { ...nodeCodec, inflate: () => new Uint8Array(LIMITS.payloadBytes + 1) };

    expect(readInk(png, throws)).toEqual(NONE);
    expect(readInk(png, overruns)).toEqual(NONE);
  });
});
