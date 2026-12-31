# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

**jottery** is a privacy-focused, self-hosted scratch pad for capturing, organising and searching notes, with syntax highlighting, attachments and client-side encryption. Every client keeps its own encrypted vault and works offline; the sync server is optional and never sees plaintext notes.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) is the overview: components, encryption, sync, shared contracts, cross-client rules and the feature parity matrix. Read it before changing behaviour that more than one client shares. The detailed references are [SECURITY.md](SECURITY.md), [docs/sync-protocol.md](docs/sync-protocol.md), [docs/backup-format.md](docs/backup-format.md) and [TESTING.md](TESTING.md).

**License**: MIT

## Components and Technology

| Component | Directory | Stack |
|---|---|---|
| Web client | `src/`, `e2e/` | Svelte 5, Vite 7, TypeScript, Tailwind CSS 3, svelte-i18n, CodeMirror 6, IndexedDB through `idb`, Web Crypto. Icons are inline SVG |
| Sync server | `server/` | Rust, Axum 0.8, Tokio, SQLite through sqlx 0.9, Argon2id |
| Admin dashboard and user portal | `admin/` | One Svelte 5 SPA, served by the server at `/admin` (dashboard) and `/user` (portal) |
| TUI and CLI | `tui/` | Rust, ratatui, crossterm, SQLite through rusqlite (SQLCipher only in the macOS release), blocking `reqwest`, no async runtime of its own. Notes are edited in `$EDITOR`; there is no built-in editor |
| iOS | `ios-native/` | Swift 6, SwiftUI, GRDB (SQLite), Runestone (editor, pinned to an upstream `main` commit), iOS 17+ |
| Android (parked) | `android-native/` | Kotlin, Compose, Room. Not in active development since December 2026: don't build, test or update it unless asked. See `android-native/README.md` |
| Editor pages for iOS | `webview-bundles/` | TypeScript; `dist/` is committed. Android's copies are no longer kept in step |

Each has its own README where one exists: `server/`, `admin/`, `tui/`, `ios-native/`, `android-native/`.

## Architecture Principles

### UI/UX Guidelines

**CRITICAL: NEVER USE NATIVE BROWSER CONTROLS IN WEB APPLICATIONS**

- ❌ **NEVER** use `alert()`, `confirm()`, or `prompt()` - they block the UI thread and provide poor UX
- ❌ **NEVER** use native `<input type="file">` dialogs without custom styling
- ❌ **NEVER** use native `<select>` dropdowns without custom styling
- ✅ **ALWAYS** use inline messages, custom modals, or toast notifications
- ✅ **ALWAYS** style form controls with Tailwind/CSS to match the application design
- ✅ **ALWAYS** provide visual feedback through the UI, not through alerts

**Examples:**
- Instead of `alert('Success!')` → Show a success message in the UI or use a toast component
- Instead of `confirm('Delete?')` → Use the ConfirmModal component
- Instead of `prompt('Enter name')` → Create a custom modal with an input field

This applies to the web client and to `admin/`.

### Storage Architecture
- **Repository Pattern**: Abstract all storage logic behind repository interfaces to enable future backend changes
- **Separate Object Stores**: Notes metadata, encrypted content, encrypted attachments, user settings, encryption metadata
- **Lazy Loading**: Only decrypt and load data when needed (selected note, viewed attachment)
- **Lazy Decryption**: Decrypt content on-demand, not on app startup

### Security Design
- **Encryption Algorithm**: AES-256-GCM for all sensitive data
- **Master Key**: a random 256-bit key per vault, kept in memory only while unlocked, never stored unwrapped
- **Key Wrapping**: the master key is wrapped with a key derived from the notes password by PBKDF2-SHA256: 600,000 iterations with a random per-device salt for the local copy, 1,000,000 with the user id as salt for the copy on the server. Changing the password re-wraps; it doesn't re-encrypt
- **Session-Based**: Password required on app load, with auto-lock after inactivity (default: 15 minutes)
- **No Key Recovery**: If password is lost, data cannot be recovered
- **Encrypted Fields**: Note content, tags, attachment data and filenames, version history content, saved search names and queries
- **Unencrypted Fields**: Note ID, timestamps, flags (pinned, archived, locked, deleted), colour, syntax language, attachment size and MIME type, sync metadata
- The server is untrusted for note content: never send it plaintext, and validate everything it returns. SECURITY.md lists what it can still do

