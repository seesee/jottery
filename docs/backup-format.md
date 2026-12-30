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
`showPreview`, `color`, `needsSync`.

The TUI writes `needsSync` on every note, and `serverHash` (the last hash or token a server
accepted) whenever it knows it, not only while something is unsent. `onlyBinned` (putting the
note in the bin is its only unsent change) and `deletionHeld` are there where they are true.
In a TUI's backup `deletionHeld` can be on a note outside the bin: another device deleted it,
the user kept it, and no server has accepted that yet.

`syncHash`, which only the TUI writes, is the hash a note had when it was last put in the bin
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
and then edited or deleted for good on another device.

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

Optional: `syntaxLanguage`, `wordWrap`, `showPreview`, `color`, `contentHash`, `parentHash`.

The TUI can hold a version that exists only on that device, because another version already had
its number. It leaves those out of a backup.

`reason` says why the version was kept:

| Value | Written by | When |
|---|---|---|
| `sync` | iOS, TUI | The note was synced |
| `manual-sync` | Web, iOS, TUI | Web: a changed note was closed, or was about to be edited for the first time or restored. TUI: before an edit or a restore. iOS: before a note's first edit |
| `pre-overwrite` | iOS | Before unsaved edits, an import, or the side kept in a conflict, replaced a copy, here or on the server |
| `pre-restore` | iOS | Before an earlier version was restored |
| `pre-replace` | iOS | Before one of the note's attachments was replaced, or a drawing was added to it or taken out |
| `sync-conflict-resolved` | iOS | A conflict was settled with the server's copy |
| `backup-restore` | iOS | Restored from a backup that gave no reason |

Versions sync, so a client's backup can hold values another client wrote. Treat a value
you don't know as you would `sync` or `manual-sync`; don't refuse the version.

An iOS backup holds the versions that carry a server number. History of states that were
never synced stays on the device that made it and is not in the backup.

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

Optional: `syncedAt`, `deletedAt`, `needsSync`. A backup from an older web client can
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
  has is replaced only if the backup's copy is newer. The backup's password may differ
  from the vault's.
- **The TUI merges** too (`jottery restore-backup`): a note the vault lacks is added, and
  a note it already has is overwritten by the backup's copy. Notes the backup lacks stay.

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
