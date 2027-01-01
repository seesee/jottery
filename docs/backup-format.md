# Backup format

Every client writes this format, so that any client can restore any other client's
backup. The reference is `src/lib/services/backupService.ts`. If this document and
that file disagree, the file is right and this document needs fixing.

A backup holds everything needed to restore a vault on a device with nothing else on
it. Its contents are encrypted with the vault's master key, and the password that
unlocks the vault is what unlocks the backup.

## The file

A backup is one UTF-8 JSON object, in a file ending `.jottery-backup`. The web client
refuses any name that doesn't end in `.jottery-backup` or `.json`.

```json
{
  "version": "3.0",
  "type": "jottery-encrypted-backup",
  "createdAt": "2026-11-05T02:36:39.488Z",
  "encryption": { },
  "batches": [
    { "type": "notes", "index": 0, "count": 2, "data": "eyJhbGciOiJkaXIi..." }
  ],
  "summary": { "notes": 2, "attachments": 1, "versions": 1, "savedSearches": 1 }
}
```

| Field | Meaning |
| --- | --- |
| `version` | `"3.0"`. Write this. Web also reads `2.x` (see [Version 2.1](#version-21)). |
| `type` | Always `"jottery-encrypted-backup"`. |
| `createdAt` | ISO 8601, with a timezone. |
| `encryption` | How to get the key. See [Getting the key](#getting-the-key). |
| `batches` | The encrypted contents. See [Batches](#batches). |
| `summary` | How many items the backup holds. It is checked before a restore. |

**Keep the keys in this order.** A file can be too large to load, so a reader may take
the header from the first 10 KB and the summary from the last 1 KB. The web client
does this for its backup statistics, and for restoring any file over 100 MB. So
`version`, `type`, `createdAt` and `encryption` come first, `summary` comes last, and
the header has to fit in 10 KB. A batch has its own `type`, so a file that puts
`batches` first has its header misread.

## Getting the key

The key is 32 bytes. It is the master key of the vault, used directly for every batch.
The `encryption` object is the vault's own local metadata, in one of two forms.

### Envelope vaults

```json
{
  "envelopeVersion": 1,
  "deviceSalt": "base64",
  "localWrappedMaster": "{\"ciphertext\":\"base64\",\"iv\":\"base64\"}",
  "wrappingKdfVersion": 1,
  "createdAt": "2026-11-05T02:36:39.488Z",
  "algorithm": "AES-256-GCM"
}
```

1. Derive a 256-bit key with PBKDF2-HMAC-SHA256 from the password and the
   base64-decoded `deviceSalt`, using **600,000** iterations. The header doesn't record
   the count, so it is fixed for this format.
2. `localWrappedMaster` is a JSON object held as a string. Decrypt its `ciphertext` with
   AES-256-GCM using that key and its `iv`, with no additional data. The authentication
   tag is the last 16 bytes of `ciphertext`.
3. The result is the master key. If decryption fails, the password is wrong.

`wrappingKdfVersion` describes the copy of the key held on the sync server, and isn't
needed to read a backup.

### Legacy vaults

```json
{ "salt": "base64", "iterations": 100000, "algorithm": "AES-256-GCM", "createdAt": "..." }
```

The key comes straight from the password: PBKDF2-HMAC-SHA256 with the base64-decoded
`salt` and the given `iterations`. Nothing in the header can show a wrong password, so
the first batch has to be decrypted to find out.

## Batches

```json
{ "type": "notes", "index": 0, "count": 2, "data": "<JWE>" }
```

| Field | Meaning |
| --- | --- |
| `type` | `notes`, `attachments`, `versions`, `saved_searches`, `settings` or `sync_metadata`. |
| `index` | Position among batches of the same type, from 0. |
| `count` | How many items `data` holds. It is checked. |
| `data` | The items, encrypted. |

`data` is made like this:

1. Serialise the items as a JSON array, in UTF-8.
2. Compress with zlib (RFC 1950, as `pako.deflate` does), **not** raw DEFLATE.
3. Encrypt as a JWE in compact serialisation (RFC 7516), with the protected header
   `{"alg":"dir","enc":"A256GCM"}`, a 96-bit IV and a 128-bit tag. The key is the master
   key, so the encrypted key part is empty and the token has the form
   `header..iv.ciphertext.tag`.

As RFC 7516 requires, **the additional authenticated data is the ASCII bytes of the
first part of the token**, the base64url protected header. Sealing with no additional
data produces a token that looks right and won't decrypt.

Web writes at most 250 notes, 50 attachments or 250 versions per batch, and starts a
new batch of attachments once one holds about 16 MB. A reader
shouldn't depend on those sizes, or on the order of the batches. A type with nothing to
hold can be left out. `settings` and `sync_metadata` are optional. iOS writes
`settings` only when a category is named or a tag coloured, and never writes
`sync_metadata`.

## Items

Items are the records as a client stores them, so **encrypted fields stay encrypted
inside the batch**. Unless it says otherwise below, an encrypted field is a JSON object
held as a string, `{"ciphertext":"base64","iv":"base64"}`, sealed with AES-256-GCM under
the master key, with no additional data.

Lists are JSON arrays, not strings holding JSON.

**`extra`** can be on a note, a version, a saved search, or an entry of `attachments`. It is
encrypted text like any other, and decrypts to a JSON object: the fields that a later
client added to the item and that the writer of the backup doesn't know. It can hold what
someone wrote, so it is never stored or written in the clear. It is left out when there are none, which is
always so on a device that hasn't joined a sealed account. A client that restores into a
vault with another key encrypts it again, as it does the content. Released clients up to
1.6.2 don't know it: iOS and the TUI leave it out, and web keeps it as it is.

### `notes`

```json
{
  "id": "10a2c41e-06df-4535-bf61-ff6d27e4189f",
  "createdAt": "...",
  "modifiedAt": "...",
  "content": "<encrypted text>",
  "tags": ["<encrypted JSON array of tags>"],
  "attachments": [
    { "id": "uuid", "filename": "<encrypted text>", "mimeType": "image/png", "size": 1024, "data": "uuid" }
  ],
  "pinned": false,
  "archived": false,
  "locked": false,
  "deleted": false,
  "version": 1,
  "contentHash": "base64",
  "parentHash": null,
  "hashChain": ["base64"]
}
```

Optional: `archivedAt`, `lockedAt`, `deletedAt`, `syncedAt`, `wordWrap`, `syntaxLanguage`,
`showPreview`, `color`, `needsSync`, `extra`, and these, which a reader can ignore. All
three clients write the first three, and only web writes the others:

| Field | Meaning |
|---|---|
| `serverHash` | The last hash or token that a server accepted. Web records it while something is unsent, and can leave an old one behind. iOS and the TUI write it whenever they know it |
| `onlyBinned` | Putting the note in the bin is its only unsent change |
| `deletionHeld` | Another device deleted the note. It is in the bin, or the user has taken it out again and no server has accepted that yet. The sync design calls this `deletedElsewhere` |
| `binnedAt` | When this device found the note in the bin |
| `lackedToken` | The note is unsent only because the server lacks the state with this token. Nobody has changed it, unless by putting it in the bin |

A backup doesn't hold conflicts that wait for a choice. A note in one is written with
`needsSync: true`, so that a sync after a restore can't replace its text. If it has the other
side's token, or has that in its chain, the TUI writes it with a new token and without the other
one, so that it isn't taken for a note that was built on the other side.

iOS writes `needsSync` since 1.5.0, and goes by it after 1.6.2: a note that it says was
unsent is unsent again once restored, if it also has a `syncedAt`. One that no server had when
the backup was made may have been sent since then, and changed or deleted on another device,
so it is restored like any other.

The TUI writes `needsSync` on every note. `onlyBinned` and `deletionHeld` are there where they
are true.

`syncHash`, which only the TUI writes, beside `serverHash`, is the hash a note had when it was last put in the bin
with nothing else unsent. It can be older than what the server has. TUIs up to 1.6.2 write it
and none of the fields above.

The TUI takes `serverHash` for the last accepted hash as it is only with `needsSync: true`.
Otherwise it does so only if it equals `contentHash`, and treats a `syncHash` without any of
the fields above in the same way. If they differ, it isn't known what the server had last:
web leaves `serverHash` as it was when the server accepts an edit.

When the TUI restores a note with `needsSync: true` and a `syncedAt`, the note stays unsent,
so that a deletion made on another device doesn't take the change with it. Any other note
counts as sent, unless it changed after the device's last sync. That includes one that no
server had at the time (`needsSync: true` without `syncedAt`): it can have been sent since,
and then edited or deleted for good on another device. One whose `lackedToken` is its
`contentHash` counts as sent too, and so does a saved search.

`tags` normally has one entry: the whole list, encrypted as a JSON array. An empty list
means no tags. Older notes can instead have one entry per tag, each an encrypted
JSON-encoded string, so a reader has to accept both. Soft-deleted notes are included.

### `attachments`

```json
{ "id": "uuid", "blob": "base64", "thumbnail": "base64" }
```

`blob` is the stored blob, base64-encoded. Decoded, it is UTF-8 JSON in the usual
`{"ciphertext","iv"}` form, and the ciphertext decrypts to the file. `thumbnail` is
optional. An attachment that no note or version refers to is skipped on restore, but
still counts towards `summary.attachments`.

### `versions`

```json
{
  "versionKey": "<noteId>:<version>",
  "noteId": "uuid",
  "version": 1,
  "createdAt": "...",
  "syncedAt": "...",
  "content": "<encrypted text>",
  "tags": ["<as for a note>"],
  "attachments": [],
  "reason": "sync"
}
```

Optional: `syntaxLanguage`, `wordWrap`, `showPreview`, `color`, `contentHash`, `parentHash`,
`extra`.

**`versionKey` is always `<noteId>:<version>` in a backup, and no two versions of a note have
the same `version`.** In a vault neither need be so: a version can have a UUID for its key,
if it was made for sealed sync, by a restore that found its key taken or, on web, by a JSON
import that replaced the note, and two versions can then have one number ([which of an import's versions, and what that
means](ARCHITECTURE.md#cross-client-rules)). But released clients up to 1.6.2 look a version
up by that key when it is to be restored, and can't hold two with one number: web gives up
the whole restore, and the TUI leaves one out. So a writer changes them in the
backup, and leaves the vault as it is:

- **`versionId`** (optional) is the key that the version has in the vault, if that isn't its
  `versionKey` in the backup.
- Where versions of a note share a number, one keeps it and the others get the next free
  one, which can list them out of order. No other version changes its number. The one that
  is already keyed by the number keeps it.
- A version is never given the note's own `version`, which would show it as the current one.
  One that has that number already keeps it.

A reader that knows `versionId` makes it the version's key again, and doesn't store the
field. The number stays as it is in the backup. **It keeps the version under its
`versionKey` instead**, and never drops it, if the `versionId`:

- can't be a version's id on a sealed server: it must be a UUID, or start with the version's
  own `<noteId>:`, whatever follows (iOS has `<noteId>:local:<UUID>`), and be at most 200
  bytes long, with no control characters;
- belongs to another note, as `<another noteId>:<number>` does;
- appears on more than one version in the backup, whichever notes they are of. It is given to
  at most one of them: iOS gives it to the first, web and the TUI to none;
- is the key under which another version is kept.

**The vault can have the key already**, for another state of the note, when iOS or the TUI
restores into it. In the TUI, and on iOS once the device has joined a sealed account, the
version from the backup then gets a new UUID as its key, so that both are kept. If the note's
history has the same state already, the version is left out. iOS before joining leaves it out
in either case. The TUI before joining also gives a new UUID to every version whose
`versionId` is `<noteId>:local:<UUID>`, taken or not, as those are for what the device itself
keeps back.

**iOS and the TUI leave out the versions that stay on the device**
([which those are](sync-protocol.md#versions-that-are-never-sent)). Web puts them in, with
their key as `versionId`.

`reason` says why the version was kept:

| Value | Written by | When |
|---|---|---|
| `sync` | Web, iOS, TUI | iOS and the TUI: the note was synced. TUI also: a pulled copy, a backup's copy or the side kept in a conflict replaced another. Web: a sync ended a conflict, or, in a sealed account, a pulled copy replaced one that the other devices may lack |
| `manual-sync` | Web, iOS, TUI | Web: a changed note was closed, or was about to be edited for the first time, restored, replaced by a JSON import, or replaced as the user settled a conflict, or a JSON import had just put its contents in a note's place. TUI: before an edit, or before an earlier version was restored or a JSON import replaced the note. iOS: before a note's first edit |
| `pre-overwrite` | iOS | Before unsaved edits, an import, a backup, or the side kept in a conflict, replaced a copy, here or on the server |
| `pre-restore` | iOS | Before an earlier version was restored |
| `pre-replace` | iOS | Before one of the note's attachments was replaced, or a drawing was added to it or taken out |
| `sync-conflict-resolved` | iOS | A conflict was settled with the server's copy |
| `backup-restore` | iOS | Restored from a backup that gave no reason |

Versions sync, so a client's backup can hold values another client wrote. Treat a value
you don't know as you would `sync` or `manual-sync`; don't refuse the version.

### `saved_searches`

```json
{
  "id": "uuid",
  "name": "<encrypted text>",
  "query": "<encrypted text>",
  "order": 1,
  "createdAt": "...",
  "modifiedAt": "...",
  "deleted": false,
  "version": 1
}
```

Optional: `syncedAt`, `deletedAt`, `needsSync`, `extra`, and, from a device that has joined a
sealed account, `contentHash`, `parentHash`, `hashChain`, `serverHash` and `lackedToken` as for a note. iOS and
the TUI write `serverHash` whether or not anything is unsent. A backup from an older web client can
hold `name` and `query` as plaintext. Web encrypts those once, after restoring.

### `settings`

One item, in a batch of its own. These are the web client's `UserSettings`, and a
reader takes the fields it knows. `rememberPassword`, `persistSession` and
`persistSessionTimeout` stay behind on a restore: they are security choices about one
device, made with a warning and the password. A client that writes this batch should use those
names, such as `language`, `theme`, `sortOrder` and `autoLockTimeout`.

Category names and tag colours travel in two of these fields, in the web's shape:
`colorPalette` maps a colour key to `{ "light", "dark", "displayName" }`, and `tagColors`
maps a tag to a colour key. Each client takes from this batch only what it has:

| Client | Writes | Takes on restore |
| --- | --- | --- |
| Web | its whole `UserSettings` | all of it, except the three fields above |
| TUI | `language`, `theme`, `tuiTheme`, `sortOrder`, `autoLockTimeout`, and `colorPalette` and `tagColors` when set | the same fields, from either client's spelling |
| iOS | only `colorPalette` and `tagColors` | only those two, laid over the vault's own: a name or tag colour the file gives wins, and the rest stay |

iOS has no colour values of its own, so its `colorPalette` carries the web's default
`light` and `dark` values beside the names.

`theme` is `light`, `dark` or `auto`. The TUI's colour schemes don't fit that, so it adds
an optional **`tuiTheme`** field holding the scheme's name, and sets `theme` to `light` or
`dark` to match. Only the TUI acts on `tuiTheme`. Web doesn't use it, but keeps it with
the rest of the settings, so it survives being restored and backed up again on web.

### `sync_metadata`

One item, in a batch of its own, and optional. It holds the sync connection, including
`apiKey`, which is encrypted text. A restored vault has to register as a device of its
own, so web marks the key with a `RESTORE:` prefix when restoring, and gets a new one at
the next unlock. A client that can't do this should leave the batch out, and the user
connects again.

**The sync key of a sealed account is never in a backup**, in this batch or anywhere else,
and neither is what a device knows about that account: its generation, key id and cursor, and
what was sent, held back or couldn't be verified. A restored vault hasn't joined.

## The summary

```json
{ "notes": 2, "attachments": 1, "versions": 1, "savedSearches": 1 }
```

Each number is the total of `count` over the batches of that type. A client must only
count what it wrote: a mismatch means the file is treated as damaged.

## Restoring

The clients restore differently, and this is intended:

- **Web replaces the vault**, and only offers a restore when there is no vault yet. IndexedDB
  only frees space when a database is deleted, so web deletes first, which is why
  everything is checked before that happens.
- **iOS merges** the backup into the vault it is unlocked into. A note the vault already
  has is replaced only if the backup's copy is newer, and what it held goes into its
  history, unless that has it already. The backup's password may differ from the vault's.
- **The TUI merges** too (`jottery restore-backup`): a note the vault lacks is added, and
  a note it already has is overwritten by the backup's copy, and what it held goes into its
  history, unless that has it already. Notes the backup lacks stay.

Unless the device has joined a sealed account, the version of what was replaced stays on it:
it isn't sent (on iOS, unless a server later takes that very state), and isn't in later
backups. If the backup has a version of the same state, that one takes its place.

**Once a device has joined a sealed account**, which so far only web and the TUI can, where a server allows it, iOS and the TUI replace the
same notes as before. What a restored note then counts as:

- A note that the vault lacks keeps the backup's token. If the backup says that nothing in it
  was unsent, a newer state or a deletion on the server wins. What it records as unsent stays
  an unsent change: with a newer state it is a conflict, and an edit outlives a deletion. The
  backup's word on what a server had accepted isn't taken: iOS sends the note to find out, and
  the TUI pulls everything.
- A note that replaces another state is a change on top of it, with a new token, and is sent.
  What it replaces goes into the history, and is sent too. If the server has moved on, it is a
  conflict.
- A state that was itself built on the one here is no change: it keeps its token. The TUI still
  puts what was here into the history; iOS doesn't, as whoever wrote the later state had it.
- The same state under the same token changes nothing.
- Over a deletion that was made on this device, the note comes back, built on the deletion.
- A note with `deletionHeld` and nothing unsent isn't put over a note or a deletion that is
  here.

Web restores in these steps:

1. Check the structure: the type, the version, and that every batch has a five-part
   token and a whole-number `count`.
2. Get the key, and decrypt the first batch. If either fails, the password is wrong.
3. Refuse a backup with no batches. There is nothing to restore, and nothing that proves
   the password, so any password would pass and the vault would be wiped.
4. Decrypt **every** batch. Each must hold `count` items, and the totals must agree with
   `summary`. Any failure stops here, with the vault untouched.
5. Replace the vault.
6. Never skip an item and report success. If storage runs out, web goes back to an empty
   vault and says so: the backup file is still good, but part of a vault could be
   mistaken for all of it.

iOS and the TUI also check the structure and the password first, but then restore what
they can read and report how many items they skipped, rather than stopping at the first
item that fails. The TUI writes everything in one transaction.

## Version 2.1

Web still reads this older form, and no client should write it. Web's code still has a
writer for it (`createBackup` in `backupService.ts`), which nothing in the app calls. In place of `batches`
and `summary` it has `data`, an array of JWE tokens, one per record. Each token is sealed
as above but isn't compressed, and decrypts to `{"type": "...", "data": {...}}`, where
`type` is `note`, `attachment`, `version`, `saved_search`, `settings` or `sync_metadata`.

## Older iOS backups

iOS backups made before this format was adopted differ from it. They seal the JWE with
no additional data, use raw DEFLATE, hold tags and attachments as strings, put `batches`
first, and can have a `.jottery` name. The iOS app still opens them. Web doesn't: restore
one on iOS, then back up again.

## Testing

`src/test/fixtures/` holds a real file from each other client: iOS, the TUI, and Android
from a legacy and an envelope vault. Each password sits beside its file, in a
`.password` file. `backupService.crossclient.test.ts` restores them all, through both
readers, and unlocks the result. The Android tests read fixtures written by web, in
`android-native/app/src/test/resources/backup/`.
