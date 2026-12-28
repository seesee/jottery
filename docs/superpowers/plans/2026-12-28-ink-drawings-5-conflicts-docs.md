# Ink drawings 5: conflicts and documentation — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When two devices change the same drawing between syncs, web and iOS can resolve the conflict keeping both versions of every page that both changed, by one shared rule; and the drawing feature is documented.

**Architecture:** One pure function on each client merges the note's lines three ways against the ancestor the server returns, treating only drawing reference lines as mergeable and leaving all other text as the local side has it. A shared JSON fixture defines the result, and both suites run it. Each client adds one resolution that writes the merged text and the matching attachment list on top of the server's version, exactly as its "keep mine" does today for everything else. No stored, encrypted or wire format changes, and no server change.

**Tech Stack:** TypeScript and Svelte (web, Vitest, Playwright), Swift 6 and SwiftUI (iOS, Swift Testing), Markdown.

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md`, sections "Conflicts" and "Order of work" step 5.

## Global Constraints

- British English in code comments, strings and documents.
- No change to stored, encrypted or wire formats or the sync protocol. The server is not touched. Android is parked: not touched. The TUI's conflict choices are unchanged.
- Web UI never uses `alert`, `confirm`, `prompt` or unstyled native controls.
- A new string goes into every locale file of its component: 15 in `src/locales/`, 15 languages in the iOS String Catalog.
- Tests don't sleep or read the wall clock. Every behaviour change has a test that failed first.
- `ios-native/Jottery/Jottery.xcodeproj/project.pbxproj` is not edited (new Swift files in existing folders are picked up without it).
- A side of a conflict that failed to decrypt is never merged, shown or kept as if it were the note.
- No ink is lost: every drawing either side's text names when the conflict is resolved is named by the merged text, unless that side's own change against the ancestor removed or replaced it.
- Commit after each logical change, on the branch `feature/ink-conflicts-docs`, with `BEADS_SYNC_BRANCH=track git commit`. Never commit to `main`.
- iOS tests: from `ios-native/Jottery`, `xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests`, one run at a time (check `pgrep -x xcodebuild` first and wait if another is running).

## The rule (binding for Tasks 1 to 3)

Names: **L** local text, **S** server text, **A** ancestor text or none. Text is split into lines as `docs/drawing-note-fixture.json` rule 1 says. Every line keeps its own line ending; an inserted line takes the ending of the line it follows; if that line has none (it was the last), the ending of the line before it, or `\n`. The result's last line has no ending. Empty text has no lines.

A **page** is a line that the existing page-line reader accepts (trimmed, exactly `![label](attachment:<uuid>)`, outside a code fence) **and** whose id is a drawing: in a Drawing note (either side's `syntaxLanguage` is `drawing`) every such line; in any other note, only ids whose attachment, on either side, has a filename ending `.ink.png`. In such a note the set also holds the id of every page-shaped line of A that neither side's attachment list has: a drawing both sides have since redrawn is on neither list, and would otherwise not be seen as the page both replaced. The caller supplies the set of drawing ids; the merge function is pure. Every other line is **text**.

The result is the local text with the server's changes to pages applied. Text is never taken from the server, and the local order of pages stands.

**With an ancestor.**

1. *What each side did to each ancestor page.* Take the ids of the pages of A and of one side, as two sequences, and align them by longest common subsequence. To make both clients agree: `len[i][j]` is the LCS length of `a[i...]` and `b[j...]`; walk from `i = j = 0`; equal ids match and both advance; otherwise advance `i` if `len[i+1][j] >= len[i][j+1]`, else `j`. An ancestor id that also appears anywhere on that side is **kept** (matched or not: an unmatched one was moved). Between matches, the unmatched ancestor pages not kept and the unmatched side pages whose ids A lacks are paired, first each ancestor page with the first unpaired side page that has the same label, then the rest in order: each pair is a **replacement**; a leftover ancestor page is **deleted**; a leftover side page is an **addition**.
2. *Walk the local lines in order.* Text is copied. A local page gives:
   - if it keeps ancestor page x: nothing if the server deleted x; the server's replacement of x if it replaced it; otherwise the page itself;
   - if it replaces ancestor page x: itself, followed by the server's replacement of x if the server also replaced it with a different page (both versions, local first); otherwise itself alone;
   - if it is an addition: itself.
   Whenever one line stands for ancestor page x, its label is the local label if that differs from A's label for x, otherwise the server's label for x (or for its replacement).
3. *The server's other pages.* In the server's order, each server addition, and each server replacement of a page the local side deleted, is inserted after the result line that came from the nearest page before it in S that has one (the line with its id, or the local replacement of the same ancestor page), and after any local additions directly following that line, so that the local side's new pages come first; failing that, before the first page of the result; failing that, at the end. A page whose id the result already has is skipped.
4. *Nothing new is dropped.* Any page of L or of S whose id is not in A's pages and not in the result is appended at the end.

**Without an ancestor.** L, followed by each page of S whose id no page of L has.

**Attachments of the merged note.** The local list in its order, then the server's that the local list lacks, keeping an attachment when any of these holds: it is not a drawing; `attachment:<its id>` appears anywhere in the merged text; it is in the local list and is not a page of the local text; it is in the server list and is not a page of the server text. (The last two leave alone a drawing that was already attached without a line.)

**When the resolution is offered.** Both sides decrypted, and the set of page ids of L differs from the set of page ids of S.

## Review Focus

- A Drawing note where one device deleted a page and the other redrew it: the redrawn page must survive (step 3), and a page deleted on one device and untouched on the other must stay deleted even when its neighbour was redrawn.
- Two neighbouring pages, each redrawn on a different device: the result has two pages, not four.
- A page the server side added whose picture isn't on this device yet: the merged note must list it, show the "not yet synced" placeholder, and fetch it by the ordinary sync; resolving must not fail or drop it.
- The local note edited after the conflict was recorded (new stroke, new page): the merge reads the note as it stands when the button is pressed, not the conflict's snapshot.
- A text note whose two sides also differ in ordinary text: the result's ordinary text is exactly the local side's, with no server paragraph duplicated in.
- CRLF line endings and a page line inside a code fence (which is not a drawing line): neither client may reflow or reinterpret them.

---

### Task 1: The shared rule, its fixture, and the web function

**Files:**
- Create: `docs/drawing-merge-fixture.json`
- Create: `src/lib/utils/drawingMerge.ts`
- Test: `src/lib/utils/drawingMerge.test.ts`, `src/lib/utils/drawingMerge.fixture.test.ts`
- Modify: `src/lib/utils/drawingNote.ts` only if a reader for "one line as a page" must be exported (reuse the existing parser; do not write a second one)

**Interfaces:**
- Produces:
  - `mergeDrawingText(local: string, server: string, ancestor: string | null, drawingIds: ReadonlySet<string> | 'all'): string`
  - `mergedAttachmentIds(input: { merged: string; local: string; server: string; localIds: string[]; serverIds: string[]; drawingIds: ReadonlySet<string> | 'all' }): string[]`
  - `drawingsDiffer(local: string, server: string, drawingIds: ReadonlySet<string> | 'all'): boolean`
  - Fixture shape: `{ description, rules: string[], merge: [{ name, ancestor: string | null, local, server, drawingIds: string[] | "all", expected }], attachments: [{ name, merged, local, server, localIds, serverIds, drawingIds, expected: string[] }], differ: [{ name, local, server, drawingIds, expected: boolean }] }`. Contents are whole note texts, not arrays of lines.

- [ ] **Step 1: Write the fixture.** `rules` restates "The rule" above in numbered sentences. `merge` has at least these cases, each with real UUIDs: nothing changed; a page redrawn on the server only; on the local side only; redrawn on both (both kept, local first, in that position); neighbouring pages each redrawn on a different side (two pages); deleted locally and redrawn on the server (kept); deleted on the server and untouched locally (stays deleted); deleted on one side while its neighbour is redrawn on the other; the last page redrawn on one side while the other adds a page below it; added at the end on both sides; added on one side in the middle; moved on one side; moved on both; moved locally and redrawn on the server (one page, at the local position); renamed locally and redrawn on the server (one line, new label, new id); renamed on both and redrawn on one (local label); the same deletion made on both; a case whose answer depends on the LCS tie-break; a case with more ancestor pages replaced than new pages (pairing in order); no ancestor, disjoint; no ancestor, one page shared; a text note with a drawing redrawn on both sides and ordinary text changed on both (text is local's); a text note where only ordinary text differs (result is local's); a drawing line inside a code fence (not merged); CRLF endings; a line that looks like a page but whose id is not in `drawingIds`; an empty ancestor; an empty local side. `attachments` and `differ` each have at least five cases covering every clause of their rule.
- [ ] **Step 2: Write `drawingMerge.fixture.test.ts`** running every case of the three lists, and `drawingMerge.test.ts` with the Review Focus cases that the fixture can't express.
- [ ] **Step 3: Run them.** `npx vitest run src/lib/utils/drawingMerge` — Expected: FAIL, the module doesn't exist.
- [ ] **Step 4: Implement the three functions** in `drawingMerge.ts`, pure, with no imports beyond `drawingNote.ts`.
- [ ] **Step 5: Run them.** Expected: PASS. Then `npm run check` and `npx vitest run` — Expected: no errors, no failures.
- [ ] **Step 6: Commit.** `feat(web): three-way merge of drawing lines, with a shared fixture`

### Task 2: Web: "Keep both drawings"

**Files:**
- Modify: `src/lib/services/conflictService.ts`, `src/lib/components/ConflictResolutionModal.svelte`, all 15 files in `src/locales/`
- Test: the existing conflict service test file (find it beside the service), `e2e/conflict-resolution.spec.ts`

**Interfaces:**
- Consumes: Task 1's three functions.
- Produces: `ConflictResolution` gains `'keep-both-drawings'`; `resolveKeepBothDrawings(noteId: string): Promise<void>` on `conflictService`; `ConflictInfo.offersBothDrawings: boolean`.

- [ ] **Step 1: Write failing service tests.** A Drawing note in conflict with an ancestor, a page redrawn on both sides: after `resolveKeepBothDrawings` the note's text is the fixture's answer, its attachments are `mergedAttachmentIds`' answer, `parentHash` is the server's content hash, the hash chain builds on the server's, `needsSync` is true and the conflict is cleared (the same assertions the `resolveMerge` tests make). Also: the local note changed after the conflict was stored is what gets merged; a server-only page whose blob is not stored locally is still listed; an unreadable server copy throws and changes nothing; `getConflictInfo` sets `offersBothDrawings` by `drawingsDiffer`.
- [ ] **Step 2: Run.** Expected: FAIL, `resolveKeepBothDrawings` is not a function.
- [ ] **Step 3: Implement `resolveKeepBothDrawings`** by decrypting the three texts, building `drawingIds` (`'all'` when either side is a Drawing note, else the ids whose decrypted filename on either side ends `.ink.png`), and writing through the same path `resolveMerge` uses, with the attachment list from `mergedAttachmentIds` (server-side entries taken from `conflict.serverAttachments`). The server's replaced version is kept in history if, and in the way that, `resolveKeepMine` keeps it today; if it does not, do not add that here.
- [ ] **Step 4: Add the button** to the modal between Keep Server and Keep Both, shown only when `conflictInfo.offersBothDrawings`, styled as the others, with a one-line description under it as the others have. Strings `conflict.keepBothDrawings` ("Keep both drawings") and `conflict.keepBothDrawingsDescription` ("Keeps your text, and every page that changed on both devices twice: yours first"), plus the success toast if the existing ones don't fit, in all 15 locale files.
- [ ] **Step 5: Add a Playwright case** to `e2e/conflict-resolution.spec.ts`, following that file's way of producing a conflict: a Drawing note redrawn on both sides shows the button, and choosing it leaves two pages where there was one. If that file cannot produce a conflict with attachments without new server scaffolding, say so in the report and cover it in the service tests instead.
- [ ] **Step 6: Run.** `npx vitest run`, `npm run check`, `npm run build`, `npx playwright test e2e/conflict-resolution.spec.ts` — Expected: all pass.
- [ ] **Step 7: Commit.** `feat(web): keep both drawings when a conflict changed the same page`

### Task 3: iOS: "Keep both drawings"

**Files:**
- Create: `ios-native/Jottery/Jottery/Services/DrawingMerge.swift`
- Modify: `Models/ConflictInfo.swift`, `Services/SyncService.swift` (`resolveConflict`), `Views/ConflictResolutionView.swift`, the String Catalog and its `L` accessors
- Test: `ios-native/Jottery/JotteryTests/DrawingMergeFixtureTests.swift`, and the existing conflict resolution tests' file for the new strategy

**Interfaces:**
- Consumes: `docs/drawing-merge-fixture.json` (loaded the way `docs/drawing-note-fixture.json` is in the existing fixture test); `DrawingNoteText`'s page reader and `pageLine(label:attachmentId:)`.
- Produces:
  - `enum DrawingMerge { static func text(local: String, server: String, ancestor: String?, drawingIds: DrawingIds) -> String; static func attachmentIds(merged: String, local: String, server: String, localIds: [String], serverIds: [String], drawingIds: DrawingIds) -> [String]; static func differ(local: String, server: String, drawingIds: DrawingIds) -> Bool }` with `enum DrawingIds { case all; case only(Set<String>) }`
  - `ConflictResolutionStrategy.keepBothDrawings`; `ConflictInfo.offersBothDrawings: Bool`; `ConflictInfo.allows(.keepBothDrawings)` is true only when neither side is unreadable.

- [ ] **Step 1: Write `DrawingMergeFixtureTests`** running every list of the fixture (`merge`, `attachments`, `differ`, `drawingIds`), including the optional `attached` field on `merge` cases. Run it. Expected: FAIL to compile, `DrawingMerge` doesn't exist.
- [ ] **Step 2: Implement `DrawingMerge`.** Text is handled by Unicode scalar as `DrawingNoteText` does, so a combining mark never joins a bracket. Run. Expected: PASS.
- [ ] **Step 3: Write failing resolution tests**, in the style of the existing Keep Local tests: after `.keepBothDrawings` on a Drawing note redrawn on both sides, the stored note's text and attachment list are the fixture's answers; the server's side is in history, exactly as Keep Local leaves it; the note is rebased onto the server's version and marked to sync; an unsaved editor edit is treated as Keep Local treats it; a server-only page with no blob on the device is listed and shows the existing "not yet synced" state; `.keepBothDrawings` with an unreadable side throws `ConflictResolutionError.unreadable` and changes nothing.
- [ ] **Step 4: Implement the strategy** in `SyncService.resolveConflict` as a variant of `.keepLocal`: the same transaction and history, with the local side's content and attachments replaced by the merge's before rebasing. `drawingIds` is built exactly as the fixture's rules and its `drawingIds` cases say (web: `drawingIdsFrom` in `src/lib/utils/drawingMerge.ts`): `.all` when either side is a Drawing note; otherwise the ids whose decrypted filename on either side ends `.ink.png`, plus the page-shaped ancestor ids on neither side's list; an attachment whose filename won't decrypt is not a drawing. One key, taken at the start, serves the whole resolution.
- [ ] **Step 5: Add the button** to `ConflictDetailView` after Keep Server, shown only when `conflict.offersBothDrawings`, disabled when not allowed. Strings "Keep both drawings" and a footer line with the same meaning as the web description, in all 15 languages.
- [ ] **Step 6: Run the whole suite.** Expected: `Test run with N tests ... passed`, N greater than 1,414, no `✘`.
- [ ] **Step 7: Commit.** `feat(ios): keep both drawings when a conflict changed the same page`

### Task 4: Documentation and the parity matrix

**Files:**
- Modify: `docs/ARCHITECTURE.md`, `README.md`, `CLAUDE.md`, `TESTING.md`, `docs/ink-format.md` (only if it describes conflicts or `parent`), `docs/sync-protocol.md` (only its description of how a client resolves a rejection, if it lists the choices), `ios-native/README.md`, the web client's in-app documentation if it has a section per feature (find it from the command palette's "documentation" entry)

**Interfaces:**
- Consumes: the behaviour and names Tasks 1 to 3 shipped (read the code; don't describe the plan).

- [ ] **Step 1: `docs/ARCHITECTURE.md`.** Add `drawing-merge-fixture.json` to the shared-contracts table (web and iOS). Add a cross-client rule "Drawing conflicts" stating the rule in three sentences and where it is offered. In the parity matrix, split the drawing row into rows a reader can act on: Drawing notes (create, pages, rename, reorder), drawings in Markdown notes, tools (pen, highlighter, eraser, lasso, shapes), "keep both drawings" in a conflict, print or export of a Drawing note (none yet), Pencil double-tap and squeeze (not yet); TUI column says what it does with each (shows PNG attachments; conflict choices unchanged).
- [ ] **Step 2: `README.md`.** A short "Drawings" entry in the feature list and, where clients are compared, one line each. Mention the known limits already published in the v1.6.0 release notes (no print or export of a Drawing note; unsaved strokes are lost on a crash).
- [ ] **Step 3: `CLAUDE.md`.** In "Cross-Client Rules" add the drawing conflict rule with its fixture; in "Conflict Resolution" correct the list of what web offers to what its modal actually offers after Task 2; in "Testing" add the new fixture to the shared fixtures line.
- [ ] **Step 4: `TESTING.md`.** Add the new fixture and which suites run it; correct the iOS test count if it is stated.
- [ ] **Step 5: Check every statement against the code** (`grep` for each named function, file and string), and run `npm run check` and the repository's document checks if `repo-checks.yml` runs any locally runnable script. Expected: pass.
- [ ] **Step 6: Commit.** `docs: drawings, their conflict rule and the parity matrix`
