# Testing

Each component has its own suite. This page says how to run each one, what it covers and what CI runs. The counts are approximate, as measured in December 2026; they grow with every change, so treat them as a sense of scale.

Before you start: Node from `.nvmrc` (24), and rustup, which installs the compiler pinned in `server/rust-toolchain.toml` and `tui/rust-toolchain.toml` the first time you run `cargo` there.

## The suites

| Component | Command | Tests (Dec 2026) | CI workflow |
|---|---|---|---|
| Web client, unit and integration | `npm run test:run` | about 6,380 | `test.yml` |
| Web client, end to end | `npm run test:e2e` | about 380 | `test.yml` |
| Admin dashboard and user portal | `cd admin && npm test` | about 280 | `admin-tests.yml` |
| Sync server | `cd server && SQLX_OFFLINE=true cargo test --no-fail-fast` | about 880 | `server-tests.yml` |
| TUI | `cd tui && cargo test --no-fail-fast` | about 1,850 | `tui-tests.yml` |
| iOS | `xcodebuild test`, see below | about 2,530 | `ios-tests.yml` |
| Android (parked) | `cd android-native && ./gradlew :app:testDebugUnitTest` | | `android-tests.yml`, by hand only |
| iOS and Android editor bundles | `cd webview-bundles && npm run typecheck && npm run check:dist` | | `webview-bundles.yml` |

### Web client

```bash
npm ci
npm run test:run          # once; `npm test` watches
npm run test:coverage     # the same, with coverage and its thresholds
npm run check             # svelte-check and TypeScript
npm test -- src/lib/services/crypto.test.ts   # one file
```

The unit tests run in Vitest with happy-dom. Repository tests use real IndexedDB operations through fake-indexeddb, and real encryption. The version browser's components have tests too (`VersionHistoryModal.test.ts`, `VersionPagesView.test.ts`): they mount them with Svelte's own `mount`, which `vitest.config.ts` makes possible by giving the tests Svelte's browser build, and put a stub in place of the ink canvas, as happy-dom has none. The other components are covered by the end-to-end suite only.

**Coverage.** `vitest.config.ts` sets thresholds over every `src/**/*.ts` file: statements 72%, branches 68%, functions 71%, lines 72%. These are what the suite reached in December 2026, rounded down, so that coverage can't fall; raise them as it rises. `npm run test:coverage` fails below them. CI runs `npm run test:run`, not the coverage run, so the thresholds are only enforced when someone runs it.

**End to end.** Playwright, in `e2e/`:

```bash
cd admin && npm ci && cd ..      # the suite starts the dashboard's dev server too
npx playwright install chromium
npm run test:e2e                 # Chromium only, unless FULL_MATRIX=1
npx playwright test e2e/smoke.spec.ts
npx playwright test --headed
```

The suite starts the web client's dev server on 5173 and the dashboard's on 5174 itself (move them with `E2E_WEB_PORT` and `E2E_ADMIN_PORT`). It needs no sync server: the specs that sync mock the server's responses. CI runs Chromium only, split over six jobs (`--shard`); set `FULL_MATRIX=1` locally to add Firefox and WebKit.

`e2e/sealed-sync.spec.ts` is the exception: it upgrades an account, joins it from a second browser, replaces its key and empties it against a real sync server, which it starts itself on a free port with a database of its own. It also covers the wiring that no unit test reaches: connecting and deleting the server's notes in the settings, and the lock. It is skipped unless `E2E_SYNC_SERVER` names the server's binary. CI runs it in a job of its own, which builds the server:

```bash
(cd server && SQLX_OFFLINE=true cargo build)
E2E_SYNC_SERVER=server/target/debug/jottery-server npx playwright test e2e/sealed-sync.spec.ts
```

`drawing.spec.ts` draws with the mouse and checks what is stored (ids, strokes, history), not pixels.

**Known limitation.** fake-indexeddb can't query an index on a boolean, so one test in `noteRepository.test.ts` (`getNotesNeedingSync()`) is skipped. Real IndexedDB works.

### Admin dashboard and user portal

