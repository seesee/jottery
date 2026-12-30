# Sealed Sync 3: Client Sync Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Web, the TUI and iOS sync with `/api/v2` once a device has joined a sealed account, and work exactly as today until then.

**Architecture:** A device is *joined* when it holds a sync key. That state, not a build flag, chooses between today's sync and the new one, and between today's hashes and random tokens. Nothing in this plan lets a user join, so a released app never does; tests join by storing a key. Each client gets the same five pieces in the same order: stored state, recorded changes, sealed bodies and transport, the sync itself, and tests against a hostile server and a second device.

**Tech Stack:** TypeScript, Svelte 5, IndexedDB (`idb`), vitest, msw; Rust, rusqlite, blocking reqwest; Swift 6, GRDB, Swift Testing.

**Spec:** `docs/superpowers/specs/2026-12-30-sealed-sync-design.md`. The protocol is `docs/sync-protocol.md`, "Version 2, not yet in use". The pull rules are `docs/sync-rules-fixture.json`; its description defines every term used below.

## Global Constraints

- **Not joined means unchanged.** Until a device holds a sync key, every hash, chain, request and stored value is what it is today. The new fields exist, with their defaults.
- No setting, menu, command or text offered to a user. What needs a user's decision is a typed value that plan 4 will show.
- The sync key is stored only encrypted under the local key. It is in no backup, export, log or error.
- Only the opened body is acted on. `rev` is recomputed from the body's `contentHash` (for a version, with its `noteId`) and a mismatch is *unverified*.
- Nothing is overwritten that a server hasn't accepted, except as the user decides in a conflict.
- A note and the sync state that belongs to it change in one transaction.
- A chain keeps at most 50 entries, the note's own token included, and never drops the last accepted token.
- Tests don't sleep or read the wall clock. British English. No Android. No change to `project.pbxproj`.
- Fixtures in `docs/` are run by all three clients, and change in all three at once.

## Rules shared by the three clients

### State

| Name | On | Meaning |
|---|---|---|
| `syncKey`, `generation`, `keyId`, `cursor`, `lastFullPull` | the device | Present once joined. Cleared together on disconnecting, or when the server or account changes |
| `contentHash`, `parentHash`, `hashChain` | note, search | Today's names. Once joined: a random token, the one before it, and the chain, newest first, starting with the token |
| `acceptedToken` | note, search | The last token a server accepted, or that was taken from one. Web's `serverHash`, the others' `sync_hash` |
| `onlyBinned` | note | Putting the note in the bin is its only unsent change |
| `deletedElsewhere` | note | Held in the bin because another device deleted it. Its token and chain are the deletion's |
| `extra` | note, version, search | Body fields this client doesn't know, as JSON. Encrypted at rest wherever the content is |
| `sent` | version, deletion, file | A server holds it |
| `token`, `chain`, `kind` | deletion | Of the deletion itself. Rows are kept, sent or not, until the device disconnects |
| unverified items | the device | `kind`, `id`, the server's `rev`, and why |
| held back | the device | `kind`, `id`, the token or file it was refused with, why, and when |

*Unsent* is one function in each client, used everywhere: marked as changed, or in an unsettled conflict, or never accepted.

### Changing something

`recordChange(item, change)` is the one way a synced note or search changes. It compares every field of the sealed body before and after. If none differs, nothing is written. Otherwise, in one transaction, it stores the change, marks the item unsent, and:

- not joined: does what today's code does for that change, no more;
- joined: repairs the chain, makes a new token, sets `parentHash` to the old one and puts the new one in front of the chain.

`onlyBinned` becomes true if the change is putting the note in the bin and nothing was unsent before; any other change makes it false. Restoring a note, or editing one, clears nothing else: `deletedElsewhere` stays until a server accepts the change.

**Repairing a chain**: the item's own hash goes first if it isn't there; then `acceptedToken` and `parentHash` are added after it if the chain lacks them, in that order. Then the chain is cut to 50.

**Deleting for good** (by hand, by emptying the bin, by the 30-day purge, notes with `deletedElsewhere` included) writes a deletion with a new token on top of the note's repaired chain.

**A settled conflict** gives the kept copy a new token on top of the server's chain, `parentHash` being the server's token. Which side "keep both" copies stays as it is in each client.

### A sync

