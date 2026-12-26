# Ink drawings, step 1B: push splitting — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A note whose unsent attachment blobs together exceed the account's upload limit syncs, on web, iOS and the TUI, by sending the note first and the blobs that don't fit in later pushes.

**Architecture:** Each client budgets a push by its real encoded size, defers blobs that don't fit, records them as owed once their note is accepted, and sends owed blobs in blob-only pushes, halving the budget on a 413. Server-requested repairs join the same owed queue. A blob refused on its own is named to the user and the rest of the sync goes on.

**Tech Stack:** TypeScript and Vitest (web), Swift 6 and Swift Testing (iOS), Rust and `cargo test` (TUI).

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md`, "Constraints", "Storage" and prerequisite 7; `docs/sync-protocol.md`, "Push" and "Attachments".

## Global Constraints

- No server or protocol change. Blob-only pushes are `{ notes: [], attachments: [...], versions: [] }`, as repair pushes already are. A blob never goes before the note that references it.
- `attachmentsAuthoritative` is sent on note pushes exactly as today and never on blob-only pushes.
- A reference whose blob is missing is never treated as a deleted attachment.
- British English. Every new string in every locale file of its component (web 15, iOS 15, TUI 14).
- Tests never sleep or depend on the wall clock.
- **This plan runs after step 1A.** There, iOS `NoteRepository.addAttachment` and `removeAttachment` gained a `key:` parameter, and `removeAttachment` keeps a blob while any note or version references it. Where a test below calls them without `key:`, add it.
- Don't edit `project.pbxproj`. Android is parked.
- Commit after each task with `BEADS_SYNC_BRANCH=track git commit`, ending the message with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`. Never commit to `main`.

## Review Focus

1. **A vault older than the `uploaded`/`pushed` column, where 0 means "unknown", not "owed".** Blobs there must not all be re-uploaded. Tests in Tasks 4 and 7: a row at 0 for a note already synced is not sent by the owed-blob push.
2. **An owed blob whose local file has gone (cleanup, or deleted attachment) before it is sent.** It is dropped from the queue without an error and without a push. Tests in Tasks 2, 4 and 7.
3. **A note deleted, or its attachment removed, while its blobs are still owed.** The owed blob is not sent. Tests in Tasks 2, 4 and 7.
4. **The storage quota is reached part-way through owed blobs (507).** Treated as the quota case is today; blobs stay owed; no "too large" message. Tests in Tasks 2, 4 and 7.
5. **Two devices: the second pulls the note before its blobs arrive, and edits and pushes it.** Its push must not drop or re-id the missing references, and the blobs arrive on a later pull. Test in Task 2 (web pull keeps the reference and stores the blob when the note is re-announced unchanged) and Task 6 (iOS).

---

Web push path next.
## Findings
- **Upload limit:** no client learns it. `/sync/status` has no such field, and the figure in the 413 body is prose. Plan: 4 MB budget per push, halved on 413, and an error only when a blob is refused alone.
- **Budgets today:** web and iOS use 4 MB. The TUI uses 8 MB, over the server's 5 MB default, and checks it only after adding a note.
- **Encoding:** web counts one base64 layer. iOS counts both (`LENGTH(data)` is the stored JSON, times 4/3). The TUI measures the real payload.
- **413 today:** web and iOS split between notes, then leave a lone note pending with a message naming no attachment. The TUI has no 413 case, so the push error ends the sync before the pull. It has the fault, in a worse form.
- **Tracking today:** web has `uploadedAttachmentIds` per note, iOS `attachments.uploaded`, the TUI `attachments.pushed`. None can say "note accepted, blob still to go".
- **Traps:** iOS marks every reference of an accepted note as uploaded, sent or not. A web pull lists every remote attachment as uploaded.
- **Repairs:** the server's `attachmentWarnings` will name deferred blobs. iOS and the TUI repair in one unsplit push, which has the same fault. The tasks merge repairs into the new "owed" queue.
- **State:** iOS and the TUI use column value 2 for "owed", so no migration. Treating every 0 as owed would re-upload blobs from vaults older than the column.
- **Pull, all clients:** a reference without a blob is kept. Known ids come from stored blobs, so the re-announced note brings the blob, which is stored even if the note is unchanged. The TUI also fetches up to 50 missing blobs per sync.
- **Missing blob shown today:** web gives an error on opening and lists it in Vault Health; iOS shows "data not available"; the TUI says so on viewing.
- **Pull violation, iOS only:** Keep Both gives a missing blob a new id no server has, so it never arrives. Duplicate drops the reference (Task 6).
- **For the ink tasks:** a blob arriving for an unchanged note doesn't refresh an open web or iOS editor.
- **Not covered:** with quotas enforced, version text counts towards the limit and still can't be split from its note.
- **Existing tests:** all three suites exercise batching between notes; none covers one note with several blobs.

