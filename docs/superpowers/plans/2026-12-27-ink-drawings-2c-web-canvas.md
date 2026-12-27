# Ink drawings 2C: the canvas, and a drawing inside a text note on web — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On the web client, insert a drawing into a text note, draw on it, save it, and edit it again later; with the canvas and toolbar built once, in `ink/`, for iOS to reuse.

**Architecture:** `ink/src/ui/` holds the framework-free canvas surface and toolbar: plain DOM built inside a host element the caller supplies, strings supplied by the caller, styles in one CSS file the host build imports. The web client wraps it in a Svelte modal, loads and saves through a small `inkService`, and saves by `noteService.replaceAttachment` (plan 2A) through the open editor's state. Before any of that, ordinary saves are made safe against undoing a swap.

**Tech Stack:** TypeScript, Svelte 5 (components here use Svelte 4 syntax), Vitest (happy-dom: no real canvas), Playwright (Chromium).

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md` (sections "The ink mode", "How a drawing is saved", "Storage", "Web", prerequisite 6). Engine: plan 2B and `ink/README.md`. Format: `docs/ink-format.md`.

## Global Constraints

- No change to the server, the sync protocol, or any stored or wire format. `docs/ink-format.md` changes only if a rendering rule changes, and then code, document and fixtures together.
- `ink/src/*.ts` (the engine) still uses no DOM globals. `ink/src/ui/*.ts` may use DOM types and the elements it is given or creates through `host.ownerDocument`; it never reads `window`/`document` globals directly (so it can be tested and embedded), takes timers and animation frames from an injected `Clock`, imports nothing from `node_modules` or `src/`, and contains no user-facing string literals.
- Web UI rules (CLAUDE.md): no `alert`/`confirm`/`prompt`; no unstyled native file, select or colour controls (`<input type="color">` is not used; colours are swatches plus a hex text field); visual feedback through the UI; British English; every new string in all 15 `src/locales/` files, translated (a value identical to en-GB fails `locales.test.ts` except in en-US).
- Icons are inline SVG. No new dependency.
- Tests must not sleep or use the wall clock. Playwright tests wait on conditions.
- A drawing is saved only by `noteService.replaceAttachment`; attachment blobs are never changed in place. Closing a canvas with no change writes nothing.
- A drawing that reads as `newer`, sits on a locked or archived note, or whose blob isn't on this device is never opened for editing. Saving over a page that was never loaded must be impossible.
- Accessibility: every control is a `<button>` or labelled input with an accessible name, `aria-pressed` on toggles, visible focus, reachable by keyboard; the modal traps focus and closes on Escape (after saving).
- Android untouched; `project.pbxproj` and `webview-bundles/` untouched (iOS is plan 4).
- Commit after each task with `BEADS_SYNC_BRANCH=track git commit`; stage by path.

## Review Focus

1. An autosave or a save from a stale in-memory copy overlapping a canvas save: the new drawing's reference, text and blob survive (the reviewer of 2B confirmed by probe that today the new blob is deleted).
2. The app locks, the tab is hidden, or the note is switched while the canvas is open with unsaved strokes, including mid-stroke: the strokes are saved, or the user is told plainly; never silently dropped.
3. A save that fails (drawing too large, storage error, note changed underneath, note became read-only): the canvas stays open with its strokes, the message says what happened, and the note is unchanged.
4. Two drawings in one note, and the same drawing referenced twice in the text: editing one changes only it, and every reference to it follows.
5. A `.ink.png` attachment that isn't a drawing (no chunk, malformed, or `newer`): shown as a plain image with no edit control, or with "made by a newer version" for `newer`; never an empty canvas.

---

### Task 1: An ordinary save can't undo a swap (`jottery-8xqy`)

**Files:**
- Modify: `src/lib/services/noteService.ts` (`updateNote`), `src/lib/services/syncService.ts` (the two store refreshes after a sync, ~:455-490), `src/lib/stores/storeHelpers.ts` if a guarded store update belongs there
- Test: `src/lib/services/noteService.test.ts`, `src/lib/services/syncService.protocol.test.ts`

**Interfaces:**
- `noteService.updateNote(id, updates, basedOn?: { contentHash?: string; attachmentIds: string[] })`: the write is a compare-and-write in one transaction (reuse `writeTogether`/`replaceIfUnchanged` from 2A/2B). When `basedOn` is given and the stored note's attachment ids or hash differ from it, **attachment changes in the stored note win**: the update's `content` is applied with any attachment id the stored note has replaced rewritten to its replacement where that can be told from the stored note's history of the swap, and otherwise the call throws `NoteChangedError` and writes nothing. It never deletes a blob the stored note lists. Without `basedOn` the behaviour is as today, except that the read and write share a transaction and the encrypted content is prepared before it.
- The editor passes `basedOn` from the note it loaded (Task 6 wires it; this task adds the parameter and its tests).
- After a sync, the in-memory list must not be replaced by a copy older than storage: build the list, then, in the same tick as `notes.set`, drop any note whose stored `modifiedAt`/`contentHash` changed while the list was being decrypted and re-read just those (or re-read once more if any changed). Test by landing a swap during the decryption.

- [ ] **Step 1: Write the failing tests:** `a save based on the note before a swap does not put the old attachment back` (Review Focus 1: load note → `replaceAttachment` → `updateNote(id, { content: old text + typing, attachments: old list }, basedOn)` → rejects with `NoteChangedError`; note lists the new id; new blob stored); `a save with no attachment change still goes through after a swap when based on the current note`; `the list refreshed after a sync never holds a note older than storage` (swap during `getNotesForList`).
- [ ] **Step 2: Run** `npx vitest run src/lib/services/noteService.test.ts src/lib/services/syncService.protocol.test.ts` — Expected: the new tests FAIL (the old id is back; the blob is gone).
- [ ] **Step 3: Implement.** Keep it to refusing (`NoteChangedError`); don't attempt to merge text.
- [ ] **Step 4: Run** `npx vitest run src` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `fix(web): a save based on an older copy of a note can't undo an attachment swap`.

### Task 2: What the engine still owes the canvas

**Files:**
- Modify: `ink/src/input.ts`, `ink/src/render.ts`, `ink/src/index.ts`, `ink/README.md`, `docs/ink-format.md` only if a rendering rule changes (clipping is a screen matter, not a file rule)
- Test: `ink/src/input.test.ts`, `ink/src/render.test.ts`

**Interfaces (Produces):**

```ts
// input.ts additions to Input
resize(canvas: { width: number; height: number }): void;        // keeps the page point at the canvas centre
fit(): void;                                                     // fit page width, top of page
zoomAt(x: number, y: number, factor: number): void;              // same clamps as pinch
setSelection(ids: string[]): void;  clearSelection(): void;
selectionBox(): Box | null;                                      // units, from strokeBounds
resizeSelection(anchorX: number, anchorY: number, factor: number): boolean; // about a corner; one undo step per drag via begin/commit
// state additions
state.eraserPath: number[];        // device px, while area-erasing, for a live preview
state.refusal: 'limit' | 'page-edge' | null;   // last refusal, cleared by the next successful change

// render.ts
export function renderStrokes(ctx: Context2D, strokes: Stroke[], view: View, clip?: Box): void; // clip in units: strokes whose bounds miss it are skipped
export function groupsOf(strokes: Stroke[]): Stroke[][];   // members that must be drawn in one renderStrokes call, in layer order
// Context2D gains: rect(x, y, w, h): void; clip(): void;
export function clipToPage(ctx: Context2D, view: View): void;   // call inside save()/restore()
```

- [ ] **Step 1: Write the failing tests** for each: `resize` keeps the centre point and the clamps; `fit`; `zoomAt` clamps; selection set/clear/box; `resizeSelection` is one undo step and refuses at the page edge with `state.refusal === 'page-edge'`; `eraserPath` fills during an area erase and empties on up and cancel; `renderStrokes` with `clip` skips strokes outside and still draws a whole group when any member is inside; `groupsOf` keeps shade groups together.
- [ ] **Step 2: Run** `npx vitest run ink` — Expected: the new tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run ink` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(ink): view, selection and clipping controls for the canvas`.

### Task 3: The canvas surface

**Files:**
- Create: `ink/src/ui/surface.ts`, `ink/src/ui/clock.ts`, `ink/src/ui/ink.css`
- Test: `ink/src/ui/surface.test.ts` (happy-dom, with `fakeContext` and a manual `Clock`)

**Interfaces (Produces):**

```ts
export interface Clock {
  now(): number;
  frame(run: () => void): number;  cancelFrame(id: number): void;
  timeout(run: () => void, ms: number): number;  cancelTimeout(id: number): void;
}
export function browserClock(view: Window): Clock;
export interface SurfaceOptions {
  drawing: Drawing;
  newId: () => string;
  clock: Clock;
  context?: (canvas: HTMLCanvasElement) => Context2D | null;   // tests inject the fake; default getContext('2d')
  pixelRatio?: number;                                          // default host window's devicePixelRatio, capped at 3
  readOnly?: boolean;                                           // view only: pan and zoom, no drawing
  onChange(): void;                                             // dirty, undo/redo availability, tool, selection or refusal changed
}
export interface Surface {
  readonly session: Session;  readonly input: Input;
  layout(): void;                // host resized
  finish(): void;                // input.reset(); call before reading the drawing to save
  destroy(): void;               // listeners, frames and timers released
}
export function mountSurface(host: HTMLElement, options: SurfaceOptions): Surface;
```

Rules:
- Two stacked canvases inside `host`: one for paper and finished strokes (redrawn only when the drawing or view changes, clipped to the page), one on top for the stroke in progress, lasso path, eraser path and selection box (redrawn each frame while a gesture is active). Each `renderStrokes` call gets whole groups (`groupsOf`).
- Pointer Events on the top canvas with `touch-action: none`, pointer capture, `getCoalescedEvents()` where the browser has it (each coalesced event becomes a `move`), `contextmenu` suppressed, `wheel` → `input.wheel` (ctrl/meta = zoom). Events become `InkPointer`s in canvas pixels, `time` from the event's `timeStamp`.
- Hold to straighten: while a drawing gesture is active and no `move` has arrived for `HOLD_TO_STRAIGHTEN_MS`, the surface repeats the last `move` with the same `buttons` and `time + HOLD_TO_STRAIGHTEN_MS` (the engine has no timer).
- Frames are requested only when something changed; nothing is drawn while idle. `destroy` cancels them.
- A lost pointer (`pointercancel`, `lostpointercapture`, window blur through `host.ownerDocument.defaultView`) calls `input.cancel` or `input.reset` as fits; `finish()` keeps a stroke in progress.
- The first pen pointer seen turns `fingerDraws` off.
- `readOnly`: no tool input reaches the session; pan, zoom and wheel still work.
- `ink.css` styles `.ink-surface` (and the toolbar in Task 4): the surface fills its host, the page has a soft shadow on a neutral backdrop that respects `prefers-color-scheme`, while the paper itself stays `PAPER_COLOUR`. No colours or sizes are set from TypeScript except canvas pixel sizes.

- [ ] **Step 1: Write the failing tests:** mounting creates two canvases sized `host size × pixelRatio`; a pen down-move-up through dispatched `PointerEvent`s adds one stroke and repaints the base layer once; coalesced events are all used; no frame is pending when idle; the hold timer repeats the last move with its buttons and snaps a rough line; a touch during a pen stroke adds nothing; first pen turns finger drawing off; `readOnly` adds no stroke but pans; `finish()` keeps a stroke in progress; `destroy()` leaves no listeners (dispatch after destroy changes nothing) and no pending frames or timeouts; `layout()` after a host resize keeps the page centre.
- [ ] **Step 2: Run** `npx vitest run ink/src/ui/surface.test.ts` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run ink` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(ink): the canvas surface`.

### Task 4: The toolbar

**Files:**
- Create: `ink/src/ui/toolbar.ts`, `ink/src/ui/icons.ts` (inline SVG strings, built with `createElementNS`, never `innerHTML` with outside data), `ink/src/ui/palette.ts`
- Modify: `ink/src/ui/ink.css`, `ink/src/index.ts` (export the UI from a separate entry `ink/src/ui/index.ts`; the engine entry stays DOM-free)
- Test: `ink/src/ui/toolbar.test.ts`

**Interfaces (Produces):**

```ts
export const INK_PALETTE = ['#1a1a1a', '#5b6570', '#c62828', '#ef6c00', '#f9a825', '#2e7d32', '#1565c0', '#6a1b9a'] as const;
export const WIDTH_PRESETS = { pen: [12, 24, 48], pencil: [10, 20, 40], shade: [120, 200, 320] } as const;   // tenths of a unit
export const OPACITY_PRESETS = { shade: [20, 35, 50] } as const;                                             // per cent
export const DEFAULT_STYLES: Record<'pen' | 'pencil' | 'shade', ToolStyle>;   // pen #1a1a1a 24 100; pencil #5b6570 20 80; shade #f9a825 200 35
export interface ToolbarLabels {      // every string the toolbar shows or announces; the host translates
  pen: string; pencil: string; shade: string; eraser: string; areaEraser: string; lasso: string;
  line: string; arrow: string; rectangle: string; ellipse: string; shapes: string;
  colour: string; customColour: string; width: string; opacity: string;
  paper: string; plain: string; ruled: string; grid: string; dots: string;
  undo: string; redo: string; fingerDraws: string; fit: string; zoomIn: string; zoomOut: string;
  duplicate: string; deleteSelection: string; done: string; cancel: string;
  drawingFull: string; pageEdge: string;
}
export interface ToolbarOptions { labels: ToolbarLabels; touchOnly: boolean; readOnly?: boolean; onDone(): void; onCancel(): void }
export interface Toolbar { refresh(): void; destroy(): void }
export function mountToolbar(host: HTMLElement, surface: Surface, options: ToolbarOptions): Toolbar;
```

Rules:
- One row that wraps: tools (pen, pencil, shade, eraser, area eraser, lasso, a shapes button opening a small popover with the four shapes), then the current tool's colour swatches plus a "custom" swatch opening a hex field (validated against `/^#[0-9a-f]{6}$/i`), width presets plus a slider, opacity presets plus a slider for shade, then paper, undo, redo, fit and zoom, "draw with finger" (shown only when `touchOnly` or once a touch pointer has been seen), then Done and Cancel. With a selection: recolour (the swatches act on it), duplicate, delete.
- Each tool remembers its own style. Changing a slider calls `input.setStyle`.
- `refresh()` reflects session and input state: `aria-pressed`, disabled undo/redo, and a polite live region that announces `drawingFull` or `pageEdge` when `state.refusal` is set.
- Keyboard, when focus is inside the host or surface: `Ctrl/Cmd+Z` undo, `Ctrl/Cmd+Shift+Z` and `Ctrl+Y` redo, `Delete`/`Backspace` delete selection, `Escape` clears a selection, else calls `onCancel`; single letters `P` pen, `N` pencil, `H` shade, `E` eraser, `L` lasso. Handled events are stopped from reaching the page (the editor's window-level shortcuts stay active under a modal).
- `readOnly`: only fit, zoom and Cancel (labelled by the host as "Close").
- `setPaper` is disabled while a gesture is in progress.

- [ ] **Step 1: Write the failing tests:** every control has an accessible name from `labels` and no label text is hard-coded (mount with labels of unique tokens and assert no other letters appear in the toolbar's text or `aria-label`s); choosing a tool sets `input.state.tool` and `aria-pressed`; each tool keeps its own colour and width; an invalid hex is refused with the field marked `aria-invalid`; the opacity controls show only for shade; undo/redo enable and disable; selection controls appear with a selection; keyboard shortcuts act and are stopped (a listener on `document` sees nothing); the live region announces a refusal; `readOnly` shows only fit, zoom and close; `destroy()` removes everything.
- [ ] **Step 2: Run** `npx vitest run ink/src/ui/toolbar.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run ink` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(ink): the drawing toolbar`.

### Task 5: Loading and saving drawings on web

**Files:**
- Create: `src/lib/services/inkService.ts`, `src/lib/utils/inkRaster.ts` (the browser `Rasterise`: an off-screen canvas and `toBlob('image/png')`)
- Test: `src/lib/services/inkService.test.ts`

**Interfaces (Produces):**

```ts
export type LoadedDrawing =
  | { kind: 'drawing'; drawing: Drawing }
  | { kind: 'newer' }                 // made by a newer version: show, don't edit
  | { kind: 'plain' }                 // not a drawing
  | { kind: 'missing' };              // blob not on this device yet
export async function isDrawingAttachment(attachment: Attachment): Promise<boolean>;   // decrypted filename ends .ink.png (cheap hint)
export async function loadDrawing(attachment: Attachment): Promise<LoadedDrawing>;
export async function blankDrawingFile(paper: Paper, now: Date, rasterise?: Rasterise): Promise<File>;   // "Drawing YYYY-MM-DD.ink.png", image/png
export async function saveDrawing(noteId: string, attachment: Attachment, drawing: Drawing, rasterise?: Rasterise): Promise<{ note: Note; attachment: Attachment }>;
```

Rules:
- `saveDrawing` sets `drawing.parent` to the old attachment's id (lower case), exports with `exportDrawing`, keeps the old decrypted filename, and calls `noteService.replaceAttachment`. Errors pass through unchanged: `DrawingTooLargeError`, `NoteChangedError`, `NoteReadOnlyError`, `AttachmentNotOnNoteError`.
- `loadDrawing` reads through `attachmentService.getAttachmentData` (the original bytes, never a displayed image); a missing blob is `missing`, not a throw.
- The browser rasteriser is injected in tests (happy-dom has no canvas); the default is `inkRaster.ts`.

- [ ] **Step 1: Write the failing tests** with a fake rasteriser built from `ink/src/testPng.ts`: blank file name, type, and that it reads back as an empty drawing; save then load gives the strokes back with `parent` set to the old id; the note lists the new id and its text names it; the old drawing is in history; `newer`, plain PNG and missing blob each give their kind; a `DrawingTooLargeError` leaves the note unchanged (Review Focus 3).
- [ ] **Step 2: Run** `npx vitest run src/lib/services/inkService.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run src` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(web): load and save drawings`.

### Task 6: The drawing modal and the editor

**Files:**
- Create: `src/lib/components/InkCanvasModal.svelte`
- Modify: `src/lib/components/EditorPane.svelte`, `src/lib/components/editor/EditorToolbar.svelte`, `src/lib/components/EditorContent.svelte`, `src/lib/components/CodeEditor.svelte`, `src/lib/types/editor.ts` (`CodeEditorRef.insertAtCursor(text: string): void`), `src/lib/components/WysiwygEditor.svelte`, `src/lib/utils/attachmentPreviewResolver.ts`, `src/lib/utils/pendingSave.ts` users, `src/locales/*.json` (15)
- Create: `src/lib/utils/drawingFlow.ts` (the save sequence, kept out of the component so it is tested)
- Test: `src/lib/utils/drawingFlow.test.ts`, `src/lib/utils/attachmentPreviewResolver.test.ts`

**Interfaces (Produces):**

```ts
// drawingFlow.ts — everything the component does that can lose work, as plain functions
export interface EditorHooks {
  flush(): Promise<void>;                                   // finish any pending or in-flight editor save
  current(): { noteId: string; content: string; attachments: Attachment[] };
  apply(note: Note, content: string, attachments: Attachment[]): void;   // set editor state in one tick, update the store and search, trigger a sync
  insertReference(markdown: string): void;                  // at the cursor (raw) or as an image node (visual)
}
export async function insertNewDrawing(hooks: EditorHooks, now: Date): Promise<Attachment>;   // blank drawing attached and referenced; then the caller opens the canvas
export async function saveOpenDrawing(hooks: EditorHooks, attachment: Attachment, drawing: Drawing): Promise<Attachment>;
```

Rules:
- `saveOpenDrawing`: `flush()` → `saveDrawing` → `apply` with the returned note's decrypted content and attachments. If the editor had unsaved typing when the canvas opened, `flush()` saves it first; a save failure there stops the sequence with the canvas still open.
- The editor's own saves pass `basedOn` (Task 1), and a `NoteChangedError` from an autosave reloads the editor from storage instead of retrying with old state.
- Toolbar: an "insert drawing" button (inline SVG) beside the attachment button, hidden when `readOnly`.
- Preview and Visual mode: an attachment whose filename is `.ink.png` and which loads as `drawing` gets an "Edit drawing" button over its image (added to the DOM after resolution, repeatable across re-renders; not part of the sanitised HTML, so it doesn't print). `newer` gets a "made by a newer version of Jottery" caption; `missing` shows a "not yet synced" placeholder in place of the image; locked and archived notes show no button. The raw editor shows the reference line, as for images.
- `InkCanvasModal`: full-window on small screens (`forceMobileLayout`), a large centred panel otherwise; `role="dialog"`, `aria-modal`, `use:modal`; mounts `mountSurface` and `mountToolbar` with labels from `$_`; Done saves and closes; Cancel with changes asks through `ConfirmModal` (discard or keep drawing); Escape = Cancel. While saving, controls are disabled and a spinner shows. Errors appear inline in the modal (`DrawingTooLargeError` → "This drawing is too large to save. Erase some of it, then try again."; `NoteChangedError` → "This note changed while you were drawing. Your drawing is still here: try saving again."; read-only → "This note can no longer be edited, so the drawing can't be saved."); the canvas stays open with its strokes.
- Lock, background and note switch (Review Focus 2): the editor's `registerPendingSave` callback first calls the modal's `saveNow()` (which calls `surface.finish()` then `saveOpenDrawing` if dirty), then its own save. `pagehide`/`visibilitychange` call it too. If that save fails the modal stays open; on lock the failure is shown as a toast after unlock.
- New strings (en-GB), all under `ink.`: the `ToolbarLabels` keys, `insert` "Insert drawing", `edit` "Edit drawing", `newer` "Made by a newer version of Jottery", `notSynced` "This drawing hasn't synced to this device yet", `discardTitle` "Discard changes to this drawing?", `discardConfirm` "Discard", `keepDrawing` "Keep drawing", `saving` "Saving drawing…", the three error messages above, `drawingFull` "This drawing is full: nothing more can be added.", `pageEdge` "That would go off the page.", `close` "Close".

- [ ] **Step 1: Write the failing tests** for `drawingFlow` with fake hooks and the real services (fake-indexeddb, fake rasteriser): insert attaches a blank drawing and inserts exactly one reference; save applies new content and attachments together; unsaved typing is flushed before the swap and survives; a failing flush stops the save and leaves the note unchanged; two drawings in a note and one drawing referenced twice (Review Focus 4); and for the resolver: edit buttons only on `drawing` attachments of an editable note, caption for `newer`, placeholder for `missing`, idempotent across repeated resolution (Review Focus 5).
- [ ] **Step 2: Run** `npx vitest run src/lib/utils` — Expected: the new tests FAIL.
- [ ] **Step 3: Implement** the flow, the modal, the editor wiring and the strings in all 15 locales.
- [ ] **Step 4: Run** `npx vitest run`, `npm run check`, `npm run build` — Expected: pass, including `locales.test.ts`.
- [ ] **Step 5: Commit** `feat(web): draw inside a note`.

### Task 7: Browser tests

**Files:**
- Create: `e2e/drawing.spec.ts`
- Modify: `e2e/page-objects.ts` (helpers: `insertDrawing()`, `drawStroke(points)`, `finishDrawing()`), `TESTING.md` (one line for the new spec)

- [ ] **Step 1: Write the tests** (Chromium, mouse as the pointer): insert a drawing into a Markdown note, draw two strokes, Done → the preview shows an image and the note's text has one `attachment:` reference ending in a `.ink.png` attachment; reopen with "Edit drawing" → undo is disabled, add a stroke, Done → the reference id changed and version history lists the earlier state; Cancel with changes asks and "Discard" leaves the note unchanged; lock the app with unsaved strokes (`Alt+L`), unlock → the strokes are in the saved drawing (reopen and check undo history is empty but the image changed: compare the attachment id before and after); a locked note shows no edit button. Assert on ids, DOM state and that the `<img>` has non-zero natural size; no pixel comparison.
- [ ] **Step 2: Run** `npx playwright test e2e/drawing.spec.ts` — Expected: PASS (these are written after Task 6; if one fails, the fault is in the feature — fix it there, with a unit test where one is possible).
- [ ] **Step 3: Run** the whole e2e suite — Expected: pass.
- [ ] **Step 4: Commit** `test(e2e): draw inside a note`.

### Task 8: A permanent deletion from another device doesn't remove a note with unsent changes (`jottery-vgyg`)

Added by the owner's decision (2026-12-27): the unsent edit wins.

**Files:**
- Modify: `src/lib/services/syncService.ts` (where a pull applies a permanent deletion); the same place in iOS (`ios-native/Jottery/Jottery/Services/SyncService.swift`) and the TUI (`tui/src/ui/operations/sync.rs`) if they have the same fault
- Modify: `docs/sync-protocol.md` (the client rule, where deletions are described), `docs/ARCHITECTURE.md` cross-client rules if deletions are listed there
- Test: each client's sync protocol tests

**Interfaces:**
- When a pull carries a permanent deletion for a note that has changes this device hasn't had accepted by the server (it needs a push: edited since its last accepted push, or never pushed), the note is **kept**, stays marked as needing a push, and is pushed on the next sync, so it returns to the other devices. Its attachments and versions are kept. The check and the delete happen in one transaction, so a change landing mid-sync counts.
- A note with no unsent changes is deleted as today. A note in the local bin with no unsent content change is deleted as today (binning alone is not an edit that outranks a permanent deletion).
- No server or protocol change: if the server refuses the push of a note it has recorded as deleted, report in the task report exactly what it answers and what the client then does (keep the note locally, never lose it), and stop for a ruling rather than inventing a protocol change.

- [ ] **Step 1: Write the failing tests** on each client that has the fault: `a permanent deletion from another device keeps a note with unsent changes, and pushes it`; `…deletes a note with nothing unsent`; `…a change made while the pull was in flight is kept` (web, using the compare-and-write helpers); `…a binned note with nothing unsent is deleted`.
- [ ] **Step 2: Run** each suite's protocol tests — Expected: the first and third FAIL.
- [ ] **Step 3: Implement**; update the documents.
- [ ] **Step 4: Run** web `npx vitest run src` + `npm run check`; iOS `-only-testing:JotteryTests`; TUI `cargo test --no-fail-fast` + `cargo clippy --all-targets` — Expected: pass.
- [ ] **Step 5: Commit** per client (`fix(web|ios|tui): a permanent deletion elsewhere keeps a note with unsent changes`), then `bd close jottery-vgyg`.
