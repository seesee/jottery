# Architecture

An overview for contributors: what the parts are, how they fit, and the rules they share. Each component's README has the detail; the documents linked from each section are the reference.

## Components

```
   Web client            iOS app              TUI                Android
   (browser,             (SwiftUI,            (Rust, ratatui,    (Kotlin,
    IndexedDB)            GRDB/SQLite)         SQLite)            Room)
        │                     │                   │                  │
        └─────────────────────┴─────── sync ──────┴──────────────────┘
                     HTTPS, /api/v1, a device API key per device
                                      │
   ┌──────────────────── Docker image, port 8088 ─────────────────────┐
   │ Caddy ── serves the web client (dist/)                           │
   │   └── proxies /api, /admin, /user, /health ──▶ jottery-server    │
   │                                                (Axum, SQLite,     │
   │                                                 port 3030)        │
   │       jottery-server also serves admin/dist at /admin (admin      │
   │       dashboard) and /user (user portal)                          │
   └──────────────────────────────────────────────────────────────────┘
```

Every client works offline against its own encrypted vault; the server is optional and only syncs. The server stores what the clients send, encrypted, and never holds the key to decrypt it.

| Component | Directory | Language | Local store | Tests | Ships as |
|---|---|---|---|---|---|
| Web client | `src/`, `e2e/` | TypeScript, Svelte 5 | IndexedDB (`src/lib/services/db.ts`) | Vitest, Playwright | In the Docker image at `/`, and an offline ZIP on each GitHub release |
| Sync server | `server/` | Rust, Axum, sqlx | SQLite | `cargo test` | Docker image (`ghcr.io/seesee/jottery`); `jottery-admin` recovery tool inside it |
| Admin dashboard and user portal | `admin/` | TypeScript, Svelte 5 | none (session only) | Vitest | Built into the image, served by the server at `/admin` and `/user` |
| TUI and CLI | `tui/` | Rust, ratatui | SQLite (SQLCipher in the macOS release) | `cargo test` | Binaries for Linux, macOS and Windows on each GitHub release |
| iOS | `ios-native/` | Swift, SwiftUI | SQLite through GRDB | Swift Testing (`xcodebuild test`) | App Store (not yet submitted) |
| Android | `android-native/` | Kotlin, Compose | Room (SQLite) | JUnit (`gradlew`) | Parked since December 2026: not developed, not built for releases, tests run by hand only |
| Editor bundles | `webview-bundles/` | TypeScript | none | `typecheck`, `check:dist` | `dist/` committed and embedded by iOS. Android's assets hold older copies, no longer checked |

READMEs: [server](../server/README.md), [admin and portal](../admin/README.md), [TUI](../tui/README.md), [iOS](../ios-native/README.md).

Some details worth knowing early:

- The dashboard and portal are **one Svelte build**. Paths under `/user` show the portal, everything else the dashboard (`admin/src/lib/appMode.ts`). Both load their files from `/admin/assets/`.
- The server finds that build at `admin/dist` in the tree it was compiled from, or at `ADMIN_DIST_DIR` (`server/src/config.rs`). Without it, `/admin` and `/user` answer 404.
- iOS and Android show the Markdown preview, calc and outliner notes in web views, and iOS the drawing canvas. Those pages come from `webview-bundles/`, not from the web client's code.
- A **drawing** is a PNG attachment that carries its pen strokes ([ink-format.md](ink-format.md)). The canvas, its tools and the file format are one engine, in [`ink/`](../ink/README.md), which the web client and the iOS drawing page both build in.
- The **inbox** is the one place plaintext reaches the server on purpose: a script submits a note with an inbox token, the server holds it unencrypted, and a client encrypts it when the user accepts it ([INBOX-API.md](INBOX-API.md)).

## Encryption

Every client uses the same envelope, so a vault can be opened by any of them ([SECURITY.md](../SECURITY.md) has the full detail).

```
notes password + device salt ──PBKDF2-SHA256, 600,000──▶ device key  ──AES-GCM──▶ wrapped master key, on this device
notes password + user id     ──PBKDF2-SHA256, 1,000,000─▶ wrapping key ─AES-GCM─▶ wrapped master key, on the server
random 256-bit master key ──AES-256-GCM, random 96-bit nonce──▶ every encrypted field
```