See [admin/README.md](admin/README.md#checks): `npm test`, `npm run check` and `npm run build`, in `admin/`. One test reads `server/src` to check that every server message the dashboards translate is still sent, so a change to a server error message can fail it.

### Sync server

```bash
cd server
SQLX_OFFLINE=true cargo test --no-fail-fast
```

`SQLX_OFFLINE=true` makes the `sqlx` query macros check against the committed `.sqlx` cache, as CI and the Docker build do, instead of a database named by `DATABASE_URL` in a local `.env`. The tests build their own databases from the migrations. If you change a query, regenerate the cache as [server/README.md](server/README.md) describes.

### TUI

```bash
cd tui
cargo test --no-fail-fast
cargo test --no-fail-fast --no-default-features --features sqlite   # the Windows release's features
```

The suite has unit tests in `src/`, and `tests/` for the CLI, integration, locales and untranslated interface strings. The SQLCipher build (`--features sqlcipher-vendored`) is what the macOS release uses.

### iOS

See [ios-native/README.md](ios-native/README.md). From `ios-native/Jottery`:

```bash
xcodebuild test -project Jottery.xcodeproj -scheme Jottery \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  -disableAutomaticPackageResolution
```

It needs Xcode 27.1 or later.

**iOS on a real device:** build `-configuration Release`. Runestone, the editor
library, stops the app on purpose in Debug builds when asked about text it hasn't
laid out yet (`RedBlackTree.node(containingLocation:)`); Release builds return nil
there and carry on. With Runestone 0.5.2 pasting and dictation both triggered it.
With the upstream commit the app uses now, neither did when tried on an iPhone Duo
in December 2026, but the stop is still in Runestone's code.

### Editor bundles (`webview-bundles`)

The Markdown preview, calc and outliner pages that iOS and Android show in web views, and the drawing page that only iOS has, are built from `webview-bundles/` into `webview-bundles/dist`, which is committed. `npm run check:dist` fails if the committed files aren't what the lock file builds; after changing anything there, run `npm run build` and commit `dist`. Android has older copies in `android-native/app/src/main/assets/`; that client is parked, so they are no longer updated or checked.

## Sealed sync

[Sealed sync](docs/ARCHITECTURE.md#two-ways-to-sync) isn't switched on, so these tests are the only thing that runs it. They sync against a server made for the tests, which follows [docs/sync-protocol.md](docs/sync-protocol.md#version-2-not-yet-in-use), and need no real one. All of them are part of the ordinary suites. Two kinds are worth knowing:

- **A hostile server.** The test server lies in one way at a time, always to the same vault: it swaps items, goes back in time, leaves things out, answers a push with nonsense, sends pages without end, changes a byte. After each, nothing of the user's may be lost, nothing may be sent that nobody wrote, and the sync must have ended and named what it couldn't verify. Then the server turns honest, and both sides have to agree again.
- **Random devices.** Two or three devices of one account do anything the app offers, with syncs that lose their connection, are cut off, or have somebody at work in the middle. In the end all must hold the same and no text may be lost, but for what the test names and counts, such as a text that was typed over, one that was only on a device that got lost, one that wasn't saved when the app was closed, or some old versions of a note that was deleted and came back. Each run comes from a number, its **seed**; one that fails prints what was done, in order. Every run of the suite takes the same seeds, which the table names.

| | Hostile server | Random devices |
|---|---|---|
| Web | `src/lib/services/sealedSync.hostile.test.ts`, 138 tests | `src/lib/services/sealedSync.devices.test.ts`, seeds 201 to 205 of each of its four kinds, and in CI 201 to 400 in a job of its own. Run some hundreds of others after a change to sync |
| iOS | `JotteryTests/SealedSyncHostileTests.swift`, 18 tests, most with a table of cases | `JotteryTests/SealedSyncDevicesTests.swift`, seeds 1 to 8 of each of its four kinds, and in CI 1 to 200 in a job of its own. Run some hundreds of others after a change to sync |
| TUI | `tui/src/sealed_sync_tests/hostile/`, 15 tests, most with a table of cases | `tui/src/sealed_sync_tests/random/`, seeds 0 to 4 of each of its four kinds, and in CI 0 to 199 in a job of its own. Run some hundreds of others after a change to sync |

To run other seeds, or more of them, after a change to sync:

```bash
# Web: 5,000 seeds from 1001 on
SEEDS=5000 FROM=1001 npx vitest run sealedSync.devices

# iOS, from ios-native/Jottery: seeds 1001 to 6000
TEST_RUNNER_RANDOM_SEEDS=1001-6000 xcodebuild test -project Jottery.xcodeproj -scheme Jottery \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  -disableAutomaticPackageResolution -only-testing:JotteryTests/SealedSyncDevicesTests

# iOS: the same with TEST_RUNNER_RANDOM_SEEDS=1-200 is what CI runs. With TEST_RUNNER_RANDOM_LIFE=
# as well, only one kind: sealed (from the start), moved (from version 1, by a device that isn't among
# these), upgraded (from version 1, by one of these) or replaced (sealed, and one of these replaces its key)

# TUI, from tui/: seeds 1001 to 6000. The end isn't included
RANDOM_SEEDS=1001-6001 cargo test --bin jottery random_seeds -- --nocapture

# The same of another kind: an account from version 1, one that the devices move themselves, or both
RANDOM_JOINING=1 RANDOM_MOVING=1 RANDOM_SEEDS=1001-6001 cargo test --bin jottery random_seeds -- --nocapture

# TUI: what CI runs, 200 of each kind
SEEDS=200 cargo test --bin jottery agree_in_the_end
```

All three also print how often each thing was done. Web's and iOS's variables also work for two smaller random suites, web's `sealedLongChains` and iOS's `SealedSyncRandomTests`.

## Shared fixtures

The contracts in `docs/` keep the clients in agreement, and each suite that runs one reads it from there rather than from a copy:

- `docs/search-query-fixture.json`: search queries and the notes each should find. Run by `src/lib/services/searchService.query.test.ts`, `tui/src/search.rs`, `JotteryTests/SearchQueryFixtureTests.swift` and Android's `SearchFixtureTest.kt`.
- `docs/note-title-fixture.json`: how a note's title is worked out. Run by `src/lib/utils/noteTitle.fixture.test.ts`, `tui/src/models/virtual_tags.rs` and `JotteryTests/NoteTitleFixtureTests.swift`.
- `docs/drawing-note-fixture.json`: the page lines of a Drawing note, and what a change to a page does to the text. Run by `src/lib/utils/drawingNote.fixture.test.ts` and `JotteryTests/DrawingNoteFixtureTests.swift`. The TUI shows a Drawing note as text, so it doesn't run it.
- `docs/drawing-merge-fixture.json`: "Keep both drawings" in a conflict: the merged text, the attachments it keeps, which ids count as drawings, and when the choice is offered. Run by `src/lib/utils/drawingMerge.fixture.test.ts` and `JotteryTests/DrawingMergeFixtureTests.swift`. The TUI doesn't offer the choice.
- `docs/drawing-version-fixture.json`: which pages of an old version of a Drawing note are marked as changed, and the counts of changed and removed pages. Run by `src/lib/utils/versionPages.test.ts` and `JotteryTests/VersionPagesFixtureTests.swift`. The TUI shows a version as text, so it doesn't run it.
- `docs/sealed-item-fixture.json`: the sealed sync format: keys, sealed items and files, revision ids, wrapped sync keys, and what must be refused. Run by `src/lib/services/sealedFormat.test.ts`, `tui/src/crypto/sealed.rs` and `JotteryTests/SealedItemFixtureTests.swift`. `node scripts/sealed-item-fixture.mjs` writes it, so never edit it by hand. `node scripts/sealed-item-fixture.mjs --check` fails if the committed file differs, and the web suite runs that too (`src/test/sealedItemFixture.test.ts`). No released client uses the format yet.
- `docs/sync-rules-fixture.json`: what a client does with one pulled item, given what the device holds. Run by `src/lib/services/pullRules.test.ts`, `tui/src/pull_rules.rs` and `JotteryTests/PullRulesFixtureTests.swift`, and again through each client's real store by `src/lib/services/sealedRules.test.ts`, `tui/src/sealed_sync_tests/rules.rs` and `JotteryTests/SealedSyncPullTests.swift`. It is edited by hand. No released client uses the rules yet.
- `docs/sealed-body-fixture.json`: the JSON inside a sealed item: every field with its default, bodies that every client reads and what they are read as, bodies that are refused, and bodies that a client may not write. `docs/sealed-chain-fixture.json`: repairing, extending and settling a revision chain, and what becomes of a pulled version. Both are run by `src/test/sealedClientFixtures.test.ts`, `tui/src/sealed_fixtures.rs` and `JotteryTests/SealedClientFixtureTests.swift`, and are edited by hand. A field of a case that a client's test doesn't know fails that test. No released client uses the rules yet.
- `docs/sealed-convert-fixture.json`: what each item of version 1 becomes when its account moves to sealed sync, compared as exact bytes, and which items can't be converted. Run by `src/lib/services/sealedConvert.test.ts`, `tui/src/sealed_convert.rs` and `JotteryTests/SealedConvertFixtureTests.swift`. `docs/sealed-join-fixture.json`: joining a sealed account with notes from before, and what a device finds the account to be. Run by `src/lib/services/sealedJoinRules.test.ts`, `tui/src/sealed_join_rules.rs` and `JotteryTests/SealedJoinFixtureTests.swift`. Both are edited by hand, and a field that a client's test doesn't know fails that test. No released client uses them yet.
- `docs/backup-format.md`: real backups from the other clients are in `src/test/fixtures/` and restored by `backupService.crossclient.test.ts`; iOS reads the TUI's (`tui/tests/fixtures/`) and Android's (`android-native/app/src/test/resources/backup/`) in its own tests.
- `docs/ink-fixture/`: drawing files and what each must be read as; [docs/ink-format.md](docs/ink-format.md) describes the format. Run by `ink/src/fixture.test.ts`, `src/lib/utils/inkCodec.test.ts` and, through the drawing page iOS ships, `InkFixtureTests.swift`.

A change to any `docs/*-fixture.json` triggers the TUI and iOS workflows. One to `docs/ink-fixture/`, or to the backups of the TUI and Android, triggers the iOS one. The web workflow runs on every pull request. Android is parked and its tests run only by hand, so it no longer follows the fixtures.

## Continuous integration

All workflows are in `.github/workflows/` and can be started by hand.

| Workflow | Runs on pull requests to `main` | What it runs |
|---|---|---|
| `test.yml` | every one | web unit tests; 200 random lives of each kind ([sealed sync](#sealed-sync)); end-to-end tests (Chromium, in six jobs, and a seventh against a real sync server); a production build, checked and smoke-tested; type check |
| `repo-checks.yml` | every one | no tracked databases, secrets or large files; settings documentation matches the code; one Rust compiler and one Node version across the tests and the image; the image's entrypoint script |
| `codeql.yml` | every one, plus pushes to `main`, `v*` tags and weekly | CodeQL |
| `rust-caches.yml` | none: pushes to `main` that change the Rust dependencies, and twice a week | The TUI and server workflows, to save the compiled dependencies that pull requests start from. Pull requests don't save any |
| `admin-tests.yml` | `admin/**`, `server/src/**`, `.nvmrc` | dashboard tests, type check, production build |
| `server-tests.yml` | `server/**` | `cargo test`; clippy with warnings as errors (pull requests and `main` only) |
| `tui-tests.yml` | `tui/**`, the fixtures, `scripts/smoke-test-tui.sh` | `cargo test` on Linux (default features, and the Windows release's) and macOS (SQLCipher); 200 random lives of each kind ([sealed sync](#sealed-sync)); a Windows build and smoke test; clippy with warnings as errors (pull requests and `main` only) |
| `ios-tests.yml` | `ios-native/**`, `webview-bundles/**`, `ink/**`, the fixtures, the TUI's and Android's backups | `xcodebuild test` on the simulator, in four jobs (the workflow lists the suites of three of them, the fourth runs all others), one test at a time in each (`-parallel-testing-enabled NO`: the runner can't launch that many web pages at once); 200 random lives of each kind ([sealed sync](#sealed-sync)); an unsigned Release build |
| `codeql-swift.yml` | none: started by hand | CodeQL for Swift |
| `android-tests.yml` | nothing: started by hand only, as Android is parked | unit tests; a minified release build |
| `webview-bundles.yml` | `webview-bundles/**`, `ink/**`, `.nvmrc` | type check; committed `dist` matches the lock file |
| `docker-check.yml` | the Dockerfile, Caddyfile, compose file, and the build inputs of the web client, dashboard and server | builds the image without pushing. For amd64 it starts it several ways: plain, with an upgraded data volume, with an admin allow-list, and with a read-only root and dropped capabilities. For arm64 and arm/v7 it starts it under emulation and makes a few requests |
| `dependency-audit.yml` | lock files and `audit.toml` | `cargo audit`, and `npm audit` (high and above) over every lock file. Weekly as well, with a check of the build tools pinned in the Dockerfile and workflows; a failed weekly run opens or updates one issue |

Each workflow has its own `paths` list; the table gives the main entries.

**Releases.** A `v*` tag starts `build-multiarch.yml`, which calls every suite above and publishes nothing unless they all pass. Started by hand, it is a rehearsal: it also runs `docker-check.yml` and builds the image for amd64, arm64 and arm/v7, but publishes nothing. See [VERSIONING.md](VERSIONING.md).

## Manual testing

Step-by-step guides for what the suites can't reach, such as sync between two devices, are in [docs/manual-testing/](docs/manual-testing/README.md).