## Test commands
- Web: `npx vitest run src/lib/services/syncService.protocol.test.ts src/lib/services/syncService.test.ts src/lib/services/syncRepository.test.ts src/lib/utils/base64.test.ts src/locales/locales.test.ts && npm run check`
- iOS (from `ios-native/Jottery`): `xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests`
- TUI: `cd tui && cargo test --no-fail-fast`

## Web

### Task 1: Count both base64 layers

**Files:** Modify `src/lib/utils/base64.ts`, `src/lib/services/syncService.ts:700-706`. Create `src/lib/utils/base64.test.ts`

**Interfaces:** Consumes: `cryptoService.encryptBinary`. Produces: `base64Length(bytes: number): number`, `pushedBlobBytes(plainBytes: number): number`

- [ ] Step 1: Write the failing test
```ts
it.each([0, 1, 2, 3, 1000, 100_001])('pushedBlobBytes is exact for %i bytes', async size => {
  const key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt']);
  const stored = new TextEncoder().encode(JSON.stringify(await cryptoService.encryptBinary(new ArrayBuffer(size), key)));
  expect(pushedBlobBytes(size)).toBe(arrayBufferToBase64(stored).length);
});
```
- [ ] Step 2: Run it; Expected: FAIL with `pushedBlobBytes` not exported
- [ ] Step 3: Implement both functions, and use `pushedBlobBytes(attachment.size)` in `estimatePushBytes`
```ts
const GCM_TAG_BYTES = 16;
const BLOB_JSON_BYTES = 41; // {"ciphertext":"","iv":"<16 characters>"}
export const base64Length = (bytes: number) => Math.ceil(bytes / 3) * 4;
export const pushedBlobBytes = (plain: number) =>
  base64Length(BLOB_JSON_BYTES + base64Length(plain + GCM_TAG_BYTES));
```
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit — `git add src/lib/utils/base64.ts src/lib/utils/base64.test.ts src/lib/services/syncService.ts`; `fix(web): size pushes by what attachments really take up`

### Task 2: Send a note first, then the blobs that don't fit

**Files:** Modify `src/lib/types/sync.ts:35-45`, `src/lib/services/syncRepository.ts`, `src/lib/services/syncService.ts:104-109, 665-698, 735-771, 877-977, 1028-1140`. Test `src/lib/services/syncService.protocol.test.ts:502-673`, `src/lib/services/syncRepository.test.ts`

**Interfaces:** Consumes: Task 1. Produces:
- `NoteSyncMetadata.pendingAttachmentIds?: string[]` (note accepted, blob still to send)
- `syncRepository.getOwedAttachmentIds(): Promise<string[]>`
- `syncRepository.oweAttachments(noteId: string, ids: string[]): Promise<void>`
- `syncRepository.settleOwedAttachments(ids: string[], uploaded: boolean): Promise<void>`: removes the ids from every note, adding them to `uploadedAttachmentIds` if `uploaded`
- `SyncService.sendOwedBlobs(endpoint: string, apiKey: string): Promise<string[]>`: returns ids refused on their own