- The **master key** is random, made once per vault, and kept in memory only while the vault is unlocked. Web: `src/lib/services/initService.ts` and `crypto.ts`; iOS: `Crypto/CryptoService.swift` and `KeyManager.swift`; TUI: `tui/src/crypto/service.rs`.
- A **new device** signs in to the account, downloads the server's wrapped copy (`GET /api/v1/auth/wrapped-key`) and unwraps it with the notes password.
- **Changing the notes password** re-wraps the master key on the device and on the server. It does not replace the master key, so nothing is re-encrypted.
- Vaults from before v1.1.0 derive the key straight from the password; they move to the envelope when sync is turned on.

**Encrypted:** note content, tags (one encrypted JSON list per note), attachment data and filenames, the same fields in version history, and saved search names and queries. Backups are encrypted whole, batch by batch ([backup-format.md](backup-format.md)).

**Not encrypted**, so the server can read them: ids, creation, modification and deletion times, the pinned, archived, locked and deleted flags, note colour, syntax language, word wrap and preview settings, attachment sizes and MIME types, version numbers and content hashes ([sync-protocol.md](sync-protocol.md#data-shapes)). Account email, device names and inbox items are plaintext too.

### What the server can and can't do

The server never receives the notes password or the master key, so it can't read note content, tags, attachments or saved searches. It does receive the **account password** at every sign-in, which is why the clients refuse a notes password that matches the account password when either is chosen, and warn about an existing match.

It is trusted for more than it should be. These are known, open limits (listed in SECURITY.md): it can change or delete the plaintext metadata above, mark notes deleted, move an encrypted field from one note to another (fields aren't bound to their record), and choose the user id that salts the wrapping key. A password change doesn't rotate the master key.

## Sync

Each device registers with an approved account (email and account password) and gets its own API key. It pushes its changed notes, attachments, versions, saved searches and permanent deletions, and pulls everything changed since its cursor. Conflicts are found with content hashes: each note carries its own hash, its parent's and a chain of ancestors, and a push is accepted when it builds on the server's copy. Anything else comes back as a rejection carrying the server's copy and, where one is found, the common ancestor, and the client merges or asks the user (web: `src/lib/services/conflictService.ts`). An edit beats an older deletion. A Server-Sent Events stream tells the other devices to pull. [sync-protocol.md](sync-protocol.md) is the reference; [SYNC-SPEC.md](SYNC-SPEC.md) explains encryption and device set-up for someone writing a client.

Each push is one transaction, but a note and all its blobs needn't be in the same one. If they don't fit the account's upload limit together, the note goes first and the rest of its blobs follow in pushes of their own. Until they arrive they are **owed**, which each client records so that it survives a restart:

| Client | An owed blob |
|---|---|
| Web | Listed in `pendingAttachmentIds` in the note's sync metadata |
| iOS | `attachments.uploaded = 2` |
| TUI | `attachments.pushed = 2` |

In both of those columns 1 means the server has the blob, and 0 means unknown, not owed: every blob in a vault older than the column says 0.

A blob the server refuses as too large by itself is named to the user and held back, still owed, while everything else syncs. It's tried again after an hour (on iOS, at the next unlock), or by a full sync.

Settings (themes, colour names, shortcuts) are not synced.

### Two ways to sync

What is described above is how an account syncs unless it has moved. From 1.9.0 the clients and the server also have a second way, **sealed sync**, in which a note goes to the server with all its fields as one encrypted item, which the server can't alter, swap or forge. [SECURITY.md](../SECURITY.md#sealed-sync) says what that protects and what it doesn't. **It is off by default.** A server lets no account in unless its operator sets `SEALED_SYNC`. Where one does, web, iOS and the TUI can move an account over, join one, and replace its key.

| | Today's sync | Sealed sync |
|---|---|---|
| Routes | `/api/v1` | `/api/v2`; sign-in, devices, the inbox and live events stay under `/api/v1` |
| Used by | Every device of an account that hasn't moved | A device that has **joined** a sealed account, which means that it holds the account's sync key, encrypted under its vault's master key |
| Key | The vault's master key | A sync key for each account, separate from the key of the device's own vault |
| Unit | Encrypted fields beside plaintext ones | A note, version, saved search or deletion, sealed whole. A file is sealed by itself |
| Revisions | `contentHash`, worked out from what the note holds | `contentHash`, a random token made at every change |

A client chooses once, as a sync starts, by whether the device has joined: `syncNow` in `src/lib/services/syncService.ts` on web, `Services/SyncService.swift` on iOS and `sync_vault` in `tui/src/ui/operations/sync.rs` in the TUI. The sealed sync itself is in `sealed*.ts`, `Sealed*.swift` and `tui/src/sealed_sync/`. It never goes back to today's sync for a device that has joined. Each device's own vault is stored as before, whichever way it syncs.

[The design](superpowers/specs/2026-12-30-sealed-sync-design.md) has the reasons and the format, and ["Version 2" in sync-protocol.md](sync-protocol.md#version-2-sealed-sync) the server's side.

## Shared contracts

The contracts in `docs/` define behaviour clients must share. Each client's suite reads them from `docs/`, not from a copy, so a new case reaches every client:

| Contract | What it fixes | Run by |
|---|---|---|
| [search-query-fixture.json](search-query-fixture.json) | The search language: text, tags, `\|`, exclusions, wildcards and every modifier | web `searchService.query.test.ts`, TUI `src/search.rs`, iOS `SearchQueryFixtureTests.swift`, Android `SearchFixtureTest.kt` |
| [note-title-fixture.json](note-title-fixture.json) | A note's title | web `noteTitle.fixture.test.ts`, TUI `src/models/virtual_tags.rs`, iOS `NoteTitleFixtureTests.swift` |
| [drawing-note-fixture.json](drawing-note-fixture.json) | The page lines of a Drawing note: reading, adding, removing, moving and renaming them | web `drawingNote.fixture.test.ts`, iOS `DrawingNoteFixtureTests.swift` |
| [drawing-merge-fixture.json](drawing-merge-fixture.json) | "Keep both drawings" in a conflict: the merged text, its attachments, and when the choice is offered | web `drawingMerge.fixture.test.ts`, iOS `DrawingMergeFixtureTests.swift` |
| [drawing-version-fixture.json](drawing-version-fixture.json) | The changed pages of a version of a Drawing note: which are marked, and how many were changed and removed | web `versionPages.test.ts`, iOS `VersionPagesFixtureTests.swift` |
| [sealed-item-fixture.json](sealed-item-fixture.json) | The sealed sync format: keys, items, files, revision ids, wrapped sync keys and what must be refused. Written by `node scripts/sealed-item-fixture.mjs`, never edited by hand | web `sealedFormat.test.ts`, TUI `src/crypto/sealed.rs`, iOS `SealedItemFixtureTests.swift` |
| [sync-rules-fixture.json](sync-rules-fixture.json) | What a client does with one pulled item, given what the device holds. Edited by hand | web `pullRules.test.ts`, TUI `src/pull_rules.rs`, iOS `PullRulesFixtureTests.swift`. Again through the real store: web `sealedRules.test.ts`, TUI `src/sealed_sync_tests/rules.rs`, iOS `SealedSyncPullTests.swift` |
| [sealed-body-fixture.json](sealed-body-fixture.json) | The JSON inside a sealed item: every field with its default, what each body is read as, and what is refused. Edited by hand | web `sealedClientFixtures.test.ts`, TUI `src/sealed_fixtures.rs`, iOS `SealedClientFixtureTests.swift` |
| [sealed-chain-fixture.json](sealed-chain-fixture.json) | What a change, a settled conflict or a repair does to a revision chain, and what becomes of a pulled version. Edited by hand | the same three |
| [sealed-convert-fixture.json](sealed-convert-fixture.json) | What each item of version 1 becomes when its account moves to sealed sync, to the byte. Edited by hand | web `sealedConvert.test.ts`, TUI `src/sealed_convert.rs`, iOS `SealedConvertFixtureTests.swift` |
| [sealed-join-fixture.json](sealed-join-fixture.json) | Joining a sealed account: the tokens of old items, what goes up after the first pull, old deletions, and what a device finds the account to be. Edited by hand | web `sealedJoinRules.test.ts`, TUI `src/sealed_join_rules.rs`, iOS `SealedJoinFixtureTests.swift` |
| [backup-format.md](backup-format.md) | The encrypted `.jottery-backup` file | web `backupService.crossclient.test.ts` restores real iOS, TUI and Android backups; iOS restores the TUI's and Android's |
| [ink-format.md](ink-format.md), [ink-fixture/](ink-fixture/cases.json) | The drawing file: a PNG with its pen strokes in a chunk | web `ink/src/fixture.test.ts` and `inkCodec.test.ts`, iOS `InkFixtureTests.swift` through its drawing page |

The five `sealed-…` fixtures and `sync-rules-fixture.json` are the contract of [sealed sync](#two-ways-to-sync), which clients have from 1.9.0 and a server has to allow.

Change behaviour in one client and you change the contract: update the fixture, and make every client pass it.

## Cross-client rules

Decided in December 2026 so that the clients agree:

- **Tags** keep the case they were typed in. Two tags that differ only in case are the same tag: adding one when the other is there does nothing, for a single add and a bulk add.
- **Titles.** A `t:` or `title:` tag gives the title. Otherwise it is the first non-empty line, with leading `#`s and every `**`, `__`, `*`, `_` and backtick removed, trimmed. If that line is nothing but one image, `![label](…)`, or one attachment link, `[label](attachment:…)`, the title is its label, trimmed, with nothing else removed but the escapes of brackets and backslashes. A bracket in the label must be escaped, or the line is an ordinary one; an empty label counts as an empty line, so the next one is tried. This is what names a Drawing note after its first page. The same title is used for `[[wiki links]]` (matched ignoring case), alphabetical sort and display. iOS may cut it to 80 characters for display only.
- **Search modifiers.** `category:` takes one word, or a quoted name (`category:"Work Stuff"`). Two `color:` terms are ORed. Only the whole tokens `archived`, `archived:true` and `archived:false`, outside quotes, are the archive modifier; `archive`, `#archive`, `-archive` and quoted text are ordinary search terms. Modifiers never join a `|` group.
- **Import** skips any entry with `deleted: true` (the TUI's export includes binned notes; the web, iOS and TUI importers don't bring them back). Every client offers skip, replace and merge; the default is skip on web and iOS and `newer` in the TUI (`jottery import --strategy`). Before a note is replaced, every client puts what it holds into its history, unless a version there has it. Only web puts the imported contents there at the same time, so that the next edit, here or on another device, can't take them away. Until the device joins a sealed account, what becomes of the version of what is replaced differs. On web it has a UUID as its key and stays on that device, where its number is in no other version's way. On iOS it is sent if the server has had that state, and in the TUI like the version that an edit makes; on both it stays on the device if another version has its number. On web, the version of the imported contents is sent like any other if the note's history there has no version with a number for its key. If another device then gives the same number to a version of its own at the same time, each device keeps only its own, as with any edit in today's sync. Otherwise that version has a UUID and stays too: if somebody types over the import on another device first, only the device that imported has the imported text in its history. Web and the TUI don't replace a note that is here but can't be read, and report it. An importer that stores an attachment under a new id rewrites the note's `attachment:<id>` references; an `id` that isn't a UUID counts as absent.
- **Duplicating** a note never pins the copy.
- **A permanent deletion from another device** never removes a note with unsent changes: the unsent change wins, and the note stays and is pushed back to the other devices, given a date after the deletion if it hasn't one. Putting a note in the bin doesn't count as such a change ([sync-protocol.md](sync-protocol.md#what-a-client-does-with-a-deletion)).
- **Text typed into a note that goes meanwhile** isn't lost. If another device deletes the note while somebody types in it, what was typed goes into a new note with its tags and files, and the user is told. The same happens if another device locks or archives it: the old note stays as it arrived, and the new one is neither locked, archived nor pinned ([sync-protocol.md](sync-protocol.md#what-a-client-does-with-a-deletion)).
- **Drawing conflicts.** "Keep both drawings" keeps the local text and order of pages, and applies to it what the server's side did to the drawings since the common ancestor: a page redrawn, added, renamed or deleted on one side only takes that change, a page redrawn on both sides is there twice, the local one first, and a redrawn page is kept even if the other side deleted it. Without an ancestor, the result is the local text followed by the drawings that only the server's side has. Web and iOS offer it on the conflict screen when both sides can be read and don't name the same drawings; the TUI doesn't. The rules in [drawing-merge-fixture.json](drawing-merge-fixture.json) are the full statement.
- **Drawings in version history.** Web and iOS show an old version of a Drawing note as its pages, with the changed ones marked by the rules in [drawing-version-fixture.json](drawing-version-fixture.json), and an old version of a Markdown note as its preview. Each compares a version with the entry shown next below it in its own list. The two lists are ordered differently (web by version number; iOS by time, and it also lists versions that exist only on the device), so the clients agree on how two versions are compared, not on which two. Only the pictures that a preview draws are fetched. A fetched file is stored on the device and old versions aren't pruned, so browsing them adds to local storage. A page opens read-only, in the canvas on web and in Quick Look on iOS. Web makes every link in a version's preview inert; on iOS an external link still opens when tapped, as in a locked note's preview. Restore is unchanged and takes the whole note. History made on web carries the reason `manual-sync` whatever the cause, so it reads "Saved"; the more exact labels appear on versions made by iOS.
- **Colour names and tag colours** travel in JSON exports (`settings.colorPalette` and `settings.tagColors`, in the web's shape) and in backups' `settings` batch, between all three clients. They are not synced through the server.
- **Restoring a backup**: web replaces the vault, and only when there isn't one yet; iOS and the TUI merge into the vault they open. This difference is intended.

### Rules of sealed sync

These hold for a device that has joined a sealed account, which web, iOS and the TUI can where a server allows it. Where a fixture is named, it has the cases; the rest is tested in each client.

- **What a pulled item does** goes by [sync-rules-fixture.json](sync-rules-fixture.json). An item that doesn't open, or isn't what it says, is never applied: the copy here stays, the item is recorded, and the sync goes on. Only what is sealed counts, whatever the server says beside it.
- **Every change makes a new token**, the bin and flags included, but not the preview, which is each device's own. A save that changes nothing makes none. A chain has at most 50 ([sealed-chain-fixture.json](sealed-chain-fixture.json)).
- **Fields that a client doesn't know** are kept, and sent back when it changes the item ([sealed-body-fixture.json](sealed-body-fixture.json)).
- **New versions** have a UUID as their id. If another version already has the id, on the server or here, this device's gets a new one, so neither is lost. One whose key starts with `<note id>:local:` stays on its device ([which these are](sync-protocol.md#versions-that-are-never-sent)).
- **One token with two contents**: the server's copy is taken if nothing is unsent here. If that changes a note's text, the old text goes into its history under a new token.
- **A note that waits in a conflict**, or is only held for another device's deletion, isn't pushed.
- **Saved searches** conflict without a question: the later `modifiedAt` wins.
- **A full pull** is made every 30 days, whatever the cursor says, to find what a server left out. A note that the server has in an older state is then sent again, if that state is among the note's last 50 changes. A device can't tell that anything older is old, and [takes it](../SECURITY.md#what-a-server-can-do-that-no-client-can-see). One that it had said it took, and now lacks altogether, isn't.
- **An item or file that the server refuses** for itself, for its size say, is held back while everything else syncs, and tried again when it changes or after a day.
- **A device can't join while today's sync runs**, and a sync that ends after its account was left stores nothing about it, neither its time nor its cursor.
- **Restoring a backup into a joined vault** (iOS and the TUI). Which notes it replaces is each client's own rule, as in [backup-format.md](backup-format.md#restoring). A note the vault lacks keeps the backup's token. One that replaces a different state here is a change on top of it: what was here goes into the history, and if the server has moved on it is a conflict. But if the backup's state was itself built on the one here, it keeps its token, and only the TUI puts what was here into the history. The same state under the same token changes nothing.

### Undecided

Still different, waiting for a decision: web can't select pinned or locked notes for bulk actions, while iOS and the TUI can.

## Feature parity

Web, iOS and TUI, as of December 2026. Android is parked and not covered. `✓` works, `partial` says what is missing, `✗` absent. "By design" means the gap is intended.

| Feature | Web | iOS | TUI | Notes |
|---|---|---|---|---|
| **Notes and editing** | | | | |
| Create, edit, auto-save | ✓ | ✓ | ✓ through `$EDITOR` | |
| Title from `t:` tag or first line | ✓ | partial: no title editor | partial: edited as a tag | One rule, from the fixture |
| Pin, colour, lock | ✓ | ✓ | ✓ | Same eight colour keys everywhere |
| Archive, unarchive | ✓ | ✓ | ✓ | iOS pin, lock and archive don't advance the content hash, so an edit elsewhere can undo them |
| Duplicate | ✓ | ✓ | ✓ | The copy is never pinned |
| Recycle bin, 30-day purge | ✓ | ✓ | ✓ | Purged at unlock, by the device's clock |
| Version history, restore | ✓ | ✓ | ✓ | Some versions stay on the device: on iOS those of states that were never synced, in the TUI those whose number another version has, on both what a restored backup replaced, and on web, until it joins a sealed account, what an import replaced ([which](sync-protocol.md#versions-that-are-never-sent)) |
| Drawings and Markdown previews in version history | ✓ | ✓ | ✗ shows the text | Changed pages follow `drawing-version-fixture.json` |
| Note info | ✓ | ✓ | ✓ | |
| Copy content | ✓ | ✓ | ✓ `o`, OSC 52 | TUI refuses notes over 100,000 bytes |
| Copy link `[](link:UUID)` | ✓ | ✓ | ✓ `Shift+O` | |
| Export one note | ✓ | ✓ share sheet | partial: `jottery show`, or `e` on a selection | By design |
| Print | ✓ | ✓ | ✗ | By design: `jottery show ID \| lp` |
| Undo, redo; find and replace | ✓ | ✓ (undo by system gestures) | `$EDITOR` | |
| Word wrap | ✓ | ✓ | ✓ | |
| Font size | ✓ | ✓ pinch | ✗ | By design |
| Default note type | ✓ | ✓ | ✓ | |
| Quick commands (`/now` etc.) | ✓ user-editable | partial: five fixed | ✗ | By design |
| Vim mode, WYSIWYG | ✓ | ✗ (formatting bar) | `$EDITOR` | By design |
| **Note types and preview** | | | | |
| Syntax highlighting | ✓ 45 types | partial: 13 types | partial: 14 types | By design; no client loses an unknown type |
| Markdown preview, note links `[[Title]]` | ✓ | ✓ | ✓ | |
| Inline attachment images | ✓ | ✓ | partial: chafa or system viewer | By design |
| HTML/XML preview | ✓ | partial: as Markdown | ✗ source only | By design |
| Calc notes | ✓ math.js | ✓ shared bundle | partial: `evalexpr` | By design |
| Outliner | ✓ | ✓ | partial: tree view, edited as text | By design |
| Drawing notes: create; add, rename, move and delete pages | ✓ | ✓ | partial: the text, with an image line for each page | The pages are PNG attachments, which the TUI opens as pictures |
| Drawings in Markdown notes: insert, edit | ✓ | ✓ | partial: PNG attachments, not editable | |
| Drawing tools: pen, pencil, highlighter, erasers, lasso, shapes | ✓ | ✓ same canvas | ✗ | |
| Pencil double-tap and squeeze | n/a | ✓ | n/a | Switches to the eraser and back, or to the tool before, as chosen in Settings |
| Print or export one Drawing note | ✗ not offered | ✗ gives its text, not its pages | ✗ gives its text | Not yet. JSON exports of selected or all notes, and backups, include its pages |
| **Tags and organisation** | | | | |
| Add, remove, autocomplete | ✓ | ✓ | ✓ | Case kept; duplicates compared ignoring case |
| Filter by a tag | ✓ | ✓ | ✓ | |
| Tag browser with counts | partial: top 20 in About | ✓ | partial: `jottery list --tag` | |
| Tag colours, category names | ✓ | ✓ | partial: CLI only (`jottery colours`) | Travel in exports and backups |
| Custom palette | ✓ | ✗ fixed | partial: honoured, can't be set | By design |
| Sort orders (recent, oldest, alpha, created) | ✓ | ✓ | ✓ | Pinned first; alpha sorts on the shared title |
| **Search** | | | | |
| Text, tags, OR, phrase, wildcards, exclusions, modifiers | ✓ | ✓ | ✓ | All pass `search-query-fixture.json` |
| Match count, recent searches, tag suggestions, "N in Archive" hint | ✓ | ✓ | ✓ | |
| Saved searches | ✓ create, edit, reorder, sync | ✓ | partial: no rename or reorder | |
| Search help | ✓ | partial: ten tappable examples | ✓ | |
| CLI search | n/a | n/a | ✓ same parser | |
| **Attachments** | | | | |
| Add, preview, save, delete | ✓ | ✓ | ✓ (preview through chafa or the system app) | |
| Several at once, thumbnails, copy Markdown reference | ✓ | ✓ | ✗ | By design |
| Size limit | 10 MB | 10 MB | 10 MB | No client limits count or type |
| **Multi-select and bulk** | | | | |
| Select, range, all, clear | ✓ | ✓ | ✓ | Web can't select pinned or locked notes; the others can |
| Add/remove tags, colour, archive, export, delete, combine | ✓ | ✓ | ✓ | Combine separator is `\n\n---\n\n` in all three |
| **Data** | | | | |
| Export all (JSON 1.0) | ✓ | ✓ | ✓ CLI | TUI includes binned notes; importers skip them |
| Import with a strategy | ✓ skip, replace, merge | ✓ skip, replace, merge | ✓ newer, skip, replace, merge | Default skip, skip, newer |
| Backup (format 3.0) | ✓ | ✓ | ✓ CLI | iOS and the TUI leave out the [versions that are never sent](sync-protocol.md#versions-that-are-never-sent); web has the whole history |
| Restore at first run | ✓ | ✓ | ✓ CLI | |
| Restore into an existing vault | ✗ | ✓ merges | ✓ CLI, merges | |
| Colour settings in a backup | ✓ all settings | ✓ names and tag colours | ✓ | |
| Backup reminders | ✓ | ✓ | ✗ | By design: cron |
| Automatic backup download | ✓ | ✗ | ✗ | By design |
| Vault health and repair | ✓ | ✓ | ✓ `jottery doctor` | |
| **Security and account** | | | | |
| Set up, unlock, manual lock | ✓ | ✓ | ✓ | |
| Auto-lock | ✓ 1–1440 min | ✓ to "never"; any touch counts | ✓ 1–1440 min | Default 15 everywhere |
| Change password | ✓ Settings, General | ✓ | ✓ | |
| Remember password, persist session | ✓ | ✗ | partial: remember only | iOS by design: biometrics |
| Biometric unlock | ✗ | ✓ | n/a | Web by design |
| Delete all local data | ✓ | ✓ | ✓ `--reset` | |
| Create account | ✓ | ✓ | ✓ | |
| Delete account | partial: link to the user portal | ✓ | ✓ CLI | By design |
| Usage, quota, delete server notes | ✓ | ✓ | ✓ CLI | |
| **Sync** | | | | |
| Push, pull, live updates | ✓ | ✓ | ✓ | |
| Sync now, force full sync | ✓ | ✓ | ✓ `y`, `Y` | |
| Conflict resolution with ancestor | ✓ | ✓ | ✓ | Same pull rules. All offer keep mine, keep the server's, and keep both as two notes |
| "Keep both drawings" in a conflict | ✓ | ✓ | ✗ | Offered when the two sides' drawings differ. Follows `drawing-merge-fixture.json` |
| Inbox, inbox token | ✓ | ✓ | ✓ | |
| Status: device, pending count | ✓ | ✓ | ✓ | |
| Disconnect revokes the device | ✓ | ✓ | ✓ | |
| Settings sync | ✗ | ✗ | ✗ | Not supported by any client or the server |
| **Settings, language, shortcuts** | | | | |
| Theme | ✓ light, dark, auto | ✓ | ✓ 11 schemes | |
| Language | ✓ 15 | ✓ 15 | ✓ 14 plus auto | TUI lacks en-US |
| Keyboard shortcuts | ✓ remappable | ✓ fixed | ✓ fixed | |
| Command palette, in-app documentation | ✓ | partial: support and privacy links | partial: help screen `?` | |
| Home screen quick actions, share extension | ✗ | ✓ | ✗ | By design |
| CLI | ✗ | ✗ | ✓ | By design |

## Tests and CI

| Component | Tests | Workflow |
|---|---|---|
| Web client | `src/**/*.test.ts`, `e2e/` | `.github/workflows/test.yml` |
| Dashboard and portal | `admin/src/**/*.test.ts` | `admin-tests.yml` |
| Server | `server/src/`, `server/tests/` | `server-tests.yml` |
| TUI | `tui/src/`, `tui/tests/` | `tui-tests.yml` |
| iOS | `ios-native/Jottery/JotteryTests/` | `ios-tests.yml`, `codeql-swift.yml` |
| Android (parked) | `android-native/app/src/test/` | `android-tests.yml`, by hand only |
| Editor bundles | `webview-bundles/` | `webview-bundles.yml` |
| Image, repository, dependencies | | `docker-check.yml`, `repo-checks.yml`, `dependency-audit.yml`, `codeql.yml` |

A `v*` tag runs `build-multiarch.yml`, which calls every test workflow and publishes nothing unless all pass. [TESTING.md](../TESTING.md) has the commands and the triggers.
