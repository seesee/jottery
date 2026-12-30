# Sealed Sync 2: Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The server stores and orders sealed items under `/api/v2`, moves an account from one key to the next in a single switch, and leaves accounts that haven't moved working as they do today.

**Architecture:** New tables hold items, files and one vault row per account, keyed by generation. A copy being prepared is the next generation, so the switch is one row's update. The old tables and routes stay; an account that has moved is refused by the old routes, and one that hasn't is untouched.

**Tech Stack:** Rust, Axum 0.8, sqlx 0.9 on SQLite, Tokio.

**Spec:** `docs/superpowers/specs/2026-12-30-sealed-sync-design.md`, sections "How the server decides", "Server", "Moving a vault", "Deleting the server's notes".

## Global Constraints

- British English in comments, messages and documents. Comments say why.
- Tests never sleep or depend on the wall clock: they age rows with SQL, as `tests/sync_attachment_tests.rs` does.
- Run tests with `SQLX_OFFLINE=true`. After changing a `query!`, regenerate `.sqlx` as `server/README.md` says and commit it. Never run bare `cargo fmt` in `server/`.
- Clippy must pass: `cargo clippy --locked --all-targets -- -D warnings`.
- Every write is one `BEGIN IMMEDIATE` transaction, with `next_seq` called inside it, so sequence order stays commit order.
- The server never tries to read `data`, and never logs it, a wrapped key or a key id.
- Bodies are camelCase JSON. Errors go through `AppError`.
- Every new route goes into `DEVICE_ROUTES` in `tests/route_auth_tests.rs`, and everything is filtered by the caller's `user_id`.
- Existing tests pass unchanged. Branch `feature/sealed-sync-2-server`; never commit to `main`.

### Limits, in `server/src/api/v2/mod.rs`

| Constant | Value |
|---|---|
| `MAX_KIND_LENGTH` | 20, `a`–`z` only |
| `MAX_ID_LENGTH` | 200 bytes, no control characters |
| `REV_LENGTH` | exactly 22 of `A`–`Z a`–`z 0`–`9 - _`: 16 bytes as base64url |
| `MAX_PUSH_ITEMS` | 1,000 items in one request; over it, 413 |
| `MAX_MISSING_BLOBS` | 1,000 ids in one reply's `missingBlobs`. After uploading those, a client pushes the same items again to learn of any others |
| `MAX_LIST_BYTES` | 1 MiB for one item's `ancestors`, and for its `blobs`; over it, 413 |
| `MIN_SEALED_BYTES` | 29 |
| `MAX_ITEM_BYTES` | `config.max_note_content_size` + 1 MiB, decoded |
| `PAGE_BYTES` | 16 MiB of counted size; the first item always goes. Also the most that the heads and ancestors in one push's reply may take |
| `MOVE_IDLE_MINUTES` | 15 |
| `MOVE_RETENTION_DAYS` | 7 |
| `OLD_COPY_RETENTION_DAYS` | 30 |

An item's **counted size** is what storing it takes: its decoded `data`, its `ancestors` as stored, and for each file it names, the text of the link's row twice (table and index). The upload limit, the quota, a page and the storage used all go by it, so that no list of ids escapes them. The account's upload limit applies to one request, or to one file. Over it: 413.

### Error codes

| Status, `code` | When |
|---|---|
| 409 `vault_changed` | Generation, key id or state isn't the account's |
| 409 `key_changed` | A conditional key write lost |
| 409 `move_in_progress` | Another device holds the move; also `device` and `lastActivity` |
| 409 `move_lost` | This move was taken over, abandoned or finished |
| 409 `copy_changed` | The commit found changes after `readUpTo` |
| 409 `copy_incomplete` | The commit's counts don't match |
| 426 `update_required` | An old route, for an account that has moved |

## Review Focus

- The reply to a commit is lost and the client sends it again: it must learn that it worked, not get `move_lost` and start over. Task 6.
- A push to the old generation that arrives while a commit runs: refused, or in the commit's `copy_changed`; never stored where nothing reads it. Task 6.
- An item whose id holds `/`, `:` or `%`: old version ids hold `:`, and `GET /items/{kind}/{id}` must decode them. Task 3.
- Two accounts using the same ids: neither sees or alters the other's items, files or moves. Tasks 3, 4 and 5.
- An account at its quota: it can still delete, and can still upgrade. Tasks 3 and 5.

