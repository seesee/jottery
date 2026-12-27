/**
 * Writes docs/ink-fixture/: node ink/scripts/make-fixtures.mjs
 *
 * It builds the files itself rather than through ink/src, so that the fixtures
 * check that code instead of agreeing with it. The same Node version always
 * writes the same bytes: nothing here depends on the date or on chance.
 */
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { crc32, deflateSync } from 'node:zlib';

const OUT = join(dirname(fileURLToPath(import.meta.url)), '../../docs/ink-fixture');

const deflate = data => deflateSync(data, { level: 9 });
const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const LETTERS_ID = 'abcdefab-cdef-4abc-8def-abcdefabcdef';

function chunk(type, data = Buffer.alloc(0)) {
  const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([length, body, crc]);
}

const SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
// Width 1, height 1, 8 bits, greyscale; then a filter byte and one white pixel
const IHDR = chunk('IHDR', Buffer.from([0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]));
const IDAT = chunk('IDAT', deflate(Buffer.from([0, 0xff])));
const IEND = chunk('IEND');

const png = (before = [], after = []) => Buffer.concat([SIGNATURE, IHDR, ...before, IDAT, ...after, IEND]);
// The version byte, then the compressed payload
const versioned = (version, stream) => chunk('joIK', Buffer.concat([Buffer.from([version]), stream]));
const ink = (payload, version = 1) => versioned(version, deflate(Buffer.from(payload)));
const withInk = (drawing, version) => png([ink(JSON.stringify(drawing), version)]);

const stroke = (n, changes = {}) => ({
  id: id(n),
  tool: 'pen',
  colour: '#1a1a1a',
  width: 20,
  opacity: 100,
  // The worked example in docs/ink-format.md
  pts: [1000, 2000, 128, 10, 15, -20, 140, 12, -5, 30, 90, 0],
  ...changes,
});
const drawing = (strokes, changes = {}) => ({
  v: 1,
  page: { w: 1000, h: 1414, paper: 'plain' },
  strokes,
  parent: null,
  ...changes,
});

const VALID = drawing(
  [
    stroke(1),
    stroke(2, { tool: 'pencil', colour: '#336699', width: 12, opacity: 80, pts: [0, 0, 0, 0, 10000, 14140, 255, 90] }),
    stroke(3, { tool: 'shade', colour: '#ffcc00', width: 300, opacity: 40, pts: [5000, 7000, 200, 45] }),
  ],
  { page: { w: 1000, h: 1414, paper: 'ruled' }, parent: id(100) }
);
const SHADE = { tool: 'shade', colour: '#ffcc00', width: 200, opacity: 40 };
const validInk = ink(JSON.stringify(VALID));

const badCrc = Buffer.from(validInk);
badCrc[badCrc.length - 1] ^= 1;

const validPng = withInk(VALID);
// Half-way through the ink chunk, which follows the signature and IHDR
const cut = SIGNATURE.length + IHDR.length + Math.floor(validInk.length / 2);

// A valid drawing padded with spaces, so that only its size is wrong
const bomb = Buffer.alloc(16 * 1024 * 1024, ' ');
bomb.write(JSON.stringify(VALID));
const newerBomb = Buffer.alloc(bomb.length, ' ');
newerBomb.write(JSON.stringify({ v: 2, layers: [] }));

// The dictionary holds the whole payload, so the stream is little but references
// into it: a reader that skips the dictionary's id can't get the JSON by luck
const validJson = Buffer.from(JSON.stringify(VALID));
const withDictionary = deflateSync(validJson, { level: 9, dictionary: validJson });