### Data Model

The types are the reference; don't copy them here:

- Web: `src/lib/types/models.ts` (`Note`, `Attachment`, `UserSettings`, `ExportData`, `DEFAULT_KEYBOARD_SHORTCUTS`)
- On the wire: [docs/sync-protocol.md](docs/sync-protocol.md#data-shapes)
- In a backup: [docs/backup-format.md](docs/backup-format.md)

Always use ISO 8601 timestamps with a timezone, and UUID v4 ids.

### Conflict Resolution

Notes carry `contentHash`, `parentHash` and `hashChain`; the server accepts a push that builds on its copy and rejects the rest with its copy and, where found, the common ancestor ([docs/sync-protocol.md](docs/sync-protocol.md#how-a-note-is-accepted)). The client then asks: web offers keep mine, keep the server's, keep both (a second note is made: from the server's version on web, from the local one on iOS) and, when the two sides' drawings differ, "Keep both drawings" (`src/lib/services/conflictService.ts`, `ConflictResolutionModal.svelte`). It has no general merge: `resolveMerge` is in the service, but nothing in the interface calls it. iOS offers the same four, the TUI the first three. Saved searches are last-write-wins on `modifiedAt`.

### Multi-User Architecture

**Authentication Hierarchy:**
```
User Account (email/password)
  ├── Device 1 (API key)
  ├── Device 2 (API key)
  └── Device N (API key)
```

**Separation of Concerns:**
- **User Registration:** Creates user account, requires admin approval
- **Device Registration:** Links device to approved user, issues API key
- **Dashboard Sessions:** The admin dashboard and the user portal each sign in with email and account password and get a session of their own
- **Sync Operations:** Device-level authentication with API keys

**Security Model:**
- User passwords: Argon2id hashed (memory=19456, time=2, parallelism=1)
- API keys: 32-byte random, SHA-256 hashed
- Session tokens: 32 random bytes as 64 hex characters, SHA-256 hashed (`server/src/utils/crypto.rs`)
- Sessions last 1 day by default (`SESSION_EXPIRY_DAYS`). With `ENABLE_HSTS=true` the dashboards keep the session in an HttpOnly cookie; otherwise as a bearer token in `sessionStorage`
- All sensitive data encrypted client-side before sync

**User Isolation:**
- Notes belong to users (user_id foreign key)
- Devices belong to users (user_id foreign key)
- Sync operations filtered by user
- Admin can view metadata, not decrypted content

**Default Admin Account:**
- Email: `admin@localhost`, unless `DEFAULT_ADMIN_EMAIL` is set
- Password: `DEFAULT_ADMIN_PASSWORD` if set, otherwise a random one printed once in the server log on first start
- A generated password must be changed at first sign-in, and the dashboards show a change-password screen until it is
- An older install still on the password published in migration 003 can sign in, but can do nothing else until it changes it
- Created by migration 003, then secured on every start by `server/src/bootstrap.rs`
- Pre-approved and active

## Cross-Client Rules

Web, iOS and the TUI must agree on these (details in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#cross-client-rules)). The JSON fixtures in `docs/` are the contract, and every client's test suite runs them: change the fixture and all clients together.

- **Tags** keep the case they were typed in; two tags differing only in case are the same tag, so adding the second does nothing (single and bulk add).
- **Titles** follow `docs/note-title-fixture.json`: a `t:`/`title:` tag, else the first non-empty line with leading `#`s and `**`, `__`, `*`, `_` and backticks removed. A line that is only `![label](…)` or `[label](attachment:…)` gives its label, trimmed and unescaped but otherwise as typed (a bracket in it must be escaped, or the line is an ordinary one); an empty label moves on to the next line. Used for wiki links (case-insensitive), alphabetical sort and display.
- **Search** follows `docs/search-query-fixture.json` (see Search Syntax below).
- **Import** skips entries with `deleted: true`, offers skip, replace and merge, and defaults to skip (the TUI also has `newer`, its default). An importer that stores an attachment under a new id rewrites the note's `attachment:<id>` references; an `id` that isn't a UUID counts as absent.
- **Duplicating** a note never pins the copy.
- **Drawing conflicts** (web and iOS) follow `docs/drawing-merge-fixture.json`: "Keep both drawings" keeps the local text and page order, and applies the server's changes to drawings since the common ancestor. A page redrawn on both sides is kept twice, local first; a redrawn page wins over a deletion; with no ancestor, the server's other drawings go at the end.
- **Colour names and tag colours** travel in JSON exports and backups as `settings.colorPalette` and `settings.tagColors`; they are not synced.
- **Drawing versions** (web and iOS) follow `docs/drawing-version-fixture.json` for which pages of an old version are marked as changed. Each client compares a version with the entry shown next below it in its own list, and the two lists are ordered differently (web by version number; iOS by time, with device-only versions too), so they agree on how two versions are compared, not on which two.
- **Restore**: web replaces the vault (first run only); iOS and the TUI merge. Intended; don't change it.
- Undecided: web can't select pinned or locked notes for bulk actions; iOS and the TUI can. Don't change either without the owner.

## Design Patterns to Avoid

- **Direct DOM Manipulation**: Makes sync harder and breaks reactive patterns
- **Timestamps Without Timezone**: Always use ISO 8601 with timezone
- **Tightly Coupled Storage**: Abstract behind repository pattern
- **Inline Base64 for Large Files**: Use reference-based blob storage
- **Absolute Paths**: Use relative paths from project root

## Performance Optimizations

- **Virtual Scrolling**: Use virtualized list for note list (render visible items only)
- **Search**: a scan of the decrypted notes in memory (`src/lib/services/searchService.ts`); there is no search index or search library
- **Database Indices**: Index on `modifiedAt`, `deleted`, `pinned`, compound index on `deleted + modifiedAt`
- **In-Memory Cache**: Cache recently accessed decrypted notes (clear on lock)
- **Lazy Load Attachments**: Only load when viewed, not on app start

## Search Syntax

`docs/search-query-fixture.json` is the definition; this is a summary.

```
# Tags and text (case-insensitive)
#tagname                   - Notes with a tag containing this text
#tag1 #tag2                - Both (AND)
#tag1 | #tag2              - Either (OR); groups may mix tags and text
dog                        - Contains "dog", anywhere, inside words too
"exact phrase"             - Exact phrase
-cat  -"phrase"  -#tag     - Exclude
dog*  *dog  *dog*          - Word starts with, ends with, contains

# Modifiers (filters: ANDed wherever they appear, never part of a | group)
has:attachment
created:>2024-01-01   created:<2024-06-30   created:2024-01-01..2024-06-30
modified:>2024-01-01
words:>100   words:<50   words:50..200
color:red   colour:red      - Note colour or a tag with that colour; two color: terms are ORed
color:red note / color:red tag   - Note colour only / tag colour only
category:Work               - By category name: one word, or quoted: category:"Work Stuff"
archived  archived:true     - Archived notes only (otherwise they are left out)
archived:false              - Non-archived only
```

Only the whole tokens `archived`, `archived:true` and `archived:false`, outside quotes, are the archive modifier; `archive`, `#archive`, `-archive` and quoted text are ordinary terms.

## UI Architecture

```
┌─────────────────────────────────────────────────┐
│  [Search Bar]  [+ New]  [Sort ▼]  [☰ Settings] │
├──────────────┬──────────────────────────────────┤
│              │                                   │
│  Note List   │      Editor Pane                 │
│              │                                   │
│  □ Note 1    │  [Tags: #tag1 #tag2]             │
│  ★ Note 2    │                                   │
│  □ Note 3    │  Content here...                 │
│              │                                   │
│              │                                   │
│              │                                   │
│              │  [Attachments: file.png]         │
│              │                                   │
│              │  Created: 2025-01-01 14:30       │
│              │  Modified: 2025-01-02 09:15      │
└──────────────┴──────────────────────────────────┘
```

### Key Components
1. **SearchBar** - Input with search syntax support and result count
2. **NoteList** - Virtualized list for performance with multi-select support
3. **NoteListItem** - Preview with auto-generated title, tags, date, selection checkbox
4. **EditorPane** - CodeMirror 6 editor with syntax highlighting
5. **TagInput** - Tag editor with autocomplete
6. **AttachmentList** - File attachments with preview/download
7. **SettingsModal** - Application configuration
8. **RecycleBin** - View for soft-deleted notes
9. **BulkOperationsToolbar** - Fixed bottom toolbar for bulk operations on selected notes

## Keyboard Shortcuts

### Web (defaults, remappable in Settings; `DEFAULT_KEYBOARD_SHORTCUTS` in `src/lib/types/models.ts`)
- `Ctrl/Cmd + K` - Focus search
- `Alt + N` - New note
- `Alt + L` - Lock application
- `Ctrl/Cmd + ,` - Settings
- `Alt + /` - Show keyboard shortcuts
- `Ctrl/Cmd + Shift + R` - Recycle bin
- `↑/↓` or `J/K` - Navigate notes; `Enter` - Open; `Delete` - Delete; `P` - Pin/unpin
- `Alt + C` copy note, `Alt + H` version history, `Alt + I` note info, `Ctrl/Cmd + D` duplicate, `Ctrl/Cmd + E` export
- `Ctrl/Cmd + F` - Find and replace in the note
- `Esc` - Close note

Notes save automatically; there is no save shortcut.

### Multi-Select (Web)
- `Ctrl/Cmd + Click` - Toggle note selection
- `Shift + Click` - Select range from last selected
- `Ctrl/Cmd + A` - Select all filtered notes
- `Esc` - Clear selection

### TUI

Keys are fixed; the help screen (`?`, `tui/src/ui/rendering/help.rs`) is the reference. Note list: `j`/`k` to move, `p` pin. Multi-select:
- `Space` - Toggle current note selection
- `Shift + V` - Select range from last selected
- `Ctrl + A` - Select all filtered notes
- `Esc` - Clear selection
- `t` / `T` - Add / remove tags on selected
- `C` - Set the colour of selected
- `z` - Archive selected
- `c` - Combine selected into one note
- `d` - Delete selected (with confirmation)
- `e` - Export selected to JSON

## Multi-Select & Bulk Operations

Web, iOS and the TUI support multi-select for bulk operations on notes.

### Selection Methods
- **Toggle**: Ctrl/Cmd+click (web) or Space (TUI)
- **Range**: Shift+click (web) or Shift+V (TUI)
- **Select All**: Ctrl/Cmd+A selects all filtered notes
- **Clear**: Escape clears the selection

### Bulk Operations
When notes are selected, a toolbar appears with these actions:
- **Add Tags** / **Remove Tags**
- **Colour**, **Archive**, **Combine**
- **Export**: Download selected notes as JSON file
- **Delete**: Move selected notes to recycle bin (with confirmation)
- **Select All**: Link to select all currently filtered notes

### Search Result Count
When searching, the UI displays `matches/total` (e.g., "87/456") to show how many notes match the current search.

## Import/Export Format

Two formats; don't confuse them:

- **JSON export** (`version: "1.0"`, plaintext): `{ version, exportDate, notes, settings?, skipped? }`. Each note has `id`, `createdAt`, `modifiedAt`, `content`, `tags`, `attachments` (optional `id`, `filename`, `mimeType`, base64 `data`), `pinned`, and optionally `archived`, `locked`, `wordWrap`, `syntaxLanguage`, `showPreview`, `color`. The TUI also writes recycle-bin notes with `deleted: true` and `deletedAt`, which the web, iOS and TUI importers skip. `settings` holds `colorPalette` and `tagColors`. The README has an example; `ExportData` in `src/lib/types/models.ts` is the reference.
- **Encrypted backup** (`.jottery-backup`, version 3.0): see [docs/backup-format.md](docs/backup-format.md).

## Internationalization

- Default language: English (en-GB)
- **IMPORTANT**: Always use British English spelling and grammar in all documentation, code comments, and user-facing text (e.g., "organise" not "organize", "customisable" not "customizable", "colour" not "color")
- Use translation keys: `t('note.create')`
- No hardcoded strings in components
- Translation files: `src/locales/` (web, 15 languages), `admin/src/locales/` (15), `tui/locales/` (14, no en-US), and the String Catalogs in `ios-native/Jottery/Jottery/` (15). A new string goes into every file of its component
- Use Intl API for date/time and number formatting

## Security Considerations

- **CSP Headers**: Implement Content Security Policy
- **No Third-Party Tracking**: Zero analytics or tracking
- **Local-First**: All operations work offline
- **XSS Prevention**: Sanitize all user input, especially in editor
- **No Key Recovery**: Users must understand data is unrecoverable without password

## Testing

Every component has its own suite; [TESTING.md](TESTING.md) has the commands and what CI runs. Run the server's tests with `SQLX_OFFLINE=true`. Tests must not sleep or depend on the wall clock.

- **Unit Tests**: Encryption/decryption, search query parsing, conflict resolution, data validation
- **Integration Tests**: IndexedDB operations, import/export, sync process, encryption round-trips
- **E2E Tests**: User workflows (Playwright, Chromium in CI)
- **Shared fixtures**: `docs/search-query-fixture.json` and `docs/note-title-fixture.json` are run by every client's suite. So are the four of sealed sync, which isn't switched on: `docs/sealed-item-fixture.json` (the format; written by `node scripts/sealed-item-fixture.mjs`, never by hand), `docs/sealed-body-fixture.json`, `docs/sealed-chain-fixture.json` and `docs/sync-rules-fixture.json`. `docs/drawing-note-fixture.json` (the page lines of a Drawing note) and `docs/drawing-merge-fixture.json` ("Keep both drawings" in a conflict) are run by web and iOS, as is `docs/drawing-version-fixture.json` (the changed pages of an old version). `docs/ink-fixture/` (drawing files, described in `docs/ink-format.md`) is run by web and iOS. `docs/sealed-item-fixture.json` (the sealed sync format; written by `node scripts/sealed-item-fixture.mjs`, never edited by hand), `docs/sync-rules-fixture.json` (what a client does with a pulled item), `docs/sealed-body-fixture.json` (the fields of a sealed note, version, search or deletion, and what is refused) and `docs/sealed-chain-fixture.json` (what a change does to a revision chain, and what becomes of a pulled version) are run by web, iOS and the TUI; no released client uses any of them yet

## Git Workflow and Commit Practices

**CRITICAL: NEVER LOSE WORK - COMMIT EARLY AND OFTEN**

### Mandatory Commit Rules

1. **Commit After Each Logical Change**
   - ✅ Fixed a bug? Commit immediately.
   - ✅ Added a feature? Commit immediately.
   - ✅ Updated translation strings? Commit immediately.
   - ✅ Modified multiple related files? Commit them together as one logical unit.

2. **NEVER Use `git reset --hard` on Uncommitted Work**
   - ❌ **FORBIDDEN**: `git reset --hard` destroys uncommitted changes permanently
   - ✅ Use `git reset --soft` or `git reset --mixed` to preserve working directory
   - ✅ Use `git stash` to temporarily save uncommitted work
   - ✅ Always commit work before any destructive git operations

3. **Before Switching Branches**
   - ✅ **ALWAYS** commit all work on current branch first
   - ✅ Or use `git stash` to save uncommitted changes
   - ❌ **NEVER** switch branches with uncommitted changes unless they're trivial

4. **Commit Message Guidelines**
   - Use clear, descriptive commit messages
   - Format: `<type>: <description>` (e.g., "fix: decrypt notes before adding to store")
   - Include context and rationale when needed
   - Add attribution footer for AI-assisted commits

5. **Incremental Development Pattern**
   ```bash
   # Bad: Make 10 changes, then try to commit everything
   # Risk: Lose all work if something goes wrong

   # Good: Make change, commit, repeat
   git add <files>
   git commit -m "feat: add translation keys to PdfViewer component"

   # Make next change
   git add <files>
   git commit -m "feat: add translation keys to VersionHistoryModal"

   # Continue iterating...
   ```

6. **Safety Checks Before Destructive Operations**
   ```bash
   # Before git reset --hard, git clean, or other destructive commands:
   git status                    # Check for uncommitted changes
   git stash                     # Save changes if needed
   # Then proceed with destructive operation
   ```

7. **Work-in-Progress Commits Are OK**
   - ✅ Commit unfinished work with "WIP: " prefix
   - ✅ Better to have WIP commits than lose work
   - ✅ Can squash or amend commits later during cleanup

### Recovery from Lost Work

If work is accidentally lost:
1. Check `git reflog` for recent HEAD positions
2. Check `git stash list` for stashed changes
3. Check editor auto-save/backup files
4. Redo the work (last resort)

### Example Workflow for Multi-File Feature

```bash
# Working on i18n feature affecting multiple files

# Step 1: Update translation file
# Edit: src/locales/en-GB.json
git add src/locales/en-GB.json
git commit -m "i18n: add PDF viewer translation keys"

# Step 2: Update first component
# Edit: src/lib/components/PdfViewer.svelte
git add src/lib/components/PdfViewer.svelte
git commit -m "i18n: translate PdfViewer component"

# Step 3: Update second component
# Edit: src/lib/components/VersionHistoryModal.svelte
git add src/lib/components/VersionHistoryModal.svelte
git commit -m "i18n: translate VersionHistoryModal component"

# Continue for each logical unit...
# Each commit is a checkpoint you can return to
```

### Branch Management

**IMPORTANT: Always use feature branches for development. Never commit directly to main.**

- **main**: Production-ready code, always deployable. Only receives merged PRs.
- **feature/***: Feature branches for all development work
- **fix/***: Bug fix branches
- **refactor/***: Refactoring branches

**Workflow:**
1. Create feature branch: `git checkout -b feature/my-feature`
2. Commit frequently to your branch
3. Push branch and open PR to main
4. CI runs automatically on PRs
5. Merge after review/CI passes
6. Delete feature branch after merge

**CI Triggers:**
- PRs to main → CI runs (validates before merge)
- Direct pushes to main → only CodeQL runs (they should not happen)
- Tags (`v*`) → `build-multiarch.yml` runs every suite, then publishes
- Manual trigger available via GitHub Actions UI
- `test.yml`, `repo-checks.yml` and CodeQL run on every PR. The admin, server, TUI, iOS, webview-bundles, Docker and audit workflows only run on PRs that touch their paths (TESTING.md lists them). The Android workflow runs only when started by hand

**Remember: Commits are cheap. Lost work is expensive. When in doubt, commit.**

### Beads: the issue manifest travels with your branch

`.beads/issues.jsonl` on the checked-out branch is the one copy of the issue
tracker. There is no sync branch and no daemon (`.beads/config.yaml` has no
`sync-branch` and sets `no-daemon: true`).

- **Committing** runs the pre-commit hook, which exports the database to
  `.beads/issues.jsonl` and stages it. Issue changes ride along with your
  commits and reach `main` through the PR, like any other file.
- **Switching branches or pulling** runs the post-checkout / post-merge hooks,
  which import that branch's manifest. Import only adds and updates: an issue
  missing from the branch you switch to stays in the database, and comes back
  into the manifest with your next commit.
- **Never run a bare `bd sync` on `main`.** Without a sync branch it commits the
  manifest straight to `main` and pushes it. On `main`, use
  `bd sync --flush-only`, and make issue changes on a feature branch.
- If a bd command stops with "Database out of sync with JSONL", run
  `bd sync --import-only`.

**Don't reintroduce a sync branch.** Until November 2026 the repo used
`sync-branch: beads-sync` with the bd daemon while also committing the manifest
on `main`. Whenever `.beads/issues.jsonl` changed (checkout, pull, commit), the
daemon pulled `beads-sync`, copied its JSONL over the working copy and
re-imported it. `beads-sync` had not been synced since 2026-08-17, so every git
operation pruned all issues created since then from the working manifest, and
the file watcher retriggered itself every few seconds (`daemon.log` reached
33 MB). Before that, `bd sync`'s git-history backfill tombstoned issues absent
from the checked-out branch's manifest (five lost on 2026-07-25). Two copies of
the manifest drift apart; keep one.

Nor set the sync branch to `main`: `bd sync` commits through a temporary
worktree and fails with `fatal: 'main' is already used by worktree`. The
database keeps its own `sync.branch` setting, used when `config.yaml` has none:
`bd config get sync.branch` should say "not set" (clear it with
`bd config unset sync.branch`). `bd sync` can rewrite `.beads/config.yaml` and
strip its comments, so notes like this belong here. The old `beads-sync` branch
is no longer used. Tracked in `jottery-anyy`.

To recover a tombstoned issue: delete its line from `.beads/deletions.jsonl`,
re-import it (`git show <ref>:.beads/issues.jsonl | bd import`), then commit
the manifest.
