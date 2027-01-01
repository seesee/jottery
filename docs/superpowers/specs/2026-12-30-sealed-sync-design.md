# Sealed sync: design

Status: approved by the owner on 2026-12-30. Stages 1 to 4 of the rollout are built, and are in release 1.9.0 with the server's setting off. Stage 5, which refuses version 1 for everybody, waits for a later release that has no number yet; where this says 2.0.0, that was the plan at the time. For the server's routes, fields and limits, `docs/sync-protocol.md` is the reference, and is right where this differs.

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
- Detecting a server that withholds changes, or that replays an older genuine copy to a device that can't tell: a new one, or one more than 50 revisions behind.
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

Three values are derived from the sync key with HKDF-SHA256, empty salt: `jottery/2/seal` for encryption and `jottery/2/rev` for revision ids (32 bytes each), and `jottery/2/id`, the **key id** (16 bytes, base64url). The key id is public. The server stores it with the wrapped key and checks it on every request, so two devices can never write under different keys, even if they agree on the generation.

### The server's wrapped copy

```json
{ "v": 2, "kdf": "pbkdf2-sha256", "iterations": 1000000, "salt": "<32 random bytes>", "iv": "…", "ciphertext": "…" }
```

There is one accepted text: these six fields in this order, no others, no whitespace, `iterations` in plain decimal digits, and the three byte values in padded standard base64. A client that unwraps builds that text from what it read and refuses the blob if it isn't the same, byte for byte. JSON readers differ on duplicate fields, number spellings and malformed text, and this way none of that matters.

The salt is random and new at every wrap, not the user id. The additional data is `jottery/2/key`, the user id and the generation, joined by line feeds, so the server can't pass an old key off as a newer one. Clients always wrap with their own iteration count and accept 100,000 to 10,000,000 when unwrapping.

It is wrapped with the notes password. The rules for first upload, repair and password change (`If-Match`, `replace`) stay as they are in `docs/sync-protocol.md`, except that a write that names none of the three is refused instead of overwriting.

## Sealed items

Everything synced is an **item**:

| Field | Seen by the server | Meaning |
|---|---|---|
| `kind` | yes | `note`, `version`, `search`. 1–20 lower-case letters; the server doesn't check against a list, and clients ignore kinds they don't know when they pull. A move stops at one (below) |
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

- **Note**: everything in today's wire note, unencrypted inside: `content`, `tags`, `attachments` (`id`, `filename`, `mimeType`, `size`), dates, flags, colour, language, word wrap, `version`, `contentHash`, `parentHash`, `hashChain`.
- **Version**: the same as today's wire version, and its `noteId`.
- **Saved search**: today's fields, plus `contentHash` and `hashChain`.
- **Deletion** (a note or search with `gone`): `{ "gone": true, "deletedAt", "contentHash", "hashChain" }`.

`showPreview` isn't synced. Web and the TUI already keep each device's own choice; iOS now does too.

Clients validate the opened body as strictly as they validate a pull today. **A client keeps body fields it doesn't know and sends them back** when it pushes the item, so a later version can add one without another forced update.

### Files

A blob is the same envelope with raw bytes inside, sent and stored as binary. The additional data is `jottery/2`, `blob` and its id. A blob never changes: a replaced or redrawn attachment already gets a new id. Dropping today's text encoding inside text encoding makes a stored file about a quarter smaller.

### Revisions

`contentHash` becomes a random 16-byte token, base64url, **made afresh at every change** to anything in the sealed body. The names, `parentHash` and `hashChain` stay. Today's hashes don't do, for two reasons:

- None covers the bin, and iOS and the TUI leave the hash alone for some flags (`jottery-kwlc`), so under the rules below those changes would be accepted and dropped.
- They describe a state, so undoing a change brings an old hash back, and it couldn't be told from a replayed old revision.

A save that changes nothing still makes no token: clients compare the fields. "Only the bin state is unsent", which clients now work out from an unmoved hash, becomes a flag stored with the note.

On the wire, `rev` is the first 16 bytes, base64url without padding, of HMAC-SHA256 under the `rev` key over `note` (or `search`), the item's id and the `contentHash`, joined by line feeds. `ancestors` is the same for each entry of `hashChain` after the first. The server learns nothing from them, and replacing the key changes them all.

Saved searches gain a token and a chain, and work the same way.

### Versions

A new version's id is a random UUID. A converted one keeps its old key, `<noteId>:<version>`, as its id. `version` stays in the body as a number to show, and may repeat.