---

### Task 1: Tables and the vault's state

**Files:**
- Create: `server/migrations/022_sealed_sync.sql`, `server/src/db/vaults.rs`, `server/src/api/v2/mod.rs`, `server/src/api/v2/vault.rs`, `server/src/models/sealed.rs`
- Modify: `server/src/db/mod.rs`, `server/src/api/mod.rs`, `server/src/models/mod.rs`, `server/src/app.rs`, `server/src/error.rs`
- Test: `server/tests/sealed_vault_tests.rs`, `server/tests/route_auth_tests.rs`, `server/tests/migration_tests.rs`

**Interfaces:**
- Produces:

```rust
pub enum VaultState { Legacy, Empty, Ready }                 // "legacy" | "empty" | "ready"
pub struct Vault { pub state: VaultState, pub generation: i64, pub key_id: Option<String>,
                   pub wrapped_key: Option<String>, pub key_updated_at: Option<String> }
impl VaultRepository {
    pub async fn get(conn: &mut SqliteConnection, user_id: &str) -> Result<Vault, sqlx::Error>;
    /// `vault_changed` unless the account is ready at exactly this generation and key.
    pub async fn require(conn: &mut SqliteConnection, user_id: &str, generation: i64, key_id: &str) -> AppResult<()>;
}
AppError::Coded { status: StatusCode, code: &'static str, message: String, extra: Option<serde_json::Value> }
```

- `GET /api/v2/vault` → `{ state, generation, keyId, wrappedKey, keyUpdatedAt, move: null | { device, startedAt, lastActivity, mine } }`

Tables, all with `user_id` referencing `users(id) ON DELETE CASCADE`:

```sql
vaults(user_id PRIMARY KEY, state TEXT CHECK (state IN ('empty','ready')), generation INTEGER, key_id TEXT,
       wrapped_key TEXT, key_updated_at TEXT, old_copy_expires_at TEXT)
vault_moves(user_id PRIMARY KEY, move_id TEXT, client_id TEXT, generation INTEGER, started_at TEXT, active_at TEXT)
items(user_id, generation, kind, id, note_id, rev, ancestors TEXT, gone INTEGER, data BLOB, seq INTEGER,
      client_id, received_at, PRIMARY KEY (user_id, generation, kind, id))
item_blobs(user_id, generation, kind, item_id, blob_id, PRIMARY KEY (all five)) WITHOUT ROWID
blobs(user_id, generation, id, data BLOB, received_at, PRIMARY KEY (user_id, generation, id))   -- rows are never updated: SQLite would rewrite the whole file
unused_blobs(user_id, generation, blob_id, since, PRIMARY KEY (user_id, generation, blob_id)) WITHOUT ROWID   -- held files that no live item names
-- indexes: items(user_id, generation, seq), items(user_id, generation, note_id), item_blobs(user_id, generation, blob_id), items(client_id), unused_blobs(since)
```

An account with no `vaults` row is `legacy` at generation 0 if it has any row in `notes`, `note_versions`, `saved_searches`, `note_deletions` or `wrapped_keys`, and otherwise `empty` at 0.

- [ ] **Step 1: Write the failing tests**: `a_new_account_is_empty_at_generation_nought`; `an_account_with_only_a_wrapped_key_is_legacy`; the same for one old note; `another_accounts_notes_do_not_make_it_legacy`; a migration test that 022 keeps every existing row; the route in `DEVICE_ROUTES`.
- [ ] **Step 2: Run** `cd server && SQLX_OFFLINE=true cargo test --test sealed_vault_tests`. Expected: FAIL with 404.
- [ ] **Step 3: Implement.** v2 routes form one router with `auth_middleware`, merged in `build_app`.
- [ ] **Step 4: Run** that test, `route_auth_tests` and `migration_tests`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): tables for sealed items, and the vault's state`

### Task 2: The key

**Files:**
- Modify: `server/src/api/v2/vault.rs`, `server/src/db/vaults.rs`, `server/src/app.rs`
- Test: `server/tests/sealed_vault_tests.rs`

