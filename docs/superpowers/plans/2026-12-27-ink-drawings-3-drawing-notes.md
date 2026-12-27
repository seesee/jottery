# Ink Drawings 3: Drawing Notes, Pages and the Title Rule — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A "Drawing" note type on web that opens straight into a multi-page canvas, and a shared title rule on web, iOS and the TUI so such a note is named by its first page's label.

**Architecture:** A Drawing note is an ordinary note with `syntaxLanguage: 'drawing'` whose content is one reference line per page (`![label](attachment:<uuid>)`). A pure module (`src/lib/utils/drawingNote.ts`) reads and edits those lines; a new `DrawingNoteEditor.svelte`, chosen in `EditorContent.svelte` beside the outliner, hosts the existing ink surface and toolbar in the editor pane (full window on small screens) and saves each page through the existing `OpenDrawing` flow, so every page save is a `replaceAttachment` swap or a first insert. The title rule is one new case in `docs/note-title-fixture.json`, implemented in each client's existing title function.

**Tech Stack:** Svelte 5 (Svelte-4-syntax components), TypeScript, Vitest, Playwright; Swift (iOS title function and its fixture test); Rust (TUI title function, type name display).

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md` — sections "Pages", "The Drawing note type", "Titles", "Storage", "Web", "TUI". Step 3 of its "Order of work".

## Global Constraints

- No server, sync-protocol or stored/wire-format change; no IndexedDB version bump; no new dependency. `drawing` is just a new `syntaxLanguage` string (the server and released clients already accept any name up to 64 bytes).
- A released client (1.5.0) shows a Drawing note as plain text of image lines with its pages in the attachment list; nothing this step writes may break that.
- No ink and no typed text is ever lost. Saves happen when the user moves to another page, leaves or closes the note, and when the app locks or the tab is hidden; not per stroke. Leaving a page with no change writes nothing.
- A page whose blob is not on this device shows the "not yet synced" placeholder (`ink.notSynced`) and cannot be edited; a `newer` or `tooDetailed` page shows as a picture with its note; a locked or archived note's pages are view-only. Saving over a page that was never loaded must be impossible.
- Web UI rules: no `alert/confirm/prompt`; no unstyled native controls (the existing language `<select>` is already styled — keep using it); inline SVG icons; every control has an accessible name; keyboard reachable.
- Every new string goes in all 15 files in `src/locales/` with a real translation (`locales.test.ts` enforces keys and non-identical values).
- British English in code comments, documents and en-GB strings.
- Tests must not sleep or depend on the wall clock.
- The title rule is a cross-client contract: `docs/note-title-fixture.json` changes together with web, iOS and the TUI, and each client's suite runs it.
- Android is parked: do not touch `android-native/`. Do not edit `project.pbxproj`. Do not touch `server/`.
- TUI tests: no literal passwords, no sync errors printed in assertion messages (CodeQL).

## Review Focus

1. A Drawing note opened on a device where one page's blob has not arrived: the other pages are editable, the missing one cannot be drawn on, and no save rewrites its line.
2. Lock, tab hidden, switching notes or reload with unsaved strokes on page 2 of 3: the strokes are saved to page 2, the other lines are untouched, and the order of pages is unchanged.
3. Two saves racing (a page save while an autosave or a sync pull lands): no page line is lost or duplicated; a page replaced elsewhere is kept as an extra page, never discarded.
4. A hostile or odd note marked `drawing`: free text between reference lines, references to non-drawing images, duplicate ids, a 500-line note, an empty note — the editor shows what it can, never deletes text it does not understand, and never hangs.
5. Titles: a first line that is one image reference with brackets, escapes, emphasis characters or an empty label gives the same title on all three clients; a `t:` tag still wins; an ordinary link line is unchanged.

---

### Task 1: The title rule on web, iOS and the TUI

**Files:**
- Modify: `docs/note-title-fixture.json` (rules text and new cases)
- Modify: `src/lib/utils/noteTitle.ts`; Test: `src/lib/utils/noteTitle.fixture.test.ts` (raise the minimum case count)
- Modify: `ios-native/Jottery/Jottery/Models/DecryptedNote.swift` (`linkTitle`); Test: `ios-native/Jottery/JotteryTests/NoteTitleFixtureTests.swift`
- Modify: `tui/src/models/virtual_tags.rs` (`note_title`), `tui/src/ui/rendering/note_list.rs` (~:559) and `tui/src/ui/rendering/note_info.rs` (~:127) to print `syntax_name()`
- Modify: `docs/ARCHITECTURE.md` and `CLAUDE.md` (the one-line summary of the title rule)

**Interfaces:**
- Produces the rule, stated once in the fixture's `rules`: *If the first non-empty line, trimmed, is exactly one inline reference of the form `![label](target)` (any target) or `[label](attachment:<anything>)`, the title is its label with `\[`, `\]` and `\\` unescaped and surrounding whitespace trimmed; no other stripping is applied to a label. If that label is empty, the line is treated as empty and the next non-empty line is considered by the whole rule again. A `t:`/`title:` tag still overrides. A line with anything besides the one reference, and an ordinary link `[label](https://…)`, are unchanged.*
- The label grammar: the label ends at the first unescaped `]` that is immediately followed by `(`, and the target runs to the last `)` on the line; a label may contain escaped brackets and unescaped balanced or unbalanced characters other than that terminator.
- TUI: the preview metadata line and note info show an unknown type by its real name (`syntax_name()`), so a Drawing note reads "drawing".

- [ ] **Step 1: Add fixture cases** (each `{ name, content, tags, expected }`):
  - `a first line that is one image gives its label` — `![Garden plan](attachment:6f1e…)\nsecond` → `Garden plan`
  - `an attachment link alone gives its label` — `[Invoice](attachment:abc)` → `Invoice`
  - `an image with a web address gives its label` — `![Logo](https://example.org/a.png)` → `Logo`
  - `escaped brackets in a label are unescaped` — `![a \[b\] c](attachment:x)` → `a [b] c`
  - `a label keeps its emphasis characters` — `![my_file *v2*](attachment:x)` → `my_file *v2*`
  - `an empty label falls to the next line` — `![](attachment:x)\n# Real title` → `Real title`
  - `only empty-label pages` — `![](attachment:x)\n![](attachment:y)` → `` (empty)
  - `leading and trailing spaces round the reference` — `   ![Sketch](attachment:x)  ` → `Sketch`
  - `text after the image is not the rule` — `![Sketch](attachment:x) notes` → the line as the existing rule gives it
  - `two images on the line is not the rule` — `![a](attachment:x)![b](attachment:y)` → as the existing rule gives it
  - `an ordinary link alone is unchanged` — `[Jottery](https://example.org)` → `[Jottery](https://example.org)`
  - `a title tag still wins` — `![Sketch](attachment:x)`, tags `["t:Plans"]` → `Plans`
  - `a drawing note's second page does not matter` — `![Page one](attachment:x)\n![Page two](attachment:y)` → `Page one`
  Work out the two "as the existing rule gives it" expectations by running the current function, and write the literal result.
- [ ] **Step 2: Run each client's fixture test** — web `npx vitest run src/lib/utils/noteTitle.fixture.test.ts`; TUI `cargo test the_shared_title_fixture_passes`; iOS `-only-testing:JotteryTests/NoteTitleFixtureTests`. Expected: FAIL on the new label cases in all three.
- [ ] **Step 3: Implement** the rule in `noteTitle`, `linkTitle` and `note_title`; update the fixture's `rules` text and the minimum count in the web test.
- [ ] **Step 4: TUI type name** — test first (`a note of an unknown type shows its name`), then print `syntax_name()` in the two places.
- [ ] **Step 5: Run** web `npx vitest run src/lib/utils` + `npm run check`; TUI `cargo test --no-fail-fast` + `cargo clippy --all-targets`; iOS full `JotteryTests`. Expected: PASS.
- [ ] **Step 6: Commit** per client: `feat(web|ios|tui): a note that starts with a picture is titled by its label`, and `docs: the title rule gains the image-label case`.

### Task 2: The Drawing note model and its entry points (web)

**Files:**
- Create: `src/lib/utils/drawingNote.ts`; Test: `src/lib/utils/drawingNote.test.ts`
- Modify: `src/lib/utils/syntaxLanguages.ts` (add `{ id: 'drawing', name: 'Drawing', category: 'core' }`), `src/lib/components/EditorPane.svelte` (`availableLanguages`, `handleLanguageChange`), `src/lib/components/settings/EditorTab.svelte` (leave `drawing` out of the enable list and the default-type list)
- Modify: `src/App.svelte` (`handleNewDrawing`, `isBlankNote` reuse), `src/lib/components/Header.svelte`, `src/lib/components/CommandPalette.svelte`, `src/lib/components/NoteList.svelte` (empty state unchanged), `src/lib/utils/markdownStrip.ts` (`notePreview`)
- Modify: all 15 `src/locales/*.json`

**Interfaces:**
- Produces, in `drawingNote.ts`:
  - `export const DRAWING_LANGUAGE = 'drawing'`
  - `export interface DrawingPage { line: number; label: string; attachmentId: string }`
  - `export interface DrawingContent { pages: DrawingPage[]; other: { line: number; text: string }[] }` — `other` is every non-empty line that is not exactly one `![label](attachment:<uuid>)` reference
  - `export function readDrawingNote(content: string): DrawingContent`
  - `export function pageLine(label: string, attachmentId: string): string` (escapes `[`, `]`, `\` in the label)
  - `export function withPageAppended(content: string, label: string, attachmentId: string): string` (new last line; no blank line between pages; preserves `other` lines where they are)
  - `export function withPageRemoved(content: string, attachmentId: string): string`
  - `export function withPageMoved(content: string, attachmentId: string, toIndex: number): string`
  - `export function withPageRenamed(content: string, attachmentId: string, label: string): string`
  - `export function isOnlyPages(content: string): boolean` (true for empty content or reference lines only)
- `noteService.createNote('', [], { syntaxLanguage: 'drawing' })` makes one; no service change is needed.
- `handleNewDrawing()` in `App.svelte`: reuses a blank note only if it is already a Drawing note; otherwise creates one. `handleNewNote()` must not reuse a blank Drawing note (a blank note of type `drawing` is not "blank" for it), and resets nothing else.
- `drawing` is always in `availableLanguages`, whatever `enabledSyntaxLanguages` says. Choosing `drawing` in the picker on a note where `!isOnlyPages(content)` is refused with the message `drawingNote.cannotConvert`; choosing another type on a Drawing note is allowed (the reference lines stay as text).
- `notePreview` for a Drawing note returns the translated page count (`drawingNote.pageCount`, ICU plural) plus any `other` text, never a raw reference line. It needs the translate function passed in or the caller (`NoteListItem.svelte`) to do the formatting — keep `markdownStrip.ts` free of i18n imports.
- New strings (en-GB): `drawingNote.new` "New drawing", `drawingNote.create` "Create new drawing", `drawingNote.typeName` "Drawing", `drawingNote.pageCount` "{count, plural, =0 {No pages} one {# page} other {# pages}}", `drawingNote.cannotConvert` "Only an empty note can become a drawing", `commandPalette.newDrawing` "New Drawing".

- [ ] **Step 1: Write the failing tests** in `drawingNote.test.ts`: reading (pages in order with their line numbers; a non-UUID target, an ordinary image, free text and a blank line classified as `other` or skipped; Windows line endings; duplicate ids both listed; 500 lines), each `with…` function (round trips; `other` lines never moved or dropped; label escaping round-trips through `readDrawingNote`; removing the only page gives `''`), `isOnlyPages`.
- [ ] **Step 2: Run** `npx vitest run src/lib/utils/drawingNote.test.ts` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement `drawingNote.ts`.**
- [ ] **Step 4: Entry points, test first** where the logic is in plain modules: move the blank-note reuse decision out of `App.svelte` into a tested function (`src/lib/utils/newNote.ts`: `export function reusableBlank(notes, kind: 'note' | 'drawing'): Note | undefined`), then wire `handleNewDrawing`, a "New drawing" button beside "New note" in `Header.svelte` (desktop and mobile; `data-testid="btn-new-drawing"` / `btn-new-drawing-mobile`), the command palette entry, the picker rule and the preview text.
- [ ] **Step 5: Run** `npx vitest run` and `npm run check` — Expected: PASS.
- [ ] **Step 6: Commit**: `feat(web): the Drawing note type, and New drawing`.

### Task 3: The Drawing note editor (web)

**Files:**
- Create: `src/lib/components/DrawingNoteEditor.svelte`; `src/lib/utils/drawingPages.ts` with Test `src/lib/utils/drawingPages.test.ts`
- Create: `src/lib/components/InkCanvasHost.svelte` (the surface + toolbar mounting, key routing, resize handling and saver now inside `InkCanvasModal.svelte`, extracted so both the modal and the note editor use one copy); Modify: `src/lib/components/InkCanvasModal.svelte` to use it
- Modify: `src/lib/components/editor/EditorContent.svelte` (a `language === 'drawing'` branch beside the outliner, outside the `showPreview` condition), `src/lib/components/EditorPane.svelte` (hide text-only toolbar controls and the attachments panel's drawing pages for this type; `registerPendingSave`, `leaveNote` and lock paths call the editor's `saveNow()`), `src/lib/components/editor/EditorToolbar.svelte`
- Modify: `ink/src/input.ts`, `ink/src/ui/surface.ts` (an optional `onOverflow?: (edge: 'bottom') => void` in `SurfaceOptions`: fired once when a pen, mouse or drawing-finger stroke ends after its raw, unclamped position went more than 40 units below the page; nothing else changes), with tests
- Modify: `ink/src/export.ts` only if a full-page export is needed for page thumbnails — it is not: thumbnails use the stored (cropped) PNG
- Modify: 15 locale files

**Interfaces:**
- Consumes: `readDrawingNote`, `withPage…`, `pageLine`, `DRAWING_LANGUAGE` (Task 2); `OpenDrawing`, `createDrawingSaver`, `EditorHooks`, `drawingErrorKey` (`drawingFlow.ts`); `loadDrawing`, `newDrawingFile`, `LoadedDrawing` (`inkService.ts`); `EditorSession`, `createSaveQueue` (`editorSession.ts`); `mountSurface`, `mountToolbar`, `handleInkKey` (`ink/src/ui`).
- Produces, in `drawingPages.ts` (plain, tested; the component only renders its state):
  - `export type PageState = { key: string; attachmentId: string | null; label: string; status: 'drawing' | 'newer' | 'tooDetailed' | 'plain' | 'missing' | 'new'; }` (`'new'` = a page that exists only on screen until it has a stroke)
  - `export class DrawingPages` with `constructor(hooks: EditorHooks, noteId: string, now?: () => Date)`, `load(content: string, attachments: Attachment[]): Promise<void>`, `pages: PageState[]`, `current: number`, `open(index: number): Promise<Drawing | null>` (null when the page cannot be edited), `saveCurrent(drawing: Drawing): Promise<void>`, `addPage(): number`, `removePage(index: number): Promise<void>`, `movePage(from: number, to: number): Promise<void>`, `renamePage(index: number, label: string): Promise<void>`, `follow(content: string, attachments: Attachment[]): void` (a sync pull or another tab changed the note: keep the current page by attachment id where it still exists; if the current page's attachment was replaced elsewhere and there are unsaved strokes, they are saved as an extra page after it)
  - Saving the first strokes of a `'new'` page creates its attachment and appends (or inserts at its position) its reference line in ONE note write through the hooks, with the label `drawingNote.pageLabel` ("Page {number}") — except the first page of a new note, whose label is `drawingNote.defaultTitle` ("Drawing {date}", date formatted with `Intl.DateTimeFormat` in the app's locale) so the note has a name.
  - Saving an existing page goes through `OpenDrawing.save` (swap); `'separate'` and `'newNote'` outcomes are surfaced with the existing `ink.keptSeparate` / `ink.keptInNewNote` messages.
- `DrawingNoteEditor.svelte` props: `note`, `content`, `attachments`, `readonly`, `forceMobileLayout`, `hooks: EditorHooks`; exports `saveNow(): Promise<void>` and `hasUnsaved(): boolean`. Layout: on large screens, a page strip (thumbnails from the stored PNGs, the current page marked `aria-current="page"`, an "Add page" button, and per-page menu: rename, move up, move down, delete with `ConfirmModal`) beside or above the canvas inside the editor pane; on small screens (`forceMobileLayout`) the canvas fills the window below a one-row page bar (previous, "Page n of m", next, add). The note's name (first page's label) is edited in a text field at the top (`drawingNote.name`), which calls `renamePage(0, …)`.
- Moving to another page, and Done-less operation: there is no Done or Cancel in a Drawing note — the toolbar is mounted with those hidden (add OPTIONAL `ToolbarOptions.hideDoneCancel?: boolean` in `ink/src/ui/toolbar.ts`); undo is the way back. Leaving a page saves it if changed.
- `onOverflow('bottom')` while on a page: move to the next page, creating a `'new'` one if it was the last (the stroke that overflowed stays, clamped, on the page it was drawn on).
- Read-only (locked or archived note): the surface is mounted `readOnly`, page management controls are hidden.
- Keys: the editor routes keys to `handleInkKey` only while focus is inside it; it must not swallow the app's shortcuts when focus is elsewhere, and the note list's J/K/Delete/P must not act while focus is in the canvas.
- New strings (en-GB): `drawingNote.addPage` "Add page", `drawingNote.deletePage` "Delete page", `drawingNote.deletePageTitle` "Delete this page?", `drawingNote.deletePageMessage` "The page is removed from this drawing. Earlier versions of the note still have it.", `drawingNote.movePageUp` "Move page up", `drawingNote.movePageDown` "Move page down", `drawingNote.renamePage` "Rename page", `drawingNote.previousPage` "Previous page", `drawingNote.nextPage` "Next page", `drawingNote.pageOf` "Page {current} of {total}", `drawingNote.pageLabel` "Page {number}", `drawingNote.defaultTitle` "Drawing {date}", `drawingNote.name` "Name", `drawingNote.pages` "Pages", `drawingNote.otherText` "This note also has text that isn't a page. Change its type to see it.", `drawingNote.empty` "Draw on the page to begin".

- [ ] **Step 1: Write the failing tests** in `drawingPages.test.ts` with an injected rasteriser (`ink/src/testPng.ts`) and fake-indexeddb, named for the Review Focus:
  - `a new note's first stroke makes page one and names the note`
  - `leaving a page with no change writes nothing`
  - `saving page two leaves the other lines and their order alone`
  - `a page whose picture has not arrived cannot be opened for drawing, and saving never rewrites its line`
  - `a newer or too-detailed page is shown, not edited`
  - `adding a page writes nothing until it has a stroke`
  - `removing a page removes its line and attachment in one write, and the old version still has it`
  - `moving and renaming a page keep every other line`
  - `text that is not a page is never deleted`
  - `a page replaced elsewhere while I was drawing on it is kept as an extra page`
  - `a pull that reorders pages keeps me on the page I was on`
  - `two saves at once leave no line lost or doubled`
  - `a locked or archived note opens every page read only`
  - `a 500-page note loads without opening every drawing` (only the current page's blob is decrypted; thumbnails load lazily)
- [ ] **Step 2: Run** `npx vitest run src/lib/utils/drawingPages.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement `drawingPages.ts`.**
- [ ] **Step 4: ink additions, test first** — `onOverflow` (`a stroke that ends below the page says so once`; `a stroke that stays on the page does not`; `not while read only`) and `hideDoneCancel`. Run `npx vitest run ink`.
- [ ] **Step 5: Extract `InkCanvasHost.svelte`** from the modal without changing the modal's behaviour; run `npx playwright test e2e/drawing.spec.ts` — Expected: PASS unchanged.
- [ ] **Step 6: Build `DrawingNoteEditor.svelte`** and wire it in `EditorContent.svelte` and `EditorPane.svelte` (pending save, leave note, lock, hidden tab, `beforeunload` guard while `hasUnsaved()`).
- [ ] **Step 7: Run** `npx vitest run`, `npm run check`, `npm run build` — Expected: PASS.
- [ ] **Step 8: Commit**: `feat(ink): say when a stroke runs off the page`, `refactor(web): one canvas host for the modal and the note`, `feat(web): a Drawing note opens its pages in the canvas`.

### Task 4: Browser tests

**Files:**
- Create: `e2e/drawing-note.spec.ts`; Modify: `e2e/page-objects.ts` (`newDrawingButton`, `createDrawing()`, `drawingNoteEditor`, `pageButtons`, `addPage()`)

**Interfaces:**
- Consumes the test ids `btn-new-drawing`, `ink-canvas`, and new ones from Task 3: `drawing-note-editor`, `drawing-page` (one per page, `aria-current` on the open one), `btn-add-page`, `drawing-name`.

- [ ] **Step 1: Write the tests** (real pointer input; assert on stored content and attachment ids as `drawing.spec.ts` does; no fixed waits):
  - `New drawing opens a canvas, and the first stroke names the note in the list`
  - `a Drawing note with two pages keeps both after a reload`
  - `leaving the note saves the page being drawn`
  - `locking mid-stroke saves the page, and it is there after unlocking`
  - `reloading with unsaved strokes asks first`
  - `renaming the drawing changes its title in the list`
  - `deleting a page asks, removes it, and version history can bring it back`
  - `a stroke off the bottom moves to a new page`
  - `the list keys do nothing while drawing` (J, K, Delete, P with focus in the canvas)
  - `New note does not reuse an empty drawing, and New drawing does`
  - `a Drawing note is offered whatever languages are enabled`
  - `a locked Drawing note cannot be drawn on`
  - `at 375 px the page bar and the tools are on screen`
- [ ] **Step 2: Run** `npx playwright test e2e/drawing-note.spec.ts` — Expected: PASS; a failure is a fault in the feature, fixed there.
- [ ] **Step 3: Run the whole suite** `npx playwright test` — Expected: PASS.
- [ ] **Step 4: Commit**: `test(e2e): Drawing notes and pages`.