A version's `rev` is that of the note state it holds (`note`, the note's id and the version's `contentHash`), which lets the server find a common ancestor. The server never overwrites a version.

If a device holds an old version under a key that arrives with a different `contentHash`, it gives its own a new UUID and pushes it. That recovers history the old keys had been hiding. iOS's device-only versions stay as they are.

## How the server decides

For each pushed item, against its current copy (the **head**):

1. No head: accept.
2. The head's `rev` equals the pushed `rev`: accept, change nothing.
3. The head's `rev` is in the pushed `ancestors`: accept.
4. Otherwise: reject, returning the head and, if one is stored, the newest version whose `rev` is in both chains. If the reply would get too large, both are left out, and the client pushes that item again by itself.

Versions are accepted if their note is, or already exists and isn't `gone`. For a version it already has, the server answers with the `rev` it holds, so that a client can tell that its own wasn't stored. No clocks are involved.

**Deletions follow the same rules**, because a deletion is a revision. "An unsent edit beats a deletion" becomes: the edit is rejected, the client opens the sealed deletion, places its edit on top of it and pushes again. A deletion rejected because the note has changed since is dropped, and the note stays. The re-dating rules in `docs/sync-protocol.md` go.

Saved searches conflict in the same way, and the client settles it without asking: the later `modifiedAt` wins and is pushed on top.

## How a client applies a pull

The table under "Applying a pulled note" still holds, with these changes:

- **An item that doesn't open or validate is never applied.** The local copy stays. The client carries on, remembers the id, and tells the user that some items from the server couldn't be verified. Vault health lists them, and can fetch each again or, if the user agrees, replace it with this device's copy. To replace it, the client adds the bad head's `rev` to the `ancestors` it sends. Until then an edit to that note stays unsent, and the note says so.
- **Newer is tested first**: a pulled revision whose chain holds the local one is newer, even if the local chain holds it too, as chains from before the upgrade can.
- **An older revision than the local one is never taken**, even with nothing unsent. The local copy is marked unsent, so a server restored from a backup is brought up to date. If neither chain holds the other and nothing is unsent, the pulled one is taken, as now.
- **A note held only because another device deleted it** isn't sent back, even if the server lacks the deletion, unless it has an unsent edit. The device that deleted it sends the deletion again, but only if the note turns up on the server.
- **A note this device deleted for good** isn't brought back by a revision its deletion already covers. The deletion is sent again.
- **Only a sealed deletion deletes.** A missing item means nothing.

The guards against mass deletion stay as they are in each client, since a device can also go wrong. So does where each client puts a note deleted elsewhere.

The server can't see the bin, so it no longer empties it. Clients do after 30 days, as they do now at unlock, and push the deletions.

## Server

### Routes

Accounts, devices, sign-in, the inbox and live events stay under `/api/v1`. These are new. All use the device's API key. All but the first and those under `vault/next`, which name the move, name a `generation` and key id; if either isn't the account's, the answer is 409 with `code: "vault_changed"`.

| Route | Purpose |
|---|---|
| `GET /api/v2/vault` | `state` (`legacy`, `empty` or `ready`), `generation`, the key id, the wrapped key, and any move in progress with its device and last activity |
| `PUT /api/v2/vault/key` | First key, repair or password change |
| `POST /api/v2/sync/push`, `POST /api/v2/sync/pull` | Items. Pull is by cursor only, with today's cursor rules |
| `GET /api/v2/items/{kind}/{id}` | One item again |
| `PUT`, `GET /api/v2/blobs/{id}` | One file, as binary. A `PUT` of an id already held keeps the file that is there |
| `POST`, `GET`, `DELETE /api/v2/vault/next` | Start, inspect or abandon a move |
| `PUT /api/v2/vault/next/items`, `…/next/blobs/{id}` | Add to the new copy |
| `POST /api/v2/vault/next/commit` | Switch |

A push stays one transaction. The upload limit applies to each request, so a file now has the whole limit to itself, and a single item is let through even if it is over. A move has higher limits, so that a lowered one can't leave anything behind. Files may arrive before or after the note that uses them; unused ones go after seven days, as now. When one arrives after its items, those are sent to every device again.

### Old clients

From this release, `/api/v1/sync/push`, `/pull`, `/sync/attachments`, `DELETE /sync/notes/{id}` and `/auth/wrapped-key` (and the session version) answer 426 with `code: "update_required"` and an `error` telling the user to update Jottery. Until stage 5 that holds only for accounts with a sealed vault. The one exception is **reading**, for an account still in state `legacy`, with the header `Jottery-Format: 2`: that is how a new client fetches the old copy. Nothing can write the old format, so an old copy can't change while it is being converted.