- [ ] Step 1: Write the failing tests. In "pushes the server refuses", give `serveWithLimit` a second parameter `failAt?: number`, answering 500 when `pushes.length === failAt`, and add:
```ts
const BLOB = 1.6 * MB; // about 2.1 MB in a push, so two never fit together
async function noteWithBlobs(n: number, sizes: number[]): Promise<string[]> {
  const { attachmentRepository } = await import('./attachmentRepository');
  const ids = sizes.map((_, i) => ID(200 + 10 * n + i));
  for (const [i, id] of ids.entries()) await attachmentRepository.storeBlob(id, new Uint8Array(sizes[i]).buffer);
  const filename = await encrypted('plan.png');
  await noteWithBlob(n, 16, { attachments: ids.map((id, i) => ({ id, filename, mimeType: 'image/png', size: sizes[i], data: id })) });
  return ids;
}

it('sends a note whose blobs exceed the limit together, in pushes that each fit', async () => {
  const ids = await noteWithBlobs(1, [BLOB, BLOB, BLOB]);
  serveWithLimit(5 * MB);
  await syncService.syncNow();
  expect(pushes.map(p => p.notes.length)).toEqual([1, 0, 0]);
  expect(pushes[0].notes[0].attachments.map(a => a.id)).toEqual(ids);
  expect(pushes.map(p => p.attachmentsAuthoritative)).toEqual([true, undefined, undefined]);
  expect(pushes.flatMap(p => p.attachments.map(a => a.id)).sort()).toEqual(ids);
  expect(pushes.every(p => payloadBytes(p) <= 5 * MB)).toBe(true);
  expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
});

it('carries on with the blobs still to go after a failure part-way', async () => {
  const ids = await noteWithBlobs(1, [BLOB, BLOB, BLOB]);
  serveWithLimit(5 * MB, 2);
  await syncService.syncNow();
  const sent = pushes[0].attachments.map(a => a.id);
  pushes = [];
  serveWithLimit(5 * MB);
  await syncService.syncNow();
  expect(pushes.flatMap(p => p.notes)).toEqual([]);
  expect(pushes.flatMap(p => p.attachments.map(a => a.id)).sort()).toEqual(ids.filter(id => !sent.includes(id)));
});

it('halves blob pushes for an account with a lower limit', async () => {
  await noteWithBlobs(1, [600 * 1024, 600 * 1024, 600 * 1024]);
  serveWithLimit(MB);
  await syncService.syncNow();
  expect(await syncRepository.getOwedAttachmentIds()).toEqual([]);
});

it('does not send a deferred blob twice when the server warns about it', async () => {
  const ids = await noteWithBlobs(1, [BLOB, BLOB]);
  serve(() => ({}), b => b.notes.length ? { ...accept(b), attachmentWarnings: [{ noteId: ID(1), attachmentIds: [ids[1]] }] } : {});
  await syncService.syncNow();
  expect(pushes.flatMap(p => p.attachments.map(a => a.id))).toEqual(ids);
});
```
  In `isolates the one note that can never fit…`, note 2 now syncs: expect `needsSync` false and `getOwedAttachmentIds()` equal to `[ID(102)]`. In `syncRepository.test.ts`: `oweAttachments('n', ['a'])`, then `updateNoteSyncMetadata('n', { uploadedAttachmentIds: ['a'] })` as a pull does, leaves `getOwedAttachmentIds()` at `['a']`.
- [ ] Step 2: Run; Expected: FAIL with `getOwedAttachmentIds is not a function`, and one push holding all three blobs
- [ ] Step 3: Implement:
  - `attachmentsOnServer` leaves out `pendingAttachmentIds`.
  - `collectAttachmentsForBatch(batchNotes, forceAll, maxBytes): Promise<{ blobs: Map<string, string>; deferred: Set<string> }>` starts from the notes' content length and defers any blob that would pass `maxBytes`, by its real encoded length.
  - `processPushBatch` and `pushNotes` gain `maxBytes = SYNC_PUSH_MAX_BYTES`. On a 413 for a single note with unsent blobs and `maxBytes > 0`, `pushNotes` retries once with `maxBytes` 0. Only a note refused without blobs counts as refused.
  - `processAcceptedNotes` gains `deferred`, and stores that note's deferred ids, plus earlier pending ones not just sent, as `pendingAttachmentIds`. A note that isn't accepted owes nothing.
  - `handleAttachmentWarnings(warnings)` calls `oweAttachments` for blobs held here (check with `listAllIds`) and reports the others as now. Delete its push loop.
  - `push()` also proceeds when only owed blobs exist, and calls `sendOwedBlobs` last. Errors other than 413 propagate; the pull still runs.