**Interfaces:**
- Consumes: `VaultRepository`, `write_condition` and `WriteCondition` from `api/auth.rs`, made `pub(crate)`.
- Produces: `PUT /api/v2/vault/key`, body `{ generation, keyId, wrappedKey, replace? }`, optional `If-Match` → 200 `{ generation, keyUpdatedAt }`. In `tests/common/mod.rs`: `pub async fn ready_vault(app, api_key) -> (i64, String)`, giving the generation and key id.

| State | Accepted when | Result |
|---|---|---|
| `empty` | `replace: false`, and `generation` ≥ max(1, stored) | `ready` at that generation and key id |
| `ready` | generation and key id match, and today's condition holds | The wrapped key is replaced |
| `legacy` | never | `vault_changed` |

- [ ] **Step 1: Write the failing tests**, one for each row and refusal, and: `of_two_first_keys_one_wins` (the second gets `vault_changed`); `a_rewrap_cannot_change_the_key_id`; `a_stale_if_match_gets_key_changed`; a wrapped key over 8 KB gets 413 and an empty one 400; `a_put_without_a_condition_is_refused` (400: v2 has no released clients to be kind to).
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement**, each condition checked by the statement that writes, as `put_wrapped_key_for_user` does.
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): store the wrapped sync key by generation`

### Task 3: Push, pull and one item

**Files:**
- Create: `server/src/db/items.rs`, `server/src/api/v2/sync.rs`
- Modify: `server/src/api/sync.rs` (`next_seq`, `encode_cursor`, `decode_cursor` become `pub(crate)`), `server/src/app.rs`, `server/src/models/sealed.rs`
- Test: `server/tests/sealed_sync_tests.rs`, helpers in `server/tests/common/mod.rs`

**Interfaces:**
- Consumes: `VaultRepository::require`, `next_seq`, `state.sync_broadcast`.
- Produces:

```rust
pub struct SealedItem { pub kind: String, pub id: String, pub note_id: Option<String>, pub rev: String,
                        pub ancestors: Vec<String>, pub blobs: Vec<String>, pub gone: bool, pub data: String /* base64 */ }
