# Ink Drawings 4B: Drawing Notes and Pages on iOS — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On iOS, a note of type `drawing` opens as its pages rather than as text, pages can be drawn on, added, renamed, moved and deleted, and "New drawing" makes one — matching web.

**Architecture:** A Drawing note is an ordinary note whose content is one `![label](attachment:<uuid>)` line per page (web's `src/lib/utils/drawingNote.ts` is the reference; a new shared fixture pins the rule for both clients). A Swift port of that page-line model and of web's `DrawingPages` rules sits behind a native page list that replaces the text editor for this type; tapping a page opens the existing full-screen canvas (plan 4A) on that page, with previous, next and add in a native bar. Each page saves through the existing `OpenDrawing` flow when the person moves to another page, taps Done, or the app locks or backgrounds.

**Tech Stack:** Swift 6, SwiftUI, GRDB, WKWebView (`draw.html` from `webview-bundles/`), Swift Testing; TypeScript for the fixture test on web and two small bridge additions.

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md` — "Pages", "The Drawing note type", "Storage", "iOS". Second half of step 4.

## Global Constraints

- No server, sync-protocol, stored-format or database change; no new Swift package; `project.pbxproj` is NOT edited (new Swift files sit in synchronised groups).
- What iOS writes must be what web writes: page lines exactly as `pageLine` in `src/lib/utils/drawingNote.ts` (label with `[`, `]`, `\` escaped), file names `Drawing YYYY-MM-DD.ink.png`, first page label "Drawing {date}", later pages "Page {n}", `parent` lower-cased. A note made on either client opens on the other.
- Text that is not a page line is never deleted or moved; a page whose blob is missing, newer, too detailed or plain is shown (placeholder or picture) and never opened for editing or rewritten. A locked or archived note is view-only.
- No ink is lost: moving to another page, Done, lock, auto-lock and backgrounding save the open page first; a save that cannot go to its page becomes an extra page right after it (web's `'separate'` outcome) or a new note, never a silent drop. Closing a page unchanged writes nothing. A new page exists only on screen until it has a stroke or a name.
- Removing a page keeps a version of the note first, then removes its line and attachment in one write.
- The `drawing` type is always offered in the type menu, is not in the default-type picker, and a note with text that is not only page lines cannot be changed to it (message, no change).
- Every new string goes into `Localizable.xcstrings` in all 15 languages (wording from `drawingNote.*` in `src/locales/<lang>.json`); British English; no hard-coded user-facing strings. Home-screen quick actions are not changed.
- Tests must not sleep or use the wall clock. Swift 6 strict concurrency. Don't touch `android-native/`, `server/`, `tui/`. Nothing is installed on a physical device.
- Web behaviour does not change; the web suite gains only the fixture test.

## Review Focus

1. Moving between pages quickly (next, next, add) while a save is in flight: each page's strokes land on that page; none on its neighbour; order of lines unchanged.
2. A sync pull changes the note while a page is open (a page replaced, removed, reordered, the note deleted, locked or archived): the open strokes are kept as an extra page or a new note; nothing overwrites the newer file.
3. A note marked `drawing` with odd content: free text between page lines, a code fence holding a reference, duplicate ids, references to non-drawing pictures, 300 pages, no pages: shown without hanging, nothing deleted.
4. iOS and web disagree on a page line (escapes, case of ids, spaces, CRLF): the shared fixture pins every case on both.
5. Lock or background with the canvas open on page 2 of 3: page 2 is saved; reopening shows three pages in order.

---

### Task 1: The shared page-line rule and its Swift port

**Files:**
- Create: `docs/drawing-note-fixture.json`; `src/lib/utils/drawingNote.fixture.test.ts`; `ios-native/Jottery/Jottery/Services/DrawingNoteText.swift`; `ios-native/Jottery/JotteryTests/DrawingNoteFixtureTests.swift`
- Modify: `docs/ARCHITECTURE.md` and `CLAUDE.md` (shared fixtures list), `TESTING.md` if it lists fixtures, `.github/workflows/ios-tests.yml` only if `docs/*-fixture.json` does not already match the new file's name

**Interfaces:**
- Fixture shape: `{ description, rules: [...], read: [{ name, content, pages: [{ label, attachmentId }], isOnlyPages }], edit: [{ name, content, op: 'append'|'remove'|'move'|'rename', args: {...}, expected }], line: [{ name, label, attachmentId, expected }] }` — generated from the CURRENT behaviour of `src/lib/utils/drawingNote.ts` (the web functions are the reference; do not change them unless a case exposes a real bug, and then say so).
- Produces, in `DrawingNoteText.swift` (pure, no AppState): `struct DrawingPageLine { let line: Int; let label: String; let attachmentId: String }`, `enum DrawingNoteText { static func read(_ content: String) -> (pages: [DrawingPageLine], hasOtherText: Bool); static func pageLine(label: String, attachmentId: String) -> String; static func appending(_ content: String, label: String, attachmentId: String) -> String; static func removing(_ content: String, attachmentId: String) -> String; static func moving(_ content: String, attachmentId: String, toIndex: Int) -> String; static func renaming(_ content: String, attachmentId: String, label: String) -> String; static func isOnlyPages(_ content: String) -> Bool }` — the label grammar must be the same one `DecryptedNote.linkTitle` uses (share its parser; a page's label must equal the note title that line would give).

- [ ] **Step 1: Write the fixture** with at least 40 cases across the three groups, covering the Review Focus 3 and 4 inputs (free text, code fences, duplicate ids, CRLF, lone CR, BOM, indentation, trailing spaces, upper-case ids, escaped and unescaped brackets, emoji, empty label, non-UUID target, ordinary image, two references on a line, trailing blank lines, out-of-range move).
- [ ] **Step 2: Web test** reads the fixture and passes against the existing functions (`npx vitest run src/lib/utils/drawingNote.fixture.test.ts`).
- [ ] **Step 3: iOS test first** (`DrawingNoteFixtureTests`, reading the file via `#filePath` as `NoteTitleFixtureTests` does) — RED; implement `DrawingNoteText`; GREEN.
- [ ] **Step 4: Commit**: `test: a shared fixture for Drawing note page lines`, `feat(ios): read and edit the pages of a Drawing note`.

### Task 2: The type, New drawing, and the page list

**Files:**
- Create: `Services/DrawingPages.swift`, `Views/Drawing/DrawingNoteView.swift`, `Views/Drawing/DrawingPageThumbnail.swift`, `Extensions/Strings+DrawingNote.swift`; Tests: `DrawingPagesTests.swift`, `DrawingNoteViewTests.swift`
- Modify: `Models/NoteType.swift`, `Views/NoteEditorView.swift` (the `drawing` branch beside calc and outliner; type-menu rule), `Views/SettingsView.swift` (default-type picker excludes it), `Views/NoteListView.swift`, `Views/TwoPaneView.swift`, `App/JotteryCommands.swift` (New drawing), `ViewModels/AppState.swift` (`createDrawingNote()`), `Models/DecryptedNote.swift` (`preview` for a Drawing note = page count plus other text), `Localizable.xcstrings`

**Interfaces:**
- Consumes: `DrawingNoteText` (Task 1); `OpenDrawing`, `DrawingFile`, `DrawingSession`/`DrawingCanvasScreen`, `PendingSaves`, `AppState.replaceAttachment` (plan 4A — read those files for exact names).
- Produces `@MainActor @Observable final class DrawingPages` mirroring `src/lib/utils/drawingPages.ts`: `init(appState:noteId:now:)`, `func follow(_ note: DecryptedNote)` (re-read on every change; keep the current page by attachment id), `var pages: [Page]` with `Page { id, attachmentId: String?, label, status: .drawing|.newer|.tooDetailed|.plain|.missing|.new }` (status for existing pages is decided lazily: `.missing` from `hasBlob`; the canvas page reports `newer`/`tooDetailed`/`plain` when opened and the result is remembered for the session), `func addPage() -> Int` (reuses a blank last page), `func removePage(at:) throws`, `func movePage(from:to:) throws`, `func renamePage(at:label:) throws` (an empty name changes nothing; renaming a `.new` page stores it with a blank drawing as web does — or keeps the name on screen until the first stroke, whichever needs no new bridge message; say which), `func target(for index: Int) -> OpenDrawing?` (nil unless editable), and for a `.new` page a first save that adds the attachment and its line at that position in ONE write. All writes go through one serial path so two cannot interleave.
- `AppState.createDrawingNote()`: creates a note with `syntaxLanguage: "drawing"`, empty content, selects it; reuses an existing blank Drawing note (re-read from storage, as web's `reusableBlank`); the ordinary New note never reuses a blank Drawing note.
- `DrawingNoteView`: a name field (first page's label), then a grid or list of page thumbnails (the stored PNGs decoded off the main actor, downsampled; `.missing` shows the "not yet synced" placeholder), each with a context menu (rename, move up, move down, delete with confirmation) and an "Add page" button; tapping a page opens the canvas. Read-only notes hide the editing controls. If the note has other text, a line says so (`drawingNote.otherText`). VoiceOver: each page is a button named "Page n of m, <label>".
- New drawing: a second button or a menu on the existing new-note control in `NoteListView` and `TwoPaneView`, and a command in `JotteryCommands` (no keyboard shortcut clash; pick one that is free or none).

- [ ] **Step 1: Failing tests, `DrawingPagesTests`** (in-memory vault), named as web's `drawingPages.test.ts` cases where they apply: `a new note's first stroke makes page one and names the note`, `leaving a page with no change writes nothing`, `saving page two leaves the other lines and their order alone`, `a page whose picture has not arrived cannot be opened for drawing`, `adding a page writes nothing until it has a stroke`, `removing a page removes its line and attachment in one write, and the old version still has it`, `moving and renaming a page keep every other line`, `text that is not a page is never deleted`, `a page replaced elsewhere while I was drawing on it is kept as an extra page`, `a pull that reorders pages keeps me on the page I was on`, `two saves at once leave no line lost or doubled`, `a locked or archived note offers no editing`, `New note does not reuse an empty drawing, and New drawing does`, `a note with text cannot become a drawing`.
- [ ] **Step 2: RED**, implement, GREEN.
- [ ] **Step 3: The views, strings (15 languages), entry points**; `DrawingNoteViewTests` hosts the view (as other view tests do) for: pages shown in order, the placeholder for a missing blob, controls hidden when read-only.
- [ ] **Step 4: Commit**: `feat(ios): the Drawing note type and New drawing`, `feat(ios): a Drawing note shows its pages`.

### Task 3: Drawing on pages

**Files:**
- Modify: `webview-bundles/src/draw/index.ts`, `webview-bundles/src/bridge.ts` (+ rebuilt `dist/draw.html`), `Views/Drawing/DrawingCanvasScreen.swift`, `Views/Drawing/DrawingCanvasView.swift`, the session type from 4A, `Views/Drawing/DrawingNoteView.swift`; Tests: `DrawingPageCanvasTests.swift`, additions to `DrawingCanvasBridgeTests.swift`

**Interfaces:**
- Bridge additions: page → Swift `{ type: 'overflow', token, edge: 'bottom' }` (from the surface's `onOverflow`); `bridge.open` gains `paper: string | null` (a new page takes the previous page's paper) and `carry: { tool, styles, fingerDraws } | null` with page → Swift `{ type: 'tools', token, carry }` sent when the tool or a style changes, so the pen is not reset on each page (the engine has setters; `InkCanvasHost.svelte` on web shows the carry). Stale tokens stay ignored; a second `open` replaces the first, as now.
- The canvas screen, when opened from a Drawing note, shows a native bar: previous, "Page n of m", next, add page; Done closes. Moving page = request save (`reason: 'done'`-like, new reason `'page'` if the page needs to tell them apart) → store through that page's `OpenDrawing` → `stored` → `open` the next page with a new token. Input is not accepted between `requestSave` and the next `opened` unless the page keeps strokes for the right page (state which; web keeps accepting strokes and they stay on the page they were drawn on). `overflow` moves to the next page, adding one if it was the last.
- A page that cannot be edited is skipped by next/previous inside the canvas, or shown as a native picture with its message — choose the simpler and state it.
- Lock/background: the existing pending save covers the open page; after unlock the note view shows what was saved.

- [ ] **Step 1: Bridge tests first** (real page in a `UIWindow`): `a stroke past the bottom says so once`, `the pen and its style carry to the next page`, `a new page takes the paper of the one before`.
- [ ] **Step 2: Failing tests, `DrawingPageCanvasTests`**: `moving to the next page saves this one first`, `strokes drawn while the page turns stay on the page they were drawn on`, `quick next-next-add saves each page to itself`, `writing off the bottom of the last page adds a page`, `a failed save keeps me on the page with my strokes`, `lock on page two of three saves page two`, `a page that cannot be edited is not opened for drawing`.
- [ ] **Step 3: RED, implement, GREEN**; rebuild `dist`, `npm run typecheck`, `npm run check:dist`.
- [ ] **Step 4: Snapshots** of the page list (light, dark, a missing page, read-only) and the canvas with its page bar (portrait, small, landscape-sized) from a test skipped unless an environment variable is set, into the scratchpad directory given in the dispatch; look at them and fix what is visibly wrong.
- [ ] **Step 5: Documents**: `docs/ARCHITECTURE.md` parity matrix, `ios-native/README.md`.
- [ ] **Step 6: Full `JotteryTests`, an unsigned Release build, `npx vitest run`**. Commit: `feat(webview): the drawing page reports overflow and carries the pen`, `feat(ios): draw on the pages of a Drawing note`, `docs: Drawing notes on iOS`.