```ts
const queue = await syncRepository.getOwedAttachmentIds();
const refused: string[] = [];
let budget = SYNC_PUSH_MAX_BYTES;
while (queue.length > 0) {
  const group: { id: string; data: string }[] = [];
  let bytes = 0;
  while (queue.length > 0) {
    const blob = await attachmentRepository.getBlob(queue[0]);
    if (!blob) { await syncRepository.settleOwedAttachments([queue.shift()!], false); continue; }
    const data = arrayBufferToBase64(blob);
    if (group.length > 0 && bytes + data.length > budget) break;
    group.push({ id: queue.shift()!, data });
    bytes += data.length;
  }
  if (group.length === 0) break;
  this.noteSyncActivity();
  try {
    await pushToServer(endpoint, apiKey, { notes: [], attachments: group, versions: [] });
    await syncRepository.settleOwedAttachments(group.map(b => b.id), true);
  } catch (error) {
    if (!(error instanceof SyncApiError) || error.status !== 413) throw error;
    if (group.length === 1) { refused.push(group[0].id); continue; }
    budget = Math.floor(bytes / 2);
    queue.unshift(...group.map(b => b.id));
  }
}
return refused;
```
- [ ] Step 4: Run; Expected: PASS, including the existing repair tests in `syncService.test.ts:470-560`
- [ ] Step 5: Commit — `git add src/lib/types/sync.ts src/lib/services/syncRepository.ts src/lib/services/syncRepository.test.ts src/lib/services/syncService.ts src/lib/services/syncService.protocol.test.ts`; `fix(web): sync a note whose attachments exceed the upload limit together`

### Task 3: Name the attachment that can't be uploaded

**Files:** Modify `src/lib/services/syncService.ts` (`push`), and all 15 of `src/locales/{de,el,en-GB,en-US,es,fr,it,ja,ko,nl,pl,pt,ru,tr,zh}.json`. Test `src/lib/services/syncService.protocol.test.ts`

**Interfaces:** Consumes: ids returned by `sendOwedBlobs`, `attachmentService.getDecryptedFilename(attachment)`. Produces: key `sync.attachmentsRefused`; `attachmentNames(ids: string[]): Promise<string[]>` (private)

- [ ] Step 1: Write the failing test. Change the file's `svelte-i18n` mock formatter to `(key, options) => options?.values?.names ? `${key}: ${options.values.names}` : key`.
```ts
it('names an attachment too large on its own, and syncs the rest', async () => {
  const error = vi.spyOn(toast, 'error');
  const [big, small] = await noteWithBlobs(1, [2 * MB, 16]);
  await noteWithBlob(2, 16);
  serveWithLimit(MB);
  const result = await syncService.syncNow();
  expect(error).toHaveBeenCalledWith('sync.attachmentsRefused: plan.png');
  expect(error).not.toHaveBeenCalledWith('sync.notesRefused');
  expect(await syncRepository.getOwedAttachmentIds()).toEqual([big]);
  expect((await syncRepository.getNoteSyncMetadata(ID(1)))?.uploadedAttachmentIds).toContain(small);
  expect((await noteRepository.getById(ID(2)))?.needsSync).toBe(false);
  expect(pulls).toHaveLength(1);
  expect(result.success).toBe(true);
});
```
- [ ] Step 2: Run; Expected: FAIL with `toast.error` not called with that message
- [ ] Step 3: Implement `attachmentNames` by finding each id's reference in `noteRepository.getAll()`, then show `toast.error` with `values: { names: names.join(', ') }`. British text, translated in each file: "Too large for your account's upload limit, so not synced: {names}. The file is safe on this device, and everything else was synced."
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit — `git add src/locales/*.json src/lib/services/syncService.ts src/lib/services/syncService.protocol.test.ts`; `feat(web): say which attachment is too large to sync`

## iOS

### Task 4: Send a note first, then the blobs that don't fit

**Files:** Modify `ios-native/Jottery/Jottery/Database/AttachmentRepository.swift:41-74`, `ios-native/Jottery/Jottery/Services/SyncService.swift:132-153, 281-450`. Test `ios-native/Jottery/JotteryTests/SyncProtocolTests.swift:657-722`, `ios-native/Jottery/JotteryTests/SyncAttachmentWarningTests.swift:29-50`