1. `GET /vault`. Go on only if it is `ready` with this device's generation and key id. Otherwise stop with one of `lowerGeneration` (tested first), `needsKey`, `needsUpgrade`, `serverEmpty`. A 401 or 404 from a server that still accepts the API key on `GET /api/v1/sync/status` is `oldServer`. Another device's move doesn't stop a sync.
2. **Push**: files not yet sent; then deletions in a request of their own; then notes, each with its unsent versions in the same request; then searches. At most 1,000 items and the byte limits of the protocol.
3. **Pull** by cursor to the end. The cursor is stored with the page it follows. Every 30 days the pull starts from the beginning: after a server is restored from a backup, a cursor can hide changes.
4. **Files** that notes refer to and the device lacks, then `missingBlobs`. A round that uploads nothing ends it.
5. What step 3 decided to push goes up in the next round. A sync has at most three rounds.

The protocol document says what to do after each refusal; these are the points that touch stored state:

- **Held back**: an item or file refused by itself (413, or 400 found by halving) is recorded with the token it had, reported, and tried again when it changes or after a day. Everything else syncs.
- **Files**: one is marked `sent` when the server answers, and unmarked when `missingBlobs` names it. An item pulled again with an equal token still means that a file it names may have arrived: a missing one is asked for again.
- **Versions**: one that was `skipped` isn't sent. When a note that was deleted is brought back, by `rebase` or by its user, its versions become unsent, as the server dropped them.

**Accepted**: `acceptedToken` becomes the pushed token. If the item's token is still that one, it is no longer unsent, and `onlyBinned` and `deletedElsewhere` become false. A version accepted under another `rev` than its own is a collision (below).

**Rejected**: the returned head goes through the same rules as a pulled item. A rejection without a head is pushed again by itself. A head those rules would push over is `unverified`: the server contradicts itself. A deletion whose head is another deletion is dropped as done; one whose head is live is dropped and the note taken.

**The common ancestor** is used only if it opens, belongs to that note, and its `contentHash` is in both chains; otherwise there is none.

**Pulled**: open and validate, then `decidePull`, then the action, all from the state stored at that moment:

- Before a page is applied, unsaved text in an open editor is saved. The decision is made after that.
- `take` stores only if the item's token and unsent state are still what the decision was made from; otherwise it decides again.
- Outside joining, a pulled item with the token the device already holds changes nothing.
- `take` on a deleted note removes the deletion. `delete` goes through the client's own guard against mass deletion.
- `rebase` gives the unsent edit a new token on top of the deletion's chain, and takes the note out of the bin only if the edit had.
- `unverified` stores nothing, records the item, and leaves the cursor free to move on. The record goes when the item later opens, or is gone.
- Unknown kinds are passed over. An item may arrive before what it refers to: a version before its note, a note before its files.
- Searches: a conflict is settled without asking. The later `modifiedAt` wins; on a tie, the server's. The device's own, if it wins, gets a new token on top of the server's chain.

**Versions**: a new one gets a UUID. A pulled one is stored if its id isn't held. If its id is held with another `contentHash`, the device's own gets a new UUID, stays unsent, and the pulled one is stored. A version keeps the `contentHash` of the note state it holds; one made before this plan without a hash is pushed under the legacy token of its id and `createdAt`.

## Review Focus

- A token made while a push is in flight: the acceptance must not mark the newer change as sent. Tasks W5, T5, I5.
- The app closed between any two steps of a sync, then opened. Tasks W5, T5, I5.
- Text typed while a page is being applied. Tasks W5, T5, I5.
- A body with a field from a later version, edited here and sent back. Task 1 and Tasks W4, T4, I4.
- A vault that never syncs, or syncs with today's server, before and after this update. The second and third task of each client.

---

### Task 1: Shared fixtures

**Files:**
- Create: `docs/sealed-body-fixture.json`, `docs/sealed-chain-fixture.json`
- Test: `src/test/sealedClientFixtures.test.ts`, `tui/src/sealed_fixtures.rs` (test module), `ios-native/Jottery/JotteryTests/SealedClientFixtureTests.swift`
- Create, pure functions only: `src/lib/services/sealedBody.ts`, `chain.ts`; `tui/src/sealed_body.rs`, `chain.rs`; `Services/SealedBody.swift`, `Chain.swift`

**Interfaces, in each language's style:**
- `readBody(kind, id, rev, noteId?, bytes, keys) -> NoteBody | VersionBody | SearchBody | DeletionBody`, or refused with a reason; `writeBody(body) -> bytes`. A body keeps `extra`.
- `repairChain(item) -> [token]`, `extendChain(item, newToken) -> { contentHash, parentHash, hashChain }`, `placeOn(item, remoteChain, newToken)`, `newToken()`.
- `resolveVersion(held, pulled) -> store | ignore | storeAndRename`.

