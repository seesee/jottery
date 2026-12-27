# Ink drawings: design

Status: draft for the owner's approval. Nothing here is built.

## Intent

Jottery gets a drawing surface for pen input: one ink mode that serves both handwritten notes and freehand illustration. The owner wants to use an Apple Pencil on their iPhone Duo now, and an S Pen on a Galaxy S23 later. Drawings are created and edited on web and iOS, and viewed in the TUI the way images are.

## Goals

- One ink mode: pen, pencil, shading (the highlighter, refined), eraser, lasso, a few basic shapes.
- A drawing can sit inside a text note like an image, or be a note of its own ("Drawing" note type). Both are the same mechanism: an editable attachment.
- One canvas implementation, shared by the web client and iOS, and usable unchanged by Android later.
- The TUI, and any released client that has never heard of drawings, shows a drawing as an ordinary image.
- No change to the sync protocol, the server, or any encrypted, hashed or wire format.

## Non-goals

- Handwriting recognition, or searching the ink. A drawing is found by the note's text, tags and title.
- Text boxes, layers, fills, placing images on the canvas.
- An infinite canvas.
- Android. It stays parked; the design only avoids ruling it out.
- PencilKit, or any second renderer.
- Merging two devices' strokes into one drawing (the format is ready for it; see Conflicts).
- Export to SVG or PDF.
- Pruning version history (see Storage).

## Anti-goals

The feature has failed, even if it works, if any of these is true:

- The server receives anything it didn't before, or a protocol field changes.
- Ink is lost in a conflict, a restore, an export and import round trip, or a half-finished save.
- A released client shows a drawing as a broken file.
- A drawing looks different on web and iOS.

## Constraints

- CLAUDE.md rules apply: British English, no native browser controls, every new string in every locale file of its component, tests don't sleep.
- The server is untrusted, and so is any imported file: everything read from a drawing is validated.
- The default per-push upload limit on the server is 5 MB per user (`server/src/config.rs:190`). A blob is base64 inside JSON and then base64 again for the push, so a file over about 2.8 MB can't sync on a default server. **A drawing blob must stay under 2.5 MB.**
- `ios-native/…/project.pbxproj` may only be edited with the owner's permission. A new bundled page needs three entries there (see iOS). **This needs the owner's go-ahead.**

## What was tested

A throwaway spike (branch `spike/ink-canvas`, not for merging) ran a bare Pointer Events canvas in a `WKWebView` on the owner's Duo with their Pencil.

- The owner's verdict: "very smooth and fast", pressure and tilt reported, no visible lag with prediction on or off.
- The web view delivers about 70 points a second, one per event; `getCoalescedEvents` isn't available there. The Pencil samples at about 240. The canvas must therefore smooth strokes into curves, not join points with straight lines.
- If fast small writing still looks angular after smoothing, a native iOS layer can capture touches at full rate and feed the same canvas. That changes neither the format nor the engine. It is not in scope; it is the named fallback.

## Approaches

**How the pen is captured.**

| | Shared web canvas (chosen) | PencilKit on iOS | Native capture, own renderer |
|---|---|---|---|
| Code | One engine for web, iOS, later Android | One canvas per platform | One renderer per platform |
| Feel | Tested: good | Best available | Best available |
| Same look everywhere | Yes | No: Apple's ink can't be reproduced on web | Only with great care |
| S Pen later | Mostly done | A third implementation | A third implementation |

The owner chose the shared canvas after the spike.

**Where a drawing lives.** Its own note only; inside a text note only; or both from one mechanism, an editable attachment. The owner chose both.

**What the file is.** This is the author's call, and it differs from the SVG first suggested to the owner, because of what the code does today:

| | PNG carrying its ink (chosen) | SVG with pen data | Ink file plus a PNG preview |
|---|---|---|---|
| TUI | Works today, unchanged (chafa or system viewer) | Refused: the TUI deliberately won't open SVG (`tui/src/ui/operations/attachments.rs:174-182`, with a test) | Works for the preview |
| Released clients | An ordinary image | Web rasterises it, iOS passes it through, no thumbnails | Two attachments, one unknown |
| Thumbnails, previews, print | Existing image paths | SVG is excluded from web thumbnails | Existing paths for the preview |
| Risk | Something outside Jottery re-encodes the PNG and drops the ink: it degrades to a plain image | SVG is an active format | The pair can come apart |

A drawing is one PNG file: the picture every client can show, plus a private chunk holding the strokes. The strokes are the truth; the pixels are a rendering of them.

## The drawing file

