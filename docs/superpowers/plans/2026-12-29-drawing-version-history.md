# Drawings in Version History Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The version browser on web and iOS shows a version of a Drawing note as its pages, and of a Markdown note as its preview, with missing pictures fetched on open.

**Architecture:** No change to version records, sync or the server. A shared fixture defines which pages of a version count as changed; each client gets a small pure module for that, a loader that fetches a version's missing pictures with the calls restore already uses, and a new read-only view inside its existing version browser. The existing note views (`DrawingNoteEditor`, `DrawingPages`, `DrawingNoteView`) are not made to carry versions.

**Tech Stack:** Svelte 5 + Vitest + Playwright (web); Swift 6, SwiftUI, Swift Testing (iOS).

**Spec:** `docs/superpowers/specs/2026-12-29-drawing-version-history-design.md`. Read it first; it is the authority.

## Global Constraints

- British English in code comments, documentation and en-GB strings.
- Web: never `alert`/`confirm`/`prompt`, no unstyled native controls. Every new string in all 15 files of `src/locales/`.
- iOS: every new string in the String Catalog with all 15 languages. Do not edit `project.pbxproj` (new files are picked up by the synchronised groups). Swift 6 strict concurrency.
- Tests must not sleep or use the wall clock. iOS tests wait with `waitUntil` / `AsyncGate` (`JotteryTests/TestWaiting.swift`).
- Browsing a version writes nothing to the note, its attachment list or its versions. A fetched file may be stored; nothing else.
- A version is drawn from its own attachment list, never the current note's.
- No change to `NoteVersion` / `NoteVersionRecord`, the sync protocol, the server, the TUI, Android, `webview-bundles/` or what makes a version.
- Attachment ids are compared without regard to case.
- Commit after each step that leaves the tree green: `BEADS_SYNC_BRANCH=track git commit`. Never commit to `main`; the branch is `feature/drawing-version-history`.
- iOS tests, from `ios-native/Jottery`, one xcodebuild at a time: `xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests` (a suite: `-only-testing:JotteryTests/<SuiteName>`).

## Review Focus

- A version whose page id is still on the current note under a different file, or absent from the note: the picture must come from the version's own `Attachment`/`AttachmentRef`.
- A fetch that answers after the user has moved to another version or closed the browser: nothing late is shown and nothing throws.
- The vault locks while a version is open or a fetch is in flight: no picture stays on screen or in a cache that outlives the lock, no crash.
- A version whose content won't decrypt, or whose attachment filename won't: the browser still opens, Text says so, Restore behaves as before.
- A Drawing version with no pages, with lines that aren't pages, and with the same attachment id on two lines.

---

### Task 1: The fixture and the web rule

**Files:**
- Create: `docs/drawing-version-fixture.json`
- Create: `src/lib/utils/versionPages.ts`, `src/lib/utils/versionPages.test.ts`

**Interfaces:**
- Produces the fixture, shape:
  ```json
  { "description": "…", "rules": ["…"], "cases": [
    { "name": "…", "text": "<version content>", "before": "<older version's content>" | null,
      "pages": ["<attachment id of each page line of text, in order, as written>"],
      "changed": [<index into pages>, …], "removed": <number> } ] }
  ```
  Rules: pages are the page lines of a Drawing note as `docs/drawing-note-fixture.json` defines them; page `i` is changed when its id (lower-cased) is not the id of any page of `before`; `before: null` (the oldest version) changes nothing and removes nothing; `removed` counts the distinct ids among `before`'s pages that no page of `text` has. At least these cases: identical texts; one page redrawn; a page added; a page deleted; pages reordered only (nothing changed); a rename only (nothing changed); ids differing only in case (nothing changed); the same id on two lines; a text with non-page lines among the pages; an empty text; `before` null; `before` empty and `text` with pages (all changed).
- Produces `versionPages.ts`:
  ```ts
  export interface VersionPage { label: string; attachmentId: string; changed: boolean }
  export interface VersionPages { pages: VersionPage[]; changedCount: number; removedCount: number }
  /** `before` is the content of the entry shown next below in the list, or null for the oldest. */
  export function versionPages(text: string, before: string | null): VersionPages
  /** The attachment ids a Markdown version's text draws as pictures: `![…](attachment:<id>)`, in order, once each. */
  export function picturedIds(markdown: string): string[]
  ```
  `versionPages` reads page lines with the existing Drawing-note parser (find it from the tests that run `docs/drawing-note-fixture.json`); do not write a second parser. `picturedIds` uses the existing attachment-reference parsing used by the Markdown preview where one exists.

