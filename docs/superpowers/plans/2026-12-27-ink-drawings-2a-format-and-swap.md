# Ink drawings 2A: file format, web swap and version-held uploads — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Everything the drawing canvas needs beneath it: the drawing file format with its fixtures, a one-write "replace attachment" on web, web history that can't be overwritten, and uploads for attachments that only a stored version still references.

**Architecture:** A new top-level `ink/` directory holds framework-free TypeScript (no DOM, no dependencies; deflate is injected) that reads and writes the ink chunk of a PNG and validates its payload. Web gains `noteService.replaceAttachment`, which writes the pre-swap version, the new blob, and the note's list, text and hash in one IndexedDB transaction. Each client's "is this owed blob still wanted" test also counts versions of notes outside the bin.

**Tech Stack:** TypeScript (Vitest, happy-dom, fake-indexeddb, pako on web only), Swift Testing, Rust.

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md` (sections "The drawing file", "How a drawing is saved", "Storage", prerequisite 6). No canvas, rendering or UI for drawing is in this plan; that is plan 2B.

## Global Constraints

- No change to the server, the sync protocol, or any encrypted, hashed or wire format.
- British English in code comments, documentation and strings. No native browser controls.
- A new string goes into every locale file of its component (web: 15 files in `src/locales/`; a value identical to en-GB fails `locales.test.ts` except in en-US, so translate it).
- Tests must not sleep or use the wall clock.
- Android is parked: don't touch `android-native/`.
- `project.pbxproj` is not edited in this plan.
- `ink/` imports nothing from `src/`, from `node_modules`, or from the DOM. `import type` where only types are used (`verbatimModuleSyntax`).
- Everything read from a drawing file is untrusted. Anything outside the limits means "not a drawing"; it never throws to the caller of `readInk`.
- Commit after each task with `BEADS_SYNC_BRANCH=track git commit`; don't commit `.beads/issues.jsonl` by hand (the hook stages it).
- A drawing blob must stay under 2.5 MB (enforced by the engine in 2B; `writeInk` here doesn't resize pixels).

## Facts the tasks rely on

- The server stores a blob only if its id was once in an **accepted note's** attachment list (`server/src/db/attachments.rs:185`); a version listing it doesn't count. So this plan uploads version-held blobs whose reference the server already has. A blob whose reference never reached the server (two saves between syncs) stays on its device, as the spec's Storage section accepts.
- Web versions are keyed `${noteId}:${version}` and written with `put` (`versionRepository.ts:24,43`), so a second snapshot at the same number replaces the first.
- Web's `deleteUnreferencedAttachments` keeps any blob a note or stored version lists (`storageCleanupService.ts:27-72`).
- iOS already has the swap (`NoteRepository+ReplaceAttachment.swift`); it is the model for Task 2.

## Review Focus

1. A swap interrupted part-way (the transaction aborts, or encryption fails): the note, its versions and the old blob must be exactly as before, and no new blob left referenced.
2. A swap on a note whose current content already has a version: no duplicate version, and the existing one is untouched.
3. A note in the bin whose version lists an owed blob: the blob waits, as live references do, until the note is restored.
4. A drawing file built to exhaust memory (a small chunk that inflates to gigabytes, or a stroke claiming millions of points): `readInk` returns `none` without allocating past the cap.
5. A PNG with two `joIK` chunks, a chunk after `IDAT`, or a truncated chunk: `none`, never a throw, and `writeInk` on a file that already has a chunk leaves exactly one.

---

### Task 1: Web history is never overwritten

**Files:**
- Modify: `src/lib/services/versionRepository.ts`
- Modify: `src/lib/components/EditorPane.svelte` (the pre-restore snapshot near :1408), `src/lib/components/VersionHistoryModal.svelte` (near :130)
- Test: `src/lib/services/versionRepository.test.ts` (create if absent)

**Interfaces:**
- Produces: `versionRepository.snapshot(note: Note, metadata: { syncedAt: string; reason: 'sync' | 'manual-sync' }): Promise<{ version: NoteVersion | null; noteVersion: number }>`.
  - Skips (returns `version: null`, `noteVersion: note.version`) when **any** stored version of the note has identical `content` and the same attachment ids in the same order.
  - Otherwise stores the snapshot under the first number ≥ `note.version` that no stored version of the note uses, and returns `noteVersion` = that number + 1. The caller must save the note with `version = noteVersion` so the next snapshot can't collide.
- Produces: `versionRepository.buildSnapshot(note, metadata, existing: NoteVersion[]): { version: NoteVersion | null; noteVersion: number }` — the same decision as a pure function over the note's stored versions, for use inside another transaction (Task 2).
- `createVersion` stays for its existing callers, but must refuse to replace: if `${note.id}:${note.version}` is stored with different content, it stores under the next free number instead (and returns that version).

- [ ] **Step 1: Write the failing tests** in `versionRepository.test.ts` (fake-indexeddb, as other repository tests set it up):
  - `a second snapshot at the same version number keeps the first`: store a note at version 3 with content `a`, `createVersion`; change content to `b`, keep version 3, `createVersion`; expect two versions, contents `a` and `b`, numbers 3 and 4.
  - `snapshot reports the version number the note must move to`: `snapshot` on a note at version 3 with nothing stored returns `noteVersion === 4` and stores `:3`.
  - `snapshot skips content and attachments already in history, wherever they are`: versions 1 (`a`) and 2 (`b`) stored, note content `a` → `version === null`, still two versions.
  - `a changed attachment list alone is a new snapshot`: same content, different attachment ids → stored.
- [ ] **Step 2: Run** `npx vitest run src/lib/services/versionRepository.test.ts` — Expected: FAIL (first test finds one version; `snapshot` undefined).
- [ ] **Step 3: Implement** `buildSnapshot`, `snapshot` and the non-replacing `createVersion`.
- [ ] **Step 4:** In the two restore paths, replace the bare `createVersion(note, …)` before a restore with `snapshot`, and save the note at the returned `noteVersion` in the restore write (pass it through `noteService.restoreVersion` as an optional fourth field `version?: number` on its second argument's sibling: add a third parameter `noteVersion?: number`).
- [ ] **Step 5: Run** `npx vitest run src` and `npm run check` — Expected: all pass, no type errors.
- [ ] **Step 6: Commit** `fix(web): a version snapshot never replaces a stored version`.

### Task 2: Web replaces an attachment in one write

**Files:**
- Modify: `src/lib/services/noteService.ts`, `src/lib/services/attachmentService.ts`
- Test: `src/lib/services/noteService.replaceAttachment.test.ts`

**Interfaces:**
- Consumes: `versionRepository.buildSnapshot` (Task 1); `rewriteAttachmentReferences(content, idMap)` (`src/lib/utils/attachmentMarkdown.ts:28`); `advanceContentHash(note)`.
- Produces: `attachmentService.prepareAttachment(file: File): Promise<{ attachment: Attachment; blob: ArrayBuffer; thumbnail?: <whatever storeThumbnail takes> }>` — everything `addAttachment` does up to, but not including, the writes. `addAttachment` is rewritten to call it and then store, with unchanged behaviour.
- Produces: `noteService.replaceAttachment(noteId: string, oldAttachmentId: string, file: File): Promise<{ note: Note; attachment: Attachment }>`:
  1. All crypto first (prepare the new attachment; decrypt, rewrite and re-encrypt the note's content with `oldId → newId`; compute the hash on a copy of the note).
  2. Then **one** `readwrite` transaction over `STORES.NOTES`, `NOTE_VERSIONS`, `ATTACHMENTS`, `THUMBNAILS` with no await on anything but that transaction's own requests: read the note again and fail with a new `NoteChangedError` if its `contentHash` differs from the one read in step 1; write the pre-swap snapshot from `buildSnapshot` (unless it says skip); write the blob and thumbnail; write the note with the new list (new attachment in the old one's position), new text, new hash, `version` from `buildSnapshot`, `modifiedAt` now.
  3. Throws `NotFoundError` for an unknown note, `NoteReadOnlyError` for a locked or archived note, `ApplicationLockedError` without a key, and a new `AttachmentNotOnNoteError` when the note doesn't list `oldAttachmentId`. Nothing is written in any of those cases.
  4. Never deletes the old blob. Marks the note for sync exactly as `updateNote` does for a content change (same `noteRepository` bookkeeping fields; read `noteRepository.update` and reproduce what it sets, or extract a shared pure helper).

- [ ] **Step 1: Write the failing tests:**
  - `swaps the id in the list and the text, and moves the hash`: note with attachment A and content `x ![d](attachment:A) y`; after replace, list is `[B]`, decrypted content has `attachment:B` and no `attachment:A`, `contentHash` changed and `parentHash` is the old hash, B's blob is stored.
  - `keeps the position of the replaced attachment` among three.
  - `the note as it was is in history, with the old attachment`: exactly one new version whose attachments are `[A]` and whose decrypted content has `attachment:A`; A's blob still stored.
  - `two swaps offline keep both earlier drawings`: A→B→C gives versions listing `[A]` and `[B]`, all three blobs stored.
  - `a swap with unchanged history content writes no duplicate version` (Review Focus 2).
  - `refuses a locked note`, `refuses an archived note`, `refuses an id the note doesn't list`: each rejects, and note, versions and blob store are deep-equal to before.
  - `an aborted write leaves everything as it was` (Review Focus 1): make the note store's `put` fail inside the transaction (spy on the transaction's store, or feed a note whose re-read hash differs to hit `NoteChangedError`); expect rejection, no new version, no new blob, note unchanged.
