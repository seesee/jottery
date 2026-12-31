# Sealed Sync Roadmap

**Spec:** `docs/superpowers/specs/2026-12-30-sealed-sync-design.md`. It is the authority; the plans argue from it.

The spec covers a file format, a server and three clients, so it is built from five plans. Each leaves `main` releasable, because nothing a user can reach changes until the last.

| Plan | Delivers | Needs | State |
|---|---|---|---|
| 1. Format and rules (`…-1-format.md`) | Two shared fixtures, and the code that passes them in web, iOS and the TUI. Unused | – | Built |
| 2. Server (`…-2-server.md`) | `/api/v2`, moves, housekeeping. Old routes still work | – | Built |
| 3. Client sync (`…-3-clients.md`) | Tokens at every change, and v2 push, pull and files in each client, for a device that has joined. Nothing but tests joins one yet | 1, 2 | Built, for all three |
| 4. Moving and joining | Upgrade, join, replace key, deleted server notes, vault health, all wording in every locale, in each client. Web puts a note in the bin when a replayed or far older deletion comes | 3 | Written when 3 is merged |
| 5. Switch on | The server's setting on by default, old routes refused, dead code removed, documents rewritten, 2.0.0 | 4 | Written when 4 is merged |

Plans 1 and 2 don't depend on each other and can be built at the same time. Plans 3 to 5 are written later on purpose: they change code that 1 and 2 have yet to shape, and guessing at it now would only have to be undone.

## What later plans must cover

So that nothing in the spec is lost between plans:

- **3:** a random token at every change, bin and restore included; the bin-only flag; unknown body fields kept; `showPreview` per device on iOS; saved-search tokens and chains; version UUIDs and colliding old keys; web's unique `noteId-version` index removed; the sync key stored under the local key and left out of the web backup's `sync_metadata`; validation of opened bodies; purges after 30 days pushed as deletions; the hostile-server suite; the two-device tests. Also `jottery-ghdk`, which the new conflict path replaces. And, from building plan 1:
  - shared cases for a version whose old key collides;
  - `rev` recomputed from the opened body's `contentHash` (with its `noteId` for a version), and a mismatch refused;
  - the common ancestor the server returns checked: the right `noteId`, and its `contentHash` in both chains;
  - when each client sets and clears `deletedElsewhere`, and that `unsent` includes unsettled conflicts and notes never accepted;
  - joining gives new tokens to unsent notes and settles old deletions (steps 3 and 5) before `decidePull`;
  - a note held as deleted elsewhere since before the upgrade, which has no deletion token; `delete` on a note already in the bin does no harm;
  - `take` checks that nothing is unsent and stores in one step, and never overwrites unsaved text in the editor, since row 10 fires on every echo of a device's own push;
  - a pending deletion rejected because another deletion is the head is dropped;
  - joining on iOS and the TUI honours the backup's unsent marks;
  - the 30-day purge applies to notes held as deleted elsewhere too;
  - chains repaired before any new token is added, with `parentHash` and the server's last known hash put in where they are missing; shared cases for it;
  - from the server's limits (stage 2): at most 1,000 items in a push; a 413 for a list of revisions or files over 1 MiB; a rejection without `head`, for which the item is pushed again by itself; `missingBlobs` complete only when shorter than 1,000, and always acted on; a 200 for a file meaning that one is held under that id, not that it has the same bytes; the cursor restarted when the generation changes;
  - also from the server: a version accepted under another `rev` than its own needs a new id; versions that were skipped sent again once their note is accepted or restored; deletions pushed by themselves after a 507; an item or file over a limit held back, and tried again when it changes or once a day; a commit that answers 408 or 500 may have succeeded, and `DELETE /user/notes` mustn't simply be repeated; an occasional full pull, because after a restore of the server the sequence can pass an old cursor unnoticed;
  - an older server answers `/api/v2` with 401 `session_expired`, not 404: ask version 1 before taking a device for revoked;
  - the old `decide_pull` and `PullAction` in `tui/src/ui/operations/sync.rs` removed or renamed when the new ones are wired in.
- **4:** shared cases for new tokens on unsent notes and for settling an old deletion by date; one spelling of the date in a legacy token that a device makes, as the clients write the same time differently; interrupted and resumed moves; taking over a move; unreadable items; tokens given to unsent notes before joining; pending old deletions; uploading what the server lacks; a lower generation; an empty account; an old server; the warning on a device that never synced a legacy account; `jottery upgrade-sync` and `jottery replace-key`; each client converting an account that the others read. And, from building the server (stage 2), all described in `docs/sync-protocol.md`:
  - the record of what a move has read, saved with its cursor only once the server has taken it, and tests that stop the move at every step; files that got 404 asked for again before each commit;
  - `copy_incomplete` with `absent`, and `leftBehind` only for what can't be converted; a move stops at an unknown kind;
  - `keyUpdatedAt` in the commit, for a `legacy` account from the old wrapped-key route; `key_changed` after a password change during the move: wrap again, with a different password for an upgrade than for a replacement;
  - `GET /vault/next` read to its last page, without `after` for the first; it is a bulk request, like all of a move's;
  - with a pending key saved, the vault read before a move is started or the key discarded;
  - `sealed_sync_off`; the 401 of an older server, as in 3.
- **5:** the default of the server's `SEALED_SYNC`, which is the only switch; 426 for everyone; the growth of deletions and the overhead of a row charged to the quota; repeats in an item's `blobs` dropped before they are stored, as a million of one id holds the write lock for seconds; the nginx example's limits in `server/README.md`; `POST /user/change-password` without a wrapped key; dashboards saying their count includes the bin; `sync-protocol.md`, `SYNC-SPEC.md`, `SECURITY.md`, `ARCHITECTURE.md`, `CLAUDE.md`, the READMEs; release notes telling operators to back up and to have disk space for a second copy; closing `wnu3`, `y2lk`, `qx44`, `4i4i`, `uy5r`, `h2kq`, `kwlc`.
