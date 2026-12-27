# ink

The drawing file format: a PNG that carries its pen strokes in a private chunk.
This directory reads, writes and checks that chunk. It draws nothing.

- `src/format.ts`: the types, the limits and `validateDrawing`
- `src/png.ts`: `readInk` and `writeInk`
- `src/index.ts`: what other code may import

The web client imports it from `src/lib/utils/inkCodec.ts`. The drawing page the
iOS app will show in a web view is to be built from it too, by `webview-bundles/`.

**It has no dependencies.** Nothing here may import from `node_modules`, from
`src/` or from the DOM: the `webview-bundles` build installs only its own
packages, so any other import would fail there. Compression is passed in as an
`InkCodec`. Tests, and the helpers in `src/testPng.ts`, may use Vitest and Node's
own modules.

**If you change a stroke's `pts`, drop its unknown fields.** Splitting, moving,
resizing and straightening all count. A later client may keep a list with an entry
for each point, which would no longer match. Give every piece of a split stroke a
new id. Unknown fields on the drawing, the page and untouched strokes are kept.
See [docs/ink-format.md](../docs/ink-format.md#compatibility).

The tests run with the web client's: `npx vitest run ink` from the repository root.