- [ ] **Step 2: Run** the file — Expected: FAIL, `replaceAttachment is not a function`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run src` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(web): replace an attachment in one write, keeping the old one in history`.

### Task 3: Web uploads an owed blob that a version still holds

**Files:**
- Modify: `src/lib/services/syncService.ts` (`owedIdsInUse` ~:1181, `processAcceptedNotes` ~:784-799, `attachmentNames`)
- Test: `src/lib/services/syncService.protocol.test.ts`

**Interfaces:**
- An owed id counts as in use when a note outside the bin lists it, **or a stored version of a note outside the bin lists it**.
- When a push without an owed id is accepted, the id stays owed if a version of that note lists it.
- `attachmentNames` finds a filename in versions when no note lists the id.

- [ ] **Step 1: Write the failing tests** beside the existing ones at :766-789:
  - `sends an owed blob that only a version of the note still lists`: note pushed with A deferred (owed), a version listing A stored, note then drops A; next sync's blob-only push contains A.
  - `keeps a blob owed when the push that drops it is accepted, if a version lists it`.
  - `a binned note's version-held blob waits until the note is restored` (Review Focus 3).
  - `names a refused blob that only a version lists` (413 alone → message contains its filename).
  - The two existing "does not send an owed blob whose attachment was removed / a pull took off" tests must still pass unchanged (they have no version).