- [ ] **Step 1: Write the fixtures.** `sealed-body-fixture.json`: for each kind, bodies that must be read, with the values expected, among them one with every optional field missing, one with each null, one with unknown fields at the top level and inside an attachment; and bodies that must be refused: a wrong or missing type for every required field, a date without a timezone, a `contentHash` that doesn't give the `rev`, an id that differs from the item's, a version with another `noteId`, a chain that doesn't start with the token, more than 1,000 entries, not an object, not UTF-8. A chain of 51 to 1,000 entries is read, and cut to 50 when the item is stored: refusing it would lock a note out for ever. For each readable body, the fields that writing it back must hold. `sealed-chain-fixture.json`: repairing (hash missing, chain missing, chain not starting with the hash, accepted token or parent missing, both, 50 entries with the accepted one last), extending, placing on a remote chain, and versions (new, same, colliding, colliding without a hash).
- [ ] **Step 2: Write the three test files. Run.** Expected: FAIL, functions missing.
- [ ] **Step 3: Implement. Run.** Expected: PASS in all three.
- [ ] **Step 4: Commit** `feat: shared rules for sealed bodies and chains`. Merge before the clients' tasks start.

The clients' tasks follow. Each client has its own branch and pull request; the three can be built at the same time.

### Tasks W2, T2, I2: Stored state

**Files:**
- Web: `src/lib/services/db.ts` (version 10), `types/models.ts`, `types/sync.ts`, `repositories/{noteRepository,versionRepository,savedSearchRepository,syncRepository}.ts`, `services/backupService.ts`
- TUI: a new migration after 026, `src/db.rs`, `src/models/`, `src/repository/{note,note_version,saved_search,sync}.rs`, `src/backup.rs`
- iOS: a new named migration in `Database/DatabaseManager.swift`, `Models/`, `Database/*Repository.swift`, `Services/BackupService.swift`

**Interfaces:** every row of the State table; `isJoined()`, `join(syncKey, generation, keyId)`, `leave()`, `isUnsent(note)`.

- [ ] **Step 1: Write the failing tests**: a vault of the previous schema opens with every note, version, search, deletion and conflict as it was, and the new fields at their defaults; joining and leaving; `leave` on a changed server or account; the sync key unreadable without the local key, and absent from the bytes of a backup and an export; a backup made while joined restores as not joined; `isUnsent` for each of its three causes.
  - Web and TUI: the unique index on `(noteId, version)` is gone, and two versions with one number can be stored.
  - iOS: a conflict survives closing and opening the app.
  - TUI: a backup carries the unsent mark, and restoring honours it; iOS honours the one it already writes. An older backup without the mark restores as today.
- [ ] **Step 2: Run.** Expected: FAIL. **Step 3: Implement. Run.** Expected: PASS, and the client's whole suite.
- [ ] **Step 4: Commit** `feat(<client>): room for sealed sync's state`

### Tasks W3, T3, I3: Recording changes

**Files:** every change site in the map of the client's code: web `noteRepository`, `noteService`, `bulkOperationsService`, `conflictService`, `exportService`, `inboxService`, `savedSearchRepository`; TUI `repository/note.rs`, `repository/saved_search.rs`, `repository/note_version.rs`, `ui/operations/{notes,bulk,saved_searches,attachments}.rs`, `export.rs`; iOS `NoteRepository` and its extensions, `SavedSearchRepository`, `VersionRepository`, `ImportService`, `SyncService.rebasing`.

**Interfaces:** `recordChange` as above; nothing else writes a synced field.

- [ ] **Step 1: Write the failing tests**, one table for the client's every kind of change (create, edit, each flag, colour, language, word wrap, tags, attachments, bin, restore, delete for good, purge, combine, duplicate, import new, import replace, restore a version, settle a conflict each way, accept from the inbox; a search created, edited, deleted): not joined, the stored hash and chain are byte for byte what the code before this task gives; joined, a new token on the old chain, unsent, and `onlyBinned` as defined; a save that changes nothing writes nothing; undoing a change makes another token.
  - Web: importing with *replace* keeps the note's chain when joined.
  - `showPreview` alone never makes a token when joined.
- [ ] **Step 2: Write a test that fails when a new place writes a synced field** without `recordChange`, if the client's code allows a simple one; otherwise list every write in the report.
- [ ] **Step 3: Run**, expected FAIL; **implement; run**, expected PASS, and the whole suite.
- [ ] **Step 4: Commit** `feat(<client>): every change to a note is recorded`