- **Mime type** `image/png`. **Filename** ends `.ink.png` (for example `Drawing 2026-12-26.ink.png`). The filename is a hint for showing an "edit" control without decrypting the blob; the chunk is what makes a file a drawing. A `.ink.png` without a valid chunk is a plain image.
- **Ink chunk.** One private, ancillary, unsafe-to-copy PNG chunk named `joIK`, placed before `IDAT`. Unsafe-to-copy is deliberate: an image editor that changes the pixels should drop the ink, not keep stale ink.
- **Payload.** One byte holding the format version, then deflate-compressed UTF-8 JSON (the byte was added while building, so a reader can recognise a newer drawing without inflating it; `docs/ink-format.md` is the reference):
  - `v`: format version, an integer, starting at 1.
  - `page`: `{ w, h, paper }`. Units are abstract; `w` is 1000. `paper` is `plain`, `ruled`, `grid` or `dots`.
  - `strokes`: in drawing order. Each has `id` (UUID v4), `tool` (`pen`, `pencil`, `shade`), `colour` (`#rrggbb`), `width`, `opacity`, and its points as x, y, pressure and tilt, quantised to integers.
  - `parent`: the attachment id this drawing was edited from, or null. This is what a later stroke merge needs.
  - Shapes and straightened lines are strokes like any other. The eraser removes or splits strokes; it leaves no record of its own.
- **Compatibility.** A client keeps fields it doesn't recognise when it saves. A client that meets a higher `v` than it knows shows the picture and doesn't offer editing.
- **Validation.** Hard limits on decompressed size, stroke count, points per stroke and coordinate range; colours must match the pattern; anything outside means "not a drawing", shown as a plain image. Nothing from the payload reaches HTML or is evaluated.
- **Pixels.** Opaque paper, cropped to the ink with a margin, 2 pixels per unit. If the file would pass 2.5 MB, the engine lowers the pixel scale until it fits; the ink is unaffected. Paper is opaque so the picture reads the same in dark mode, in chafa and in print.
- **Contract.** `docs/ink-format.md` describes the format. `docs/ink-fixture/` holds sample files (a valid drawing, one with unknown fields, one with a higher version, several malformed) and the expected result for each. Web's and iOS's suites run them. Encoding the point arrays compactly is left to the builder, within this contract.

## Pages

A page is a fixed 1000 × 1414 units (A-series proportions). There is no growing canvas: a PNG can't grow without limit under the 2.5 MB budget, and rewriting one ever-longer file on each save would bloat history.

- A drawing inserted in a text note is one page, shown cropped to its ink.
- A Drawing note is a stack of pages, each its own attachment. Writing off the bottom of one continues on the next; "add page" appends one. Saving rewrites only the pages that changed.

## The ink mode

- **Pen**: width follows pressure. **Pencil**: thinner, textured by pressure, tilt widens it.
- **Shade** (the refined highlighter; the owner asked for this):
  - width and opacity each have presets and a slider; any colour;
  - one stroke is even however it crosses itself, and going over an area again darkens it;
  - tilting the pen widens the stroke;
  - shading is drawn beneath pen and pencil strokes, whatever order they were made in.
- **Eraser**: by stroke, and by area (splits strokes).
- **Lasso**: select strokes to move, resize, recolour, duplicate or delete.
- **Shapes**: line, arrow, rectangle, ellipse. **Hold to straighten**: pause at the end of a rough line, rectangle or ellipse and it snaps clean.
- **Undo and redo**, unlimited within an editing session.
- **Paper**: plain, ruled, grid, dots.
- **Input**:
  - a pen draws; fingers scroll and pinch to zoom; a resting palm does nothing;
  - a mouse draws; wheel and trackpad scroll and zoom;
  - on a touch screen with no pen, a "draw with finger" toggle makes one finger draw and two scroll;
  - a pen's eraser end or barrel button, where the browser reports one, erases.
- Colours come from a small fixed ink palette plus a custom colour. The note colour palette is not involved.

## How a drawing is saved

Attachment blobs are never changed in place. Saving an edited drawing:

1. writes a new blob with a new attachment id, its `parent` set to the old id;
2. in **one write**, replaces the old id with the new one in the note's attachment list and in the note's text, and recomputes the content hash.

To sync, that is an ordinary note edit: the hash chain detects conflicts, `attachmentsAuthoritative` removes the old reference, and the server keeps the old blob for as long as a stored version of the note points at it.

**The previous drawing is always recoverable.** On every client, the swap snapshots a version of the note as it was before the swap, in the same write, unless a version with that content already exists. This holds with sync off and across several saves made offline. It is a requirement, not a side effect of each client's present snapshot timing: iOS today snapshots only after an accepted push, which is not enough.