impl ItemRepository {
    /// Insert or replace, with its links. The caller has decided that it may.
    pub async fn put(conn: &mut SqliteConnection, user_id: &str, client_id: &str, generation: i64, item: &SealedItem, now: &str) -> AppResult<()>;
    pub async fn get(conn: &mut SqliteConnection, user_id: &str, generation: i64, kind: &str, id: &str) -> AppResult<Option<SealedItem>>;
}
pub fn validate_item(item: &SealedItem, config: &Config) -> AppResult<Vec<u8>>;   // decoded data
```

- `POST /api/v2/sync/push` `{ generation, keyId, items }` → `{ accepted: [{kind, id, rev}], rejected: [{kind, id, head?, ancestor?}], skipped: [{kind, id}], missingBlobs: [id] }`
- `POST /api/v2/sync/pull` `{ generation, keyId, cursor, limit? }` → `{ items, nextCursor, hasMore, remaining, inboxCount }`. `limit` defaults to 100, clamped to 1–500.
- `GET /api/v2/items/{kind}/{id}?generation=&keyId=` → a `SealedItem`, or 404
- Test helpers: `sealed(kind, id, rev, ancestors: &[&str]) -> Value`, `push_sealed`, `pull_sealed`

Acceptance is the spec's four rules. A `version` whose id exists is accepted and changes nothing. A new one is accepted if its note exists and isn't `gone`, counting notes accepted earlier in the same push whatever order the items came in; otherwise it is `skipped`. `ancestor` is the stored version of that note with the first `rev` in the pushed `ancestors` that is also in the head's. Accepting a `gone` note deletes its versions. Once the heads and ancestors in a reply pass `PAGE_BYTES`, the remaining rejections carry neither, and the client fetches each head with `GET /items`; the first always carries its own. Only what is newly stored counts towards the quota, so a repeated push isn't charged twice. One bad item fails the whole push with 400 or 413, before anything is written.

- [ ] **Step 1: Write the failing tests** for acceptance: each of the four rules; `an_equal_revision_changes_nothing` (its `data` and `seq` stay as they were); `a_rejection_carries_the_head_and_the_common_version`; versions as above; `a_deletion_built_on_an_old_revision_is_rejected`; `an_edit_built_on_the_deletion_brings_the_note_back`; a wrong generation, a wrong key id and a `legacy` account each get `vault_changed`; an unknown kind `settings` round-trips; an account at an enforced quota can push a `gone` item and nothing else (507).
- [ ] **Step 2: Write the failing tests** for reading: paging in commit order with `hasMore`; a page ends at 16 MiB; an unusable cursor restarts; `gone` items are sent; other accounts' items never are; `an_old_version_id_can_be_fetched`, with `<uuid>:5` percent-encoded and not, and an id holding `/` encoded as `%2F`; another device gets the live event and the sender doesn't.
- [ ] **Step 3: Run** `SQLX_OFFLINE=true cargo test --test sealed_sync_tests`. Expected: FAIL with 404.
- [ ] **Step 4: Implement.** `missingBlobs` lists ids named by accepted, live items that have no row in `blobs`. The push route's body limit is `max_payload_size`.
- [ ] **Step 5: Run.** Expected: PASS.
- [ ] **Step 6: Commit** `feat(server): push and pull sealed items`

### Task 4: Files

**Files:**
- Create: `server/src/db/blobs.rs`, `server/src/api/v2/blobs.rs`
- Modify: `server/src/app.rs`, `server/src/db/items.rs`
- Test: `server/tests/sealed_blob_tests.rs`

**Interfaces:**
- Consumes: `VaultRepository::require`, `ItemRepository::put`.
- Produces: `PUT /api/v2/blobs/{id}?generation=&keyId=`, body `application/octet-stream` → 201, or 200 if already held; `GET` of the same → the bytes, `application/octet-stream`, `Cache-Control: no-store`, or 404. `BlobRepository::put(conn, user_id, generation, id, &[u8], now) -> Result<bool, sqlx::Error>`, true when new. `BlobRepository::refresh_references(conn, user_id, generation)`, which adds and removes rows of `unused_blobs` and never updates `blobs`.

A file nothing names yet starts with a row in `unused_blobs`, `since` its arrival. A link from any item that isn't `gone`, versions included, removes the row. A row that stays keeps its `since`, except that uploading a held, unused file again renews it, so that a retry can't lose the file to housekeeping.

- [ ] **Step 1: Write the failing tests**: exact bytes back, for the 256 byte values; a second `PUT` with other bytes gets 200 and leaves the first; under 29 bytes gets 400; over the account's limit gets 413; over quota gets 507; wrong generation gets `vault_changed`; another account's file gets 404; `a_late_file_tells_the_other_devices`: every live item that already names it, versions included, gets a new `seq`, so that a device that found the file missing hears of it, and a move in progress notices.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.** Checks that need no body come first. **Run.** Expected: PASS.
- [ ] **Step 4: Commit** `feat(server): store sealed files as they are`

### Task 5: Preparing a move

**Files:**
- Create: `server/src/api/v2/moves.rs`, `server/src/db/moves.rs`
- Modify: `server/src/app.rs`
- Test: `server/tests/sealed_move_tests.rs`

**Interfaces:**
- Consumes: `ItemRepository::put`, `BlobRepository::put`, `validate_item`.
- Produces:

| Route | Body → reply |
|---|---|
| `POST /api/v2/vault/next` | `{ takeOver?: bool }` → 201 `{ moveId, generation }` |
| `GET /api/v2/vault/next?after=` | → `{ moveId, generation, items: [{kind, id, rev}], blobs: [id], after }` for the device that holds it, otherwise 404. At most 2,000 entries a page, items by kind and id, then files by id. `after` is null on the last page; otherwise the client sends it back as it is |
| `DELETE /api/v2/vault/next?moveId=` | → 204; the copy goes |
| `PUT /api/v2/vault/next/items` | `{ moveId, items }` → 204, replacing any already there |
| `PUT /api/v2/vault/next/blobs/{id}?moveId=` | bytes → 201 or 200 |

- `MoveRepository::hold(conn, user_id, client_id, move_id) -> AppResult<i64>`: the generation being prepared, with `active_at` refreshed; `move_lost` otherwise.

`generation` is one more than the highest the account uses: its current one (0 for `legacy`), or that of any item, link, file or mark still stored. So what an abandoned move left, sealed under another key, can never mix with a new one, however slowly it is deleted. Copies are deleted in batches of 500 rows (of 20 files), each its own transaction, which first checks that the generation is neither the current one nor held by a move. While a move exists, a first key is refused with `move_in_progress`; storing one first deletes, in the same transaction, any rows left at its generation, so that nothing sealed under a lost key comes alive. A move whose device was removed can be taken over at once. An `empty` account gets `vault_changed`: it has nothing to move.

- [ ] **Step 1: Write the failing tests**: starting from `legacy` and from `ready`; a second device gets `move_in_progress` with the first's name; `takeOver` within 15 minutes still does; after 15 minutes (age `active_at` by SQL) it gets a new `moveId`, the old copy is gone, and the first device gets `move_lost`; the same device starting again gets its existing move back; `what_is_prepared_is_invisible`, to pull, `GET /items`, blobs and storage used; ordinary pushes still work during a move; staging isn't counted against the quota, but by itself may not pass the larger of the quota and twice what the live copy uses (507), so an account at or over its quota can still upgrade; another account's `moveId` gets `move_lost`.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement**, with the upload limit per request as in Tasks 3 and 4. **Run.** Expected: PASS.
- [ ] **Step 4: Commit** `feat(server): prepare a second copy of a vault`

### Task 6: The switch

**Files:**
- Modify: `server/src/api/v2/moves.rs`, `server/src/db/moves.rs`, `server/src/db/vaults.rs`
- Test: `server/tests/sealed_move_tests.rs`

**Interfaces:**
- Produces: `POST /api/v2/vault/next/commit` `{ moveId, keyId, wrappedKey, keyUpdatedAt, items, blobs, readUpTo }` → `{ generation, keyUpdatedAt }`, `items` and `blobs` being counts. `VaultRepository::delete_generations_below(pool, user_id, generation)`, in batches of 500 rows, each its own transaction. `VaultRepository::delete_old_copy(conn, user_id)`: the account's rows in the old tables, and its `wrapped_keys` row.

`readUpTo` is a cursor of the copy that was read: the old pull's for `legacy`, the v2 pull's otherwise. Anything in that copy with a higher sequence is `copy_changed`.

- [ ] **Step 1: Write the failing tests**:
  - `the_switch_is_all_or_nothing`: before it, pull gives the old copy; after it, the new one; the old generation and key id get `vault_changed`.
  - Each refusal (`copy_changed` for a `ready` and a `legacy` account, `copy_incomplete`, `move_lost`) leaves the account as it was and the prepared copy in place.
  - `after_copy_changed_the_rest_can_be_sent_and_committed`.
  - `a_password_changed_during_a_move_is_noticed`: the commit also carries `keyUpdatedAt`, the time of the wrapped key the device read when it started (from `wrapped_keys` for `legacy`), and gets `key_changed` if it is no longer that. The client wraps again with the new password.
  - `the_same_commit_twice_gives_the_same_answer`: with no move left, a commit whose `keyId` is the account's current one gets the current generation.
  - `a_push_racing_the_commit_is_never_lost`: run both with `tokio::join!` 20 times; afterwards the push was refused, or its item is in the new copy, or the commit said `copy_changed`.
  - `an_upgrade_keeps_the_old_copy_for_thirty_days`: `old_copy_expires_at` is set and the old rows are still there.
  - `replacing_the_key_deletes_every_earlier_copy`: items, files, the old tables and `wrapped_keys`, even inside those 30 days.
  - Every other device gets the live event.
  - `an_emptied_account_is_not_brought_back`: an account that became `empty` during the move gets `vault_changed`, and stays empty.
  - `versions_of_a_deleted_note_are_left_out`: the counts are of everything sent; once they match, versions of notes that are `gone` are dropped in the same transaction.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.** One transaction checks everything, updates `vaults`, removes the move, and, when replacing a key, deletes `wrapped_keys` and sets `old_copy_expires_at` to a fixed time long past, so that a clock put back can't keep the copy. The handler then calls `delete_generations_below`, and `delete_old_copy` when replacing a key; housekeeping finishes whatever a crash leaves, which no route can read. **Run.** Expected: PASS.
- [ ] **Step 4: Commit** `feat(server): switch a vault to its new copy in one step`

### Task 7: Old routes, deleted notes, housekeeping and counts

**Files:**
- Create: `server/src/api/old_format.rs`
- Modify: `server/src/config.rs`, `server/src/app.rs`, `server/src/api/user.rs`, `server/src/maintenance.rs`, `server/src/db/users.rs`, `server/src/api/admin/stats.rs`
- Test: `server/tests/old_format_tests.rs`, `server/tests/sealed_maintenance_tests.rs`, `server/tests/cors_tests.rs`, `server/tests/stats_and_user_api_tests.rs`

**Interfaces:**
- Produces: `Config::refuse_old_format: bool`, false, set in code and by tests but by no environment variable; plan 5 makes it true. A middleware on the old sync, attachment, note deletion and wrapped-key routes, device and session. `DELETE /api/v1/user/notes` takes an optional `atLeastGeneration` beside `currentPassword`.

| Account | `refuse_old_format` false | true |
|---|---|---|
| has a `vaults` row | 426 | 426 |
| `legacy` | as today | 426, but `POST /sync/pull`, `GET /sync/attachments/{id}` and `GET /auth/wrapped-key` work with `Jottery-Format: 2` |
| `empty`, no row | as today | 426 |

A middleware alone leaves a gap: the check passes, a commit switches the account, and the write then lands in the old tables, where nothing reads it. So every old write (push, attachment, note deletion, wrapped key, `POST /user/change-password`) also checks for a `vaults` row inside its own write transaction, and answers the same 426.

The message is `Your notes need a newer version of Jottery. Update it to keep syncing.`

- [ ] **Step 1: Write the failing tests** for the table, one for each cell and route; the header is allowed by CORS; `POST /user/change-password` with a wrapped key gets 426 for an account that has moved, and changes nothing. An old push, and an old change of password, each racing the commit of a `legacy` account: refused, or seen by the commit, never stored unseen.
- [ ] **Step 2: Write the failing tests** for deleting notes: an account that has moved loses its items, files, move, key and old copy, and becomes `empty` at the higher of its generation + 1 and `atLeastGeneration` + 1; other devices get the live event. Its old copy goes before it becomes `empty`, and its key id and `old_copy_expires_at` are cleared. A `legacy` account's move ends too, with its copy, or the commit would bring the deleted notes back: test it with an account that has a wrapped key, which therefore stays `legacy`. Otherwise a `legacy` account behaves as today while the switch is off, and becomes `empty` at 1 or more when it is on.
- [ ] **Step 3: Write the failing tests** for housekeeping, ageing rows by SQL: files unused for seven days go, checked again in the deletion's own transaction, and ones a live version names stay, as do all files of a copy held by a move; a move idle for seven days goes with its copy; an old copy goes once `old_copy_expires_at` passes; every generation goes that is neither the current one nor held by a move, above or below it; binned old notes are purged only for accounts that haven't moved, so a kept old copy isn't altered.
- [ ] **Step 4: Write the failing tests** for counts: `noteCount`, the admin list and the statistics count `note` items that aren't `gone` for an account that has moved and today's rows for one that hasn't, never both; storage, `users.storage_used_bytes` included, is the current generation's `items` and `blobs` by their counted size, with neither the prepared nor the kept copy.
- [ ] **Step 5: Run** the four test files. Expected: FAIL.
- [ ] **Step 6: Implement**, then **run** them again. Expected: PASS.
- [ ] **Step 7: Commit** `feat(server): keep old clients out of a vault that has moved`

### Task 8: Documents and the whole suite

**Files:**
- Modify: `docs/sync-protocol.md` (new section "Version 2, not yet in use"), `server/README.md`

- [ ] **Step 1: Document** every v2 route, field, limit and code above. The rest of `sync-protocol.md` stays: it describes what released clients do.
- [ ] **Step 2: Run** `cd server && SQLX_OFFLINE=true cargo test --no-fail-fast` and `cargo clippy --locked --all-targets -- -D warnings`, and `cd admin && npm test`, which reads the server's messages. Expected: all pass.
- [ ] **Step 3: Rehearse the migration** on a copy of a development database in a temporary folder: start the server on it, and check the row counts of the old tables before and after.
- [ ] **Step 4: Commit** `docs: version 2 of the sync protocol`, push, and open a pull request to `main`.
