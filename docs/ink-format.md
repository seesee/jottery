# The drawing file format

A drawing is a PNG that also carries its pen strokes. Any image viewer shows the picture; a client that knows the format can open the strokes and edit them. The code is in [`ink/`](../ink/README.md), and sample files with the result each must give are in [`ink-fixture/`](ink-fixture/cases.json).

This page describes version 1. "This reader" and "this writer" mean `readInk` and `writeInk` in `ink/`.

## The file

- **Mime type:** `image/png`.
- **Filename:** ends in `.ink.png`, in any case, for example `Drawing 2026-12-26.ink.png`. The name is only a hint, so that a client can offer "edit" without decrypting the file. The ink chunk is what makes a file a drawing: a `.ink.png` without a valid one is a plain picture.
- **Pixels:** a rendering of the strokes, made when the drawing is saved. The strokes are the drawing; nothing is ever read back from the pixels. The rules for the pixels (scale, margin, size limit) arrive with the drawing engine.

## The ink chunk

One PNG chunk named `joIK`, before the first `IDAT`. Writers put it directly before that `IDAT`; readers accept it anywhere between `IHDR` and there.

The case of each letter in the name has a meaning in PNG:

| Letter | Meaning |
|---|---|
| `j` | Ancillary: a viewer that doesn't know the chunk ignores it |
| `o` | Private: not a registered chunk |
| `I` | Reserved by PNG, always a capital |
| `K` | Unsafe to copy: an editor that changes the pixels and doesn't know the chunk should drop it |

Unsafe to copy is deliberate. If another program changes the picture, no ink is better than ink that no longer matches it.

The chunk's data is:

| Bytes | Value |
|---|---|
| The first | The format version, 1 to 255. It is 1 for the format on this page; 0 is invalid |
| The rest | The payload: one zlib stream (RFC 1950, not gzip and not raw deflate, with no preset dictionary) holding UTF-8 JSON |

The version is outside the compressed data so that a reader can tell a later version without decompressing it. The chunk's name, its place in the file and the meaning of its first byte are the same in every version.

Any compression level will do. The chunk's CRC, as for every PNG chunk, covers its type and data.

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

Every field shown is required, one more is optional, and every number in them is a whole number. Lengths are in abstract page units: the page is 1000 units wide. The origin is the top left corner of the page, with x to the right and y down.

| Field | Value |
|---|---|
| `v` | Format version: 1, the same as the chunk's first byte |
| `page.w`, `page.h` | Exactly 1000 and 1414 units |
| `page.paper` | `plain`, `ruled`, `grid` or `dots` |
| `strokes` | In drawing order, so a later stroke lies over an earlier one; may be empty |
| `parent` | The id of the attachment this drawing was edited from (a UUID of any version), or `null` |

`parent` is recorded for later use, and no client acts on it yet. When two devices edit the same drawing, the conflict is resolved in the note's text and not in the file: see [drawing-merge-fixture.json](drawing-merge-fixture.json).

Each stroke:

| Field | Value |
|---|---|
| `id` | UUID v4, not used by any other stroke in the drawing |
| `tool` | `pen`, `pencil` or `shade` |
| `colour` | `#rrggbb`, lower case |
| `width` | The stroke's nominal width in tenths of a unit, 1 to 2000. What pressure and tilt do to it is for the renderer, and is defined with the engine |
| `opacity` | A percentage, 1 to 100 |
| `pts` | The points: one flat list, four numbers a point, at least one point |
| `group` | Optional. A UUID of any version, shared by strokes that were drawn as one. Leave it out for a stroke that stands alone; `null` is invalid |

Shapes and straightened lines are strokes like any other. The eraser removes or splits strokes and leaves no record of its own. A client that splits a stroke gives each piece a new id, and all of them the original's `group`, or one new `group` if it had none. That holds for the pieces an eraser leaves and for the parts of a stroke with too many points to store as one. What `group` does is under [Rendering](#rendering). It is a known field, so it stays when `pts` changes. Copies of strokes get new groups, shared as the originals shared theirs.

