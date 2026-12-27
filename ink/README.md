# ink

Pen drawings: the file format, which is a PNG that carries its pen strokes in a
private chunk, the engine that edits, draws and saves one, and in `src/ui/` the
canvas and toolbar that show it.

- `src/index.ts`: what other code may import
- `src/format.ts`: the types, the limits and `validateDrawing`
- `src/png.ts`: `readInk` and `writeInk`
- `src/session.ts`: `openSession`, the operations on a drawing, with undo
- `src/hit.ts`: finding strokes near a point or inside a lasso
- `src/geometry.ts`: a stroke's curve and outline, shapes, and straightening
- `src/render.ts`: drawing the paper and the strokes on a 2D context
- `src/export.ts`: `exportDrawing`, the PNG to save, small enough to sync
- `src/input.ts`: `openInput`, from pointer events to strokes, pan and zoom
- `src/ui/index.ts`: `mountSurface` and `mountToolbar`, apart from the engine as they
  need a page; `src/ui/ink.css` is their looks, and the host loads it
- `src/points.ts`: what these share about points; not exported
- `src/testPng.ts`, `src/testSession.ts`, `src/fakeContext.ts`: for tests only

The web client imports the format from `src/lib/utils/inkCodec.ts`. The drawing page the
iOS app will show in a web view is to be built from it too, by `webview-bundles/`.

**It has no dependencies.** Nothing here may import from `node_modules` or from
`src/`: the `webview-bundles` build installs only its own packages, so any other
import would fail there. Only `src/ui/` uses the DOM, through the host element it is
given. Compression is passed in as an `InkCodec`, the canvas as a `Context2D` or a
`Rasterise`, ids as a function, and time with each pointer event, or as a `Clock` in
`src/ui/`. Nothing reads a clock of its own or uses chance, so the same input gives
the same drawing everywhere. Tests and their helpers may use Vitest and Node's own
modules.

**Strokes and drawings are never changed, only replaced.** Undo steps share them,
and `hit.ts` and `session.ts` remember what they measured of each. Treat whatever
`drawing()` returns as read only.

**If you change a stroke's `pts`, drop its unknown fields.** Splitting, moving,
resizing and straightening all count. A later client may keep a list with an entry
for each point, which would no longer match. Give every piece of a split stroke a
new id, and all of them one `group`: the original's, or a new one if it had none.
Shading with the same group is filled as one shape, so give `renderStrokes` every
stroke of a group at once. Unknown fields on the drawing, the page and untouched strokes are kept.
See [docs/ink-format.md](../docs/ink-format.md#compatibility).

## Using the engine

`openSession(drawing, newId)` holds the drawing, and `openInput(session, view,
canvas, onChange, onRefused)` changes it. A user interface has to:

- pass on every pointer event with its `timeStamp`, and draw again in the next
  animation frame after `onChange`. `state.preview` is worked out when it is
  read, so read it once a frame;
- call `move` again with the last pointer once `HOLD_TO_STRAIGHTEN_MS` have
  passed without an event. A pointer held still sends none, and the engine has no
  timer, so otherwise the shape snaps only when the pointer lifts;
- call `resize()` when the canvas gets another size;
- give each `renderStrokes` call every stroke, with a `clip` box: it passes over what
  can't be seen, and needs every group whole;
- refuse to open a drawing whose `renderCost` is over `MOST_RENDER_COST`, and show its
  pixels. The session refuses changes that would pass it, as it does for the limits;
- draw again by itself after `session.undo()`, `redo()` or `setPaper()`. `onChange`
  reports only what came through the input. While a pointer is down, `undo` and
  `redo` may do nothing;
- keep finished strokes on canvases of their own, one for shade and one above it
  for pen and pencil, and draw only `state.preview` each frame. Drawing thousands
  of strokes takes tens of milliseconds;
- tell the user when `state.refusal` is set: what they just did had no effect, as the
  drawing is full or it would have left the page. `onRefused` is called for the
  first of these. After calling the session itself, look at
  `session.refusedByLimit`;
- call `reset()` before saving when the app is locked or goes to the background, or
  when the pointers may have been lost: it keeps the stroke being drawn;
- set `parent` on the drawing it passes to `exportDrawing`, and catch
  `DrawingTooLargeError`.

Coordinates are in tenths of a unit, as in the file. Only `View`, `Box` and
`InkPointer` differ: they say so where they are defined.

## Using the canvas and toolbar

`mountSurface(host, options)` does all of the above but the saving, and
`mountToolbar(host, surface, options)` adds the controls. The host:

- loads `src/ui/ink.css`, gives the canvas's element a size and no padding, and calls
  `layout()` when that changes, as a `ResizeObserver` tells it. After mounting both,
  call `layout()` and then `input.fit()`: the toolbar has just taken some of the room;
- calls the toolbar's `refresh()` from the surface's `onChange`, also so that it
  notices another width, and gives it every word in `labels`. The toolbar is two rows,
  or one where its host is under 640 pixels wide, whatever the tool. Under 360, redo is
  with paper and zoom behind the "more" button;
- names the canvas for screen readers, with the surface's `label`;
- may call `handleInkKey(event, surface, toolbar)` from a `keydown` listener on a
  dialog around both, for keys pressed while the focus is on neither;
- with more than one page, may leave out Done and Cancel with the toolbar's
  `hideDoneCancel`, and go to the next page when the surface's `onOverflow` says that the
  writing went on below this one. For another page, mount both again;
- calls `finish()` before it reads `session.drawing()` to save, and `destroy()` on both
  when it closes;
- puts the class `ink-theme-by-class` on an element around both if its theme is a
  setting of its own, with `.dark` around that when it is dark. Otherwise the
  system's setting decides.

## Tests

The tests run with the web client's: `npx vitest run ink` from the repository root.
