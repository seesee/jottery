# Ink Drawings 4A: the iOS Canvas and a Drawing inside a Note — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On iOS, insert a drawing into a Markdown note and edit an existing one with finger or Apple Pencil, saved as the same `*.ink.png` attachment web reads and writes.

**Architecture:** A new page `draw.html`, built by `webview-bundles/` from the shared engine in `ink/`, does all format work (read, render, export); Swift only moves bytes over the existing `bridge` handler and owns storage. A Swift port of web's `OpenDrawing` decides where a save goes (same attachment, a separate new one, or a new note). Because the canvas saves asynchronously and `AppState.lock()` is synchronous, lock and backgrounding first run registered pending saves (as web's `registerPendingSave` does), with a time limit.

**Tech Stack:** TypeScript + Vite single-file bundles (`webview-bundles/`), the `ink/` engine, Swift 6, SwiftUI, WKWebView, GRDB, Swift Testing.

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md` — sections "iOS", "Storage", "How a drawing is saved". This is the first half of step 4 of its "Order of work"; Drawing notes and pages on iOS are plan 4B.

## Global Constraints

- No server, sync-protocol or stored/wire-format change; no database migration; no new Swift package. `webview-bundles` gains `pako` (already a root dependency) as its own dependency so CI's install resolves it.
- The page's content security policy stays `default-src 'none'` (plus the pinned script hash and inline style, as `add-csp.mjs` writes for the outliner); no `img-src`. It reads bytes, not image URLs. `webview-bundles/dist/draw.html` is committed and `check:dist` passes.
- `project.pbxproj` may be edited ONLY to add `draw.html` to the app's resources (four entries, mirroring `outliner.html` at lines ~24, ~63, ~141, ~298). Nothing else in that file changes.
- A drawing blob stays under 2.5 MB (`MAX_DRAWING_BYTES`); the page enforces it and Swift re-checks the size before storing.
- No ink and no typed text is ever lost: Done saves then closes and stays open on failure; lock, auto-lock, backgrounding and web-process death save first or keep the strokes; a save that can't go to the original attachment goes to a separate one or a new note, as on web.
- The swap snapshots a version of the note as it was, in the same write (existing `replaceAttachment`). Closing with no change writes nothing. Nothing is inserted into the note until the first Done.
- View-only cases, each with its message: a newer-format drawing, a locked or archived note, a blob not on this device ("not yet synced"), a drawing over the render budget. A plain PNG named `.ink.png` is shown as a picture and offers no edit.
- "Insert drawing" is offered only in Markdown notes.
- The canvas is presented full screen, from outside the `Group` that carries `.id(editorGeneration)` (`NoteEditorView.swift:311`); edge swipes, text selection, Scribble and the editor's pinch-to-resize-font must not interfere with drawing.
- Every new string goes into `Localizable.xcstrings` in all 15 languages (translate from `ink.*` in `src/locales/<lang>.json`, which already has them); British English in en-GB, comments and documents.
- Tests must not sleep or depend on the wall clock (`waitUntil`, `AsyncGate`). Swift 6 strict concurrency. Don't touch `android-native/` or `server/`. Web behaviour does not change.
- Nothing is installed on a physical device.

## Review Focus

1. Lock or auto-lock while a stroke is unsaved: the key must not be wiped before the PNG is stored; if the page never answers, the lock still happens within the limit and the person is told what was lost.
2. The web process dies (memory pressure) or the app is backgrounded and killed with unsaved strokes: what survives, and is the person told?
3. A sync pull replaces or removes the attachment, or deletes, locks or archives the note, while its drawing is open: strokes are kept (separate drawing or new note), never written over the newer file.
4. Hostile bytes from the vault or a hostile page message: a 3 MB non-PNG, an `.ink.png` that is HTML, a message with a wrong id or a second `saved` for a closed canvas, a base64 string of 50 MB — nothing crashes, nothing is stored unchecked, nothing navigates.
5. Attachment ids in different case between the note's text, its attachment list and a drawing's `parent`: lookups ignore case; the stored id's case is not changed unless web's rule says so.

---

### Task 1: Prerequisites

**Files:**
- Modify: `docs/ink-fixture/cases.json` and new PNGs beside it; `ink/src/fixture.test.ts`; `docs/ink-format.md` (if a rule needs stating) — bead `jottery-3dh6`
- Modify: `ios-native/Jottery/Jottery/Repositories/NoteRepository+ReplaceAttachment.swift`, `ios-native/Jottery/Jottery/ViewModels/AppState.swift` (`replaceAttachment`), the editor's reference rescan (find via `jottery-l3ya`: `bd show jottery-l3ya`); Tests: `AttachmentHistoryTests.swift`, `NoteEditorStaleStateTests.swift`
- Modify: `webview-bundles/package.json` (+ lockfile): add `pako` and `@types/pako` at the root's versions

**Interfaces:**
- Produces: `replaceAttachment` matches `attachmentId` ignoring case and throws a new `ReplaceAttachmentError.noteArchived` for an archived note (web refuses those). Fixture kinds stay `drawing | newer | none`.

- [ ] **Step 1: Fixtures** — add cases: bytes after the end of the zlib stream inside the chunk; a zlib stream with a preset dictionary (FDICT); a JSON payload starting with a byte order mark. Decide each expected kind from `docs/ink-format.md` as written (state the rule there if it is silent; a reader must never throw). Run `npx vitest run ink/src/fixture.test.ts`; make the codec agree if it doesn't.
- [ ] **Step 2: iOS replace, test first** — `a replace finds the attachment whatever the case of its id`, `an archived note's attachment is not replaced`; RED, implement, GREEN.
- [ ] **Step 3: `jottery-l3ya`, test first** — skip the per-keystroke reference rescan after a replace when the text holds no old id; tests for two replaces in one turn and for calc and outliner notes, as the bead says.
- [ ] **Step 4: `pako` in webview-bundles**; `npm run typecheck` and `npm run check:dist` there still pass.
- [ ] **Step 5: Commit** each: `test(ink): fixtures for trailing bytes, a preset dictionary and a byte order mark`, `fix(ios): replacing an attachment ignores id case and refuses an archived note`, `perf(ios): no reference rescan when no old id is in the text`, `build(webview): pako is the bundles' own dependency`. Close the two beads.

