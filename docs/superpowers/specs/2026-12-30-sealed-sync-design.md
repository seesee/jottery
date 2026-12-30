# Sealed sync: design

Status: draft for the owner's approval. Nothing here is built.

Covers `jottery-wnu3`, `jottery-y2lk`, `jottery-qx44`, `jottery-4i4i`, and with them `jottery-uy5r`, `jottery-h2kq` and `jottery-kwlc`.

## Intent

Before the App Store launch, make one format change after which the sync server can't alter, swap or forge anything in a user's notes, history from different devices never overwrites itself, and the encryption key can be replaced. Doing it later would mean a second forced update for people who don't know each other or the operator.

## Goals

- A note, version, saved search, attachment or deletion that no device of the account made is refused by every client.
- The server sees only what it needs to store and order the data.
- Two devices' history entries never collide.
- A user who thinks their password has leaked can replace the encryption key, after which the old password and old key open nothing on the server.
- The move to the new format can be interrupted at any point without losing or mixing data.
- Later additions, such as synced settings, need no further forced update.

## Non-goals

- Syncing between old and new clients. The owner decided that every device must update before it syncs again.
- Changing how a device stores its own vault, or the backup and JSON export formats.
- Hiding ids, sizes, timing, or which files belong to which note.
- Protecting web users from a hostile server: it serves the web app's code.
- Detecting a server that withholds changes, or one that gives a brand new device an older genuine copy.
- Argon2id, padding, compression, pruning history, Android.

## Anti-goals

The change has failed, even if it works, if any of these is true:

- An unsynced edit on any device is lost in the upgrade.
- Two devices can each believe a different key is the account's.
- A client falls back to the old format for a vault that has been upgraded.
- The interface claims more protection than there is.

## Constraints

- CLAUDE.md applies: British English, strings in every locale file of the component, no native browser controls, tests that don't sleep or use the wall clock.
- Android isn't touched. An Android build stops syncing with an upgraded server.
- `project.pbxproj` may only be edited with the owner's permission. The iOS work should fit in files Xcode picks up by itself; if not, ask.
- The owner deploys and tags releases.

## What the owner decided

- Every device must update before it syncs again.
- Changing the notes password stays instant. A separate "Replace encryption key" action does the slow, thorough thing, and the password screen says old backups still open with the old password.
- Everything about a note goes into one sealed record, and a vault moves over in a single switch.

## Approaches

| | A. Sealed records, one switch (chosen) | B. Today's fields plus a tamper check | C. Sealed records, converted in place |
|---|---|---|---|
| Tampering | Fails by default | Depends on listing every field, identically in three clients | As A |
| Server sees | Ids, revisions, sizes, links | Colours, pins, file types, dates too | As A |
| Interrupted move | Old copy untouched | Old copy untouched | Vault left half under each key |
| Cost | Largest change; room for two copies | Less work in each client | As A, no extra room |

The owner chose A, because it fails safe.

## Keys

Today one master key does everything. It is split in two:

- The **local key** protects a device's own vault. It is today's master key, wrapped as it is today. Nothing about it changes.
- The **sync key** protects what is on the server. It is 32 random bytes, one per account and **generation**. A device keeps it encrypted under its local key.

Consequences, all wanted:

- Upgrading or replacing the key re-encrypts the server's copy only. No device rewrites its own database.
- A vault that never syncs isn't affected at all.
- Joining an account with a different key no longer re-encrypts the local vault. The iOS prompt that asks before merging stays; the re-encryption behind it goes.
- Backups hold the local key only, as now. Someone who opens an old backup can read that backup, but no longer gets the key to the server's copy. The web backup's `sync_metadata` batch must leave the sync key out.

A new device joining an account makes its own random local key.

Two keys are derived from the sync key with HKDF-SHA256, empty salt: `jottery/2/seal` for encryption and `jottery/2/rev` for revision ids (32 bytes each).

### The server's wrapped copy

```json
{ "v": 2, "kdf": "pbkdf2-sha256", "iterations": 1000000, "salt": "<32 random bytes>", "iv": "…", "ciphertext": "…" }
```

The salt is random and new at every wrap, not the user id. The additional data is `jottery/2/key`, the user id and the generation, joined by line feeds, so the server can't pass an old key off as a newer one. Clients always wrap with their own iteration count and accept 100,000 to 10,000,000 when unwrapping.