**Interfaces:** Produces:
- `AttachmentRepository.markOwed(ids: [String]) throws` (sets `uploaded = 2` on rows present)
- `AttachmentRepository.owedSizes() throws -> [(id: String, bytes: Int)]` (ordered by `rowid`)
- `SyncService.buildSyncAttachments(for: [SyncNote], budget: Int) -> (blobs: [SyncAttachment], deferred: Set<String>)`
- `SyncService.pushOwedBlobs() async throws -> [String]` (ids refused on their own)

- [ ] Step 1: Write the failing tests in `SyncProtocolTests`
```swift
private func noteWithBlobs(_ fixture: Fixture, sizes: [Int]) throws -> (note: String, blobs: [String]) {
    let note = try fixture.repo.create(content: "pages", key: key)
    let ids = try sizes.map { size in
        let id = UUID().uuidString
        try fixture.attachmentRepo.storeBlob(id: id, mimeType: "image/png", size: size, data: Data(count: size))
        try fixture.repo.addAttachment(noteId: note.id, ref: AttachmentRef(
            id: id, filename: try AttachmentFilename.encrypted("plan.png", key: key),
            mimeType: "image/png", size: size, data: id))
        return id
    }
    return (note.id, ids)
}
private func limitPushes(to limit: Int, failingAt failure: Int? = nil) {
    ScriptedServerProtocol.pushHandler = { request in
        if ScriptedServerProtocol.pushRequests.count == failure { return .init(status: 500) }
        let bytes = request.attachments.reduce(0) { $0 + $1.data.utf8.count }
        return bytes > limit ? .init(status: 413) : ScriptedServerProtocol.acceptEverything(request)
    }
}

@Test func aNoteWhoseBlobsExceedTheLimitTogetherSyncs() async throws {
    let fixture = try makeFixture()
    let (note, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000, 1_600_000])
    limitPushes(to: 5 * 1024 * 1024)
    try await fixture.service.push()
    let sent = ScriptedServerProtocol.pushRequests
    #expect(sent.map(\.notes.count) == [1, 0, 0])
    #expect(sent[0].notes[0].attachments.map(\.id) == blobs)
    #expect(sent.map(\.attachmentsAuthoritative) == [true, nil, nil])
    #expect(Set(sent.flatMap(\.attachments).map(\.id)) == Set(blobs))
    #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    #expect(try fixture.repo.getRaw(id: note)?.needsSync == false)
}

@Test func aFailurePartWaySendsOnlyTheBlobsStillToGo() async throws {
    let fixture = try makeFixture()
    let (_, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000, 1_600_000])
    limitPushes(to: 5 * 1024 * 1024, failingAt: 2)
    await #expect(throws: (any Error).self) { try await fixture.service.push() }
    let first = Set(ScriptedServerProtocol.pushRequests[0].attachments.map(\.id))
    ScriptedServerProtocol.pushRequests = []
    limitPushes(to: 5 * 1024 * 1024)
    try await fixture.service.push()
    let sent = ScriptedServerProtocol.pushRequests
    #expect(sent.allSatisfy { $0.notes.isEmpty })
    #expect(Set(sent.flatMap(\.attachments).map(\.id)) == Set(blobs).subtracting(first))
}
```
  Also `blobPushesAreHalvedForALowerLimit`: sizes `[500_000, 500_000, 500_000]`, limit `1024 * 1024`; expect no throw and `owedSizes()` empty. Remove the two `collectRepairAttachments` tests and add `aBlobTheServerLostGoesAgain`: push a small blob, edit the note, answer the next note push with an `attachmentWarnings` entry for it, and expect the last request to have no notes and that blob.