- [ ] **Step 2: Run** `npx vitest run src/lib/services/syncService.protocol.test.ts` — Expected: the four new tests FAIL.
- [ ] **Step 3: Implement** the three edits.
- [ ] **Step 4: Run** `npx vitest run src` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `fix(web): upload an owed attachment that history still holds`.

### Task 4: Web fetches a version's missing attachments before restoring it

**Files:**
- Modify: `src/lib/services/noteService.ts` (`restoreVersion`), `src/lib/errors` (new `VersionAttachmentsMissingError`), the two restore call sites, `src/locales/*.json` (15)
- Test: `src/lib/services/noteService.test.ts` (or the file that already tests `restoreVersion`)

**Interfaces:**
- Consumes: `attachmentRepository.getBlob`, `repairAttachment(id): Promise<'repaired' | 'not-on-server' | 'failed'>` (`vaultHealthService.ts:166`).
- `restoreVersion` first checks every attachment of the version: present locally, else `repairAttachment`. If any is still missing it throws `VersionAttachmentsMissingError` (carrying the count) **before changing anything**.
- New string `versionHistory.attachmentsMissing`: en-GB "This version can't be restored here: {count, plural, one {an attachment} other {# attachments}} from it never reached this device or the server. Nothing was changed." Shown where the call sites show restore errors today (inline or toast; no native dialogs).

- [ ] **Step 1: Write the failing tests:** `restoring a version fetches an attachment this device lacks` (repair mocked to store the blob → restore succeeds, list restored); `a version whose attachment is nowhere is not restored, and the note is unchanged` (repair → `'not-on-server'`; rejects with `VersionAttachmentsMissingError`; note deep-equal to before).
- [ ] **Step 2: Run** — Expected: both FAIL (restore succeeds without the blob).
- [ ] **Step 3: Implement**, add the string to all 15 locale files, show it at both call sites.
- [ ] **Step 4: Run** `npx vitest run src` and `npm run check` — Expected: pass, including `locales.test.ts`.
- [ ] **Step 5: Commit** `fix(web): don't restore a version whose attachments can't be had`.

### Task 5: iOS uploads an owed blob that a version still holds