- [ ] **Step 1:** Write the fixture with the cases above, working out each expected value by hand from the rules.
- [ ] **Step 2:** Write `versionPages.test.ts`: one test per fixture case comparing `pages.map(p => p.attachmentId)`, the changed indexes and `removedCount`; plus tests for `picturedIds` (an image, a drawing, a plain link `[x](attachment:…)` is not pictured, a repeated id once, an id inside a code fence is not pictured if the preview wouldn't draw it).
- [ ] **Step 3:** Run `npx vitest run src/lib/utils/versionPages.test.ts`. Expected: fails, module not found.
- [ ] **Step 4:** Implement `versionPages.ts`.
- [ ] **Step 5:** Run the same command (expected: pass), then `npm run check`. Commit.

### Task 2: The web version browser

**Files:**
- Create: `src/lib/services/versionPictures.ts` (+ test), `src/lib/components/VersionPagesView.svelte` (+ test)
- Modify: `src/lib/components/VersionHistoryModal.svelte` (+ a test file for it if none exists), `src/locales/*.json` (15), `e2e/` (one new case in the spec that covers version history, or a new `e2e/version-history-drawings.spec.ts`)

**Interfaces:**
- Consumes: `versionPages`, `picturedIds` (Task 1); `repairAttachment` (`vaultHealthService.ts`: `'repaired' | 'not-on-server' | 'failed'`); `attachmentRepository.getBlob`; `DrawingPageThumbnail.svelte`; `InkCanvasHost.svelte` (`readOnly`); `resolveAttachmentPreviews`; the Markdown renderer the note preview uses.
- Produces `versionPictures.ts`:
  ```ts
  export type PictureState = 'here' | 'fetching' | 'unreachable' | 'not-on-server';
  /** Fetches those of `attachments` that this device lacks, one at a time, telling `onChange(id, state)` as each settles.
   *  Returns a function that stops it: nothing is told after that. An id is asked for once per `session`. */
  export function fetchPictures(attachments: Attachment[], session: Set<string>, onChange: (id: string, state: PictureState) => void): () => void
  ```
  `'failed'` from `repairAttachment` is `unreachable`.

**Behaviour (spec sections "What a version shows", "Which pages changed", "Pictures that aren't on the device", "Reason labels"):**
- The modal's version pane gets a Preview/Text control (two styled buttons with `aria-pressed`, not a native select) for versions whose `syntaxLanguage` is `drawing` or Markdown; default Preview. Text is the existing `<pre>`.
- Drawing preview: `VersionPagesView` with props `content`, `before` (content of the entry below, or null), `attachments` (the version's). Grid of pages with label, thumbnail, a visible "changed" mark with accessible name, the count line, the three fetch states in a page's place, "This version has no pages". A page opens (click, Enter, Space) in a read-only `InkCanvasHost` inside the modal with a Back control; a page that isn't an ink drawing shows as its picture.
- Markdown preview: the note preview's renderer on the version's content, pictures resolved from the version's attachments with `resolveAttachmentPreviews` and no `onEditDrawing`; do not use the `data-preview-container` attribute (the editor looks for the first one in the document). Links and checkboxes inert. One line above when pictures couldn't be had. Redrawn when a fetched file arrives.
- Restore unchanged, available from both forms.
- Reason labels per the spec's table, replacing `formatReason`'s two-way choice. Check each reason against the code that writes it.
- New locale keys under `versionHistory.*` in all 15 files (`scripts/check-translations.js` must pass).

- [ ] **Step 1:** Tests for `fetchPictures` (present file → `here` with no fetch; missing → `fetching` then each outcome; stopped → nothing told after; same id twice in one session → one fetch), with `repairAttachment` and the repository mocked at the module boundary as neighbouring service tests do. Run: fail. Implement. Run: pass. Commit.
- [ ] **Step 2:** Component tests for `VersionPagesView` (pages in order with labels; changed mark and count line from a fixture case; no pages; each fetch state's words; a page drawn from the version's attachment when the id is absent from any note; keyboard opens a page). Run: fail. Implement. Run: pass. Commit.
- [ ] **Step 3:** Modal tests (a Drawing version opens in Preview; Text shows the raw lines and is selectable; a Markdown version shows rendered pictures; a text note's version has no control; every reason's label; opening and switching versions writes nothing — spy on `noteRepository`/`versionRepository` writes). Run: fail. Implement, with locale keys. Run: pass. Commit.
- [ ] **Step 4:** Playwright case: make a Drawing note, draw a page, redraw it, open history, see the older picture differs from the newer (compare the two thumbnails' image sources or pixels), restore the older, and see the note show it. Run it: `npx playwright test <file>`.
- [ ] **Step 5:** `npm run test:run`, `npm run check`, `npm run build`, `node scripts/check-translations.js`. All pass. Commit.

### Task 3: The iOS version browser

**Files:**
- Create: `Jottery/Services/VersionPages.swift`, `Jottery/Views/VersionDetailView.swift`, `Jottery/Views/VersionPagesView.swift`, tests `JotteryTests/VersionPagesFixtureTests.swift`, `JotteryTests/VersionHistoryViewTests.swift`
- Modify: `Jottery/Views/VersionHistoryView.swift`, `Jottery/ViewModels/AppState.swift` (or an extension file) for the fetch, the String Catalog
- (paths under `ios-native/Jottery/`)

**Interfaces:**
- Consumes: `docs/drawing-version-fixture.json` (see how `DrawingMergeFixtureTests` loads its fixture); `DrawingNoteText.read`; `AppState.readDrawing`; `AttachmentThumbnails`; the fetch that `AppState.restoreVersion` uses for a version's missing files; `MarkdownPreviewView`; Quick Look as the read-only `DrawingNoteView` uses it.
- Produces:
  ```swift
  struct VersionPages: Equatable {
      struct Page: Equatable { let label: String; let attachmentId: String; let isChanged: Bool }
      let pages: [Page]; let changedCount: Int; let removedCount: Int
      init(text: String, before: String?)
      static func picturedIds(inMarkdown text: String) -> [String]
  }
  enum VersionPictureState: Equatable { case here, fetching, unreachable, notOnServer }
  ```
  and on `AppState`: `func fetchVersionPicture(_ ref: AttachmentRef) async -> VersionPictureState` (never `.fetching`), which stores the file if it comes and changes nothing else.

**Behaviour:** as Task 2, in SwiftUI: a segmented Preview/Text control; a Drawing version's grid with marks, count line and the three states; Quick Look for a page; a Markdown version through `MarkdownPreviewView` with the version's content and attachments and no editable drawings; Restore unchanged. Plus, from the spec's "iOS" section: the detail view decrypts its own content from the `NoteVersionRecord` it is given (no `previewContent` state shared with the list); the empty state no longer mentions syncing; reason labels as the spec's table. Pictures made for a version must not survive a lock (see how `AttachmentThumbnails` is cleared). Dynamic Type and VoiceOver: the mark has an accessibility label, the grid adapts at large sizes.

- [ ] **Step 1:** `VersionPagesFixtureTests` running every fixture case, and `picturedIds` cases matching Task 1's. Run: fails to compile. Implement `VersionPages.swift`. Run: pass. Commit.
- [ ] **Step 2:** The blank screen first. In `VersionHistoryViewTests`, host `VersionHistoryView` for a text note with two versions (see `DrawingPresentationTests` / `ConflictResolutionViewTests` for hosting a view in a window), tap the first entry, and expect the version's text on screen. Run it against the present code and record whether it fails; if it passes, say so in the report and keep the test (the fault is then unconfirmed, and the new detail view still removes the shared state). Then build `VersionDetailView` owning its content. Run: pass. Commit.
- [ ] **Step 3:** Tests: a Drawing version shows its pages from the version's own refs when the note no longer lists them; changed marks and count line; no pages; Text shows the raw lines; each fetch state with the fetch gated by `AsyncGate`; leaving the version before the fetch answers shows nothing late; a lock clears the pictures; every reason's label; the empty state's words. Run: fail. Implement `VersionPagesView`, the fetch, the Markdown preview form, labels and strings. Run: pass. Commit.
- [ ] **Step 4:** Whole suite (command in Global Constraints). Expected: all pass. Commit.

### Task 4: Documentation

**Files:** Modify `docs/ARCHITECTURE.md` (parity matrix row for history of drawings; cross-client rules: the new fixture and that each client compares with the entry below in its own list), `CLAUDE.md` (Cross-Client Rules and Testing: the new fixture), `TESTING.md` (fixture list; counts only where it already states them and you have run the suites), `src/lib/docs/en-GB.ts` and `en-US.ts` (version history section: pages as pictures, fetched on open, stored on the device), `ios-native/README.md`.

- [ ] **Step 1:** Make the edits; state the storage cost of fetched files and that history made on web reads "Saved".
- [ ] **Step 2:** `npm run test:run -- docs` if the help text has tests, `npm run check`. Commit.