- [ ] Step 2: Run; Expected: FAIL to compile with no member `owedSizes`
- [ ] Step 3: Implement:
  - `getBlobToUpload` and `uploadSizes` use `uploaded != 1`.
  - `buildSyncAttachments` reads `uploadSizes` first, so a deferred blob is never loaded, and counts `(bytes + 2) / 3 * 4` for each.
  - `pushBatch` gains `blobBudget: Int = SyncService.pushByteBudget`. For accepted notes, call `markOwed` for their deferred blobs before `markSynced`, and `markUploaded` only for blobs in this request. Owe warned blobs held here, and delete the repair push and `collectRepairAttachments`.
  - In `push()`, a 413 for a single note with `uploadSizes` not empty is requeued once with budget 0 (keep a `Set` of ids already tried). Otherwise count it in `tooLarge`.
  - `push()` also proceeds when only owed blobs exist. Unless `quotaReached`, it calls `pushOwedBlobs()` after deletions and searches, treating `storageQuotaExceeded` there as `quotaReached`.
  - `pushOwedBlobs` takes ids from `owedSizes()` into a group while it fits the budget, always at least one. On success it calls `markUploaded`. On 413 with several, it sets the budget to half the group's bytes and requeues them; on 413 with one, it records the id and carries on. Other errors propagate.
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit — `git add ios-native/Jottery/Jottery/Database/AttachmentRepository.swift ios-native/Jottery/Jottery/Services/SyncService.swift ios-native/Jottery/JotteryTests/SyncProtocolTests.swift ios-native/Jottery/JotteryTests/SyncAttachmentWarningTests.swift`; `fix(ios): sync a note whose attachments exceed the upload limit together`

### Task 5: Name the attachment that can't be uploaded

**Files:** Modify `ios-native/Jottery/Jottery/Services/SyncService.swift:374-380, 1403-1413`, `ios-native/Jottery/Jottery/Extensions/Strings.swift:72`, `ios-native/Jottery/Jottery/Localizable.xcstrings` (15 languages). Test `ios-native/Jottery/JotteryTests/SyncProtocolTests.swift`

**Interfaces:** Consumes: `pushOwedBlobs()`, `AttachmentFilename.display(stored:key:)`. Produces: `SyncServiceError.attachmentsTooLarge(names: [String], notes: Int)`, `L.syncAttachmentsTooLarge(_ names: String) -> String`

- [ ] Step 1: Write the failing test
```swift
@Test func anAttachmentTooLargeOnItsOwnIsNamedAndTheRestSyncs() async throws {
    let fixture = try makeFixture()
    let (note, blobs) = try noteWithBlobs(fixture, sizes: [2_000_000, 16])
    let incoming = try remoteNote()
    ScriptedServerProtocol.pullReplies = [page(notes: [incoming])]
    limitPushes(to: 1024 * 1024)
    await #expect(throws: SyncServiceError.attachmentsTooLarge(names: ["plan.png"], notes: 0)) {
        try await fixture.service.sync()
    }
    #expect(try fixture.repo.getRaw(id: note)?.needsSync == false)
    #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == [blobs[0]])
    #expect(try fixture.repo.getRaw(id: incoming.id) != nil)
    #expect(SyncServiceError.attachmentsTooLarge(names: ["plan.png"], notes: 0).localizedDescription.contains("plan.png"))
}
```
- [ ] Step 2: Run; Expected: FAIL to compile with no member `attachmentsTooLarge`
- [ ] Step 3: Implement. Look names up in the stored notes' references. If `notes > 0`, the description adds `L.syncNotesTooLarge(notes)` on a second line. New key `syncError.attachmentsTooLarge`: "Too large for the server to accept: %@. The file is safe on this device, and everything else has synced."
- [ ] Step 4: Run; Expected: PASS, including `LocalisationCatalogTests`
- [ ] Step 5: Commit — `git add ios-native/Jottery/Jottery/Services/SyncService.swift ios-native/Jottery/Jottery/Extensions/Strings.swift ios-native/Jottery/Jottery/Localizable.xcstrings ios-native/Jottery/JotteryTests/SyncProtocolTests.swift`; `feat(ios): say which attachment is too large to sync`

### Task 6: Keep a copy's link to a blob that hasn't arrived

Do this after prerequisite 2, which must also keep a blob that another note references: `removeAttachment` deletes blobs unconditionally today, and this shares an id between notes.

**Files:** Modify `ios-native/Jottery/Jottery/Services/SyncService.swift:1273-1299`, `ios-native/Jottery/Jottery/ViewModels/AppState.swift:1310-1325`. Test `ios-native/Jottery/JotteryTests/ConflictAttachmentTests.swift`, `ios-native/Jottery/JotteryTests/LocalListChangeTests.swift`

