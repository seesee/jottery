# Sync protocol

This is the reference for how the sync API behaves today. It covers push, pull, attachments and deletions, and the three additions that clients adopt by detecting them: the pull cursor, authoritative attachment lists, and rejected deletions.

[SYNC-SPEC.md](SYNC-SPEC.md) explains, for third-party authors, how notes are encrypted and how a new device sets up. Routes, fields and limits are only here.

## Conventions

- All paths are under `/api/v1`. Bodies are JSON, field names are camelCase.
- Device endpoints authenticate with `Authorization: Bearer <apiKey>`.
- Times are RFC 3339 strings. Send UTC.
- Note content, tags, attachment filenames and blobs are encrypted by the client. The server can't read them.
- **The server is untrusted.** Clients must validate everything it sends when it arrives: ids are UUIDs, timestamps parse, sizes and mime types are sane. Decryption failure is an error, never plaintext.

### Compatibility rules

- Every change to this protocol is additive. A new client must work with an old server, and an old client with a new server.
- Clients must ignore fields they don't recognise.
- Servers ignore request fields they don't recognise. This is what makes it safe to send the new request fields to an old server.

### Errors

An error response has the shape `{ "error": "message" }`. Some carry a stable `code` as well.

That includes requests the server couldn't read (400 for a body that isn't JSON or a missing query parameter, 415 for the wrong content type, 422 for a missing or mistyped field, 405 for the wrong method) and a 401 or 403 from an authentication check. Servers up to 1.3.1 answered those with plain text or an empty body, so a client must still cope with an error body that isn't JSON.