### Tasks W4, T4, I4: Bodies and transport

**Files:** web `services/sealedClient.ts`; TUI `src/sync/sealed_client.rs` or beside today's client; iOS `Networking/SealedClient.swift`; and a mapping between the client's stored item and the body.

**Interfaces:** one function for each v2 route this plan needs: vault, push, pull, item, put and get blob. Replies are typed, validated and bounded; errors are the protocol's codes as values. `bodyOf(note)`, `noteFrom(body, held?)` keep `extra` and the device's own `showPreview`. The routes that move a vault are plan 4's.

- [ ] **Step 1: Write the failing tests**: each request's bytes for a fixed input; each error code in the protocol's table; replies with missing, extra, oversized and wrongly typed fields; a push cut by count, by bytes, and by a 413; a body with unknown fields taken, edited and sent back with them; a file sealed, sent, fetched and opened, and one that doesn't open; `Retry-After`; nothing secret in an error or log.
- [ ] **Step 2: Run**, expected FAIL; **implement; run**, expected PASS.
- [ ] **Step 3: Commit** `feat(<client>): speak version 2 of the sync protocol`

### Tasks W5, T5, I5: The sync

**Files:** web `services/sealedSync.ts`, `syncService.ts` (chooses), `conflictService.ts`, `vaultHealthService.ts`; TUI `src/ui/operations/sealed_sync.rs`, `sync.rs` (chooses; `decide_pull` and `PullAction` there renamed `legacy_…`); iOS `Services/SealedSync.swift`, `SyncService.swift` (chooses).

**Interfaces:** `syncSealed() -> SyncOutcome`, with the reasons for stopping, counts, and the unverified items. It is reached from the same entry points, guard against two at once, and lock handling as today's sync; on iOS that includes `SetupScreen`, which goes round the guard now.

- [ ] **Step 1: Write a fake server for the client's tests** that applies the four rules of acceptance, keeps revisions, sequence numbers and files, and can be told to misbehave. Its own tests: the acceptance cases of `docs/sync-protocol.md`.
- [ ] **Step 2: Write the failing tests** for each sentence under "A sync", among them: the 20 rules through the real store, not only `decidePull`; a change made during a push stays unsent; stopping after every request and every transaction, then syncing again, ends in the same state; text typed while a page is applied survives; a rejection with and without a head, and one that contradicts itself; a deletion that loses, wins, and meets another; a search both sides changed; a colliding version; a missing file asked for once a round; a full pull after 30 days; each reason for stopping, with nothing pushed or pulled after it.
- [ ] **Step 3: Run**, expected FAIL; **implement; run**, expected PASS, and today's sync tests unchanged.
- [ ] **Step 4: Commit** `feat(<client>): sync sealed notes`. Closes `jottery-ghdk` for joined devices; on web, also fix it in today's sync, with a test, in a commit of its own.

### Tasks W6, T6, I6: A hostile server and a second device

**Files:** web `services/sealedSync.hostile.test.ts`, `sealedSync.devices.test.ts`; TUI and iOS the same in their own suites.

- [ ] **Step 1: Hostile server.** With notes held, edited, binned and deleted, the server in turn: swaps two items' data; gives one id's data under another, or one kind's as another; replays an older revision, and a deletion since undone; forges `ancestors`, `gone`, `noteId` and `blobs`; sends a genuine but unrelated ancestor; claims acceptance of what it dropped; withholds items; changes generation or key id mid-sync; flips each byte of an envelope; gives a wrong file; repeats a page for ever; sends 10,000 deletions. Expected each time: no local text, tag, flag or file is lost, nothing is sent that the user didn't write, the sync ends, and the outcome names what couldn't be verified.
- [ ] **Step 2: Two devices** of the client on one fake server: bin, restore, pin, undo, colour, tags, a drawing, a search, deleting for good against an edit, both ways round and at once; 200 random sequences of changes and syncs from fixed seeds. Expected: both end with the same bodies, nothing unsent, no change undone, and a further sync sends nothing.
- [ ] **Step 3: Run.** Fix what they find in the task they belong to. **Commit** `test(<client>): a hostile server and two devices`

### Task 7: Documents

- [ ] **Step 1:** `docs/ARCHITECTURE.md` (the two modes, the new fixtures), `TESTING.md`, the fixtures line in `CLAUDE.md`, the workflows' lists of fixture paths, and the roadmap's state column.
- [ ] **Step 2:** The three clients' whole suites on `main` with all three merged.
- [ ] **Step 3: Commit** `docs: how the clients sync sealed notes`