### Ids

UUIDs are in the usual form of 8-4-4-4-12 hex digits with hyphens and nothing around them. The case of the digits is ignored, both when checking an id and when comparing two, so two stroke ids that differ only in case are duplicates. Writers write lower case. This reader also returns ids in lower case, whatever the file has: ignore case when looking for the attachment that `parent` names.

### Points

The four numbers of a point are:

1. **x**, in tenths of a unit. On the page it is 0 to 10000.
2. **y**, in tenths of a unit. On the page it is 0 to 14140.
3. **Pressure**, 0 to 255, where 255 is full pressure. For a device that reports none, such as a mouse or a finger, store 128.
4. **Tilt**, in whole degrees from perpendicular to the page: 0 is upright and 90 is flat. Store 0 if it isn't reported.

The first point's x and y are its position. Every later point's are the change from the point before, which keeps the numbers small. Pressure and tilt are always the value itself.

For example, `[1000, 2000, 128, 10,  15, -20, 140, 12,  -5, 30, 90, 0]` is three points:

| Point | Stored x, y | Position | In units | Pressure | Tilt |
|---|---|---|---|---|---|
| 1 | 1000, 2000 | 1000, 2000 | 100.0, 200.0 | 128 | 10 |
| 2 | 15, -20 | 1015, 1980 | 101.5, 198.0 | 140 | 12 |
| 3 | -5, 30 | 1010, 2010 | 101.0, 201.0 | 90 | 0 |

The ranges for x and y apply to the position of every point, after the changes are added up. Round the positions to whole tenths first and then take the differences, so that rounding errors don't add up.

### JSON rules

| Writers must | Readers |
|---|---|
| Write the numbers in the fields above as plain integers, with no fraction or exponent: `20`, not `20.0` or `2e1` | May reject other forms. This reader accepts any JSON number equal to a whole number |
| Not repeat a key within an object | May do anything with a repeated key. This reader takes the last |
| Not start with a byte order mark | Must ignore one: the file is still a drawing |
| Put nothing in the chunk after the end of the zlib stream | Must ignore anything there, another zlib stream included: the file is still a drawing |
| In fields of their own, use only numbers that an IEEE 754 double holds, and put larger or more precise values in strings | May lose the precision of any other number when they save it |

A stream that asks for a preset dictionary is not one this format allows, so it counts as corrupt and gives `none`.

The fixtures have a file with a byte order mark and one with bytes after the zlib stream, as Jottery's clients must agree on which files can be edited.

## Limits

| What | At most |
|---|---|
| The JSON, decompressed | 8 MiB (8,388,608 bytes) |
| Strokes | 20,000 |
| Points in a stroke | 20,000 |
| Points in the drawing | 500,000 |
| Nesting of objects and lists | 64 levels |

All of them apply at once. The byte limit can be reached before the others, for example by a drawing with many short strokes or large unknown fields.

For nesting, the drawing object is level 1, `strokes` is level 2, a stroke is level 3 and its `pts` is level 4. A number, string, `true`, `false` or `null` adds no level. The limit isn't applied inside fields named `__proto__`, `constructor` or `prototype`, because those are dropped before their contents are checked.

A reader must stop decompressing at the limit, not check the size afterwards: a small chunk can hold gigabytes.

**These limits don't bound the work of drawing it.** A few kilobytes can hold thousands of segments, each as long as the page, whose outline has millions of corners. A client may refuse to *edit* a valid drawing that would take too long to show, and must then still show the file's pixels. It must not treat the file as malformed, or save over it. Where the line is drawn is the client's own choice and not part of the format, so a drawing refused by one client may open in another. The engine's is `MOST_RENDER_COST` in `ink/src/render.ts`: `renderCost` estimates the pieces of curve, round joins included, without making any outline. The engine also refuses a change that would take a drawing over it.