**Interfaces:** Consumes/Produces: `copyAttachments(_:)` and `duplicateNote(id:)`, signatures unchanged

- [ ] Step 1: Write the failing tests
```swift
@Test func keepBothKeepsTheIdOfABlobThatHasntArrived() async throws {
    let (service, noteRepo, attachmentRepo, key) = try makeServices()
    let note = try noteRepo.create(content: "mine", key: key)
    let ref = try makeStoredAttachment(attachmentRepo: attachmentRepo, key: key, filename: "page", blobData: Data("x".utf8))
    try attachmentRepo.deleteBlob(id: ref.data)
    await service.addPendingConflictForTesting(try makeConflict(
        noteId: note.id, localContent: "mine", localAttachments: [],
        serverContent: "theirs", serverAttachments: [ref], key: key))
    try await service.resolveConflict(noteId: note.id, strategy: .keepBoth)
    let lists = try noteRepo.listNeedingSync().map { decodeAttachments($0.attachments).map(\.data) }
    #expect(lists.contains([ref.data]))
}
```
  In `LocalListChangeTests`, `duplicatingANoteKeepsAnAttachmentThatHasntArrived`: using that file's state set-up, add a reference with no blob, call `duplicateNote(id:)`, and expect the duplicate's `attachments.map(\.data)` to equal the original's.
- [ ] Step 2: Run; Expected: FAIL with a fresh id in the first test and an empty list in the second
- [ ] Step 3: Implement: with no blob, `copyAttachments` appends `ref` unchanged. `duplicateNote` appends it with its filename encrypted and adds nothing to `newIds`, so inline references still resolve.
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit — `git add ios-native/Jottery/Jottery/Services/SyncService.swift ios-native/Jottery/Jottery/ViewModels/AppState.swift ios-native/Jottery/JotteryTests/ConflictAttachmentTests.swift ios-native/Jottery/JotteryTests/LocalListChangeTests.swift`; `fix(ios): keep copied references to attachments still on their way`

## TUI

### Task 7: Fit pushes to the limit and survive a 413

**Files:** Modify `tui/src/repository/attachment.rs:84-96`, `tui/src/ui/operations/sync.rs:46-47, 80-116, 317-355, 452-499, 564-770, 1759-1771`, `tui/src/main.rs:1071-1089`, and all 14 of `tui/locales/{de,el,en-GB,es,fr,it,ja,ko,nl,pl,pt,ru,tr,zh}.yml`. Test: `mod tests` in `sync.rs`

**Interfaces:** Produces:
- `AttachmentRepository::mark_owed(&self, id: &str) -> Result<()>` (`pushed = 2`), `list_owed(&self) -> Result<Vec<String>>`; `is_pushed` becomes `pushed == 1`
- `SyncRefused::TooLarge(String)`
- `SyncOutcome { refused_notes: usize, refused_attachments: Vec<String>, .. }` (no longer `Copy`)
- `PushBatch { deferred: HashSet<String>, .. }`, `PushBatch::add(&mut self, run: &Run<'_>, note: Note, with_blobs: bool) -> Result<()>`
- `push_owed_blobs(run: &Run<'_>, outcome: &mut SyncOutcome) -> Result<()>`