It is wrapped with the notes password. The rules for first upload, repair and password change (`If-Match`, `replace`) stay as they are in `docs/sync-protocol.md`.

## Sealed items

Everything synced is an **item**:

| Field | Seen by the server | Meaning |
|---|---|---|
| `kind` | yes | `note`, `version`, `search`. 1–20 lower-case letters; the server doesn't check against a list, and clients ignore kinds they don't know |
| `id` | yes | For notes and searches, their UUID. For versions, see below |
| `noteId` | yes | Versions only: the note it belongs to, so both can be removed together |
| `rev` | yes | Which state this is |
| `ancestors` | yes | Earlier revisions, newest first |
| `blobs` | yes | Ids of the files it refers to, so unused files can be deleted |
| `gone` | yes | The item is deleted for good, so its versions can go |
| `data` | as ciphertext | The sealed body |

`data` is one byte `0x02`, a random 12-byte nonce, then the AES-256-GCM ciphertext and tag; base64 in JSON. The additional data is `jottery/2`, `kind`, `id` and `rev`, joined by line feeds, exactly as they appear in the request. A sealed body is therefore only valid as that revision of that item.

**Clients act on the sealed body only.** `ancestors`, `blobs`, `noteId` and `gone` outside it are for the server. A client that finds them different from the body uses the body.

The body is a JSON object in UTF-8:

- **Note**: everything in today's wire note, unencrypted inside: `content`, `tags`, `attachments` (`id`, `filename`, `mimeType`, `size`), dates, flags, colour, language, view settings, `version`, `contentHash`, `parentHash`, `hashChain`.
- **Version**: the same as today's wire version, and its `noteId`.
- **Saved search**: today's fields, plus `contentHash` and `hashChain`.
- **Deletion** (a note or search with `gone`): `{ "gone": true, "deletedAt", "contentHash", "hashChain" }`.

Clients validate the opened body as strictly as they validate a pull today. **A client keeps body fields it doesn't know and sends them back** when it pushes the item, so a later version can add one without another forced update.

### Files

A blob is the same envelope with raw bytes inside, sent and stored as binary. The additional data is `jottery/2`, `blob` and its id. A blob never changes: a replaced or redrawn attachment already gets a new id. Dropping today's text encoding inside text encoding makes a stored file about a quarter smaller.

### Revisions

Clients keep `contentHash`, `parentHash` and `hashChain` as they are. On the wire, `rev` is the first 16 bytes, base64url without padding, of HMAC-SHA256 under the `rev` key over `note` (or `search`), the item's id and the `contentHash`, joined by line feeds. `ancestors` is the same for each entry of `hashChain` after the first. The server learns nothing from them, and replacing the key changes them all.

Two additions:

- **Every change to a sealed field advances `contentHash`.** iOS must do so for pin, lock and archive, and the TUI for archive, as web does (`jottery-kwlc`).
- A saved search gets a random 16-byte `contentHash` at every change, and a chain.

### Versions

A new version's id is a random UUID. A converted one keeps its old key, `<noteId>:<version>`, as its id. `version` stays in the body as a number to show, and may repeat.

A version's `rev` is that of the note state it holds, which lets the server find a common ancestor. The server never overwrites a version.

If a device holds an old version under a key that arrives with a different `contentHash`, it gives its own a new UUID and pushes it. That recovers history the old keys had been hiding. iOS's device-only versions stay as they are.

## How the server decides

For each pushed item, against its current copy (the **head**):

1. No head: accept.
2. The head's `rev` equals the pushed `rev`: accept, change nothing.
3. The head's `rev` is in the pushed `ancestors`: accept.
4. Otherwise: reject, returning the head and, if one is stored, the newest version whose `rev` is in both chains.

Versions are accepted if their note is, or already exists and isn't `gone`. No clocks are involved.

**Deletions follow the same rules**, because a deletion is a revision. "An unsent edit beats a deletion" becomes: the edit is rejected, the client opens the sealed deletion, places its edit on top of it and pushes again. A deletion rejected because the note has changed since is dropped, and the note stays. The re-dating rules in `docs/sync-protocol.md` go.

Saved searches conflict in the same way, and the client settles it without asking: the later `modifiedAt` wins and is pushed on top.

## How a client applies a pull

The table under "Applying a pulled note" still holds, with these changes:

- **An item that doesn't open or validate is never applied.** The local copy stays. The client carries on, remembers the id, and tells the user that some items from the server couldn't be verified. Vault health lists them.
- **An older revision than the local one is never taken**, even with nothing unsent. The local copy is marked unsent, so a server restored from a backup is brought up to date.
- **A note this device deleted for good** isn't brought back by a revision its deletion already covers. The deletion is sent again.
- **Only a sealed deletion deletes.** A missing item means nothing.

The guards against mass deletion stay as they are in each client, since a device can also go wrong. So does where each client puts a note deleted elsewhere.

The server can't see the bin, so it no longer empties it. Clients do after 30 days, as they do now at unlock, and push the deletions.

## Server

### Routes

Accounts, devices, sign-in, the inbox and live events stay under `/api/v1`. These are new. All use the device's API key, and all but the first name a `generation`; a wrong one gets 409 with `code: "generation_changed"`.

| Route | Purpose |
|---|---|
| `GET /api/v2/vault` | `state` (`legacy`, `empty` or `ready`), `generation`, the wrapped key, and any move in progress with its device and last activity |
| `PUT /api/v2/vault/key` | First key, repair or password change |
| `POST /api/v2/sync/push`, `POST /api/v2/sync/pull` | Items. Pull is by cursor only, with today's cursor rules |
| `PUT`, `GET /api/v2/blobs/{id}` | One file, as binary. A `PUT` of an id already held changes nothing |
| `POST`, `GET`, `DELETE /api/v2/vault/next` | Start, inspect or abandon a move |
| `PUT /api/v2/vault/next/items`, `…/next/blobs/{id}` | Add to the new copy |
| `POST /api/v2/vault/next/commit` | Switch |

A push stays one transaction. The upload limit applies to each request, so a file now has the whole limit to itself. Files may arrive before or after the note that uses them; unused ones go after seven days, as now.

### Old clients

From this release, `/api/v1/sync/push`, `/pull`, `/sync/attachments`, `DELETE /sync/notes/{id}` and `/auth/wrapped-key` (and the session version) answer 426 with `code: "update_required"` and an `error` telling the user to update Jottery. The one exception is **reading**, for an account still in state `legacy`, with the header `Jottery-Format: 2`: that is how a new client fetches the old copy. Nothing can write the old format, so an old copy can't change while it is being converted.

`POST /user/change-password` stops accepting a wrapped key.

### Storage

New tables: `vaults` (one per account: generation, state, wrapped key), `items`, `item_blobs` and `blobs`, the last three keyed by user and generation. A copy being prepared is simply the next generation, so the switch is one small update. Old tables stay until their data is removed (below).

Dashboards count notes that aren't `gone`, which now includes the bin, and say so. Storage is measured from stored sizes.

## Moving a vault

One procedure serves both the upgrade (from `legacy` to generation 1) and replacing the key (from generation N to N+1). It converts **the server's copy**, not the device's, so unsent edits play no part in it.

1. **Start.** The server allows one move per account. Another device sees which device is at work, and may take over, starting afresh, after 15 minutes without activity.
2. Make the new sync key. Save it on the device, encrypted under the local key and marked as pending.
3. Read the current copy page by page, open each item, seal it under the new key and upload it. Do the same for files, one at a time.
4. **Commit**, sending the new wrapped key, the number of items and files, and the cursor the copy was read up to. In one transaction the server checks that this device still holds the move, that the counts match and that nothing has changed since that cursor, then switches. If something has changed, the client converts the changes and commits again.
5. The device marks its pending key as current, and joins as below.

**If interrupted** before the commit, the account is untouched. The same device can carry on, using its pending key and the server's list of what has arrived. An abandoned copy is removed after seven days without activity. If the reply to the commit is lost, the device asks for the vault's generation and tries its pending key on the wrapped copy.

**Items that can't be opened** can't be converted. The move finishes the rest, then shows how many there are, and commits only if the user agrees to leave them behind. A file the server lost already is not an obstacle; a device that has it sends it later.

**The old copy** is kept for 30 days after the upgrade, for recovery by the operator, and doesn't count towards the quota. After a key replacement it is deleted at once. Old copies in the operator's own backups are beyond reach, and the interface says so.

**The upgrade trusts the old copy one last time.** Nothing in it is authenticated, so whatever the server says at that moment is what gets sealed. Old deletions are converted too, and each device's mass-deletion guard still applies to them.