## Compatibility

**What needs a new version.** A new tool, paper, page size or point layout needs a higher version. So does raising a limit, and because the version byte is read first, an older reader shows such a file as a picture it can't edit. Versions run from 1 to 255. Within a version, the only change allowed is to add optional fields. A reader must ignore fields it doesn't know, so a drawing must still make sense without them.

**Unknown fields** are kept when a drawing is saved, in three places:

- on the drawing;
- on the page;
- on any stroke whose `pts` the client leaves unchanged.

A client that changes a stroke's `pts` (by splitting, moving, resizing or straightening it) drops that stroke's unknown fields. One of them could be a list with an entry for each point, which would no longer match.

Fields named `__proto__`, `constructor` or `prototype` are never kept, at any level, because they could alter a JavaScript object's prototype. Don't use those names.

**A version byte higher than the reader knows** means the drawing was made by a later version. Show the picture and don't offer editing. The PNG rules for the chunk still apply (exactly one, before the first `IDAT`, with the right CRC), but nothing after the byte is decompressed or checked: the limits and layout on this page may not be that version's.

## Reading a file

Everything in the file is untrusted. A reader gives one of three results and never an error:

| Result | When | What the client does |
|---|---|---|
| `drawing` | The version byte is 1 and everything on this page holds | Shows the picture and offers editing |
| `newer` | The chunk is sound and its version byte is higher than the reader knows | Shows the picture only |
| `none` | Anything else | Treats the file as a plain picture |

1. Check the PNG signature, and that the first chunk is `IHDR`.
2. Read each chunk up to and including the first `IDAT`. Each must fit in the file and have the right CRC. Exactly one must be `joIK`. Reaching `IEND` first means there are no pixels, so the result is `none`.
3. From there, look for another `joIK`, going from chunk to chunk by their lengths. If there is one, the result is `none`, even if its CRC is wrong. Stop at `IEND`, or at the first chunk that doesn't fit in the file. CRCs aren't checked here, and neither a missing `IEND` nor a chunk that doesn't fit changes the result: whether the rest of the picture is sound is for the image decoder to say. Anything after `IEND` is not looked at.
4. Look at the first byte of the chunk's data. If there is none, or it is 0, the result is `none`. If it is higher than the reader knows, the result is `newer`, and the reader stops here.
5. Decompress the rest of the data, up to that version's limit. A stream that is corrupt, incomplete or over the limit gives `none`.
6. Parse it as UTF-8 JSON. Invalid UTF-8 or JSON, or anything but an object at the top, gives `none`.
7. Compare `v` with the version byte. If they differ, in either direction, the result is `none`.
8. Check every field and limit on this page. A known field that is missing, of the wrong type or out of range gives `none`, as do two strokes with the same id.

Nothing from the payload may be evaluated or put into HTML.

## Writing a file

1. Check the drawing against everything on this page. If it fails, refuse to write it: the file would open as a plain picture, with its strokes lost.
2. Start from a whole PNG, with every chunk sound up to `IEND`. Remove every `joIK` it has.
3. Make the new chunk's data: the version byte, with the same value as `v`, then the compressed JSON. Put the chunk directly before the first `IDAT`. Keep every other chunk as it is and in order.
4. End the file at `IEND`. Drop any bytes after it.

This writer throws a `TypeError` if the drawing is invalid or the picture isn't a whole PNG, and a `RangeError` if the JSON is over the byte limit.

A client must not write to a file whose result was `newer`.

## Rendering

How a drawing looks, so that every client draws it alike. This changes no file: a reader accepts the same drawings whatever it makes of this section, and nothing here is checked. The code is `ink/src/geometry.ts` and `ink/src/render.ts`.

**Width.** The width at a point depends on the tool, with pressure `p` (0 to 255) and `tilt` (0 to 90):

