# Sealed Sync Roadmap

**Spec:** `docs/superpowers/specs/2026-12-30-sealed-sync-design.md`. It is the authority; the plans argue from it.

The spec covers a file format, a server and three clients, so it is built from five plans. Each leaves `main` releasable, because nothing a user can reach changes until the last.

| Plan | Delivers | Needs | State |
|---|---|---|---|
| 1. Format and rules (`…-1-format.md`) | Two shared fixtures, and the code that passes them in web, iOS and the TUI. Unused | – | Written |
| 2. Server (`…-2-server.md`) | `/api/v2`, moves, housekeeping. Old routes still work | – | Written |
| 3. Client sync | Tokens at every change, and v2 push, pull and files in each client, behind a build-time switch that is off | 1, 2 | Written when 1 and 2 are merged |
| 4. Moving and joining | Upgrade, join, replace key, deleted server notes, vault health, all wording in every locale, in each client | 3 | Written when 3 is merged |
| 5. Switch on | Switches on, old routes refused, dead code removed, documents rewritten, 2.0.0 | 4 | Written when 4 is merged |

Plans 1 and 2 don't depend on each other and can be built at the same time. Plans 3 to 5 are written later on purpose: they change code that 1 and 2 have yet to shape, and guessing at it now would only have to be undone.

## What later plans must cover

So that nothing in the spec is lost between plans:

- **3:** a random token at every change, bin and restore included; the bin-only flag; unknown body fields kept; `showPreview` per device on iOS; saved-search tokens and chains; version UUIDs and colliding old keys; web's unique `noteId-version` index removed; the sync key stored under the local key and left out of the web backup's `sync_metadata`; validation of opened bodies; purges after 30 days pushed as deletions; the hostile-server suite; the two-device tests. Also `jottery-ghdk`, which the new conflict path replaces.
- **4:** interrupted and resumed moves; taking over a move; unreadable items; tokens given to unsent notes before joining; pending old deletions; uploading what the server lacks; a lower generation; an empty account; an old server; the warning on a device that never synced a legacy account; `jottery upgrade-sync` and `jottery replace-key`; each client converting an account that the others read.
- **5:** both switches; 426 for everyone; `POST /user/change-password` without a wrapped key; dashboards saying their count includes the bin; `sync-protocol.md`, `SYNC-SPEC.md`, `SECURITY.md`, `ARCHITECTURE.md`, `CLAUDE.md`, the READMEs; release notes telling operators to back up and to have disk space for a second copy; closing `wnu3`, `y2lk`, `qx44`, `4i4i`, `uy5r`, `h2kq`, `kwlc`.