| Status | Meaning on a device endpoint |
|---|---|
| 400 | The request is malformed |
| 401 | The API key is unknown or the device was revoked. The device needs registering again |
| 403 | The key is valid but the account is deactivated or not approved. Stop syncing and tell the user. Don't discard the credentials: reactivating the account restores the key |
| 404 | The attachment doesn't exist for this user |
| 413 | The body is over the limit, or over the account's upload limit. A push over the limit writes nothing |
| 408 | The request took too long. Try again: sending the same push twice is safe |
| 429 | Rate limited. See [Rate limits](#rate-limits) |
| 500 | Server error. A push that fails writes nothing, so it is safe to retry |
| 503 | The server is busy. Try again after `Retry-After` |
| 507 | The account is at its storage quota, on a server that enforces one. `code` is `storage_quota_exceeded`. Nothing was written. Pushes that only delete still work, so tell the user to make room |

## Detecting what a server supports

The three additions shipped together, so one signal implies all of them, but each has its own check. There is no version endpoint: detect from responses.

| Feature | How to tell the server has it |
|---|---|
| Pull cursor | The pull response contains `nextCursor`. A server only sends it in reply to a request that contained `cursor` |
| `rejectedDeletions` | The push response contains `rejectedDeletions`, which is always an array, even when empty |
| `attachmentsAuthoritative` | Needs no detection. Send it whenever it is true: an old server ignores it, and the attachment simply stays on the server as it always has |

A client can't assume the server stays the same. It may be rolled back, or the user may point the client at another server. Check every response rather than remembering the answer.

## Push

```
POST /api/v1/sync/push
```

A push is **one transaction**. It either applies completely or changes nothing. Conflict detection happens inside the transaction, so of two concurrent pushes of the same note from the same parent, exactly one is accepted. A pull can't see part of a push.

### Request

| Field | Type | Required | Meaning |
|---|---|---|---|
| `notes` | [Note](#note)[] | yes | Notes to create or update |
| `attachments` | `{ id, data }`[] | yes | Blobs, `data` being standard base64. May be empty |
| `versions` | [Version](#version)[] | yes | Version history entries. May be empty |
| `savedSearches` | [SavedSearch](#saved-search)[] | no | Saved searches to create or update |
| `deletions` | `{ id, deletedAt }`[] | no | Notes permanently deleted (see [Deletions](#deletions)) |
| `attachmentsAuthoritative` | boolean | no | Each note's `attachments` is its complete list (see [Removing attachments](#removing-attachments)). Defaults to false |

Keep pushes to about 100 notes. The server holds the database write lock for the whole push, so every other device's write waits for it.

The size of `attachments[].data` plus note content must fit the account's upload limit, or the push fails with 413. Version content counts too on a server that enforces quotas (`ENFORCE_STORAGE_QUOTA`). A note over `MAX_NOTE_CONTENT_SIZE` also fails the whole push with 413.

A 413 writes nothing. Its message may mention the limit, but no field gives it in a machine-readable form, so a client splits what it sends:

1. Send the note first. Leave out blobs that would make the push too large, but keep their references in the note's `attachments`.
2. Send the blobs left out in later pushes of their own: `{ notes: [], attachments: [...], versions: [] }`. A blob is still wanted while a note outside the bin lists it, or a stored version of such a note does.
3. After a 413, send the same items again in halves. Notes that went with blobs go again without them first.
4. A blob refused in a push by itself is over the limit. Hold it back for a while, as each try uploads the whole file, and sync everything else. Name it to the user only while a note outside the bin lists it: one that only history holds is retried without a message.

### Response

| Field | Type | Meaning |
|---|---|---|
| `accepted` | `{ id, serverVersion, syncedAt }`[] | Notes stored |
| `rejected` | [Rejection](#rejection)[] | Notes refused because of a conflict, with the server's copy |
| `errors` | string[] | Items skipped without failing the push, such as a blob with invalid base64. For logging: don't parse these |
| `attachmentWarnings` | `{ noteId, attachmentIds }`[] | Only present when non-empty. Accepted notes referencing attachments the server has no blob for. That includes blobs you left out of this push on purpose. Send any you hold in a later push |
| `rejectedDeletions` | string[] | Always present. Note ids whose deletion was refused (see [Deletions](#deletions)) |
| `skippedDeleted` | string[] | Always present on a current server. Pushed notes skipped because they were permanently deleted after this edit. If the edit is still unsent, [keep the note, give it a later date and push it again](#what-a-client-does-with-a-deletion). Otherwise remove it. An older server doesn't send it, so treat it as empty |

### How a note is accepted

A note's times are checked first. If `createdAt` or `modifiedAt`, or `deletedAt`, `archivedAt` or `lockedAt` when present, can't be read as RFC 3339, or is more than 24 hours ahead of the server's clock, the note is skipped. It's in neither `accepted` nor `rejected`, the reason is in `errors`, and nothing else in the push is affected. A saved search's `modifiedAt` is checked the same way. The note stays on the device, and can be sent again once the device's clock is right.

Times are stored as they were sent, and compared as instants.

For each note, in order:

1. **A tombstone exists.** If the edit is later than the tombstone's `deletedAt`, the tombstone is cleared and the note is stored, resurrecting it. Otherwise the note is **skipped**: its id is in `skippedDeleted`, it appears in neither `accepted` nor `rejected`, and the client learns it is gone from `deletions` on a pull.
2. **The note is new to the server.** It is accepted.
3. **Both sides have a `contentHash`, and they're equal.** The text is the same, so only flags can differ, or a file that iOS before 1.6.0 added without a new hash. A push with a `parentHash` is accepted. One without is accepted if `modifiedAt` is not earlier than the server's, and otherwise rejected.
4. **Both sides have a `contentHash`, and they differ.** The hashes decide, and not the times. The note is accepted if the server's hash equals the pushed `parentHash` (a fast-forward) or appears in the pushed `hashChain`. Otherwise it is rejected as a conflict, with one exception: a note without a `parentHash` is accepted if its `modifiedAt` is the same instant as the server's and its hash is neither the server's `parentHash` nor in the server's `hashChain`. That is the same save under another hash, as after importing an export over its own notes.
5. **Either side has no `contentHash`.** The note is accepted if `modifiedAt` is not earlier than the server's.

Servers up to 1.6.2 applied rule 4 only to a push that has a `parentHash`, and rule 5 to one without. A note's first text has none, so a device that only put such a note in the bin, later than another device's edit, overwrote that edit without a conflict. A client can't tell which rule a server has, and needn't: it handles a rejection the same way.

A note that isn't accepted changes nothing: its versions and attachment references are skipped too.

### Rejection

A `rejected` entry describes the server's current note, so a client can merge without another request: `id`, `reason`, `serverModifiedAt`, `serverContent`, `serverTags`, `serverVersion`, `serverAttachments`, `serverPinned`, `serverArchived`, `serverArchivedAt`, `serverLocked`, `serverLockedAt`, `serverSyntaxLanguage`, `serverWordWrap`, `serverShowPreview`, `serverColor`, `serverContentHash`, `serverParentHash`, `serverHashChain`.

`serverDeleted` and `serverDeletedAt` say whether the server's copy is in the bin. An older server doesn't send them, so treat them as `false` and `null`.

When a common ancestor is found it also has `ancestorHash`, `ancestorContent` and `ancestorTags`, for a three-way merge. It is the newest of the pushed states that the server's copy came from: the pushed `contentHash` itself, if the server's copy was edited from it, or else the first in the pushed `hashChain`.

## Pull

```
POST /api/v1/sync/pull
```

There are two modes. **Cursor mode** is selected by a `cursor` field in the request, even an empty one. Without it the request is in **timestamp mode**, which older clients use. New clients should use cursor mode and fall back to timestamp mode only for a server that doesn't support it.

### Request

| Field | Type | Required | Meaning |
|---|---|---|---|
| `cursor` | string | no | A previous `nextCursor`, or `""` to start. Selects cursor mode. `null` is the same as leaving it out |
| `lastSyncAt` | string | no | Timestamp mode: return changes since this time. Cursor mode: used only when `cursor` is empty or unusable |
| `limit` | integer | no | Page size, default 100. See each mode for what it counts |
| `offset` | integer | no | Timestamp mode only. Ignored in cursor mode |
| `knownAttachmentIds` | string[] | no | Attachments this client holds, whose blobs needn't be sent |
| `knownNoteIds` | string[] | no | Ignored by the server |

Older servers require `knownNoteIds` and `knownAttachmentIds`, so always send them, as empty arrays if need be.

### Response

| Field | Type | Meaning |
|---|---|---|
| `notes` | [Note](#note)[] | Notes that changed. `attachments` is the note's current list |
| `deletions` | `{ id, deletedAt }`[] | Notes permanently deleted |
| `attachments` | `{ id, data }`[] | Blobs for the attachments of `notes` in this response, except those in `knownAttachmentIds`. Versions' attachments are never included: fetch those with `GET /sync/attachments/:id` |
| `versions` | [Version](#version)[] | Version history entries |
| `savedSearches` | [SavedSearch](#saved-search)[] | Saved searches, including soft-deleted ones |
| `syncedAt` | string | The server's clock when the pull began |
| `totalCount` | integer | For progress display only. See each mode |
| `hasMore` | boolean | There is more to fetch. Pull again |
| `nextCursor` | string | Cursor mode only. See below |
| `inboxItems`, `inboxCount` | | Only present when the inbox isn't empty. Sent in full on every page |

### Cursor mode

The server gives every change to a note, tombstone, version or saved search a position in a per-user sequence, assigned as the change commits. A cursor is a position in that sequence, so it can't skip a change: unlike a timestamp, the order of positions is the order of commits.

The rules:

- **`cursor` is opaque.** Store it and send it back. Don't parse it, compare it or construct one, other than the empty string. It is a short ASCII string.
- **One page is one range of the sequence.** Every kind of change in that range is in the response, and nothing is sent twice unless it changed again.
- **`limit` counts changes of every kind**, not just notes. It is clamped to 1–500. A page can also end sooner, once its blobs reach about 16 MB, so don't expect it to be full.
- **`hasMore: true` means pull again at once with `nextCursor`.** Use `hasMore` alone to decide. A page can hold no notes at all and still have more behind it, because it might be all versions.
- **Save `nextCursor` only after the page is applied.** If a client stops between applying and saving, it gets the same page again, which is harmless as long as applying is idempotent. Saving first can lose a page.
- **Every cursor-mode response has `nextCursor`, even an empty one.** It then equals the cursor sent.
- **`syncedAt` is still sent.** Store it as `lastSyncAt`, so a client can fall back if the server loses cursor support.
- **`totalCount`** is the number of this user's notes changed after the position the request started from, so it falls from page to page.
- **A cursor belongs to one account on one server.** Clear it when either changes, as with `lastSyncAt`.

**A cursor the server can't use restarts the pull.** If `cursor` is unparsable, or ahead of the sequence because the server was restored from a backup, the server treats it as empty. That can only send more than needed, so clients need no special handling: everything they receive is valid and applying it is idempotent. Restoring a backup can still leave a client's cursor within the restored sequence, and that can't be detected. An operator who restores a backup should have clients do a full pull.

**Starting a cursor.** Send `cursor: ""`:

| Request | What comes back |
|---|---|
| `cursor: ""`, no `lastSyncAt` | Everything, from the start: a full sync |
| `cursor: ""` with `lastSyncAt` | Everything since that time, with the two-minute overlap described under timestamp mode. Rows from around then may come too |

### Timestamp mode

This is how released clients pull, and it keeps working. It has known weaknesses that cursor mode doesn't.

- `lastSyncAt` selects rows the **server** stamped after that time. It is reached back two minutes first, to cover a row stamped before the client's timestamp but committed after it, and modest clock skew. Rows in that window are sent again.
- Omitting it, or sending `null`, selects everything.
- Notes are paged with `limit` and `offset`, ordered by server time. `limit` counts notes only, and `totalCount` is the number of matching notes across all pages. `limit` is clamped to 1–500.
- A page can hold fewer than `limit` notes, because it ends once its blobs reach about 16 MB. The first note with blobs is always sent, however large, so a page with `hasMore: true` always has a note in it. Advance `offset` by the number of notes received, not by `limit`.
- `deletions`, `versions` and `savedSearches` aren't paged: all of them are sent on every page.
- `deletions` leaves out tombstones older than 30 days, so a client offline for longer misses them. Cursor mode has no such limit.

Its weaknesses, which is why clients should move off it:

- If a note changes while a client is partway through its pages, that note moves to the end, the rest shift forward, and one note can be skipped.
- A push that takes longer than the overlap, or a clock further out than that, can still lose a change.

### Applying a pulled note

**Any pull can deliver a note the client already has.** A push's own notes come back on the next pull, a page can be repeated after a crash, and the timestamp overlap and a full pull both re-send notes. So applying a note must be idempotent, and it must never overwrite a local edit that hasn't been pushed yet.

The note's hashes say what to do. When the client has a local edit pending:

| Pulled note | Meaning | Action |
|---|---|---|
| `contentHash` equals the local `contentHash` | The same note | Nothing |
| `contentHash` equals the local `parentHash`, or appears in the local `hashChain` | Older than the local edit: the client has already seen it | Keep the local edit, and push it |
| `hashChain` contains the local `contentHash` | Newer, and includes the local edit | Take the pulled note |
| Anything else | The two have diverged, even if `hashChain` contains the local `parentHash` | A conflict: merge, or ask the user |

`hashChain` starts with the note's own `contentHash`, so a chain containing the local `parentHash` shows only that the two share an ancestor. It doesn't make the pulled note newer.

With no local edit pending, take the pulled note unless the first row applies.

In neither case does a copy whose text or tags this device can't decrypt take the place of one that it can. Keep the local note, tell the user, and take the next copy that can be read.

### Moving a client to the cursor

Keep maintaining `lastSyncAt` from `syncedAt`, and add a stored `cursor`, initially empty.

```
request = { cursor: stored cursor or "",
            lastSyncAt: stored lastSyncAt,
            limit: 100, offset: 0,
            knownNoteIds: [], knownAttachmentIds: [...] }

loop:
    response = pull(request)
    apply response
    save response.syncedAt as lastSyncAt

    if response has nextCursor:
        save it as the stored cursor
        request.cursor = response.nextCursor
    else:
        # An older server. It ignored cursor and paged by offset.
        clear the stored cursor
        request.offset += number of notes in response

    if not response.hasMore: stop
```

The loop works against both kinds of server, because an old server ignores `cursor` and a new one ignores `offset`.

**Consider a one-off full pull on first adoption.** Timestamp mode can have silently skipped changes in the past, and nothing can detect those afterwards. Sending `cursor: ""` with no `lastSyncAt` once, the first time a client finds the server supports cursors, repairs that. It re-sends every note but no blobs the client lists in `knownAttachmentIds`.

## Attachments

An attachment belongs to a **user**, not to a note. A note references attachments, several notes can reference the same one, and the server keeps one blob for it. Attachment ids are unique per user, so two accounts can hold the same id with different contents.

To store an attachment, push a note whose `attachments` lists its reference, and push the blob in the top-level `attachments` array, in the same push if it fits. A blob for an attachment with no reference from this user is ignored, without an error, so never send a blob before the note that references it.

A blob sent after its note, in a later push, is fine. The server re-announces the notes that reference it, so devices that already pulled them get the blob on their next pull. Clients rely on this for ordinary pushes that would be [too large](#request), and to replace blobs the server has lost: `{ notes: [], attachments: [...], versions: [] }`. Never send `attachmentsAuthoritative` on a push of blobs alone.

Until its blob arrives, other devices have the reference without the blob. That is not a removed attachment: keep the reference, and send it with the note as usual.

```
GET /api/v1/sync/attachments/:id
```

Returns `{ id, data }`, or 404 if this user has no such blob. Use it for attachments a pull doesn't send, such as those of a version.

### Removing attachments

By default, a push **adds** references and never removes any, so a client that sends a shorter list changes nothing. This is deliberate: some released clients send empty lists by mistake.

A push with `attachmentsAuthoritative: true` means every note in it carries its **complete** list. For each accepted note, the server removes references not in the list. Rejected and skipped notes are left alone.

- It applies to the whole request, so in a batched sync send it on every batch.
- Only send it when each note's list is complete and known to be correct. If a client can't vouch for a list, leave the flag off for that push.
- Other devices see the shorter list on their next pull, as a normal note change, and should drop the attachment.
- A device without the flag that still holds the old list puts the reference back when it next pushes that note. This stops once all of a user's clients send the flag.

**When the blob is deleted.** The server deletes a blob once no note references it and no stored version snapshot does, because restoring that version needs it. It waits seven days after the last reference goes, so a device that is catching up can link it again, then deletes it in hourly housekeeping. Blobs of permanently deleted notes follow the same rule.

## Deletions

There are two kinds of deletion.

**Soft delete** is an ordinary note update with `deleted: true` and `deletedAt`, pushed in `notes`. It syncs like any other edit. The server purges soft-deleted notes 30 days after it received them, and records a tombstone as it does, with the note's `deletedAt`.

**Permanent delete**, as when the bin is emptied, is pushed in `deletions` with the time it happened. The server deletes the note and records a tombstone, which other devices receive in `deletions`.

### An edit beats an older deletion

One rule applies whichever reaches the server first: **the note survives if its `modifiedAt` is later than the deletion's `deletedAt`.** Times are compared as instants, so their formatting doesn't matter. A time that can't be parsed keeps the note, because keeping one can be undone and deleting one can't, and so does a `deletedAt` more than 24 hours ahead of the server's clock.

If a deletion loses, the server:

- keeps the note, its versions and its attachments,
- records no tombstone,
- lists the id in `rejectedDeletions`, and
- re-announces the note, so the device that deleted it receives it on its next pull.

A client that gets an id in `rejectedDeletions` should **stop sending that deletion**, removing it from its pending list. It needn't do anything else: the note comes back through the normal pull. A client that keeps re-sending a refused deletion causes the note to be re-announced to every device on each push.

A deletion for a note the server doesn't have is ignored. No tombstone is recorded, and it isn't reported.

### What a client does with a deletion

**On a device, an unsent change wins, whichever came first.** A client doesn't remove a note named in `deletions` or `skippedDeleted` while it has something the server hasn't accepted:

- a change since its last accepted push, including one to a flag only, such as the preview toggle,
- a note that no server has ever accepted, or
- the local side of a conflict.

A note this device sends although nothing in it is unsent, as in a full sync or the first sync with an account, doesn't count. The first sync of iOS and the TUI sends the whole vault without marking any of it as unsent. The TUI doesn't send the notes in its bin that were deleted elsewhere.

**A restored note isn't an unsent edit.** On iOS and the TUI, restoring a backup on a device that has never synced marks nothing as edited, but for what was unsent when the backup was made and had synced before. When the device is then linked, a note deleted for good since the backup goes to the bin, one the server never had is uploaded, and one edited after the restore outlasts its deletion. The table below has the other cases.

On iOS every note still becomes unsent when the vault is encrypted again under another key: when the user agrees to merge it into an account whose key differs, and when the password is changed on an old vault that has no wrapped key. Notes deleted for good on another device, if this one hasn't heard of it yet, then come back on every device.

It keeps the note with its versions and attachments, and pushes it, so that it returns to the other devices. The check and the removal happen together, so a change made while the pull was out counts.

The server takes the note back only if its `modifiedAt` is later than the deletion. If it isn't, the client sets `modifiedAt` to the time it keeps the note, or to just after the deletion if its own clock is behind that, but never to more than 24 hours ahead of its own clock, and **that becomes the note's modified time everywhere**. A `deletedAt` more than 24 hours ahead of the server's clock (`syncedAt` in the pull) is the exception: any edit beats it, and the server refuses a note dated that far ahead, so the client goes by the server's time instead. Nothing else changes: no version is stored, and the hashes stay as they are, because the server has no copy to compare them with. The note goes with the next push and is then an ordinary note. If it's deleted again, later still, the same happens again. `skippedDeleted` doesn't say when the note was deleted, only that it wasn't before the `modifiedAt` that was sent. So if that is all a client hears, and its clock is behind the deletion, the note is refused until the clock passes it. A note in conflict is kept as it is, for the user to resolve. The client remembers the deletion with the conflict, and whichever side the user keeps is dated and pushed in the same way. The exception is keeping the server's side of a note that is in the bin here, which isn't pushed. Keeping this device's side pushes a note in the bin too. If the server accepts the note while its conflict still waits, because the note here is later than the deletion, iOS ends the conflict and puts the server's side into the note's history.

The web client saves what is being typed before the push, and again before it applies deletions, as its editor otherwise waits for a pause.

**Typed text outlives its note.** If the note has gone by the time what was typed is saved, the text goes into a new note, with the tags, and the files that are still on the device, and the user is told. All three clients do this, the TUI both for a note that is open and for text that comes back from `$EDITOR`. The same happens if a pull locked or archived the note meanwhile: that note stays as it arrived, in no conflict, and the new one is neither locked, archived nor pinned. What had been saved before the lock or the archive arrived is a conflict, as usual. On web and in the TUI the text also goes into a new note if the stored copy can't be read any more, as when it was damaged, and that copy stays as it is. A pulled copy that can't be read [never takes the place](#applying-a-pulled-note) of one that can, so the text then stays in its own note. In the TUI so does text that a lock of the vault couldn't save, if the note was changed by the time the vault is unlocked.

A save that changes nothing doesn't write the note, or mark it as unsent.

A note with nothing unsent is removed. Putting a note in the bin isn't a change that outranks a deletion, so a binned note is removed too if that is all that's unsent. One with another unsent change is kept as above, in the bin.

**Removing** differs by client. Web deletes the note, or holds it in the bin if a sync would delete a large part of the vault. iOS and the TUI only ever move it to the bin, and leave it there if that's where it is, no longer to be pushed. Nothing authenticates the deletions list, so a compromised server could otherwise make every device delete every note. The note goes from the bin after 30 days by the device's own clock.

The clients also differ in these:

| | Web | iOS | TUI |
|---|---|---|---|
| Many deletions at once | Past 10 live notes or a quarter of the vault, whichever is more, holds them in the bin and says so | Moves them to the bin. If one sync moved 10 or more, it says so and offers to put them back | Asks first if 10 or more notes would go, counting the last 24 hours. If the user says no, they are dated and pushed like a note with an unsent change |
| History sent with a note that comes back (the server drops it with the note) | All of it, as with every push | All of it, as with every push, except versions that only exist on that device | All of it, except versions that only exist on that device, if the device heard of the deletion. If its edit was already later, the push brings the note back without the device hearing, and only versions not sent before go |
| What counts as unsent after restoring a backup | What was unsent when the backup was made | If the device has never synced, what was unsent when the backup was made and had synced before. Otherwise every restored note, so one deleted for good since the backup comes back on every device | What was unsent when the backup was made and had synced before, and, if the device has synced, the notes modified since its last sync. An older one deleted for good since the backup stays on this device only |

## Other endpoints

```
GET /api/v1/sync/status
```

Returns `clientId`, `deviceName`, `serverLastModified`, `noteCount` and `lastSyncedAt`, which is always null.

```
DELETE /api/v1/sync/device
```

Revokes the calling device. Returns 204.

### Live updates

```
GET /api/v1/sync/events/token
```

Exchanges the API key for `{ token, expires_in }`, valid for five minutes, so the key stays out of URLs. Note the snake_case field. It follows the same 401 and 403 rules as other device endpoints.

```
GET /api/v1/sync/events?token=<token>
```

A Server-Sent Events stream. An event named `sync` with data `pull` means another of the user's devices changed something, so pull. The same event is sent when the stream has fallen behind and may have missed one, so a `pull` can arrive with nothing new to fetch. If one arrives while the client syncs, sync again afterwards: that sync may have pulled before the change, and the event isn't repeated. The device that made the change isn't told. Heartbeats arrive every 30 seconds.

A device may hold 8 streams open at once and an account 32 across its devices; a client needs one, and a browser opens one for each tab. Past that, connecting gets 429 with `Retry-After`. Carry on syncing on a timer and try the stream again after the wait.

A token can be used to reconnect for as long as it's valid, but only while the device and its account are. Otherwise connecting gets 401, and a stream that's already open ends within a minute. Ask for a new token after a 401: that request says why, with the usual 401 or 403.

### Wrapped master key

```
GET /api/v1/auth/wrapped-key
PUT /api/v1/auth/wrapped-key
```

Stores the opaque wrapped key as `{ blob, kdfVersion, kdfIterations }`. `blob` is limited to 8 KB, `kdfVersion` must be at least 1 and `kdfIterations` at least 100,000. GET returns 404 when there is none.

GET also returns `updatedAt`, an opaque string that changes on every write. Its presence means the server supports conditional writes. Check for it on each GET: sending `If-Match` to an older server can fail, because a browser's preflight for a client on another origin isn't allowed that header.

There's one key per account, and overwriting it with the wrong one locks out every new device. So a new client says what it wants written, in one of three ways:

| Purpose | Send | Fails when |
|---|---|---|
| First upload, after GET returned 404 | `"replace": false` in the body | The account already has a key |
| Repair of a blob this device read but couldn't open | Header `If-Match: <updatedAt>`, with the value from the GET | The key has changed since that GET, or has gone |
| Password change | `"replace": true` in the body | Never |

A write that fails gets 409 and changes nothing. Don't retry it: GET again, and decide again from what's there. A 409 during a repair usually means another device has just changed the password.

Send these on every PUT, including to an older server, which ignores `replace`. `If-Match` wins if a request has both. The `/user/wrapped-key` route for sessions follows the same rules.

A PUT with neither overwrites whatever is stored. That's only there because released clients send it for password changes, and refusing them would leave a blob that only the old password opens. New clients must not rely on it.

## Rate limits

Device sync isn't rate limited, apart from the number of [event streams](#live-updates) held open. These apply to the anonymous routes that clients use to sign in and register:

- Sign-in, `POST /user/status`, device registration and device cloning are limited per client address.
- Account registration and `GET /api/v1/user/status` have their own per-address limits.
- Wrong passwords are counted per email address across `POST /auth/login`, `POST /user/login`, `POST /user/status`, `POST /auth/register-device`, the two change-password routes and the password confirmation on `DELETE /user/notes` and `DELETE /user/account`. After five, each attempt waits, doubling from one second up to 15 minutes. A correct password is refused during a wait.

A refused request gets 429 with a `Retry-After` header in seconds, and the body:

```json
{ "error": "Too many attempts. Try again in 30 seconds.", "code": "rate_limited", "retryAfter": 30 }
```

Show the message and don't retry until the wait is over.

## Account states on sign-in

These affect clients that sign in, not device sync.

- `POST /user/login` and `POST /auth/login` return 403 for an account that isn't approved (`Account pending admin approval`) or is deactivated (`Account deactivated`), after checking the password. Show the `error` text. Poll `GET /user/status` for approval rather than retrying sign-in.
- `POST /user/status` with `{ email, password }` returns the same `{ exists, isApproved, isActive }` as the GET, but only for the right password. Anything else gets the 401 that sign-in gives, and counts as a wrong password. Prefer it where the client has the password: the GET tells anyone whether an address has an account, and stays only for released clients. Fall back to the GET on 404 or 405, which mean an older server.
- Both login responses include `mustChangePassword`. When it is true the account has to change its password first: every other account or admin route, and `POST /auth/register-device`, returns 403 with `code: "password_change_required"`. The routes that stay open are `POST /admin/change-password`, `POST /user/change-password`, `POST /user/logout` and `POST /admin/logout`. Existing device keys keep syncing.

## Dashboard sessions

This applies to the admin dashboard and user portal, not to device clients. Anything that doesn't ask for a cookie is unaffected.

`POST /auth/login` and `POST /user/login` accept an optional `cookieSession: true`. On a server with `ENABLE_HSTS=true`, the session then comes back as a cookie, and the response has `cookieSession: true` and no `sessionId`:

```
Set-Cookie: session_token=<token>; HttpOnly; Secure; SameSite=Strict; Max-Age=<session expiry>; Path=/api/v1/admin
```

The path is `/api/v1/admin` from `/auth/login` and `/api/v1/user` from `/user/login`. Any other server ignores the field and returns `sessionId` as usual, because a `Secure` cookie wouldn't come back over plain HTTP.

A `POST`, `PUT`, `PATCH` or `DELETE` that authenticates with the cookie gets 403 unless it has the header `X-Requested-With: JotteryDashboard`. A request with `Authorization: Bearer <token>` doesn't need it.

- `DELETE /user/account` and `DELETE /user/notes` take `{ "currentPassword": "..." }` as a JSON body. A wrong one gets 401 with an `error`, and counts as a wrong password. Without one they only work within five minutes of signing in, which is what a client that asks for the password and signs in first relies on. After that they get 403 with `code: "password_required"`.
- `GET /admin/me` returns `{ id, email, isAdmin }` for the signed-in admin. It's the check that a cookie session still works, because that cookie isn't sent to `/user/account`. During a forced password change it returns 403 with `code: "password_change_required"`.
- A request to an account or admin route with no session, or with one that has expired or been signed out, gets 401 with `code: "session_expired"`. A wrong `currentPassword` is a 401 without that code, so a client can tell "sign in again" from "wrong password".
- A session whose account has since been deactivated or unapproved gets 403 with `code: "account_inactive"` (the `error` is `Account deactivated` or `Account pending admin approval`), and an admin session whose account is no longer an admin gets 403 on admin routes with `code: "not_admin"`. Both mean the session is over: sign out and show the message.
- `POST /admin/logout` and `POST /user/logout` end the session and clear that route's cookie. Both work with a token too. `/admin/logout` is new, so a dashboard holding a token should keep using `/user/logout`, which every server has.

## Account and devices

These take a user session (`Authorization: Bearer <sessionId>` from `POST /user/login`), unless they say otherwise. The user portal uses all of them; a client may too.

```
POST /api/v1/auth/clone-device
```

No session: the body is `{ "apiKey", "deviceName", "deviceType" }`, where `apiKey` is a working key of another device of the account. Returns 201 with `{ clientId, apiKey, userId, deviceName }` for a new device with its own key, as registration does. Use it to set up a second device from the first without the password; don't give two devices the same key. A key that doesn't work gets 401; an account that is deactivated or unapproved gets 403. Rate limited like sign-in.

`deviceName` and `deviceType` follow the same rules here as at registration: a name of at most `MAX_DEVICE_NAME_LENGTH` characters (255 by default) with no control characters or markup, and a type of at most 32 letters, digits, `-`, `_`, `.` or spaces.

```
GET /api/v1/user/account
```

Returns `{ email, noteCount, attachmentCount, storageUsedBytes, storageQuotaMb, createdAt, lastSyncAt, inbox: { itemCount, totalSizeBytes, maxItems, maxSizeMb, hasToken } }`.

```
POST /api/v1/user/change-password
```

Changes the account password. The body is `{ currentPassword, newPassword }`. It may also carry `wrappedBlob`, `kdfVersion` and `kdfIterations`, a new [wrapped master key](#wrapped-master-key), which is then stored together with the password, or neither is. Clients wrap the master key with the notes password, never the account password (the server sees the account password, so it could open anything wrapped with it), so an account password change normally sends no blob and the stored one is left as it is. The server ends the account's other sessions; device keys keep working. A wrong current password gets 401 and counts as a wrong password; a weak or unchanged new one gets 400.

```
DELETE /api/v1/user/account?mode=delete
DELETE /api/v1/user/notes
```

Take the password confirmation described under [Dashboard sessions](#dashboard-sessions). `mode=delete` removes the account and everything in it. `mode=deactivate` also exists, but no client offers it any more. `DELETE /user/notes` removes every note, attachment and version and keeps the account and its devices.

```
GET /api/v1/user/devices
DELETE /api/v1/user/devices/:id
```

The GET lists the account's devices: `[{ id, name, type, createdAt, lastSeenAt, isActive }]`, newest first. The DELETE revokes a device that is active, so its key stops working, and deletes one already revoked. The device's notes stay. Returns 204; another account's device gets 403, and an unknown one 404.

The inbox token routes, `POST`, `DELETE` and `GET /status` under `/api/v1/user/inbox-token`, are in [INBOX-API.md](INBOX-API.md).

## Data shapes

### Note

| Field | Type | Required on push | Notes |
|---|---|---|---|
| `id` | string | yes | UUID, chosen by the client. Unique per user |
| `createdAt`, `modifiedAt` | string | yes | |
| `content` | string | yes | Encrypted |
| `tags` | string[] | yes | Encrypted |
| `attachments` | [AttachmentRef](#attachment-reference)[] | yes | |
| `pinned`, `archived`, `deleted` | boolean | yes | |
| `locked` | boolean | no | Defaults to false |
| `archivedAt`, `lockedAt`, `deletedAt` | string or null | no | |
| `version` | integer | yes | |
| `wordWrap`, `showPreview` | boolean or null | no | |
| `syntaxLanguage`, `color` | string or null | no | |
| `contentHash`, `parentHash` | string or null | no | For conflict detection. Computed by the client |
| `hashChain` | string[] or null | no | Ancestor hashes |

### Attachment reference

`id`, `filename` (encrypted), `mimeType`, `size` (bytes), and `data`, which is the same as `id`. All required.

### Version

`versionKey` (`<noteId>:<version>`), `noteId`, `version`, `createdAt`, `syncedAt`, `content`, `tags`, `attachments` and `reason` are required. `syntaxLanguage`, `wordWrap`, `showPreview`, `color`, `contentHash` and `parentHash` are optional. A version is only stored if its note was accepted in the same push.

A client sends only versions whose key is made from their number. Any other stays on the device, as here a version is known by its number: one with a UUID, from a sealed account, a backup or, on web, a JSON import that replaced the note, which waits until the device joins such an account, and [those that are never sent](#versions-that-are-never-sent).

### Saved search

`id`, `name`, `query`, `order`, `createdAt`, `modifiedAt`, `deleted` and `version` are required, and `deletedAt` is optional. Conflicts are last-write-wins on `modifiedAt`. Ids are unique per user.

## What each client needs to do

To adopt these additions, a client needs to:

1. Pull with the loop under [Moving a client to the cursor](#moving-a-client-to-the-cursor), applying pages idempotently and saving `nextCursor` only after a page is applied.
2. Clear the stored cursor when the account or server changes.
3. Send `attachmentsAuthoritative: true` on pushes, once its attachment lists are known to be complete.
4. Read `rejectedDeletions`, treating its absence as an empty list, and drop those ids from its pending deletions.
5. Treat 403 from a device endpoint as "account disabled", not "device removed".
6. Honour `Retry-After` on 429.
7. Say what it wants on every `PUT /auth/wrapped-key`, as described under [Wrapped master key](#wrapped-master-key), and treat 409 as "read it again".
8. Read `skippedDeleted`, treating its absence as an empty list, and keep or remove those notes as set out under [What a client does with a deletion](#what-a-client-does-with-a-deletion).

## Version 2 (sealed sync)

The server also has a second sync protocol, under `/api/v2`. Web, iOS and the TUI can use it from 1.9.0, for an account that has moved to it. Everything above still holds for every other account, and older clients know nothing else. In version 2 everything synced is a sealed **item**: encrypted data that carries its own identity, so the server can't alter, swap or forge it. An account moves over in one switch, after which clients older than 1.9.0 have to be updated.

**A server lets no account in unless its operator has turned that on** (`SEALED_SYNC`, off by default). Until then the state of every account can be read, but a [first key](#the-wrapped-key) and a [move](#moving-an-account) get 403 with `code: "sealed_sync_off"`. An account that already has a sealed vault goes on as before, except that it can't replace its key.

This section is what the server does: routes, fields, limits and refusals. For the rest, see:

- [the design](superpowers/specs/2026-12-30-sealed-sync-design.md): keys, what is sealed, revisions, and what a client does when it joins or moves. Where it and this section differ about the server, this section is right.
- [sealed-item-fixture.json](sealed-item-fixture.json): the format, byte by byte.
- [sync-rules-fixture.json](sync-rules-fixture.json): what a client does with each pulled item.
- [sealed-body-fixture.json](sealed-body-fixture.json): the fields inside a sealed item, and which bodies a client refuses.
- [sealed-chain-fixture.json](sealed-chain-fixture.json): what a change does to a chain of revisions, and what a client does with a pulled version.
- [sealed-convert-fixture.json](sealed-convert-fixture.json): what each item of version 1 becomes when its account moves, to the byte.
- [sealed-join-fixture.json](sealed-join-fixture.json): what a device that joins does with what it has from before, and how it finds out what the account is.

### Conventions of version 2

- Every `/api/v2` route takes a device's key: `Authorization: Bearer <apiKey>`. The 401 and 403 are those of [Errors](#errors).
- **An older server, which has no version 2, answers these paths with 401**, even to a working key, and usually with `code: "session_expired"`, which no device route sends. So a 401 from `GET /api/v2/vault` doesn't yet mean that the device was revoked: ask `GET /api/v1/sync/status` with the same key. If that works, the server is an older one and needs updating. Don't discard the key.
- Accounts, devices, sign-in, the inbox and live events stay under `/api/v1`, and work the same before and after a move.
- Bodies are JSON in camelCase, sent with `Content-Type: application/json`, except files, which are raw bytes. Request fields the server doesn't know are ignored. Clients ignore response fields they don't know.
- "May be missing" below means that a field can be left out or `null`, unless it says otherwise. Every other request field is required. In a response every field listed is present, and `null` where the table says so; the only two that can be absent are `head` and `ancestor` of a [rejection](#how-a-push-is-judged).
- Text in a path or query is percent-encoded. An id can hold `/`, `:` or `%`.
- A request that can't be read gets 400, whatever is wrong with it: not JSON, no `application/json`, a missing or mistyped field, a missing query parameter.
- Times in responses are RFC 3339 text. Treat `keyUpdatedAt` as opaque: compare it and send it back exactly as it came.
- Nothing a refused request asked for is stored: every write is one transaction.

**Time limits.** A request gets 60 seconds, counting its body, and then 408. The routes marked **bulk** get 15 minutes. The server handles 8 bulk requests at once, version 1's push and pull included, and the wait for a turn counts towards the 15 minutes. Past 256 requests of any kind at once it answers 503. Both 408 and 503 have `Retry-After`, which a web client on another origin can read too.

**A refusal before the end of the body.** A client that sends its whole body before it reads still gets the answer: the server goes on reading, and drops what comes, while something arrives every 10 seconds, for as much as the [largest request with items](#counted-size) may take and until the request's own time is up. For a caller whose key is refused, with 401 or 403, that is 8 MiB and 30 seconds, and a few callers at once. Past that, and with a 408 or 503, the connection may be lost without an answer: before sending a large body again, ask for `GET /api/v2/vault`, which has none, to learn whether the key still works.

**After no answer.** A 408 doesn't say whether the request took effect, and nor does a lost connection, a 500 or a proxy's 502 or 504. Every request below can be sent again safely, and its section says what comes back, with two exceptions:

- `DELETE /user/notes` empties the account again, with whatever another device has uploaded since. [Read the vault first](#deleting-the-servers-notes).
- `PUT /vault/key` with `If-Match` gets `key_changed` if the first attempt was stored. Read the vault: if its `wrappedKey` is the text that was sent, it is done.

### The account's state and generation

An account is in one of three states:

| `state` | Meaning |
|---|---|
| `legacy` | It has notes, versions, saved searches, deletions or a wrapped key of version 1, and has never moved. [A move](#moving-an-account) converts them |
| `empty` | It has nothing and no key. It takes a [first key](#the-wrapped-key) |
| `ready` | It has a key, and syncs with version 2 |

Its **generation** is a whole number that goes up whenever the key is replaced or the server's notes are deleted. It is 0 until the account has its first sealed vault, and it can skip numbers. The largest is 2^53 − 1. The **key id** names the key the generation is sealed under: 16 bytes as base64url without padding, so 22 characters.

Every request for items or files names both. If the account isn't `ready` at exactly that generation and key id, the answer is 409 with `code: "vault_changed"`. The client then reads the vault again and acts on what it finds, **testing the generation first**:

1. The `generation` is lower than one this device has seen, whatever the `state`: the server was restored from a backup, or is lying. Stop syncing and tell the user. Above all, don't upgrade a `legacy` account here: its notes are older than those this device has.
2. `legacy`: it needs upgrading.
3. `empty`: the notes on the server were deleted, if this device has synced before.
4. `ready`, with another key id: this device has to join.

An account that is `empty` at generation 0 is still open to both versions: a version 1 push makes it `legacy`, and a first key makes it `ready`.

```
GET /api/v2/vault
```

| Field | Type | Meaning |
|---|---|---|
| `state` | string | As above |
| `generation` | integer | As above |
| `keyId` | string or null | `null` unless `ready` |
| `wrappedKey` | string or null | Exactly as it was sent. `null` unless `ready` |
| `keyUpdatedAt` | string or null | Changes at every write of the wrapped key. `null` unless `ready`: for a `legacy` account the wrapped key and its time are still at [`GET /auth/wrapped-key`](#wrapped-master-key) |
| `move` | object or null | The [move](#moving-an-account) in progress, if there is one |
| `move.device` | string or null | The name of the device doing it. `null` if that device has been deleted |
| `move.startedAt`, `move.lastActivity` | string | |
| `move.mine` | boolean | Whether the device asking is the one doing it |
| `sealedSync` | boolean | Whether this server accepts a first key or a move at present |

### Items

| Field | Type | Meaning and limits |
|---|---|---|
| `kind` | string | `note`, `version`, `search`, or one the server has never heard of: 1–20 letters `a`–`z`. When pulling, pass over kinds you don't know. In a [move](#4-read-the-copy-in-use-and-send-it), stop |
| `id` | string | 1–200 bytes of UTF-8, no control characters. Unique within its kind, so a note and a search can share one |
| `noteId` | string or null | The note a version belongs to, by the same limits as `id`. Required for a `version`; may be missing for the rest |
| `rev` | string | The revision: exactly 22 of `A`–`Z`, `a`–`z`, `0`–`9`, `-` and `_` |
| `ancestors` | string[] | Earlier revisions, newest first. Each as `rev`. Together at most 1 MiB of text, which is 47,662 revisions |
| `blobs` | string[] | Ids of the files it refers to. Each as `id`. Together at most 1 MiB of text |
| `gone` | boolean | Deleted for good. Not allowed for a `version`, which goes with its note |
| `data` | string | The sealed body, in standard base64 with padding. Decoded, at least 29 bytes, and at most `MAX_NOTE_CONTENT_SIZE` + 1 MiB, which is 11 MiB unless the operator changed it |

The server returns an item as it was sent, except that `blobs` comes back sorted and without repeats, and is empty for one that is `gone`. It keeps a deletion for as long as the account's vault lasts.

An item that breaks a rule fails the whole request, with 400, or with 413 for a list or `data` that is too long. The answer doesn't say which item it was. So that one bad item doesn't stop everything else, send the others again in halves until it is found, hold that one back and report it as a fault.

**Too many ancestors.** A device that has been offline for a very long time could pass the 1 MiB. Leave out the oldest, at the end of the list, until the rest fits. If the server's copy is older than all that are left, the push is rejected and settled as an ordinary conflict.

#### Counted size

The limits on size go by an item's **counted size**, which is what storing it takes, in bytes:

- the decoded length of `data`, plus
- the length of `ancestors` as compact JSON text: 2 for none, otherwise 25 for each revision, plus 1; plus
- for each different id in `blobs`, twice the combined length of the user id, `kind`, the item's `id` and the file's id. Nothing for an item that is `gone`.

The user id is the `userId` from registering the device, 36 characters. A file counts as its length.

| Limit | Goes by | Over it |
|---|---|---|
| The account's upload limit, for one push | The counted size of all its items together, whatever becomes of them. **One item by itself is always let through**, up to an item's own limits | 413 |
| The same limit, for one file, up to `MAX_PAYLOAD_SIZE` | Its length | 413 |
| The largest request with items: `MAX_PAYLOAD_SIZE`, 100 MiB by default, or what the largest item takes as JSON if that is more | The body as sent, base64 and all | 413 |
| What a move sends | [Limits of its own](#5-what-the-server-takes) | 413 |
| The quota, where the server enforces one | [Below](#what-counts-towards-the-quota) | 507, `storage_quota_exceeded` |
| A page of a pull, and the copies in one push's reply | 16 MiB | The rest waits, or is left out |

An account's upload limit is 5 MB unless the operator changed it. No field gives it. After a 413 for several items, send them again in halves. An item that gets 413 by itself is over a limit of its own, or over one of a proxy in front of the server: once its ancestors have been cut as above, hold it back, sync everything else, and tell the user. The same goes for a file. Try either again when it changes, or once a day, as the operator may have raised the limit.

### Pushing items

```
POST /api/v2/sync/push                                                  (bulk)
```

| Request field | Type | Meaning |
|---|---|---|
| `generation` | integer | |
| `keyId` | string | |
| `items` | [Item](#items)[] | At most 1,000; over that, 413. The same `kind` and `id` twice gets 400 |

```json
{
  "generation": 1,
  "keyId": "9zKDgsQSvjsn5iAmQCwYcQ",
  "items": [
    {
      "kind": "note",
      "id": "2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e",
      "noteId": null,
      "rev": "N3jJkX0thim_2E9ngLPpdQ",
      "ancestors": ["mlG2uXxxsgmVbmr-_2v73w"],
      "blobs": ["7d1b6a52-3c1f-4d0b-8a55-1f2e3d4c5b6a"],
      "gone": false,
      "data": "AsqyPG1koa+9NrwLn7FCb8FtUf+KNCFEZ7qBsR/K0Sq7fxaw9T6M2LY="
    }
  ]
}
```

The answer is 200 when the push was judged, even if every item was rejected:

| Response field | Type | Meaning |
|---|---|---|
| `accepted` | `{ kind, id, rev }`[] | Stored, or held already. `rev` is the one that the server now has, which for a version can be [another than the one pushed](#how-a-push-is-judged) |
| `rejected` | `{ kind, id, head, ancestor }`[] | Not built on the server's copy |
| `skipped` | `{ kind, id }`[] | Versions whose note the server lacks, or has as deleted |
| `missingBlobs` | string[] | Files that the accepted items name and the server doesn't hold, sorted, at most 1,000 |

```json
{
  "accepted": [
    { "kind": "note", "id": "2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e", "rev": "N3jJkX0thim_2E9ngLPpdQ" }
  ],
  "rejected": [],
  "skipped": [],
  "missingBlobs": ["7d1b6a52-3c1f-4d0b-8a55-1f2e3d4c5b6a"]
}
```

Each item is in exactly one of the first three lists. They aren't in the order of the request, so match them by `kind` and `id`.

Sending the same push again is safe: what was stored the first time is accepted and changes nothing.

Other refusals: 400, 409 `vault_changed`, 413, 507 `storage_quota_exceeded`.

#### How a push is judged

The push is one transaction that holds the write lock from its start, so of two pushes built on the same revision one is accepted and the other rejected. No clocks are involved. Versions are judged last, wherever they are in the request, so a note and its versions can go in the same push in any order.

For anything but a version, against the server's copy of that `kind` and `id`:

1. The server has none: accepted.
2. It has the same `rev`: accepted, and nothing changes.
3. Its `rev` is in the pushed `ancestors`: accepted, and replaces it.
4. Otherwise: rejected.

A deletion is a revision like any other. So one that isn't built on the server's copy is rejected, and an edit built on a deletion brings the item back. When a deleted note is accepted, the server removes the note's versions. No message says so: the other devices learn it from the note's deletion. If the note is brought back, its versions aren't: a device that still has them sends them again.

**Deleting a note for good doesn't settle a conflict that it waits in**: the client builds the deletion on its own side only, so it is rejected, and the note comes back with the other side, which the person hadn't decided about and can delete again.

For a version:

1. The server has one of that `id`: accepted, and nothing changes, **even if its `rev` is another**. A version is never overwritten. The reply has the `rev` that is held: if it isn't the one pushed, this device's own version isn't stored, and needs an id of its own.
2. Its note is there and not `gone`: accepted, even if the note itself was rejected in this push.
3. Otherwise: `skipped`. The note is deleted, or the server never got it, perhaps because this device is holding it back. Don't count the version as sent: send it again once the note has been accepted, or has come back.

**A rejection** has the server's copy:

- `head`: the server's item, which may be `gone`.
- `ancestor`: for a note, the newest stored version whose revision is in the history of both the pushed note and the server's, counting each one's own `rev`. It is absent if there is no such version, and for other kinds.

The copies in one reply take at most 16 MiB of counted size, except that the first rejection always has them, however large. From the first that doesn't fit, **the rest come without `head` and without `ancestor`**. A rejection without `head` says only that the item was refused. Push that item again **by itself**, and the reply has both. Don't fetch the item instead: that gives the head without the ancestor, which looks as if there were none.

**`missingBlobs`** covers the accepted items only, including those held already. The list is complete only if it has **fewer than 1,000** ids. Otherwise upload what you hold of those, and if you uploaded any, push the same items again, which changes nothing and gives the next ones. If you hold none of them, the same push would only give the same ids: push fewer of the items at a time to see the others. Always act on the list: it is how a server that has lost a file gets it back.

#### The same note on both sides

A note that this device has changed and that meets a copy not built on it is a conflict, with one exception. **If the two differ in nothing but dates and chain, there is nothing to choose between, and nobody is asked.** It happens when two devices do the same thing to a note, and when each makes its copy of one in [a move](#moving-an-account). The client then:

1. Takes the server's copy, with its dates and chain. The note counts as synced, and isn't pushed.
2. Sends the steps of the note's history that only this device has, as it does for any note that the server has.
3. Sends the note's files, **also one that it had sent before**. While a note waits in a conflict nothing on the server may have named its file, which is then deleted after [seven days](#files), and `missingBlobs` would only say so to whoever pushes the note. They are marked as still to be sent **in the same transaction that takes the note**: if the app is closed in between, nothing else would ever send them. A file that the server still has gets 200.
4. Removes none of those files here before the server has them.

Dates are `createdAt`, `modifiedAt`, `archivedAt`, `lockedAt` and `deletedAt`, and the chain is `contentHash`, `parentHash`, `hashChain` and `version`. Everything else counts, and so do fields that the client doesn't know. A conflict that waits for the person ends in the same way if the server comes to have this device's side of it; the other side goes into the history. `casesOfSameNote` in [sync-rules-fixture.json](sync-rules-fixture.json) has the cases.

**The two sides of an open conflict never have one token, and the other side's is never in this side's chain.** Either would say what nobody knows: that the server took this side, that a newer revision contains it, or that it was built on the other one. Each ends the conflict with nobody asked, and can lose a side without a trace. (There are two exceptions, and both are harmless. A restored backup can put that token back into this side's chain while the conflict waits, and it goes on waiting. And an editor that finds another copy under unsaved text can store the conflict just before it saves: the two sides are the same note until then, and this side gets its fresh token with that save.) So where any other conflict is stored, and where one from version 1 is brought along as a device joins, this side gets a fresh token at once, in the same transaction, if it has the other side's token or has that in its chain. It is placed on this side's chain **without the other side's token**, or, if both have one token, on the other side's chain without it. If the two are the same note by the comparison above, there is no conflict, and no new token. From there the ordinary rules do the rest: the other side coming again, a newer revision on top of it, and joining again all leave the conflict waiting, and what the person chooses goes up on top of the other side. A conflict that has been answered isn't open any more: that side keeps the other one's token in its chain until it is sent, also if the app is closed or the device joins before that. A device that is disconnected while such a conflict is open remembers it, so that it waits again once the device joins, unless a sync by version 1 has settled the note before.

Where this side gets a fresh token for that reason, the device remembers that the other side's token stood for two states, also if it joins again, and if it was disconnected before that. A backup holds neither this nor a conflict that is open, so a vault that is restored from one knows nothing of them. If that other side is then replaced or dropped without the person's choice, as when another device went on from this side's state under that token, or the server comes to have this side, it goes into the note's history under a token of its own **although its token is in the server's chain**, unless its contents are in the note, in the server's copy or in the history already. The device goes on remembering that token after the person has answered with the other side: if another device then goes on from what was this side under it, the state that was chosen here goes into the history in the same way. If another device deletes the note for good after that answer, the chosen state goes with it, as with any synced note. A mark such as the bin, a pin, a lock or the archive is no content. After any other conflict, a side whose token is in the server's chain isn't kept, as before. The cases are in `casesOfReplacedSide`.

**An accepted limit: a restored backup.** A note can come from a backup under a token that stood for two states, and nothing in the backup says so. If it was unsent then, as a note in a conflict is, or is edited before the device joins, it goes up as if it were built on the server's state under that token. Nobody is asked, and that other state goes into no history.

One token can stand for two states because version 1 makes no new hash for the bin, in any client, and the iPhone app's makes none for a pin, a lock or the archive. iOS before 1.6.0 added a file without one too. The cases are in `casesOfOpenConflict`, and in row 19 under "an open conflict".

#### Versions that are never sent

A version whose key is `<noteId>:local:<UUID>` stays on the device that made it. No client sends it, by either version of the protocol. Otherwise it is in the note's history like any other. Which versions these are differs:

| Client | Made before joining a sealed account | Made once joined |
|---|---|---|
| Web | None | This device's copy of a note, if the one that replaces it is so much newer that its full chain of 50 has nothing of this one's. Nobody can tell then whether the others had it |
| iOS | Any state that the server hasn't had, or whose number is taken, and what a restored backup replaces. If the server later takes that very state, the version gets its number and is sent | As web |
| TUI | A state whose number another version of the note has, and what a restored backup replaces | As web |

One made before joining isn't sent afterwards either. iOS and the TUI leave these versions out of a backup; web puts them in.

#### What counts towards the quota

Only on a server that enforces quotas (`ENFORCE_STORAGE_QUOTA`). A push may not take the account's storage past its quota:

- Each item that is stored counts by its whole counted size. An edit counts in full, although it replaces something, until the server measures the storage again, which it does every hour.
- What the server holds already, what it rejects and what it skips count for nothing.
- Deletions count for nothing, so a full account can still make room.
- Each new file counts by its length.

One item over the quota refuses the whole push, with the deletions in it. So after a 507 push the deletions by themselves, then the rest in smaller parts. A deletion lowers the account's figure only when the server next measures, so the room it makes can take an hour to appear.

A copy being prepared by a move has a [limit of its own](#5-what-the-server-takes). The old copy that is kept after an upgrade doesn't count.

### Pulling items

```
POST /api/v2/sync/pull                                                  (bulk)
```

| Request field | Type | Meaning |
|---|---|---|
| `generation` | integer | |
| `keyId` | string | |
| `cursor` | string | The last page's `nextCursor`, or `""` to start from the beginning |
| `limit` | integer | May be missing. The most items in the page: 100 by default, and clamped to 1–500 |

| Response field | Type | Meaning |
|---|---|---|
| `items` | [Item](#items)[] | What has changed since the cursor, in the order the server stored it |
| `nextCursor` | string | Always present. The cursor for the next page, or for the next pull |
| `hasMore` | boolean | Pull again at once with `nextCursor` |
| `remaining` | integer | How many items come after this page |
| `inboxCount` | integer | Items waiting in the inbox. Fetch them with [`GET /inbox`](INBOX-API.md#list-inbox-items) |

```json
{ "generation": 1, "keyId": "9zKDgsQSvjsn5iAmQCwYcQ", "cursor": "" }
```

```json
{
  "items": [
    {
      "kind": "version",
      "id": "2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e:1",
      "noteId": "2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e",
      "rev": "mlG2uXxxsgmVbmr-_2v73w",
      "ancestors": [],
      "blobs": [],
      "gone": false,
      "data": "AsqyPG1koa+9NrwLn7FCb8FtUf+KNCFEZ7qBsR/K0Sq7fxaw9T6M2LY="
    }
  ],
  "nextCursor": "v2.1.2",
  "hasMore": true,
  "remaining": 2,
  "inboxCount": 0
}
```

Refusals: 400, 409 `vault_changed`.

- **The cursor is opaque**, and the rules under [Cursor mode](#cursor-mode) apply: save it only once the page has been applied, and go by `hasMore` alone. There is no timestamp mode.
- **A cursor belongs to one generation**, and names it. When the generation changes, start again from `""`.
- A cursor starts from the beginning if it is from another generation or from version 1, if the server can't read it, or if it is ahead of all the server has stored because it was restored from a backup. The client then gets everything again, which does no harm.
- A page ends at 16 MiB of counted size, though its first item always goes, so it can hold fewer items than `limit` and still have more behind it. As JSON it can be a third larger.
- An item that changes again while a client is paging moves to the end, and is sent there.
- A device's own pushes come back to it on its next pull.
- An item can come before one it refers to: a version before its note, or an item before its files have arrived.

```
GET /api/v2/items/{kind}/{id}?generation=<generation>&keyId=<keyId>     (bulk)
```

Returns one [item](#items), for a client whose copy didn't open. Refusals: 400, 404 if there is none, 409 `vault_changed`. For example, version 3 of a note is `/api/v2/items/version/2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e%3A3`.

### Files

```
PUT /api/v2/blobs/{id}?generation=<generation>&keyId=<keyId>            (bulk)
GET /api/v2/blobs/{id}?generation=<generation>&keyId=<keyId>            (bulk)
HEAD /api/v2/blobs/{id}?generation=<generation>&keyId=<keyId>           (bulk)
```

The body, each way, is the sealed file as raw bytes, `application/octet-stream`. The id has the limits of an item's `id`. A file is at least 29 bytes, and at most the account's upload limit, up to the server's largest request.

| Answer to `PUT` | Meaning |
|---|---|
| 201, empty | The file is stored |
| 200, empty | The server already has a file under this id, and has kept that one. **It doesn't say that it is the same file**: ids are never reused, so a client has no reason to send another |
| 400 | The id isn't allowed, the file is shorter than 29 bytes, or the request can't be read |
| 409 `vault_changed` | Checked before the body is read, and again before the file is stored |
| 413 | Over the limit. Don't send it again at once |
| 507 `storage_quota_exceeded` | |

`GET` answers 200 with the file, 400, 404 if the server hasn't got it, or 409 `vault_changed`. A 404 isn't a removed attachment: another device may still be uploading it.

`HEAD` answers as `GET` does, without the body: 200 if the server has the file, with its length in `Content-Length`, and 404 if not. It says whether a file is there without fetching it, which iOS uses in vault health. A proxy may refuse it with 405; `GET` then says the same.

- A file may be sent before or after the items that name it.
- **A late file.** When a new file arrives that live items already name, versions included, the server moves those items to the end of the sequence, so every device gets them again on its next pull and can fetch the file. They are otherwise unchanged. It also sends a [live event](#live-events), and the commit of a move notices.
- **A file that nothing names** is deleted after seven days. The time runs from when the last item naming it went, or from when it arrived. Sending such a file again starts it afresh, so send again, rather than assume, a file uploaded some time before its note. A version names its files too, which keeps them for as long as the version lasts.

### The wrapped key

```
PUT /api/v2/vault/key
```

Stores the account's first key, or a new wrapping of the key it has, after a change of password or as a repair. It can't replace the key itself: that takes a [move](#moving-an-account).

| Request field | Type | Meaning |
|---|---|---|
| `generation` | integer | From 1 to 2^53 − 1 |
| `keyId` | string | |
| `wrappedKey` | string | Opaque to the server. Not empty, at most 8,192 bytes |
| `replace` | boolean | May be missing if the request has `If-Match` |

A request has to say what it means to write over, as on the [old route](#wrapped-master-key). There, a write that doesn't say overwrites; here it gets 400.

| Purpose | Send | Fails with |
|---|---|---|
| First key, of an `empty` account | `"replace": false` | `vault_changed` if the account is `legacy`, or has another key by now, or if `generation` is below the account's. `key_changed` if it has this very key already |
| Repair | Header `If-Match: <keyUpdatedAt>` | `key_changed` if the wrapped key has been written since. `vault_changed` if the generation or key id isn't the account's |
| Password change | `"replace": true` | `vault_changed`, as above |

`If-Match` takes the `keyUpdatedAt` that `GET /vault` or the last write returned, with or without double quotes. There is no `ETag` header: that field stands in for it. `If-Match` wins if a request has both.

Returns 200 with `{ "generation": 1, "keyUpdatedAt": "…" }`.

**The first key's generation** is the client's to choose: 1 for a new account, and otherwise the `generation` of the empty account, but at least 1, or, if this device has seen a higher one, one above that. If two devices send a first key at once, the second gets `vault_changed`, reads the vault and joins. If the reply to a first key is lost, send it again or read the vault: with `key_changed`, or this device's own `keyId` in the vault, it was stored.

**During a move**, the account's present key can still be wrapped again, and the move's commit then gets [`key_changed`](#6-commit). A first key for an `empty` account gets 409 `move_in_progress` if a move is still recorded for it, which is rare, as deleting the server's notes ends one. A [start request](#1-start) from the device that has the move, or with `takeOver` from another that may take it over, ends it, and answers `vault_changed`.

Other refusals: 400 for a generation or key id that isn't allowed, an empty `wrappedKey`, or no condition; 403 `sealed_sync_off` for a first key; 413 for a longer `wrappedKey`.

### Moving an account

A move makes a second copy of the account's data, sealed under a new key, beside the one in use, and then switches to it. It does two jobs: the **upgrade** of a `legacy` account, and the **replacement of the key** of a `ready` one. One device does it. Until the commit nothing else changes: every device can go on pushing and pulling the copy in use, that one included.

| Route | | Purpose |
|---|---|---|
| `POST /api/v2/vault/next` | bulk | Start, or carry on |
| `GET /api/v2/vault/next?after=<after>` | bulk | What has arrived |
| `PUT /api/v2/vault/next/items` | bulk | Send items |
| `PUT /api/v2/vault/next/blobs/{id}?moveId=<moveId>` | bulk | Send a file |
| `POST /api/v2/vault/next/commit` | bulk | Switch |
| `DELETE /api/v2/vault/next?moveId=<moveId>` | bulk | Give up |

`moveId` stands in for the generation and key id. If this device doesn't hold that move any more, because another took it over, because it ended after seven days without activity, or because the server's notes were deleted, each of these but the first two answers 409 `move_lost`. **The device then reads the vault** before it discards anything:

- Its `keyId` is that of this device's pending key: the move was committed, and only the reply was lost. Keep the key, and finish as after [a commit](#6-commit).
- Otherwise the move is over. Discard the pending key and the record of the move. If the vault is `ready` under a key this device doesn't have, join it. An upgrade is then done; a user who wanted to replace the key is asked whether they still do. If the vault is as it was, start again if a move is still wanted.

**Two things guard against losing notes in a move**, as nothing else holds them once the earlier copy is gone. The first is the device's own **record** of what it has read, kept as the steps below say. The second is the server: a commit compares the two copies, and refuses to switch while the new one lacks something that the device hasn't said it is leaving behind. The second is there for faults in the first, and can't replace it: the server compares names, and can't tell that an item in the new copy is out of date.

A device keeps these, encrypted, from before it sends anything until the move is over, and writes them together:

- the pending key, and the `moveId` and generation it is for;
- the cursor that the copy in use has been read up to;
- the record: the `kind` and `id` of every item read, the id of every file they name, and for each whether the server has taken it, hasn't got the file (404), or it couldn't be converted.

#### 1. Start

**If a pending key is saved, read the vault first.** If the vault's `keyId` is that key's, the move was committed: finish as after [a commit](#6-commit), and start nothing. If the vault is `ready` under a key that is neither the pending one nor the one this device holds, another device has finished a move: discard the pending key and the record, start nothing, and [join](superpowers/specs/2026-12-30-sealed-sync-design.md#joining). **Never start a move of a vault whose present key this device doesn't hold.** It could convert nothing, and what a commit leaves behind is deleted.

Otherwise, `POST /vault/next` with `{ "takeOver": false }`. The field may be left out, but isn't `null`, and the body has to be there: send `{}`. Returns 201:

| Field | Type | Meaning |
|---|---|---|
| `moveId` | string | |
| `generation` | integer | The generation the new copy will have. The new key is wrapped for this number, so take it from here and don't work it out: it is 1 or more above the present one |

- **If this device already has a move, it gets that one back**, with the same `moveId` and everything already sent, also as a 201. Sending the request again after a lost reply is therefore safe. Whether it is new shows only in the `moveId`: compare it with the saved one.
- 400: no generation is left, as the account is at 2^53 − 1. Only a client that made up its numbers gets an account there. Emptying it is refused too, so its owner has to delete the account and register again.
- 403 `sealed_sync_off`: this server doesn't let accounts move yet. Tell the user.
- 409 `move_in_progress`: another device has a move. The body also has `device` (string or null) and `lastActivity` (string). Tell the user which device it is. Go to step 2 if they want this one to do it.
- 409 `vault_changed`: the account is `empty`, so there is nothing to move. It takes a first key.

#### 2. Taking over

`{ "takeOver": true }` ends another device's move, deletes its copy and starts afresh, with a new `moveId` and usually a new generation. It is allowed once the other move has had no activity for 15 minutes, or at once if its device has been deleted; a device that is only revoked still counts. Before that the answer is `move_in_progress` again. For a device's own move `takeOver` changes nothing.

Activity is a start, items or a file that the server took, or the beginning of a file's upload. Refused requests, reading the list and reading the account's data aren't. A device that needs longer than that to read or convert something sends the start request again meanwhile.

#### 3. Make the new key, or find the pending one

- **The `moveId` is the saved one:** carry on with the pending key, the record and the cursor.
- **It isn't, and something is saved:** before you discard any of it, read the vault again. A commit that you sent before can have arrived since step 1. If the vault has the saved key id, the move went through: [give up](#giving-up) the one just started, and finish as [after a commit](#6-commit).
- **It isn't, or nothing is saved, and the list below is empty:** a new move. Discard what was saved for an earlier one. Make a key and save it as pending, with the `moveId`, the generation, an empty cursor and an empty record, before sending anything.
- **It isn't, or nothing is saved, and the list isn't empty:** the key that this copy was sealed under is lost, and nothing would open what was sent. [Give the move up](#giving-up) and start again.

**What has arrived.** `GET /vault/next` lists it, a page of up to 2,000 entries at a time, the items first and then the files:

| Field | Type | Meaning |
|---|---|---|
| `moveId`, `generation` | | As from the start |
| `items` | `{ kind, id, rev }`[] | |
| `blobs` | string[] | |
| `after` | string or null | Send it as `after` for the next page. `null` on the last |

**Leave `after` out for the first page.** It is opaque. Refusals: 400 for an `after` the server didn't give, an empty one included; 404 if this device has no move.

The list is for finding what is absent. It doesn't show that an item is up to date: one with the same `rev` can still have changed, as putting a note in the bin didn't change its hash before the upgrade.

#### 4. Read the copy in use, and send it

Read page by page from the saved cursor, or from `""` if there is none:

- **`ready`**: [pull](#pulling-items) with the present generation and key id, and `GET /blobs/{id}` for the files that the items name.
- **`legacy`**: first the [wrapped key](#wrapped-master-key), keeping its `updatedAt`, then `POST /api/v1/sync/pull` in [cursor mode](#cursor-mode), without `lastSyncAt`, and `GET /api/v1/sync/attachments/{id}` for files the pull didn't bring, such as those of a version. Send the header [`Jottery-Format: 2`](#what-old-clients-get) with all three. If there is no wrapped key, as for some old accounts, the notes are encrypted with the master key of the devices that have synced them. Only such a device can do the upgrade: another tells the user so.

For each page:

1. Put the `kind` and `id` of everything on it in the record, and the id of every file it names.
2. Convert **every** item on it and [send](#5-what-the-server-takes) it, even one that is in the list or that was sent before. Ids stay as they are, those of files and saved searches too, and an old version's is its `versionKey`. A deletion in the old format becomes the note's item with `gone`.
3. Send each file that hasn't been taken yet. One that gets 404 was lost by the server or hasn't arrived yet. Record that, and send its item all the same: a missing file isn't an obstacle.
4. Only now save the page's `nextCursor`, with the record: once the server has **taken** every item and file up to it, or the record says why one wasn't sent. A cursor saved on reading the page would skip it after an interruption.

If the record is lost, or may not match the cursor, begin again from `""` with an empty one and send everything again. That does no harm.

**What can't be converted.** An item that doesn't open, that has an id which isn't allowed here, or that is over a limit by itself even with its [ancestors cut](#items), is recorded as such, and the move goes on. So is a file that doesn't open or is too large. At the end the device says how many there are, and leaves them behind only if the user agrees. The versions of such a note are sent all the same.

**A note whose `modifiedAt` can't be read** gets its `createdAt` instead, and that is accepted to have one effect: a deletion of that note from before, still waiting on a device that joins, is then compared with the earlier date and can win over a later edit, where version 1 would have kept the note.

**A kind you don't know** can't be converted, because its body may hold what only a newer client knows how to seal again. Stop: [give the move up](#giving-up) and tell the user to update Jottery on this device.

#### 5. What the server takes

`PUT /vault/next/items` with `{ "moveId": string, "items": Item[] }`, and one `PUT /vault/next/blobs/{id}` for each file, as raw bytes. An item is checked as in a [push](#pushing-items), with 1,000 to a request and none twice. The differences:

- Items aren't judged. Each replaces what the new copy has under its `kind` and `id`, whatever the revisions, so the order doesn't matter, and sending again is safe. Nothing can be taken out of the copy again.
- Versions are taken without their note.
- Items get 204 and no body, with nothing about missing files. A file gets 201, or 200 if the copy has one under that id.
- **Size.** The items of one request may take 16 MiB of counted size, or the account's upload limit if that is more, and one item by itself is always let through. A file may be as large as the server's own limit, `MAX_PAYLOAD_SIZE`, whatever the account's. So what the account already holds can be moved although its limit was lowered since. A file over the account's limit can be moved, but its replacement can't be uploaded afterwards.
- **Quota.** On a server that enforces quotas, the whole new copy may take as much as the quota, or twice what the account's data takes now as the server reckons it, whichever is more. So a full account can still move. Over it: 507 `storage_quota_exceeded`. The move can go on once the operator has raised the quota. Without that, nothing sent can be taken out again: ask the user to make room, [give the move up](#giving-up), wait an hour for the server to measure, and start again.
- Files that nothing names aren't deleted while the move lasts.

Refusals: 400, 409 `move_lost`, 413, 507. After a 413 for several items, send them in halves. What gets 413 by itself can't be converted, as above.

#### 6. Commit

Before **every** commit, also one sent after a refusal:

1. Read on from the saved cursor, as in step 4, until `hasMore` is `false`.
2. Ask again for each file that got 404, and send those that have arrived. For a `legacy` account nothing else tells of a file that only a version names.
3. Read the whole [list](#3-make-the-new-key-or-find-the-pending-one), and check that every item and file in the record is there, but for those that got 404 or can't be converted. Send what isn't.
4. Take `items` and `blobs` from the list as it is then: how many of each it has. There can be more than the record says, which is normal: for example, versions of a note that was deleted during the move can't be taken out again. They aren't a count of what was meant to be sent, and prove nothing without the check before.

`POST /vault/next/commit`:

| Field | Type | Meaning |
|---|---|---|
| `moveId` | string | |
| `keyId` | string | The new key's |
| `wrappedKey` | string | The new key, wrapped for the new generation. Limits as under [The wrapped key](#the-wrapped-key) |
| `keyUpdatedAt` | string | The time of the wrapped key **that is being replaced**, as read before this move: `keyUpdatedAt` from `GET /vault` for a `ready` account, `updatedAt` from `GET /auth/wrapped-key` for a `legacy` one. Missing or `null` only if the account has no wrapped key, as some old accounts have none |
| `items` | integer | How many different items the new copy holds, deletions and all versions included |
| `blobs` | integer | How many files it holds |
| `readUpTo` | string | The saved cursor: from a version 1 pull for a `legacy` account, and from a version 2 one for a `ready` one |
| `leftBehind` | object | May be missing. What the new copy lacks on purpose |
| `leftBehind.items` | `{ kind, id }`[] | May be left out, but isn't `null`. At most 1 MiB of text |
| `leftBehind.blobs` | string[] | The same, for files |

Put in `leftBehind` only what can't be converted, and only once the user has agreed. The server doesn't check the names: one that is in the copy after all, or never was in the vault, does nothing. A file that got 404 needn't be named, as the server doesn't hold it.

**The password.** For an upgrade, wrap the new key with the notes password that opens the present one. For a replacement, the user gives the present password as a check, and the new key is wrapped with the password they choose for it, which can be the same.

An example, with the wrapped key's three values cut short, and its answer:

```json
{
  "moveId": "4d40b780-67b3-4cd6-988c-3c2f8a718c8a",
  "keyId": "qLr0mYc3Tn2sVd8xWk1b5g",
  "wrappedKey": "{\"v\":2,\"kdf\":\"pbkdf2-sha256\",\"iterations\":1000000,\"salt\":\"…\",\"iv\":\"…\",\"ciphertext\":\"…\"}",
  "keyUpdatedAt": "2026-12-30T17:24:05.693633+00:00",
  "items": 1204,
  "blobs": 87,
  "readUpTo": "v2.1.2210",
  "leftBehind": {
    "items": [{ "kind": "version", "id": "2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e:1" }],
    "blobs": []
  }
}
```

```json
{ "generation": 2, "keyUpdatedAt": "2026-12-30T17:31:48.733706+00:00" }
```

In one transaction the server checks everything and switches. It checks in this order, and gives the first thing that is wrong. A refusal changes nothing, and the move and its copy stay:

| Refusal | Why | What to do |
|---|---|---|
| 400 | The request can't be read, the key id isn't allowed, or `wrappedKey` is empty. Also if `keyId` is the account's present one: a key can't be replaced by itself | A fault in the client |
| 413 | `wrappedKey` or a list in `leftBehind` is too long | A fault in the client, or too much that can't be converted to go ahead |
| 409 `move_lost` | As above | Read the vault, as above |
| 409 `vault_changed` | The account is empty | Read the vault. There is nothing left to move |
| 409 `key_changed` | The wrapped key was written during the move, usually by a change of password on another device | Read the wrapped key and its time again, and ask for the password that opens it. **Upgrade:** wrap the same pending key with that password. **Replacement:** it is only the check; keep the wrapping with the new password that the user chose. Commit again with the new `keyUpdatedAt`. The copy is still good |
| 409 `copy_changed` | Something in the copy in use has changed since `readUpTo`: a push, a file that arrived for items that name it, or for a `legacy` account anything a pull returns | Prepare the commit again from its first point, and send it |
| 409 `copy_incomplete`, without `absent` | The new copy doesn't hold `items` items and `blobs` files | The same |
| 409 `copy_incomplete`, with `absent` | The vault holds what `absent` names, and the new copy doesn't. This device's record was wrong | Send those, and commit again |

**`absent`** is `{ "items": [{ "kind", "id" }], "blobs": [id] }`, at most 1,000 names in all, so there can be more after the next commit. It is everything the vault holds under a `kind` and `id` that the new copy hasn't, deletions included, but for the versions of a note that is `gone` in the new copy. It also has files that no item names, which no pull tells of: another device may have uploaded them for a note it hasn't pushed yet.

```json
{
  "error": "The new copy lacks something that the vault holds",
  "code": "copy_incomplete",
  "absent": {
    "items": [{ "kind": "note", "id": "2f0c1f0e-6a53-4a52-9d2e-0f3a6b7c8d9e" }],
    "blobs": []
  }
}
```

Fetch each by its name, from [`GET /items/{kind}/{id}`](#pulling-items) and `GET /blobs/{id}`, convert it, send it and put it in the record. For a `legacy` account there is no route for one item: read again from `""`, and send everything. Fetch a missing file of such an account from `GET /api/v1/sync/attachments/{id}`. A pull may name it nowhere: the server keeps a removed attachment for about seven days. **Never put a name in `leftBehind` because it was in `absent`**, but only if it then turns out that it can't be converted.

A `readUpTo` that the server can't read, or that is from the other version or another generation, counts as the very start, so it gets `copy_changed` unless the account has nothing at all.

**If the reply is lost, send the same commit again.** If the switch was made, the answer is 200 with the vault's present `generation` and `keyUpdatedAt`, for as long as that key is the account's. The server recognises the commit by its `keyId`. Should another device have replaced the key again since, the answer is `move_lost`, and the vault says the rest. A 408 or 500 can also come after the switch, because the reply waits for earlier copies to be deleted; sending the commit again finishes that too.

**After its checks**, the server drops the versions of every note that is `gone` in the new copy, as a push would have. Count them all the same.

The device then marks its pending key as current, forgets the record and its cursor, and pulls everything from `""`. The other devices get a live event, and `vault_changed` on their next request.

#### Giving up

`DELETE /vault/next?moveId=<moveId>` ends the move and deletes its copy. Returns 204, and the account is as it was. Sent again, it gets `move_lost`. So does one sent after a commit whose reply was lost, and then the pending key is the account's key: read the vault before discarding it, as [above](#moving-an-account).

#### If the account is emptied during a move

Deleting the server's notes ends the move, whichever state the account was in, so the device gets `move_lost`. It must not bring the notes back by itself: it reads the vault, and does what it does for any account whose notes were deleted.

### What happens to earlier copies

**After an upgrade** the version 1 data, with its wrapped key, is kept for 30 days, so that the operator can recover from it. No route reads or writes it any more, whatever headers are sent, and it doesn't count towards the quota. Then the server deletes it.

**When a key is replaced**, everything sealed under earlier keys is deleted, with their wrapped keys, and so is a kept version 1 copy, even if its 30 days aren't over. The wrapped keys go with the switch itself, and the commit's reply waits for the rest. What is cut short is finished by the next commit sent again, or within the hour. What is deleted is overwritten in the database file, so it can't be read there afterwards either. That doesn't reach the operator's backups, copies the file system or the disk may keep, or what a server from before this version deleted, so a client must not promise more than this.

### Deleting the server's notes

```
DELETE /api/v1/user/notes
```

This stays a version 1 route, and takes a user session and the password as [described above](#dashboard-sessions). It gains one field:

| Field | Type | Meaning |
|---|---|---|
| `currentPassword` | string | As before |
| `atLeastGeneration` | integer | May be missing, and must be for an account that has never had a sealed vault. The highest generation this device has seen, from 0 to 2^53 − 2 |

For an account that has a sealed vault, or once had one, it deletes everything synced: items, files, the wrapped key, a move and its copy, and a kept version 1 copy. The account becomes `empty`, at the first generation above both its own and `atLeastGeneration`. Without that field, a device that has seen a higher generation, because the server was restored from a backup, would go on refusing the account.

Returns 204 without a body, so read the vault for the generation. 400 means that `atLeastGeneration` is out of range, that the account has no generation for it to apply to, or that [no generation is left](#1-start). Nothing was deleted then.

- **Don't simply send it again after a 408 or a lost reply.** The account may be empty already, and another device may have uploaded its notes since. Read the vault: if it is `empty`, or at a higher generation than before, the deletion has happened.
- **Send the body as JSON, with its `Content-Type`.** On this route one that can't be read counts as none. Within five minutes of signing in the deletion then goes ahead all the same, without the generation.

For any other account it does what it always has: the notes, attachments and versions go, and saved searches, deletions and the wrapped key stay, so the account is usually still `legacy`. It also ends a move and deletes its copy. With an `atLeastGeneration` it gets 400.

### What old clients get

Once an account has a sealed vault, from a move or from a first key, and for good, even if it is emptied later, these answer 426 with `code: "update_required"` and an `error` that asks the user to update Jottery:

| Route | Read with `Jottery-Format: 2` |
|---|---|
| `POST /api/v1/sync/push` | |
| `POST /api/v1/sync/pull` | yes |
| `GET /api/v1/sync/attachments/{id}` | yes |
| `DELETE /api/v1/sync/notes/{id}` | |
| `GET /api/v1/auth/wrapped-key` | yes |
| `PUT /api/v1/auth/wrapped-key` | |
| `GET` and `PUT /api/v1/user/wrapped-key` | |

`POST /api/v1/user/change-password` does too if it carries a `wrappedBlob`, and then the password isn't changed either. Without one it works.

The server also has a switch that closes these routes to **every** account, moved or not. It is off, and no setting turns it on: it is a constant in the code, for a later release. While it is on, an account that is still `legacy` can be read, but not written, through the three routes marked "yes" if the request has the header `Jottery-Format: 2`, exactly once and with exactly that value. That is how a new client will fetch what it has to convert, so send it now with those three. While the switch is off, as in 1.9.0, the header changes nothing, and it never opens an account that has moved. With the switch on, `DELETE /user/notes` also makes any account `empty`, as if it had moved.

Everything else in version 1 stays open. For an account with a sealed vault, `noteCount` in `GET /sync/status` and `GET /user/account` counts the notes that aren't `gone`, **including those in the bin**, which the server can't see. `attachmentCount` counts the files those notes name and the server holds, and `storageUsedBytes` is the counted size of the vault in use, without a copy being prepared or a kept old one.

### Live events

The [stream](#live-updates) is the same, and so is its one event. The other devices are told when a push stores something, when a late file arrives, and when a move is committed. When a sealed vault is emptied, every device is told, as no device did it. A first key, a new wrapping of the key and the progress of a move aren't announced. An event says only that something changed: pull, and if that gets `vault_changed`, read the vault.

### Error codes

An error is `{ "error": "message", "code": "…" }`. Go by `code`, and by the status where there is none. The message may change.

| Status | `code` | Meaning | What a client does |
|---|---|---|---|
| 409 | `vault_changed` | The account isn't `ready` at the generation and key id named. From a start or a commit: it is `empty`. From a first key: it isn't empty, or its generation is higher | Read the vault, and act on its [generation first and then its state](#the-accounts-state-and-generation). Don't repeat the request as it is |
| 409 | `key_changed` | The wrapped key was written since the time named, or the account has its first key already | Read the wrapped key again and decide again. In a commit, see [which password to use](#6-commit) |
| 409 | `move_in_progress` | Another device is moving the account; from a first key, any device. Also has `device` and `lastActivity` | Tell the user which device. Offer to take over after 15 minutes |
| 409 | `move_lost` | This device doesn't hold the move it named | Read the vault: with the pending key's id there, the move was committed. If not, [the move is over](#moving-an-account) |
| 409 | `copy_changed` | The copy in use has changed since `readUpTo` | Read on from there, convert, send, commit again |
| 409 | `copy_incomplete` | The new copy doesn't hold as much as the commit says, or lacks what `absent` names | Send what is missing, commit again |
| 426 | `update_required` | A version 1 route, for an account that has a sealed vault | An old client: tell the user to update. A client that knows version 2: read the vault, and use version 2 |
| 507 | `storage_quota_exceeded` | What was sent doesn't fit in the quota | Tell the user to make room. Deletions still work, [in a push of their own](#what-counts-towards-the-quota). For a move, see [step 5](#5-what-the-server-takes) |
| 403 | `sealed_sync_off` | The operator hasn't let accounts move to version 2 yet. From a start or a first key | Tell the user. Everything else goes on |
| 401 | `session_expired` | From `DELETE /user/notes`: no session, or it has ended. A 401 without a code is a wrong password | Sign in again |
| 403 | `password_required` | From `DELETE /user/notes`: no password sent, and the session isn't fresh | Ask for the account password |
| 403 | `password_change_required` | From `DELETE /user/notes`: the account must change its password first | Send the user to change it |
| 403 | `account_inactive` | From `DELETE /user/notes`: the account is deactivated or not approved | Sign out and show the message |
| 429 | `rate_limited` | Too many wrong passwords, or too many event streams. Also has `retryAfter`, in seconds | Wait that long |

Without a code:

| Status | Meaning | What a client does |
|---|---|---|
| 400 | The request can't be read, or breaks a rule above | A fault in the client. Don't repeat it as it is. For several items, [find the one that is wrong](#items) |
| 401, 403 | On a device route, as under [Errors](#errors) | On 401, first make sure that [the server has version 2](#conventions-of-version-2), then register again. On 403, stop syncing and tell the user |
| 404 | No such item or file, or this device has no move | See the route |
| 405 | The wrong method | A fault in the client |
| 408, 503 | Too slow, or too busy | Send the same request again after `Retry-After`, [with the same two exceptions](#conventions-of-version-2) as for a 500. After a second 408, send fewer items at once. A file that takes over 15 minutes never gets through: hold it back as after a 413 |
| 413 | Over a limit of [Items](#items) or [Files](#files) | Send less at once, and [hold back](#counted-size) what doesn't fit by itself |
| 500 | A fault in the server | Send the same request again later, [with two exceptions](#conventions-of-version-2) |