**Files:**
- Modify: `ios-native/Jottery/Jottery/Database/AttachmentRepository.swift` (`liveReferences()` :133)
- Test: `ios-native/Jottery/JotteryTests/SyncProtocolTests.swift`

**Interfaces:**
- `liveReferences()` also returns the attachment lists of **numbered** versions (not device-local: `NOT NoteVersionRecord.isDeviceLocalSQL`) whose note has `deleted = 0`. Its other callers must be checked: if any needs notes only, add a separate `uploadableReferences()` and use that from `sendableOwedBlobs()` instead.

- [ ] **Step 1: Change the test** `anAttachmentTakenOffItsNoteIsNotSent` (~:897) into two: `anOwedBlobHistoryStillHoldsIsSent` (acceptance has made a numbered version listing it → the blob-only push contains it) and `anOwedBlobNothingHoldsIsNotSent` (delete the note's versions first → not sent). Add `aBinnedNotesVersionHeldBlobWaits` (Review Focus 3). `aBinnedNotesBlobsWaitUntilItIsRestored` (:875) must pass unchanged.
- [ ] **Step 2: Run** `xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests/SyncProtocolTests` from `ios-native/Jottery` — Expected: `anOwedBlobHistoryStillHoldsIsSent` FAILS.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the whole `-only-testing:JotteryTests` — Expected: pass.
- [ ] **Step 5: Commit** `fix(ios): upload an owed attachment that history still holds`.

### Task 6: TUI uploads an owed blob that a version still holds

**Files:**
- Modify: `tui/src/repository/attachment.rs` (`list_owed` :129)
- Test: `tui/src/ui/operations/sync.rs` tests (~:4768-4830)

**Interfaces:**
- `list_owed`'s in-use set adds `SELECT v.attachments FROM note_versions v JOIN notes n ON n.id = v.note_id WHERE n.deleted = 0 AND v.pushed = 1 AND v.attachments != '[]'`.

- [ ] **Step 1: Change the test** `a_blob_owed_for_an_attachment_since_removed_is_not_sent` (:4808) into `an_owed_blob_history_still_holds_is_sent` and `an_owed_blob_nothing_holds_is_not_sent` (versions deleted first); add `a_binned_notes_version_held_blob_waits`. `a_binned_note_keeps_its_owed_blob_until_it_is_restored` must pass unchanged. No assertion message may print a sync error or use a literal password (CodeQL flags both).
- [ ] **Step 2: Run** `cargo test --no-fail-fast owed` in `tui/` — Expected: the "is_sent" test FAILS.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --no-fail-fast` and `cargo clippy --all-targets` — Expected: pass, no warnings.
- [ ] **Step 5: Commit** `fix(tui): upload an owed attachment that history still holds`.

### Task 7: The ink codec

**Files:**
- Create: `ink/src/format.ts` (types, limits, validation), `ink/src/png.ts` (chunk reading and writing, CRC-32), `ink/src/index.ts` (exports), `ink/README.md` (what the directory is, who imports it, the no-dependency rule)
- Create: `src/lib/utils/inkCodec.ts` (web's pako-backed `InkCodec`)
- Test: `ink/src/format.test.ts`, `ink/src/png.test.ts`, `src/lib/utils/inkCodec.test.ts`
- Modify: `tsconfig.json` (include `ink/**/*.ts`), `vitest.config.ts` (tests and coverage include `ink/**`), `Dockerfile` (`COPY ink ./ink` beside the other copied paths), `.github/workflows/webview-bundles.yml` and `ios-tests.yml` path filters (`ink/**`)

**Interfaces (Produces):**

```ts
export const INK_CHUNK = 'joIK';
export const INK_VERSION = 1;
export const PAGE_WIDTH = 1000;   // units
export const PAGE_HEIGHT = 1414;
export const LIMITS = {
  payloadBytes: 8 * 1024 * 1024,  // inflated JSON
  strokes: 20_000,
  pointsPerStroke: 20_000,
  points: 1_000_000,              // whole drawing
};

export type Paper = 'plain' | 'ruled' | 'grid' | 'dots';
export type Tool = 'pen' | 'pencil' | 'shade';

export interface Stroke {
  id: string;        // UUID v4
  tool: Tool;
  colour: string;    // /^#[0-9a-f]{6}$/
  width: number;     // tenths of a unit, integer 1..2000
  opacity: number;   // integer 1..100
  pts: number[];     // flat, 4 per point: x, y (tenths of a unit), pressure 0..255, tilt 0..90
                     // first point absolute, later x and y are deltas from the previous point
  [unknown: string]: unknown;   // kept on save
}
export interface Drawing {
  v: 1;
  page: { w: 1000; h: 1414; paper: Paper; [unknown: string]: unknown };
  strokes: Stroke[];
  parent: string | null;        // attachment id (UUID) this was edited from
  [unknown: string]: unknown;
}
export interface InkCodec {
  deflate(data: Uint8Array): Uint8Array;                 // zlib stream
  inflate(data: Uint8Array, maxBytes: number): Uint8Array | null;  // null if larger or corrupt; must stop at maxBytes
}
export type InkRead =
  | { kind: 'drawing'; drawing: Drawing }
  | { kind: 'newer'; v: number }     // show the picture, don't offer editing
  | { kind: 'none' };                // a plain image, or anything malformed

export function validateDrawing(value: unknown): InkRead;
export function newDrawing(paper: Paper, parent: string | null): Drawing;
export function readInk(png: Uint8Array, codec: InkCodec): InkRead;      // never throws
export function writeInk(png: Uint8Array, drawing: Drawing, codec: InkCodec): Uint8Array; // throws TypeError if png isn't a PNG with IDAT
export function absolutePoints(stroke: Stroke): number[];   // deltas undone
export function isInkFilename(name: string): boolean;       // ends '.ink.png', case-insensitive
```

Rules the tests pin:
- Decoded absolute coordinates must lie in x `0..10000`, y `0..14140`; `pts.length` a non-zero multiple of 4; every number a safe integer. `page.w`/`page.h` must be exactly 1000/1414. `v` must be a positive integer: `1` → validate fully; `> 1` → `newer`; anything else → `none`.
- `readInk`: signature and every chunk's length and CRC checked up to and including the first `IDAT`; exactly one `joIK`, before the first `IDAT`; otherwise `none`. JSON parsed only after `inflate` returned within `LIMITS.payloadBytes`. `__proto__`/`constructor` keys in the payload must not pollute anything (parse, then copy own enumerable keys; test it).
- `writeInk` removes any existing `joIK` and inserts one immediately before the first `IDAT`; all other chunks byte-identical and in order.
- Web's codec uses pako's streaming `Inflate` and stops feeding once output passes `maxBytes` (Review Focus 4: test with a chunk that inflates to 64 MB of zeros and assert `null`, with the bytes produced capped).

- [ ] **Step 1: Write the failing tests** — `png.test.ts`: CRC-32 of `"123456789"` is `0xCBF43926`; round trip (write then read gives a deep-equal drawing, unknown fields at all three levels included); chunk placed directly before first IDAT; second write leaves one chunk; two chunks → `none`; chunk after IDAT → `none`; bad CRC → `none`; truncated file at every byte length of a small sample never throws; not a PNG → `none` from read, `TypeError` from write. `format.test.ts`: a table of invalid drawings each giving `none` (colour `#GGGGGG`, `red`, width 0, opacity 101, tool `brush`, non-UUID id, `pts` length 6, coordinate 10001 after deltas, stroke count over limit, points over limit, `page.w` 999, `parent` not a UUID or null); `v: 2` → `newer`; `v: 0`, `v: 1.5`, `v: "1"` → `none`; prototype-pollution case; `absolutePoints`; `isInkFilename`. `inkCodec.test.ts`: deflate/inflate round trip; the 64 MB bomb → `null`; corrupt stream → `null`. A minimal valid PNG for tests is built in a test helper `ink/src/testPng.ts` (1×1 grey, IDAT made with the codec under test passed in), not committed as a binary.
- [ ] **Step 2: Run** `npx vitest run ink src/lib/utils/inkCodec.test.ts` — Expected: FAIL (modules missing) once the vitest include is added; add the config first so the failure is the right one.
- [ ] **Step 3: Implement** `format.ts`, `png.ts`, `index.ts`, `inkCodec.ts`, the config, Dockerfile and workflow edits.
- [ ] **Step 4: Run** `npx vitest run`, `npm run check`, `npm run build`, and in `webview-bundles/` `npm run check:dist` — Expected: all pass; `dist/` unchanged.
- [ ] **Step 5: Commit** `feat(ink): the drawing file format, read and written`.

### Task 8: Fixtures and the format document

**Files:**
- Create: `docs/ink-format.md`, `docs/ink-fixture/cases.json`, `docs/ink-fixture/*.png`, `ink/scripts/make-fixtures.mjs` (Node, uses `node:zlib`; deterministic output; run by hand, output committed)
- Test: `ink/src/fixture.test.ts`
- Modify: fixture lists in `TESTING.md` (~:94-102), `CLAUDE.md` (~:292, Testing section) and `docs/ARCHITECTURE.md` (~:95); `.github/workflows` path filters that name `docs/*-fixture.json` gain `docs/ink-fixture/**` (iOS and TUI filters only if those suites read it — in this plan only web does, so add it to none of them and say so in `docs/ink-format.md`: iOS runs the fixtures from plan 4).

**Interfaces:**
- `cases.json`: `{ "version": 1, "cases": [{ "file": string, "expect": "drawing" | "newer" | "none", "strokes"?: number, "points"?: number, "why": string }] }`.
- Cases, at least: `valid.ink.png` (3 strokes, one per tool); `unknown-fields.ink.png` (extra keys at drawing, page and stroke level — the test asserts they survive `readInk` → `writeInk` → `readInk`); `newer-version.ink.png` (`v: 2`); `plain.png` (no chunk); `bad-crc.ink.png`; `chunk-after-idat.ink.png`; `two-chunks.ink.png`; `not-deflate.ink.png`; `bomb.ink.png` (inflates past the limit; keep the file under 100 KB); `bad-colour.ink.png`; `out-of-range.ink.png`; `too-many-points.ink.png`; `truncated.ink.png`; `not-json.ink.png`.
- `docs/ink-format.md` describes: filename and mime type, the chunk (name, why unsafe-to-copy, position), the payload field by field with units and ranges, the delta encoding with a worked three-point example, the limits, the compatibility rules (unknown fields kept; higher `v` shown not edited), the validation outcome ("not a drawing" → plain image), how the fixtures are regenerated, and that pixels are a rendering of the strokes (pixel rules arrive with the engine).

- [ ] **Step 1: Write the failing test** `fixture.test.ts`: reads `cases.json` (path resolved from `__dirname`, as `noteTitle.fixture.test.ts` does), asserts at least 14 cases, and for each: `readInk(...).kind === expect`; where given, stroke and point counts; for every `drawing` case the write-and-read-again round trip is deep-equal. Also: every `.png` in the directory is named in `cases.json`.
- [ ] **Step 2: Run** `npx vitest run ink/src/fixture.test.ts` — Expected: FAIL, `cases.json` not found.
- [ ] **Step 3: Write** the generator, run it, commit its output; write `docs/ink-format.md`; update the three fixture lists.
- [ ] **Step 4: Run** `npx vitest run`, `npm run check`, `./scripts/check-tracked-files.sh` (or whatever the Tracked Files workflow runs) — Expected: pass.
- [ ] **Step 5: Commit** `docs(ink): the format document and its fixtures`.

### Task 9: TUI only marks a version pushed when its note was accepted (`jottery-spqi`)

Added at the owner's request. The server stores a version only if its note was accepted in the same push (`server/src/api/sync.rs:709-722`); `record_push` marks every version of the batch pushed (`tui/src/ui/operations/sync.rs:727`), so a rejected note's versions are never sent again.

**Files:**
- Modify: `tui/src/ui/operations/sync.rs` (`record_push`), `tui/src/repository/note_version.rs` if `mark_pushed` needs a narrower form
- Test: `tui/src/ui/operations/sync.rs` tests

**Interfaces:**
- After a push, a version is marked pushed only if its note's id is in the response's `accepted` list **and** was in this batch. Versions of rejected or unanswered notes stay `pushed = 0` and go with the note's next accepted push.

- [ ] **Step 1: Write the failing tests:** `a_rejected_notes_versions_are_sent_again_once_it_is_accepted` (two notes with unpushed versions, the stub server accepts one and rejects the other; after the sync the rejected note's versions are still unpushed; resolve the rejection so the next push is accepted and assert that push carries those versions) and `an_accepted_notes_versions_are_not_sent_twice`. No assertion message may print a sync error.
- [ ] **Step 2: Run** `cargo test --no-fail-fast versions_are` in `tui/` — Expected: the first test FAILS (versions already marked pushed).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --no-fail-fast` and `cargo clippy --all-targets` — Expected: pass, no warnings.
- [ ] **Step 5: Commit** `fix(tui): keep a rejected note's versions unsent until it is accepted`, then `bd close jottery-spqi`.