### Task 2: The page, `draw.html`

**Files:**
- Create: `webview-bundles/draw.html`, `webview-bundles/src/draw/index.ts`, `webview-bundles/src/draw/draw.css` (only what `ink.css` lacks: full-viewport layout, safe-area insets)
- Modify: `webview-bundles/scripts/build.mjs` (page list), `webview-bundles/src/bridge.ts` (types), `webview-bundles/vite.config.ts` if needed; commit `webview-bundles/dist/draw.html`
- Test: `webview-bundles/src/draw/draw.test.ts` if the package has a test runner; otherwise the page is tested through Task 4's WKWebView tests

**Interfaces (the bridge contract; Task 3 and 4 use these names verbatim):**
- Swift → page (via `evaluateJavaScript("bridge.<name>(…)")`):
  - `bridge.open({ token: string, bytes: string | null, parentId: string | null, labels: Record<string,string>, locale: string, dark: boolean, readOnly: boolean, touchOnly: boolean })` — `bytes` is base64 of the attachment, `null` for a new drawing; `parentId` is the id of the attachment being edited (the page writes it, lower-cased, as the saved drawing's `parent`); `token` identifies this canvas session and is echoed in every message.
  - `bridge.requestSave({ token, reason: 'done' | 'background' | 'lock' })` — the page calls `finish()`, and answers `saved` or `unchanged` or `saveFailed`.
  - `bridge.setTheme(dark: boolean)`.
- Page → Swift (`window.webkit.messageHandlers.bridge.postMessage`):
  - `{ type: 'ready' }`
  - `{ type: 'opened', token, kind: 'drawing' | 'newer' | 'tooDetailed' | 'plain' | 'new' }` — the page mounts the canvas only for `drawing` and `new`. Under `default-src 'none'` it cannot show a PNG, so for the other kinds it only reports the kind and Swift shows the picture natively.
  - `{ type: 'dirty', token, dirty: boolean }` — sent when the session first has, or no longer has, unsaved changes.
  - `{ type: 'saved', token, reason, bytes: string, strokes: number }` — base64 PNG from `exportDrawing`.
  - `{ type: 'unchanged', token, reason }`
  - `{ type: 'saveFailed', token, reason, error: 'tooLarge' | 'failed' }`
  - `{ type: 'done', token }` / `{ type: 'cancel', token }` — the toolbar's buttons; the page does not close itself.
- The page: `readInk` on the bytes → kind; mounts `mountSurface` + `mountToolbar` with the given labels (`ToolbarLabels` keys, plus `canvasLabel`), `formatNumber` from `Intl.NumberFormat(locale)`, `ink-theme-by-class`; `ResizeObserver` → `layout()`; rasteriser and codec as `src/lib/utils/inkRaster.ts` and `inkCodec.ts` do (copy the two small modules into `webview-bundles/src/draw/` or import them by relative path if the bundler allows — one copy is better; say which you chose). A second `open` replaces the first (destroy, remount). Messages with a stale token are ignored.
- Keeps unsaved strokes across a `requestSave` failure. Never calls `open`-supplied text as HTML (labels are set as text).

- [ ] **Step 1: Write the page and its build entry**; `npm run build` in `webview-bundles/`; the CSP in `dist/draw.html` is `default-src 'none'; style-src 'unsafe-inline'; script-src 'sha256-…'; base-uri 'none'; form-action 'none'`.
- [ ] **Step 2: `npm run typecheck` and `npm run check:dist`** — Expected: PASS.
- [ ] **Step 3: Commit**: `feat(webview): the drawing page for iOS`.

### Task 3: Swift: the canvas, storage flow and entry points

**Files:**
- Create: `ios-native/Jottery/Jottery/Views/Drawing/DrawingCanvasView.swift` (WKWebView host; reuse `WebEditorView`'s hardening: non-persistent store, main-frame messages only, navigation limited to the bundle), `Views/Drawing/DrawingCanvasScreen.swift` (the full-screen cover: canvas, saving overlay, error banner, cancel question), `Services/DrawingFlow.swift` (the port of `drawingFlow.ts`), `Services/DrawingFile.swift` (file naming, `isDrawingAttachment`), `Services/PendingSaves.swift`, `Extensions/Strings+Drawing.swift`
- Modify: `Views/NoteEditorView.swift` (insert-drawing action in Markdown notes; the cover attached outside the `.id(editorGeneration)` group), `Views/AttachmentListView.swift` (an "Edit drawing" context-menu item and a pencil button on drawing rows), `webview-bundles/src/preview/index.ts` + `MarkdownPreviewView.swift` (an edit control on a drawing's image → new bridge message `editDrawing{id}`; rebuild `dist/preview.html`), `ViewModels/AppState.swift` (`lock` → pending saves; `handleScenePhaseChange(.background)`), `Localizable.xcstrings`, `project.pbxproj` (the four `draw.html` entries only)
- Tests: `JotteryTests/DrawingFlowTests.swift`, `DrawingCanvasBridgeTests.swift`, `DrawingLockTests.swift`, `InkFixtureTests.swift`

**Interfaces:**
- Consumes: Task 2's bridge contract; Task 1's `replaceAttachment`.
- Produces:
  - `enum DrawingFile { static func isDrawing(_ ref: AttachmentRef) -> Bool; static func newName(on date: Date, calendar: Calendar) -> String }` — `Drawing YYYY-MM-DD.ink.png`, local date; the Markdown label is the full filename, as web writes (`AttachmentMarkdown` strips the extension today — don't change it for other files).
  - `enum SavedAs { case same, separate, newNote(UUID) }`
  - `@MainActor final class OpenDrawing { init(appState: AppState, noteId: UUID, opened: AttachmentRef?, insertAt: Int?, now: @escaping () -> Date); func save(_ png: Data) throws -> SavedAs; var attachment: AttachmentRef? }` — rules as `src/lib/utils/drawingFlow.ts`: flush the editor's pending text first; read the stored note afresh; note gone, binned, locked or archived → a new note with the same tags holding the drawing (`newNote`); attachment still listed (ignoring case) → swap (`same`); attachment replaced or removed elsewhere → add beside its successor, or at the end (`separate`); first save of a new drawing → add the attachment and insert its reference line at `insertAt` (or the end) in ONE repository transaction (add a `NoteRepository` method for attachment-list-plus-text in one write, with a version snapshot, built on `rewrite(id:_:)`); on failure after a blob was stored, remove the blob.
  - `@MainActor final class PendingSaves { func register(_ save: @escaping () async -> Bool) -> Cancellation; func runAll(limit: Duration) async -> Bool }` on `AppState`; `AppState.requestLock() async` runs them (limit 30 s, as web) then calls the existing synchronous `lock()`; every caller of `lock()` that is user- or timer-driven goes through `requestLock()` (`JotteryCommands.swift:91`, `SettingsView.swift:176`, `NoteListView.swift:156`, the auto-lock callback `AppState.swift:417`, `lockIfAwayTooLong` :2245). Backgrounding: `handleScenePhaseChange(.background)` takes a `UIApplication.beginBackgroundTask`, runs the pending saves, ends the task. If a pending save fails or times out, lock anyway and show `ink.lostOnLock` after unlock (as web).
  - Clock injection for tests: `PendingSaves.runAll` takes its limit from an injected sleeper so tests don't wait.
- Entry points: "Insert drawing" in a Markdown note's insert menu (where pictures are inserted, `NoteEditorView.swift` ~:606-643), hidden when the note is read-only; "Edit drawing" on a drawing attachment in the list and on its image in the preview. Opening: missing blob → message `ink.notSynced`, no canvas; read-only note → no edit control. After `opened` with `newer` / `tooDetailed` / `plain`: close the canvas and show the message (`ink.newer`, `ink.tooDetailed`), or nothing for `plain` (no edit offered again for that attachment this session).
- Cancel with changes asks (discard / keep drawing) with a SwiftUI `confirmationDialog`; after a background or lock save already stored the session's strokes, Cancel asks to remove (new drawing) or go back to how it was (existing), as web's `CancelQuestion`.
- Web-process death: `DrawingCanvasView` reports it; the screen says the drawing could not be kept since the last save and closes (strokes since the last `saved` are gone — known gap; reduce it by asking the page to `requestSave(reason: 'background')` whenever the app resigns active).
- The cover disables the interactive dismiss and edge-swipe back; the web view has scrolling, bouncing, zoom gestures and link previews off, and `allowsBackForwardNavigationGestures = false`.

- [ ] **Step 1: Failing tests, `DrawingFlowTests`** (in-memory vault via `TestVaults`), named:
  - `the first Done adds the drawing and its line in one write`
  - `closing with no change writes nothing`
  - `editing swaps the attachment and keeps the old one in history`
  - `a drawing replaced elsewhere is kept as a separate drawing beside it`
  - `a note deleted, locked or archived meanwhile gets the drawing in a new note with its tags`
  - `ids in another case still find the attachment`
  - `a blob stored for a save that then fails is removed`
  - `bytes over 2.5 MB or not a PNG are refused`
  - `typed text waiting to be saved is flushed before the drawing is inserted`
- [ ] **Step 2: RED**, then implement `DrawingFile`, `OpenDrawing`, the repository method. GREEN.
- [ ] **Step 3: Failing tests, `DrawingLockTests`**: `lock waits for the canvas to save`, `a canvas that never answers does not stop the lock`, `what could not be saved is reported after unlocking`, `backgrounding saves the open drawing`, `a lock with nothing pending is immediate`. RED, implement `PendingSaves`, `requestLock`, background task. GREEN.
- [ ] **Step 4: The canvas and screen**, wired to the entry points; strings in all 15 languages; the four pbxproj entries.
- [ ] **Step 5: `DrawingCanvasBridgeTests`** (the real page in a `UIWindow`, as `WebEditorHardeningTests` does): `a new drawing opens ready and clean`, `a stroke makes it dirty and Done returns a PNG that reads back with one stroke` (drive the page with synthetic pointer events through `evaluateJavaScript`), `an existing drawing round-trips with its parent set`, `a newer file reports newer and is not editable`, `a stale token is ignored`, `the page has no network and cannot navigate` (CSP), `hostile bytes report plain and do not crash`.
- [ ] **Step 6: `InkFixtureTests`**: every case in `docs/ink-fixture/cases.json` gives the expected kind through the page; add `docs/ink-fixture/**` to `.github/workflows/ios-tests.yml`'s paths and update the sentence in `docs/ink-format.md` and `CLAUDE.md` that says web only.
- [ ] **Step 7: Run** the full `JotteryTests` (command in `TESTING.md`), `npm run check:dist` in `webview-bundles/`, and an unsigned Release build as CI does. Expected: PASS.
- [ ] **Step 8: Commit** in logical pieces: `feat(ios): where a saved drawing goes`, `feat(ios): lock and backgrounding wait for unsaved work`, `feat(ios): draw in a note`, `test(ios): the ink fixtures through the drawing page`.

### Task 4: Simulator pass and documents

**Files:**
- Modify: `docs/ARCHITECTURE.md` (parity matrix: drawing in a note on iOS), `ios-native/README.md`, `README.md` if it lists features per client

- [ ] **Step 1: In the iPhone 17 simulator** (UDID in `TESTING.md` or `xcrun simctl list`; use the UDID, not `booted`): build and install, create a Markdown note, insert a drawing, draw with the pointer, Done; reopen and edit; lock mid-drawing; background mid-drawing; rotate; dark mode. Screenshot each (`xcrun simctl io <udid> screenshot`) into the scratchpad directory given in the dispatch; look at them; fix what is visibly wrong.
- [ ] **Step 2: Documents.**
- [ ] **Step 3: Commit**: `docs: drawing in a note on iOS`.
