# Sealed Sync 4: Moving and Joining Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A person can upgrade their synced notes to the sealed format, join from their other devices, replace the encryption key, and get out of every state in which sealed sync stops, in web, the TUI and iOS.

**Architecture:** One function reads the account's vault and names the situation; everything else follows from that name. Three pieces act on it: keys (first key, wrapping again), joining (the first full pull, which compares everything), and the move (a copy on the server that can be resumed, for an upgrade and for a new key alike). The interface only shows situations and starts these pieces.

**Tech Stack:** As in plan 3: TypeScript, Svelte 5, IndexedDB, vitest, Playwright; Rust, rusqlite, blocking reqwest, ratatui; Swift 6, GRDB, SwiftUI, Swift Testing. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-30-sealed-sync-design.md`: "Moving a vault", "Joining", "Deleting the server's notes", "What the user sees". The protocol is `docs/sync-protocol.md`, version 2: "The wrapped key", "Moving an account", "What happens to earlier copies", "Deleting the server's notes". It is right where the spec differs.

## Global Constraints

- **The server's setting is the only switch.** While `GET /vault` says `sealedSync: false`, or the server knows no version 2, nothing new is offered, and an account that hasn't moved syncs exactly as today. No client flag. The setting is off by default until plan 5, so `main` stays releasable after each merge.
- **"Later" keeps today's sync going for as long as the server takes it.** Once it answers 426, sync is paused and everything else works.
- **A device never writes in the old format to an account that it has seen sealed**, whatever the server says later.
- A move changes no note, version, search or file on the device. Joining deletes nothing local, except by a sealed deletion, under the ordinary guards.
- The pending key, the record of the move and its cursor are stored encrypted under the local key, in one transaction, before anything is sent. They are in no backup, export, log or error.
- Never start a move of a vault whose present key this device doesn't hold.
- What the server names (a device, a date) is shown only after control characters and characters that change the direction of text are removed.
- A password is asked for on the app's own screens, kept in memory only as long as the step needs it, and never sent, stored or logged.
- Every new text is in every locale file of its component. British English. No native browser controls.
- Tests don't sleep or read the wall clock. Made-up passwords, keys and the addresses of local servers come from one helper in each client (`jottery-c6l3`).
- No Android. No change to `project.pbxproj`. No bare `cargo fmt`.
- Fixtures in `docs/` are run by all three clients, and change in all three at once.

## Rules shared by the three clients

### The situation

`readSituation()` reads `GET /vault` and gives one of these, tested in this order:

| Situation | When | What the client does |
|---|---|---|
| `oldServer` | 401 or 404, and version 1 accepts the API key | Never seen sealed: today's sync, nothing said. Otherwise: "This server needs updating…" |
| `lowerGeneration` | `generation` below the highest this device has seen for this account, whatever the state | Stop and say so. The way out is "Delete server notes", with `atLeastGeneration` |
| `committed` | A pending key is saved, and it is the vault's `keyId` | Finish the move: the pending key becomes current, then join |
| `current` | `ready` with this device's generation and key id | Sync |
| `needsKey` | `ready` with another key | Join. If the password just typed to unlock opens it, without asking |
| `needsUpgrade` | `legacy` | If `sealedSync`: offer the upgrade. Today's sync goes on meanwhile |
| `serverEmpty` | `empty`, and this device has synced this account | Ask "Upload this device's notes?" |
| `newAccount` | `empty`, and it hasn't | If `sealedSync`: a first key, without a question. Otherwise today's sync |

The highest generation seen is stored per account (user id) in a place of its own. Disconnecting doesn't clear it; today `leave` deletes the only row that has a generation. It is raised to a number only by what the device can check: a wrapped key that opened, or its own accepted write. A bare `ready` reply raises it to 1 at most, "has been sealed". `serverEmpty` with `sealedSync: false` and generation 0 is today's sync.

A move by another device (`move.mine` false) doesn't stop a sync. It is shown where the upgrade is offered, and can be taken over after 15 minutes without activity.

### Keys

- Wrapped as in the design: always with this client's own iteration count and a new random salt.
- **Change of password**, joined: the sync key is wrapped with the new password at once, and that text is stored with the new local envelope, until the server has it. The password itself isn't kept. It is sent with `If-Match` where the vault's key time is known, now or with the next sync. If another device changed the password meanwhile, that device's stays and the user is told.
- **Our own key id in the vault proves the key, not the password.** A device that finds it there after a lost reply tries the password at hand. If the wrapped text is one that it made itself and doesn't open, it wraps the key again; if it is another device's, it asks for that password.
- **Repair:** the vault is `ready` under this device's key, but its wrapped key doesn't open with the password just typed to unlock. It is wrapped again only if the user confirms, as another device may have changed the password.

### Joining

The design's seven steps, as stages that are stored (`joining`: none, `prepare`, `pull`, `compare`), so that a device stopped at any point goes on from there:

1. **Key.** Unwrap, then `join` as plan 3 has it (key, generation, key id; cursor, `sent` marks and records cleared), and the stage becomes `prepare`, in one transaction. A conflict from before is replaced at the first pull.
2. **Prepare.** Every unsent note and search gets a new token on its repaired chain; one without a hash first gets its legacy token. One transaction, with the stage `pull`. A deletion waiting from before is settled when the pull brings the server's note: if that note's `modifiedAt` isn't later than the deletion, the deletion gets a token on top of the note's chain and is sent; otherwise it is dropped and the note comes back. If the pull brings no such note, the deletion is sent with a chain of its own token.
3. **Pull** from the beginning, in *joining* mode (rule 10 takes the server's flags under an equal token). Each note and search that the pull brings is marked in the transaction that stores its page.
4. **Compare**, once the pull got to its end: a note or search without the mark becomes unsent, unless the server sent a deletion for it or it is held as deleted elsewhere. An item without a hash gets its legacy token first. Versions and files count as unsent after step 1 already. The marks go, and the stage becomes none, in one transaction.
5. An ordinary sync.

Joining and today's sync exclude each other. Joining that finds a sync running tries again for up to a minute, then says so. If it fails before step 1 is stored, today's sync is started again.

### The move

One procedure with two sources: `legacy` (version 1's cursor pull with `Jottery-Format: 2`, opened with the old master key) and `ready` (version 2's pull). The steps, refusals and the final check are those of the protocol document, "1. Start" to "6. Commit", and aren't repeated here.

- `convert(oldItem) -> body | cannotConvert(reason)`: pure, and the same in all three clients to the byte of the opened body. It is a thin step in front of plan 3's `bodyOf…`: the old reply becomes the shape in which items are stored, and that becomes the body.
- `MoveRecord`: pending key, `moveId`, generation, cursor, the key time read before the move, and for each item and file `taken`, `absent` (404) or `cannotConvert(reason)`.
- `runMove(purpose, passwords, progress, isCancelled) -> MoveOutcome`: `done`, `needsAgreement(counts)`, `needsPassword`, `takenOver`, `inProgress(device, lastActivity)`, `updateApp`, `overQuota`, `switchedOff`, `stopped(reason)`. Running it again carries on.
- One stopped by `busy`, `offline`, `timedOut` or `serverError` carries on by itself with the client's usual waits. Every other reason waits for the person.
- Progress is items and files done, of the total known so far, told at most four times a second.
- A sync of the copy in use may run during a move, but not at the same moment on the same device: the move holds the sync's guard for each page, not for the whole.

## Decided here, where the spec is silent or was unclear

- "Later" doesn't pause sync until the server refuses version 1 (the design says that it does). Pausing earlier would gain nothing and cost people their sync.
- `jottery sync` on an account that could be upgraded syncs as today, prints one line about `jottery upgrade-sync`, and exits 0. Once version 1 is refused, it exits with an error.
- A new, empty account gets its first key without a question: there is nothing to choose, and its other devices are new as well.

## Review Focus

- The app killed at any point of a move, of joining or of a change of password, then opened, possibly weeks later, possibly after another device finished the same job: it goes on or gives way, and no note is lost or sent twice as another.
- Two devices that upgrade, join, delete the server's notes or replace the key at the same time: one does it, the other joins.
- An unsent edit made before, during or after the upgrade, on each device: it arrives everywhere, or is one side of a conflict.
- A person who types a wrong password, an old one, or the account password for the notes password, at each prompt: told which is asked for, nothing changed.
- A vault of 20,000 notes and 2 GB of files, on a phone: bounded memory, going on after the background, a way back from a full quota.

---

### Task 1: Shared rules

One branch, all three clients. Merge it before the clients' tasks start.

**Files:**
- Create: `docs/sealed-convert-fixture.json`, `docs/sealed-join-fixture.json`
- Create, pure functions only: `src/lib/services/sealedConvert.ts`, `sealedJoinRules.ts`; `tui/src/sealed_convert.rs`, `tui/src/sealed_join_rules.rs`; `ios-native/Jottery/Jottery/Services/SealedConvert.swift`, `SealedJoinRules.swift`
- Test: beside each. `.github/workflows/*.yml`: only the comments that list the fixtures

**Interfaces:**
- Consumes: `bodyOfNote/Version/Search/Deletion`, the legacy token's date (`legacyDate`, `token_date`, `legacyToken(kind:id:stored:)`), chain repair, all from plan 3.
- Produces: `convertNote`, `convertVersion`, `convertSearch`, `convertDeletion`, each `(opened old item, keys) -> body | cannotConvert(reason)`; `tokenBeforeJoining(item) -> token | none`; `settleOldDeletion(deletion, serverNote) -> send | drop`; `afterFullPull(item) -> upload | leave`; `situation(vault, device) -> Situation`.

- [ ] **Step 1: Write the fixtures.** *Convert*, for each kind: an ordinary item as each client writes it, with the exact body; no hash (the legacy token, with the date as `Z`, `+00:00`, with and without milliseconds and microseconds: one token); a chain that is missing, empty, or doesn't start with the hash; a parent that the chain lacks; a deletion; a version under its old key, and under a UUID; ids in capitals; colour, language and flags missing; a date without a timezone, and one that no client can read; an id that version 2 doesn't allow. *Join*: each combination of unsent, no hash, in the bin, held as deleted elsewhere, in a conflict, brought by the pull or not; deletions earlier than, equal to and later than the note's date, and with unreadable dates. *Situation*: every row of the table, and each pair of rows that could both match.
- [ ] **Step 2: Write the three test files. Run.** Expected: FAIL, functions missing.
- [ ] **Step 3: Implement. Run.** Expected: PASS in all three, and each whole suite.
- [ ] **Step 4: Commit** `feat: shared rules for moving to sealed sync and joining it`.

The clients' tasks follow, each client on its own branch, in the order 2, 3, 4, 5.

### Tasks W2, T2, I2: Repairs, keys and the situation

**Files:** web `services/sealedVault.ts` (new), `sealedClient.ts`, `db.ts` (version 11), `syncRepository.ts`, `initService.ts`; TUI `src/sealed_vault.rs` (new), `sealed_client.rs`, `repository/sealed.rs`, `ui/operations/envelope.rs`, `migrations/028_….sql`; iOS `Services/SealedVault.swift` (new), `Networking/SealedClient.swift`, `Database/SyncRepository+Sealed.swift`, `EnvelopeService.swift`, migration `ios_011_…`. Plan 3's fake servers learn `PUT /vault/key`.

**Interfaces:** Produces `readSituation()`, `unwrapSyncKey(wrapped, password, userId, generation)`, `putFirstKey(password)`, `rewrapSyncKey(password, condition)`, and `seenGeneration(userId)`. The migration also makes room for tasks 3 and 4: the joining stage, the mark on notes and searches, the move's record.

- [ ] **Step 1: The repairs that plan 3 left**, each with a test that fails first, a commit each. The details are in the stage 3 notes named in the brief.
  - All: a conflict whose other side can't be decrypted can be opened, and "keep mine" works. Records of what can't be verified are limited to 1,000, and what is over that is only counted.
  - Web: a pulled deletion whose chain shares nothing with a clean note's puts the note in the bin, not away (Ruling 61). The lock's name has the notebook's database name in it. `removeAcceptedInboxIds` doesn't make the metadata row again. A note sent again after a refusal without the server's copy takes its unsent versions along. The correction to the random devices' test.
  - iOS: **a restore over a note in a conflict doesn't hide what the server has next (Important).** The version made after an acceptance is of the pushed record. A text over a damaged stored note goes into a new one, also if the note is in the list. A backup's version whose id is taken here by another state gets a UUID on a device that hasn't joined too, as in the TUI; it is left out today. Once joined, a restore of the same contents under another token changes nothing, as in the TUI. The four small points of PR #263's last review.
  - Web and iOS: a restored version gets the account's number again; a state that no server is known to have had isn't named as lost; today's sync stores nothing of an account that was left.
  - TUI: `$EDITOR` doesn't hold the gate, and with it the sync lock, while it is open.
- [ ] **Step 2: Write the failing tests for keys and situations**: each situation from real replies; a first key whose reply is lost, and one that another device was quicker with; a change of password while joined, offline, refused with `key_changed`, and with the app closed before it is sent; a wrapped key with another text than the canonical one, too few or too many iterations, another generation or user; the highest generation kept over a disconnection, and for each account by itself; no password in any stored value, error or log.
- [ ] **Step 3: Run**, FAIL; **implement; run**, PASS, whole suite.
- [ ] **Step 4: Commit** `feat(<client>): the sealed vault's key`

### Tasks W3, T3, I3: Joining

**Files:** web `services/sealedJoin.ts` (new), `syncService.ts`, `syncLock.ts`, `sealedPull.ts`; TUI `src/sealed_sync/join.rs` (new), `sealed_sync/pull.rs`, `ui/operations/{auth,sync}.rs`; iOS `Services/SealedJoin.swift` (new), `SealedSync+Pull.swift`, `SyncService.swift`.

**Interfaces:** Produces `joinWith(syncKey, generation, keyId)`, for a first key and a move that this device finished, and `join(password?) -> joined | needsPassword | wrongPassword | syncIsRunning | stopped(reason)`; it carries on where it was stopped. Consumes task 2's functions and task 1's rules.

- [ ] **Step 1: Write the failing tests**: a device with clean, unsent, binned, deleted, conflicting and hashless items joins an account that holds the same, older, newer, other and none of them, with the end state of both sides; stopped after every request and transaction, and carried on; the server's notes emptied, and a second key change, while joining; an account joined by a device with a vault of its own; a device that was held at version 1 for months; what the server lacks goes up, and nothing that was deleted does; two devices that join at once; today's sync running as joining starts, and the other way round.
- [ ] **Step 2: Run**, FAIL; **implement; run**, PASS, whole suite, and the random devices of plan 3 with joining among what they do.
- [ ] **Step 3: Commit** `feat(<client>): join a sealed account`

### Tasks W4, T4, I4: The move

**Files:** web `services/sealedMove.ts`, `sealedMoveSource.ts` (new), `sealedClient.ts` (routes of `/vault/next`); TUI `src/sealed_move/{mod,source,record}.rs` (new), `sealed_client.rs`; iOS `Services/SealedMove.swift`, `Networking/SealedClient+Move.swift`, `Database/SyncRepository+Move.swift` (new). The fake servers learn the routes of a move, checked by the same acceptance cases against the real server.

**Interfaces:** Produces `runMove`, `giveUpMove(moveId)` and `MoveRecord`, as above.

- [ ] **Step 1: Write the failing tests**: an old account with history, conflicts, files the server lost, files that only a version names, unreadable items, items without hashes, deletions and searches, moved, then pulled and compared item by item; a `ready` account to a new key, after which nothing opens under the old one; the move stopped after every request and transaction and carried on, by the same device, and by another that takes over; pushes, late files, deletions and a change of password by another device during the move; every refusal in the protocol's tables for a start and a commit; a lost reply to the commit, and to giving up; a record that is lost or damaged; an unknown kind; items over a limit, with ancestors cut; a full quota; the account emptied; nothing left behind without agreement, and what `absent` names is always tried first.
- [ ] **Step 2: Run**, FAIL; **implement; run**, PASS, whole suite.
- [ ] **Step 3: Measure** 20,000 notes and 500 files: memory, the longest that a save has to wait, the time. Nothing may be kept in memory for the whole vault but ids.
- [ ] **Step 4: Commit** `feat(<client>): move an account to a new sealed copy`

### Tasks W5, T5, I5: The interface

**Files:** web `components/settings/{SyncStatusPanel,SyncTab,ChangePasswordPanel,AccountManagementPanel,VaultHealthPanel}.svelte`, a new `SealedUpgradePanel.svelte`, `ConflictResolutionModal.svelte`, `src/locales/*`; TUI `ui/{input,rendering}/{settings,credentials,conflict}.rs`, `main.rs` (`upgrade-sync`, `replace-key`), `tui/locales/*`; iOS `Views/{SyncSetupView,SettingsView,ChangePasswordView,AccountView,VaultHealthView,ConflictResolutionView}.swift`, a new `SealedUpgradeView.swift`, the String Catalogs.

**What is shown** (the design's texts word for word, where it gives them):

| Where | What |
|---|---|
| Once after updating, then in Settings | The upgrade notice, [Later] [Upgrade]; that an older version of the app mustn't be used on this device afterwards; progress in items and files; the number that can't be converted, with a list and a choice |
| A device that never synced a `legacy` account | The design's warning, before it goes on |
| Another device's move | Its name, and "Take over" after 15 minutes |
| Joining | "Your synced notes were upgraded on *device*. Enter your notes password to carry on syncing." |
| Changing the password | The design's line about old backups; that the server's copy still has the old password, until it hasn't |
| Replace encryption key | The present password, a new one or "Keep my current password", what it does and doesn't do, the list of devices |
| Emptied server | "The notes on the server were deleted. Upload this device's notes?" [Keep sync paused] [Upload] |
| Every reason for stopping | One text for each meaning, whatever the client calls it: `lowerGeneration`, `oldServer`, `switchedOff`, `updateRequired`, unreadable or too large replies, over quota, busy, a server that has moved; "Synced, but…" when the pull got to its end |
| Vault health | Items that couldn't be verified, with "Fetch again" and "Replace with this device's copy"; items held back, by reason; files that neither side has; notes whose last state the server lost |
| A note | That its edits stay unsent while the server's copy can't be verified |
| Conflicts | One that changed while it was on screen, with a held-down key swallowed; that the other side is a deletion, or can't be decrypted |
| Late text (iOS, TUI) | That a late edit went into the history or into a new note |

- [ ] **Step 1: Write the failing tests** for each row: shown when, gone when, what each button starts, a wrong password, the app closed in the middle; the two commands' exit codes and texts; every locale has every new key.
- [ ] **Step 2: Run**, FAIL; **implement; run**, PASS. Web: Playwright for upgrade, join, replace key and emptied server, against the real server.
- [ ] **Step 3: Look at every screen** in light and dark, a narrow window and the largest text size.
- [ ] **Step 4: Commit** `feat(<client>): upgrade, join and replace the key`

### Task 6: The three together

**Files:** Create `scripts/sealed-together/` (a script with a README, outside the suites). Fixes go into the clients.

- [ ] **Step 1:** On the real server, an account made by released clients, with everything in it: once by 1.6.2, the latest, and once by 1.3.1, whose vaults are still about. Each of the three converts a copy of it, and the other two join and are compared item by item. Then each replaces a key. Interrupted at ten points each.
- [ ] **Step 2:** The same account with unsent edits on all three devices before the upgrade.
- [ ] **Step 3:** "Delete server notes" and "Upload", started from each.
- [ ] **Step 4:** Fix what this finds in its client, with a test. Commit each.

### Task 7: Documents

- [ ] `docs/ARCHITECTURE.md`, `SECURITY.md` ("Sealed Sync", and what no client could do yet), `docs/sync-protocol.md` (what clients do), `docs/backup-format.md` (what is left out), the READMEs, `TESTING.md`, the roadmap's state column. Expected: links and anchors resolve, and every suite passes on `main`.