`POST /user/change-password` stops accepting a wrapped key, at the same time.

### Storage

New tables: `vaults` (one per account: generation, state, key id, wrapped key), `items`, `item_blobs` and `blobs`, the last three keyed by user and generation. A copy being prepared is simply a later generation, so the switch is one small update. Old tables stay until their data is removed (below).

Dashboards count notes that aren't `gone`, which now includes the bin, and say so. Storage is measured from stored sizes.

## Moving a vault

One procedure serves both the upgrade (from `legacy` to its first generation) and replacing the key (from generation N to a higher one, which the server names). It converts **the server's copy**, not the device's, so unsent edits play no part in it.

1. **Start.** The server allows one move per account. Another device sees which device is at work, and may take over, starting afresh, after 15 minutes without activity.
2. Make the new sync key. Save it on the device, encrypted under the local key and marked as pending.
3. Read the current copy page by page, open each item, seal it under the new key and upload it. Do the same for files, one at a time. Save the cursor of a page, with the ids read so far, only once all of it has been uploaded.
4. **Commit**, sending the new wrapped key and its key id, the time of the wrapped key it replaces, the number of items and files, the cursor the copy was read up to, and the ids of what is left behind. In one transaction the server checks that this device still holds the move, that the password hasn't been changed meanwhile, that nothing has changed since that cursor, that the counts match and that the new copy has everything the current one has, apart from what is left behind. Then it switches. If something has changed or is missing, the client converts that and commits again.
5. The device marks its pending key as current, and joins as below.

**If interrupted** before the commit, the account is untouched. The same device can carry on, using its pending key and the server's list of what has arrived. An abandoned copy is removed after seven days without activity. If the reply to the commit is lost, the device looks for its pending key's id in the vault, or sends the commit again.

**Items that can't be opened** can't be converted. The move finishes the rest, then shows how many there are, and commits only if the user agrees to leave them behind. An item or file over a limit by itself is treated the same, an item once its `ancestors` have been cut to the newest that fit. A kind the client doesn't know can't be converted either, but there the move stops, and the user is told to update. A file the server lost already is not an obstacle; a device that has it sends it later.

**Items without a hash.** Old saved searches, deletions, and some old notes and versions have none. The converter gives each the first 16 bytes of HMAC-SHA256 under the `rev` key over `legacy`, `kind`, `id` and the item's `modifiedAt` (`deletedAt` for a deletion, `createdAt` for a version), joined by line feeds. A move that is resumed therefore gives the same result. The item's chain then holds just that token: the next edit puts its own token on top of the chain, so with an empty one the converted token would be lost, and the edit would look like a conflict. The format fixture covers the token, but not the chain.

**Items whose chain lacks their hash.** An item with a hash but no chain, or whose chain doesn't start with its own hash, gets its hash put first. A device does the same to its own copies before it gives any of them a new token, whether it is joining or not. It also adds the `parentHash`, and the server's last known hash where it has one, if the chain lacks them, because an edit made before the upgrade may already have dropped the hash the server holds.

**The old copy** is kept for 30 days after the upgrade, for recovery by the operator, and doesn't count towards the quota. Replacing the key deletes every earlier copy and its wrapped key at once, including one from before the upgrade, so the 30 days end early. Old copies in the operator's own backups are beyond reach, and the interface says so.

**The upgrade trusts the old copy one last time.** Nothing in it is authenticated, so whatever the server says at that moment is what gets sealed. Old deletions are converted too, and each device's mass-deletion guard still applies to them. A hostile server could also show the old copy to a new device after the account has been upgraded, as that device can't know better. So a device that has never synced the account says: "These notes haven't been upgraded yet. If another of your devices has already upgraded them, stop: something is wrong with this server." It can still go ahead, or someone left with no other device would be stuck.

### Joining

A device that finds a higher generation than its own:

1. Asks for the notes password, unless it was just typed to unlock and it opens the new wrapped key.
2. Unwraps and stores the sync key, clears its cursor and pulls everything.
3. Before comparing, gives every unsent note a new token on top of its chain, because a bin, pin or archive from before the upgrade may not have moved its hash.
4. Compares by `contentHash`, which conversion doesn't change. If the hashes are equal and nothing is unsent, the server's copy is taken, because a bin, pin or flag from before the upgrade may differ under the same hash. An unsent edit is pushed on top, or becomes an ordinary conflict. (Since stage 4: not if the two sides differ in nothing but dates and chain. The server's copy is then taken, see [the protocol](../../sync-protocol.md#the-same-note-on-both-sides).) A note without a hash is taken from the server if nothing in it is unsent, and is otherwise a conflict.
5. For a deletion waiting from before the upgrade: if the note's `modifiedAt` isn't later than the deletion, it is sent on top of the server's copy; otherwise the note stays.
6. Keeps files it already holds.
7. **Uploads what the server lacks**: any note, saved search, version or file it holds that the full pull didn't bring, unless the server has a deletion for it, or this device holds it only because it was deleted elsewhere. The server may have lost it, or the move left it behind. This can bring back a note whose deletion was never recorded, which is better than losing one silently. An item without a hash is first given the token that conversion would give it, so that two devices holding the same old note agree.

Until then it works offline and nothing is lost by waiting.

**A lower generation** than the device has seen means the server was restored from an old backup, or is lying. The client stops syncing and says so. The way back is "Delete server notes".

### Deleting the server's notes

"Delete server notes" now clears everything synced (until stage 5 only for an account that has had a sealed vault; for the others it does what it does today): items, files, saved searches, deletions, the wrapped key and any old copy. The state becomes `empty` and the generation goes up by one, or to one above the highest the asking device has seen, whichever is more.

Today the devices aren't told, their notes stay marked as synced, and only later edits go up. Instead, a device that finds the account empty after having synced pauses and asks: "The notes on the server were deleted. Upload this device's notes?" [Keep sync paused] [Upload]. Uploading makes a new sync key and sends everything the device holds, except notes it holds only because another device deleted them. If two devices do it at once, the second finds a key already there and joins instead.

## What the user sees

**Upgrade.** After updating, a synced device shows once, and then in Settings until done:

> **Upgrade your synced notes.** This version protects them better, and your other devices need updating before they can sync again. It may take a few minutes. Keep Jottery open.
> [Later] [Upgrade]

It shows progress in items and files. "Later" leaves sync paused and everything else working.

**Another device**: "Your synced notes were upgraded on another device. Enter your notes password to carry on syncing." (It doesn't say which: the server doesn't, and one that was seen at it can have given up before another did it.)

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
- **`docs/sync-rules-fixture.json`**: local state, pulled item and expected action, for the rules under "How a client applies a pull" and "Joining" that decide what to do with one item. The same three run it. It doesn't cover new tokens for unsent notes, settling an old deletion by date, or a version whose old key collides; those get shared cases when they are built.
- **Server**: acceptance rules, generation checks, old routes refused, staging and commit, including two devices racing and a push landing during a move.
- **Moving**: from a real old-format account, with history, conflicts, missing files, unreadable items and notes without hashes. Interrupted at every step, then continued.
- **Between clients**: each of the three converts an account that the other two then read.
- **Two devices**: bin, restore, pin and undo on one reach the other and settle, with no change undone or sent back and forth.
- **Hostile server**: each client's suite swaps, forges, replays and withholds, and checks that local notes survive.

## Rollout

1. The fixtures, and the format in each client, unused.
2. The server's new routes. Old ones keep working, so `main` stays releasable.
3. Sync in web, iOS and the TUI. (Decided during this stage: there is no build-time switch in the clients. A device syncs this way once it has joined, and nothing joins one before the next stage. The server's `SEALED_SYNC` is the only setting.)
4. Moving, joining and the interface.
5. One final change turns it on everywhere, the server's `SEALED_SYNC` setting included, which until then refuses a move and a first key, and refuses the old routes. Documentation goes with it: `sync-protocol.md`, `SYNC-SPEC.md`, `SECURITY.md`, `ARCHITECTURE.md`, the READMEs.

The release is 2.0.0. Its notes tell operators to back up first and to have free disk space for a second copy of their users' data, and tell users to update every device and sync each one beforehand, which avoids conflicts but isn't required.

Rolling the server back after anyone has upgraded isn't supported: the old server would show the old copy. The way back is the operator's backup.

## Left to the builder

- Table columns, indexes, page sizes and error texts.
- How each client stores the sync key, generation, unknown fields, search tokens and the bin-only flag, given the rules above.
- How the upgrade notice fits each client's existing screens.
- Whether the web client converts in a worker.
- Splitting the work into pull requests within the rollout order.