| Tool | Width at a point |
|---|---|
| `pen` | `width × (0.35 + 0.65 × p / 255)` |
| `pencil` | `width × 0.6 × (1 + tilt / 90)` |
| `shade` | `width × (1 + tilt / 90)` |

**Curve.** The points are as the device reported them, so they are joined by a curve, not by straight lines: a centripetal Catmull-Rom spline through every point. Beyond each end, the spline uses the second point mirrored in the first, and the last but one mirrored in the last. The width changes evenly along the spline's parameter from one point to the next. Points in the same place as the one before count as one point, with the greatest of their widths. Ends and joins are round, and a stroke of one point is a disc.

What is drawn stays within a tenth of a unit of the spline. Choose the number of straight pieces by how far each segment can bend, not by its length: a valid drawing can hold thousands of segments as long as the page, and pieces of a fixed length would exhaust memory. `centreLine` cuts a segment into `⌈√(1.5 × leg)⌉` pieces, equal in the spline's parameter, where `leg` is the longest side of the segment's Bézier control polygon in tenths of a unit. A stroke that would take over 500,000 pieces gets proportionally fewer; no drawing that the engine edits has one.

The format has no mark for a corner. A client that draws a shape with straight sides stores extra points on them, close to each corner, so that the curve keeps to the sides.

**Opacity.** Each stroke is one filled shape at `opacity / 100`, so it is even where it crosses itself, and a second stroke over it darkens it. A pencil stroke is filled at `opacity / 100 × (0.55 + 0.45 × mean / 255)`, where `mean` is the mean pressure of its points or, if it has a `group`, of the points of every `pencil` stroke in that group. There is no random texture.

**Groups.** `shade` strokes with the same `group`, `colour` and `opacity` are filled together as one shape: one path with every member's outline in it, filled once by the non-zero rule, in the place of the first member in drawing order. So shading that was cut by an eraser is as even as before, however its pieces overlap. The outlines must all wind the same way, or they would cancel out where they overlap. `pen` and `pencil` strokes are always filled one by one.

**Order.** Paper, then every `shade` stroke, then every `pen` and `pencil` stroke. Within each group, strokes are in drawing order.

**Paper.** Opaque `#ffffff`, with any marks in `#c9d4e3`:

| Paper | Marks |
|---|---|
| `plain` | None |
| `ruled` | Horizontal lines, 1 unit wide, every 40 units from y = 80 |
| `grid` | Horizontal and vertical lines, 1 unit wide, every 40 units |
| `dots` | Dots of radius 1.2 units, every 40 units both ways |

Grid lines and dots start 40 units in from the left and top. There are none on the edges of the page.

**The picture in the file.** It shows the ink and a margin of 24 units on every side, as far as the page goes. An empty drawing shows the top 300 units of the page. It is made at 2 pixels a unit. If the whole file would be over 2,500,000 bytes, it is made again at 0.8 times the scale until it fits, but never below 0.5 pixels a unit. A drawing that doesn't fit even then isn't saved. The ink chunk is the same at every scale.

## Fixtures

[`ink-fixture/cases.json`](ink-fixture/cases.json) lists each sample file with the result it must give (`expect`), the number of strokes and points where that matters, and why it is there. The web suite runs them in `ink/src/fixture.test.ts`, and with the compression the web client really uses in `src/lib/utils/inkCodec.test.ts`. The iOS suite puts them through the drawing page the app ships, in `InkFixtureTests.swift`. Their pictures are a single white pixel, not a rendering of the strokes.

To change them, edit `ink/scripts/make-fixtures.mjs`, run it from the repository root and commit what it writes:

```bash
node ink/scripts/make-fixtures.mjs
```

The script doesn't use the code in `ink/src`, so the files check that code independently. The same version of Node always writes the same bytes. Another version may compress differently, which changes the bytes but not what the files mean.

`docs/ink-fixture/**` is in the path filter of `ios-tests.yml`. The web workflow runs on every pull request.