### Joining

A device that finds a higher generation than its own:

1. Asks for the notes password, unless it was just typed to unlock and it opens the new wrapped key.
2. Unwraps and stores the sync key, clears its cursor and pulls everything.
3. Compares by `contentHash`, which conversion doesn't change. An unsent edit is pushed on top, or becomes an ordinary conflict. A note without a hash is taken from the server if nothing in it is unsent, and is otherwise a conflict.
4. For a deletion waiting from before the upgrade: if the note's `modifiedAt` isn't later than the deletion, it is sent on top of the server's copy; otherwise the note stays.
5. Keeps files it already holds.

Until then it works offline and nothing is lost by waiting.

**A lower generation** than the device has seen means the server was restored from an old backup, or is lying. The client stops syncing and says so. The way back is the existing "Delete server notes", after which devices upload their own copies under the generation and key they hold; the server accepts a first key for any generation not below its own.

## What the user sees

**Upgrade.** After updating, a synced device shows once, and then in Settings until done:

> **Upgrade your synced notes.** This version protects them better, and your other devices need updating before they can sync again. It may take a few minutes. Keep Jottery open.
> [Later] [Upgrade]

It shows progress in items and files. "Later" leaves sync paused and everything else working.

**Another device**: "Your synced notes were upgraded on *Chris's iPhone*. Enter your notes password to carry on syncing."

**Change password** gains a line: "Old backups, and anyone who already has your encryption key, aren't affected. If you think your password has leaked, replace the encryption key instead."

**Replace encryption key**, beside it, asks for the current password and a new one, with "Keep my current password" for someone who has just changed it. It explains that all synced notes are uploaded again, other devices will ask for the password, copies someone already has can still be read, and each device's own storage keeps its key. It suggests checking the list of devices.

**An old server**: "This server needs updating before Jottery can sync with it." New clients don't sync with servers older than this release.

The TUI has the same through its settings screen, and as `jottery upgrade-sync` and `jottery replace-key` for scripts. `jottery sync` on a vault that needs one of them says so and exits with an error.

## What is still exposed

To go into SECURITY.md in place of today's list:

- Ids, sizes, times of arrival, how often things change, which versions and files belong to a note, and which items are deleted for good.
- Account email, device names, and inbox items until they are accepted.
- A server can withhold changes, stop serving, delete its copy, or give a new device an older genuine one.
- A web user trusts the server for the app's code.
- Someone with a device's storage and its old password can still open that device's vault.

## Testing

- **`docs/sealed-item-fixture.json`**: fixed keys, nonces and inputs with exact outputs for key derivation, wrapped keys, revisions, items and files, and cases that must be refused: a wrong id, kind, revision, generation or byte. Web, iOS and the TUI all run it.
- **`docs/sync-rules-fixture.json`**: local state, pulled item and expected action, for every rule under "How a client applies a pull". The same three run it.
- **Server**: acceptance rules, generation checks, old routes refused, staging and commit, including two devices racing and a push landing during a move.
- **Moving**: from a real old-format account, with history, conflicts, missing files, unreadable items and notes without hashes. Interrupted at every step, then continued.
- **Between clients**: each of the three converts an account that the other two then read.
- **Hostile server**: each client's suite swaps, forges, replays and withholds, and checks that local notes survive.

## Rollout

1. The fixtures, and the format in each client, unused.
2. The server's new routes. Old ones keep working, so `main` stays releasable.
3. Sync in web, iOS and the TUI, behind a build-time switch that is off.
4. Moving, joining and the interface.
5. One final change turns it on everywhere and refuses the old routes. Documentation goes with it: `sync-protocol.md`, `SYNC-SPEC.md`, `SECURITY.md`, `ARCHITECTURE.md`, the READMEs.

The release is 2.0.0. Its notes tell operators to back up first and to have free disk space for a second copy of their users' data, and tell users to update every device and sync each one beforehand, which avoids conflicts but isn't required.

Rolling the server back after anyone has upgraded isn't supported: the old server would show the old copy. The way back is the operator's backup.

## Left to the builder

- Table columns, indexes, page sizes and error texts.
- How each client stores the sync key, the generation, unknown fields and search hashes, given the rules above.
- How the upgrade notice fits each client's existing screens.
- Whether the web client converts in a worker.
- Splitting the work into pull requests within the rollout order.