- [ ] Step 1: Write the failing tests. Give `StubServer` `upload_limit: Arc<Mutex<Option<usize>>>` (413 and nothing recorded when `attachments[].data` totals more) and `fail_blob_pushes: Arc<Mutex<bool>>` (500 for a push with attachments but no notes). Add `add_note_with_blobs(app: &App, sizes: &[usize]) -> (Note, Vec<String>)`, modelled on `add_note_with_attachment`, naming files `file-0.png` onwards. Add `sent_blobs(pushes: &[Value]) -> Vec<String>`, sorted.
```rust
#[test]
fn a_note_whose_blobs_exceed_the_limit_together_syncs() {
    let server = StubServer::start(vec![], vec![]);
    *server.upload_limit.lock().unwrap() = Some(5 * 1024 * 1024);
    let mut app = app_connected_to(&server.endpoint);
    let (note, mut ids) = add_note_with_blobs(&app, &[1_300_000; 3]);
    perform_sync(&mut app, false).unwrap();
    let pushes = server.all_pushes();
    let notes: Vec<usize> = pushes.iter().map(|p| p["notes"].as_array().unwrap().len()).collect();
    assert_eq!(notes, vec![1, 0, 0]);
    assert_eq!(pushes[0]["notes"][0]["attachments"].as_array().unwrap().len(), 3);
    assert_eq!(pushes[0]["attachmentsAuthoritative"], json!(true));
    assert_ne!(pushes[1]["attachmentsAuthoritative"], json!(true));
    ids.sort();
    assert_eq!(sent_blobs(&pushes), ids);
    assert!(!stored_note(&app, &note.id).needs_sync);
}

#[test]
fn a_failure_part_way_sends_only_the_blobs_still_to_go() {
    let server = StubServer::start(vec![], vec![]);
    let mut app = app_connected_to(&server.endpoint);
    add_note_with_blobs(&app, &[1_300_000; 3]);
    *server.fail_blob_pushes.lock().unwrap() = true;
    perform_sync(&mut app, false).unwrap();
    assert_eq!(server.all_pushes().len(), 1);
    *server.fail_blob_pushes.lock().unwrap() = false;
    perform_sync(&mut app, false).unwrap();
    let later = &server.all_pushes()[1..];
    assert!(later.iter().all(|p| p["notes"] == json!([])));
    assert_eq!(sent_blobs(later).len(), 2);
}

#[test]
fn a_file_too_large_on_its_own_is_named_and_the_rest_syncs() {
    let server = StubServer::start(remote_notes(1), vec![]);
    *server.upload_limit.lock().unwrap() = Some(1024 * 1024);
    let mut app = app_connected_to(&server.endpoint);
    let (note, _) = add_note_with_blobs(&app, &[1_300_000, 16]);
    let outcome = perform_sync(&mut app, false).unwrap();
    assert_eq!(outcome.refused_attachments, vec!["file-0.png".to_string()]);
    assert_eq!(outcome.refused_notes, 0);
    assert!(!stored_note(&app, &note.id).needs_sync);
    assert_eq!(stored_note_count(&app), 2);
}
```
  Also `a_note_too_large_without_its_files_does_not_stop_the_others`: a `refuse_as_too_large` id set on the stub gives 413 for any push holding that note. Expect `refused_notes == 1`, that note still pending, the other synced, and the pull applied.
- [ ] Step 2: Run; Expected: FAIL to compile with no field `refused_attachments`; with the fields stubbed, one push holds all three blobs
- [ ] Step 3: Implement:
  - `PUSH_BYTES_PER_BATCH` is `4 * 1024 * 1024`. `add` counts note content, and defers a blob that would pass the budget or when `with_blobs` is false.
  - `post` maps 413 to `SyncRefused::TooLarge`; `report_failed_sync` treats it like `QuotaExceeded`.
  - On `TooLarge`, `push_notes` rebuilds the batch without blobs and retries. If refused again, it halves the notes. One note alone increments `refused_notes` and stays pending.
  - `record_push` calls `mark_owed` for an accepted note's deferred blobs, in its transaction. `repair_missing_blobs` only marks held blobs as owed.
  - `push_changes` calls `push_owed_blobs` after `push_notes`, inside the same quota handling. It groups blobs within the budget, at least one each, and calls `mark_pushed` through `run.link.write`. On `TooLarge` it halves the budget and requeues a group, or records a lone blob's filename and carries on. Other `SyncRefused` errors propagate; any other request error is logged and ends the loop, as a repair does now, and the blobs stay owed. Check `run.link.is_cancelled()` before each push.
  - `report_skipped` and `report_sync` show both new outcomes. Keys: `sync.refused_attachments`, "Too large for your account's upload limit, so not synced: %{names}. The file is safe on this device."; `sync.refused_notes`, "%{count} notes are too large for your account's upload limit and weren't synced. They're safe on this device."
- [ ] Step 4: Run; Expected: PASS, including `locales_test`, `untranslated_test`, `a_blob_goes_up_once` and `a_missing_blob_the_server_warns_about_goes_again`
- [ ] Step 5: Commit — `git add tui/src/repository/attachment.rs tui/src/ui/operations/sync.rs tui/src/main.rs tui/locales/*.yml`; `fix(tui): keep pushes within the upload limit and sync past a refusal`
