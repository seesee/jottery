# The drawing file format

A drawing is a PNG that also carries its pen strokes. Any image viewer shows the picture; a client that knows the format can open the strokes and edit them. The code is in [`ink/`](../ink/README.md), and sample files with the result each must give are in [`ink-fixture/`](ink-fixture/cases.json).

## The file

- **Mime type:** `image/png`.
- **Filename:** ends in `.ink.png`, in any case, for example `Drawing 2026-12-26.ink.png`. The name is only a hint, so that a client can offer "edit" without decrypting the file. The ink chunk is what makes a file a drawing: a `.ink.png` without a valid one is a plain picture.
- **Pixels:** a rendering of the strokes, made when the drawing is saved. The strokes are the drawing; nothing is ever read back from the pixels. The rules for the pixels (scale, margin, size limit) arrive with the drawing engine.

## The ink chunk

One PNG chunk named `joIK`, before the first `IDAT`. `writeInk` puts it directly before; a reader accepts it anywhere earlier.

The case of each letter in the name has a meaning in PNG:

| Letter | Meaning |
|---|---|
| `j` | Ancillary: a viewer that doesn't know the chunk ignores it |
| `o` | Private: not a registered chunk |
| `I` | Reserved by PNG, always a capital |
| `K` | Unsafe to copy: an editor that changes the pixels and doesn't know the chunk should drop it |

Unsafe to copy is deliberate. If another program changes the picture, no ink is better than ink that no longer matches it.

The chunk's data is a zlib stream (RFC 1950, not gzip and not raw deflate) holding UTF-8 JSON. The chunk's CRC, as for every PNG chunk, covers its type and data.

## The payload

```json
{
  "v": 1,
  "page": { "w": 1000, "h": 1414, "paper": "ruled" },
  "strokes": [
    {
      "id": "00000000-0000-4000-8000-000000000001",
      "tool": "pen",
      "colour": "#1a1a1a",
      "width": 20,
      "opacity": 100,
      "pts": [1000, 2000, 128, 10, 15, -20, 140, 12, -5, 30, 90, 0]
    }
  ],
  "parent": null
}
```

Lengths are in abstract page units: the page is 1000 wide. Every field is required, and every number is a whole number.

| Field | Value |
|---|---|
| `v` | Format version: 1 |
| `page.w`, `page.h` | Exactly 1000 and 1414 units |
| `page.paper` | `plain`, `ruled`, `grid` or `dots` |
| `strokes` | In drawing order; may be empty |
| `parent` | The id (a UUID) of the attachment this drawing was edited from, or `null` |

Each stroke:

| Field | Value |
|---|---|
| `id` | UUID v4 |
| `tool` | `pen`, `pencil` or `shade` |
| `colour` | `#rrggbb`, lower case |
| `width` | Tenths of a unit, 1 to 2000 |
| `opacity` | 1 to 100 |
| `pts` | The points: one flat list, four numbers a point, at least one point |

Shapes and straightened lines are strokes like any other. The eraser removes or splits strokes and leaves no record of its own.

### Points

The four numbers of a point are:

1. `x`, in tenths of a unit. On the page it is 0 to 10000.
2. `y`, in tenths of a unit. On the page it is 0 to 14140.
3. Pressure, 0 to 255.
4. Tilt, 0 to 90.

The first point's `x` and `y` are its position. Every later point's are the change from the point before, which keeps the numbers small. Pressure and tilt are always the value itself.

For example, `[1000, 2000, 128, 10,  15, -20, 140, 12,  -5, 30, 90, 0]` is three points:

| Point | Stored `x`, `y` | Position | In units | Pressure | Tilt |
|---|---|---|---|---|---|
| 1 | 1000, 2000 | 1000, 2000 | 100.0, 200.0 | 128 | 10 |
| 2 | 15, -20 | 1015, 1980 | 101.5, 198.0 | 140 | 12 |
| 3 | -5, 30 | 1010, 2010 | 101.0, 201.0 | 90 | 0 |

The range applies to the position of every point, after the changes are added up.

## Limits

| What | At most |
|---|---|
| The JSON, decompressed | 8 MiB (8,388,608 bytes) |
| Strokes | 20,000 |
| Points in a stroke | 20,000 |
| Points in the drawing | 1,000,000 |
| Nesting of objects and lists, counting the drawing itself | 64 |

A reader must stop decompressing at the limit, not check the size afterwards: a small chunk can hold gigabytes.

The JSON limit can be reached before the point limit. `writeInk` refuses a drawing that is over any limit, because the file would open as a plain picture with its strokes lost.

## Compatibility

- **Unknown fields** in the drawing, the page or a stroke are kept when the drawing is saved. The exceptions are `__proto__`, `constructor` and `prototype`, which are dropped at every level because they could alter a JavaScript object's prototype.
- **A higher `v`** than the client knows means the drawing was made by a later version. Show the picture and don't offer editing. Nothing else in the payload is checked.

## Reading a file

Everything in the file is untrusted. A reader gives one of three results and never an error:

| Result | When | What the client does |
|---|---|---|
| `drawing` | Everything on this page holds | Shows the picture and offers editing |
| `newer` | The chunk is sound and `v` is a whole number above 1 | Shows the picture only |
| `none` | Anything else | Treats the file as a plain picture |

It is `none` if:

- the PNG signature is wrong, the first chunk isn't `IHDR`, or any chunk up to and including the first `IDAT` runs past the end of the file or has a wrong CRC;
- there is no `joIK` chunk, more than one, or one after the first `IDAT`;
- the data doesn't decompress within the limit, or isn't UTF-8 JSON;
- any field is missing, of the wrong type or out of range.

Nothing from the payload may be evaluated or put into HTML.

## Fixtures

[`ink-fixture/cases.json`](ink-fixture/cases.json) lists each sample file with the result it must give (`expect`), the number of strokes and points where that matters, and why it is there. The web suite runs them in `ink/src/fixture.test.ts`, and with the compression the web client really uses in `src/lib/utils/inkCodec.test.ts`. Their pictures are a single white pixel, not a rendering of the strokes.

To change them, edit `ink/scripts/make-fixtures.mjs`, run it from the repository root and commit what it writes:

```bash
node ink/scripts/make-fixtures.mjs
```

The script doesn't use the code in `ink/src`, so the files check that code independently. The same version of Node always writes the same bytes. Another version may compress differently, which changes the bytes but not what the files mean.

Only the web suite reads the fixtures for now, so `docs/ink-fixture/**` is in no workflow's path filter: the web workflow runs on every pull request. The iOS suite is to run them once the app can open drawings, and its filter needs the path then.