Saves happen when the canvas closes, when the app is backgrounded or locks, and when a Drawing note moves to another page; not per stroke. Closing a canvas with no change writes nothing.

## The Drawing note type

- `syntaxLanguage` is `drawing`. The note's content is its pages' reference lines, one per line, in the existing inline syntax: `![label](attachment:<uuid>)`. Keeping the ids in the text is what makes each save a content change, so every client snapshots a version.
- It is offered as "New drawing" beside "New note", and in the type picker. It is always available: it doesn't depend on the user's enabled syntax languages.
- Opening one shows the canvas with its pages. Tags, colour, pin, archive, lock and history work as for any note. A locked note's drawing is view-only.
- A released client shows it as a plain-text note of image lines, with the pages in its attachment list.

## Titles

A drawing note would otherwise be titled with its raw reference line. The shared title rule gains one case, in `docs/note-title-fixture.json` and in all three clients together:

- A first line that is nothing but one inline image or attachment reference gives its label as the title.

So the label of a Drawing note's first page is its name, and renaming the drawing edits that label. A `t:` tag still overrides. This also improves ordinary notes that begin with an image.

## Storage

- History keeps every saved revision of a page for as long as the note has versions, and no client or server prunes versions today. iOS also snapshots after every accepted push. With saves on close and per-page blobs this is bounded by editing sessions, not strokes, but a much-edited drawing will grow.
- This design doesn't add pruning. **Open for the owner:** accept that for now and watch real sizes, or make version pruning a follow-up project. It affects every client and the server, so it doesn't belong inside this one.
- A version's drawing that isn't on the device is fetched from the server when the version is restored (`GET /sync/attachments/:id`, which exists for this). One that never reached the server (two saves between syncs, on another device) can't be restored here. Restoring it must say so plainly and change nothing.
- **A page whose picture hasn't arrived yet.** Because blobs can follow their note (prerequisite 7), a device can hold a page reference before its blob. It shows a "not yet synced" placeholder, never an empty canvas, and the page can't be edited until the blob arrives. Saving over a page that was never loaded must be impossible.

## Conflicts

Two devices edit the same drawing between syncs: the push is rejected as today, and each side's text names a different attachment.

- **This design:** no ink is lost. Where both devices changed the same page, the resolution keeps both versions of that page, the local one first. The user deletes the one they don't want.
- **The rule, the same on web and iOS.** Reference lines are merged line by line, three ways, against the common ancestor the server returns with the rejection:
  - a page changed, added or removed on one side only takes that side's result, so a page replaced on one device is not duplicated and a page deleted on one device stays deleted;
  - a page changed on both sides keeps both sides' lines, local first, in that page's position;
  - with no ancestor, the result is the local lines followed by any server lines not among them. Superseded pages can reappear in that case; nothing is lost.
  - The merged note's attachment list is exactly the pages its text names, plus any non-drawing attachments from both sides.
  - The same rule applies to a drawing's reference line inside a text note.
- **Where it is offered.**
  - Web: Merge does this. Keep Mine and Keep Server keep one side's text as they do today.
  - iOS: Keep Local and Keep Server stay as they are; a conflict on a note containing drawings also offers "keep both drawings", which does this.
  - TUI: unchanged; its choices keep one side or copy the note.
- `parent` is not used by this rule; the ancestor comes from the server.
- **Later:** merge strokes, using `parent` to find the common ancestor and the stroke ids to combine. Out of scope here.

## Prerequisites: existing faults this design depends on

These are faults in today's code that editable attachments would turn into lost drawings. They ship first, each with a failing test, and are worth having on their own.