const cases = [
  ['valid.ink.png', 'drawing', 'three strokes, one with each tool', validPng, { strokes: 3, points: 6 }],
  [
    'unknown-fields.ink.png',
    'drawing',
    'fields this version does not know, at every level, are kept',
    withInk(
      drawing([stroke(1, { futureStroke: 'kept' })], {
        page: { w: 1000, h: 1414, paper: 'grid', futurePage: true },
        futureDrawing: { list: [1, 'two', null] },
      })
    ),
    { strokes: 1, points: 3 },
  ],
  [
    'newer-version.ink.png',
    'newer',
    'the version byte is 2: show the picture, do not offer editing',
    withInk({ v: 2, layers: [] }, 2),
  ],
  [
    'newer-larger.ink.png',
    'newer',
    'version 2 with a payload past the limit of version 1, which does not apply to it',
    png([ink(newerBomb, 2)]),
  ],
  ['version-mismatch.ink.png', 'none', 'the version byte is 1 but the JSON says 2', withInk({ ...VALID, v: 2 })],
  ['plain.png', 'none', 'a picture with no ink chunk', png()],
  ['bad-crc.ink.png', 'none', 'the CRC of the ink chunk is wrong', png([badCrc])],
  ['chunk-after-idat.ink.png', 'none', 'the ink chunk comes after the pixels', png([], [validInk])],
  ['two-chunks.ink.png', 'none', 'two ink chunks, each valid', png([validInk, validInk])],
  [
    'not-deflate.ink.png',
    'none',
    'the payload is JSON that was not compressed',
    png([versioned(1, Buffer.from(JSON.stringify(VALID)))]),
  ],
  ['not-json.ink.png', 'none', 'the payload is compressed, but is not JSON', png([ink('not JSON')])],
  ['bomb.ink.png', 'none', 'a valid drawing padded to 16 MiB, past the 8 MiB limit', png([ink(bomb)])],
  ['bad-colour.ink.png', 'none', 'a colour that is not #rrggbb', withInk(drawing([stroke(1, { colour: 'red' })]))],
  [
    'out-of-range.ink.png',
    'none',
    'the second point is at x 10001 once its delta is added',
    withInk(drawing([stroke(1, { pts: [10000, 0, 128, 0, 1, 0, 128, 0] })])),
  ],
  [
    'too-many-points.ink.png',
    'none',
    'one stroke of 20,001 points, one past the limit',
    withInk(drawing([stroke(1, { pts: new Array(20_001 * 4).fill(0) })])),
  ],
  [
    'upper-case-ids.ink.png',
    'drawing',
    'the case of an id does not matter',
    withInk(drawing([stroke(1, { id: LETTERS_ID.toUpperCase() })], { parent: LETTERS_ID.toUpperCase() })),
    { strokes: 1, points: 3 },
  ],
  [
    'duplicate-ids.ink.png',
    'none',
    'two strokes whose ids are the same but for case',
    withInk(drawing([stroke(1, { id: LETTERS_ID }), stroke(2, { id: LETTERS_ID.toUpperCase() })])),
  ],
  [
    'grouped-shade.ink.png',
    'drawing',
    'two pieces of one shade stroke, whose group is the same but for case, and one with none',
    withInk(
      drawing([
        stroke(1, { ...SHADE, group: LETTERS_ID }),
        stroke(2, { ...SHADE, group: LETTERS_ID.toUpperCase() }),
        stroke(3, SHADE),
      ])
    ),
    { strokes: 3, points: 9 },
  ],
  ['bad-group.ink.png', 'none', 'a group that is not a UUID', withInk(drawing([stroke(1, { ...SHADE, group: 'one' })]))],
  ['truncated.ink.png', 'none', 'the file ends half-way through the ink chunk', validPng.subarray(0, cut)],
  [
    'trailing-stream.ink.png',
    'drawing',
    'a second zlib stream, of another drawing, follows the first in the chunk: only the first is read',
    png([versioned(1, Buffer.concat([deflate(validJson), deflate(JSON.stringify(drawing([stroke(4)])))]))]),
    { strokes: 3, points: 6 },
  ],
  [
    'preset-dictionary.ink.png',
    'none',
    'the zlib stream asks for a preset dictionary, which the format does not allow',
    png([versioned(1, withDictionary)]),
  ],
  [
    'byte-order-mark.ink.png',
    'drawing',
    'the JSON starts with a UTF-8 byte order mark, which is ignored',
    png([ink(`\uFEFF${JSON.stringify(VALID)}`)]),
    { strokes: 3, points: 6 },
  ],
];

mkdirSync(OUT, { recursive: true });
for (const [file, , , bytes] of cases) writeFileSync(join(OUT, file), bytes);

const index = {
  version: 1,
  cases: cases.map(([file, expect, why, , counts]) => ({ file, expect, ...counts, why })),
};
writeFileSync(join(OUT, 'cases.json'), `${JSON.stringify(index, null, 2)}\n`);