1. **iOS: attachment changes don't advance the content hash** (`NoteRepository.swift:527-554`). A swap must be one write of list, text and hash. Add a single replace operation; the canvas uses nothing else.
2. **iOS: removing an attachment deletes its blob even when a version still references it** (`AppState.swift:1625`).
3. **iOS: restoring a version restores the text but not the attachment list** (`AppState.swift:1753-1787`).
4. **Web: Keep Both copies the blobs to new ids but leaves the old ids in the copied text** (`conflictService.ts:327-341`).
5. **JSON export carries no attachment id, so inline references die on import** (all three clients). Add an optional `id` to each exported attachment; importers that assign new ids rewrite the references in the text. Additive: an old importer ignores the field.
6. **Web: the open editor holds its own attachment list.** A save from the canvas goes through the editor's state, never round it, or the next autosave puts the old list back.
7. **A note whose unsent blobs exceed the push limit never syncs** (web and iOS send a note with all its blobs in one request, and retry a 413 unchanged; the TUI's push path is to be checked and fixed if it does the same). A few pages drawn offline would hit this. The protocol already allows the fix: push the note, then its blobs in later pushes that each fit (`{ notes: [], attachments: [...], versions: [] }`, as repair pushes do). Blobs can't go first: the server ignores a blob nothing references. Clients budget against the real encoded size, both base64 layers.

## Web

- The engine is framework-free TypeScript with no DOM assumptions beyond a canvas and pointer events. **One copy of the source**, used by the web client and by the iOS page. Where it lives is the builder's call (a new top-level directory both builds import is the obvious one); copying it is not allowed.
- Text notes: an "insert drawing" control in the editor toolbar. In the Markdown preview and WYSIWYG, a drawing shows as its image with an edit control; the raw editor shows the reference line, as for images.
- Drawing notes: the canvas replaces the editor, chosen in `EditorContent.svelte` beside the outliner.
- The canvas opens as a full-window surface on small screens and in the editor pane on large ones.
- No new dependency is expected. If the builder wants one for stroke smoothing or outlines, it must be small, MIT-compatible and pinned.

## iOS

- A new page, `draw.html`, built by `webview-bundles/` from the shared engine, loaded like the outliner. Its `dist` file is committed and Xcode must copy it: three explicit `project.pbxproj` entries (**needs the owner's permission**).
- Bridge additions: Swift sends the page's drawing bytes in and receives the saved PNG out; the page asks to close. The page's content security policy stays `default-src 'none'`; it reads bytes, not image URLs.
- Swift owns storage: it performs the replace operation from prerequisite 1, and shows drawings in previews and attachment lists through the existing image paths.
- The canvas is presented full screen; edge swipes and the system text-selection and Scribble behaviours must not interfere with drawing.
- Pencil double-tap and squeeze switch between the current tool and the eraser, through `UIPencilInteraction` and the bridge. This is the last item and can be dropped without affecting the rest.

## TUI

- Views drawings through its existing image path, unchanged.
- Gains the title rule and the export `id`.
- Shows a Drawing note's type by name. The note is still editable as text in `$EDITOR`, as an outliner note is.

## Order of work

1. Prerequisites 1 to 7.
2. The format, fixtures and engine, with the web canvas for a single drawing in a text note.
3. Drawing notes and pages on web; the title rule on all clients.
4. iOS: the page, the bridge, both kinds of drawing.
5. Conflict behaviour, documentation and the parity matrix (`docs/ARCHITECTURE.md`, `README.md`, `CLAUDE.md`, `TESTING.md`).
6. Pencil double-tap and squeeze.

Each step is its own pull request and leaves `main` releasable. A drawing made in step 2 must still open after step 6.

## Testing

- Engine: unit tests for encode and decode against the fixtures, validation limits, erasing and splitting, lasso transforms, straightening, undo, and the size cap.
- Each prerequisite: a test that fails first.
- Web: Playwright for insert, edit, save, reopen, and a Drawing note with two pages.
- iOS: the replace operation, restore with attachments, and the bridge round trip. Pen feel is checked by the owner on the Duo.
- Sync: an edited drawing pushes and pulls between two clients; the replaced reference goes; a version restore brings the old drawing back.
- Title fixture cases run in all three suites.

## Left to the builder

- The compact point encoding, and the smoothing and outline algorithm.
- Where the shared engine lives and how the two builds import it.
- Toolbar layout, icons and the exact presets for widths and opacities, following each client's existing style.
- The exact validation limits, provided a full page of dense handwriting fits comfortably.
- The wording of new strings.

## Decisions for the owner

1. Permission to add `draw.html` to `project.pbxproj`.
2. Storage: accept unpruned drawing history for now, or plan pruning as a follow-up.
3. The calls made by the author that differ from what was first proposed in conversation: PNG carrying its ink in place of SVG; fixed pages in place of a page that grows; conflicts keep both versions of a page in place of merging strokes.

## Settled after review

A reviewer read this as a builder would. Its three questions were settled by the author, and are marked here so the owner can check them:

- A note with more unsent blobs than one push allows is sent in pieces (prerequisite 7), with a placeholder for a page whose picture hasn't arrived.
- "Keep both" is a three-way merge of page lines against the server's common ancestor (Conflicts).
- The previous drawing is recoverable after every save on every client, by a version written with the swap (How a drawing is saved). This adds to history growth, which is decision 2.
