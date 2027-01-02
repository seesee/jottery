# Jottery for iOS

A native SwiftUI client for iPhone and iPad. It keeps its own encrypted vault on the
device, syncs with a Jottery server when you connect one, and reads the same JSON
exports and encrypted backups as the web client and the TUI.

- Minimum iOS: 17.0
- Needs Xcode 27.1 or later (the iPhone Duo layout calls iOS 27.1 APIs that older
  SDKs can't compile)
- Swift 6 with complete strict concurrency
- Packages: GRDB (SQLite) and Runestone (the code editor), resolved from
  `Jottery.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved`

## Layout

| Path | What it is |
| --- | --- |
| `Jottery/Jottery.xcodeproj` | The project: app, share extension and tests, one scheme (`Jottery`) |
| `Jottery/Jottery/` | The app. `Localizable.xcstrings` and `InfoPlist.xcstrings` hold every string in 15 languages |
| `Jottery/JotteryShare/` | The share extension, which stages shared text and files for the app |
| `Jottery/Shared/` | Code built into both the app and the extension |
| `Jottery/JotteryTests/` | Unit tests (Swift Testing), hosted in the app |
| `app-store/` | The App Store listing, review notes and release notes |
| `../webview-bundles/` | Source of the Markdown preview, calc, outliner and drawing pages the app shows in web views |

The groups in the project are synchronised with the file system: a new Swift file
added under `Jottery/Jottery/` or `Jottery/JotteryTests/` is built without editing
the project file.

## Build and test

Open `Jottery/Jottery.xcodeproj` in Xcode and run the `Jottery` scheme, or from
`ios-native/Jottery`:

```sh
xcodebuild test \
  -project Jottery.xcodeproj \
  -scheme Jottery \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  -disableAutomaticPackageResolution
```

This is what CI runs (`.github/workflows/ios-tests.yml`), on pull requests that
touch `ios-native/`. `-disableAutomaticPackageResolution` keeps the packages at the
versions in `Package.resolved`. Runestone is pinned to one commit of its `main`
branch in the project file (see "Runestone" below). Add
`-only-testing:JotteryTests/<Suite>` to run one suite.

If Xcode is set to a custom build location, every project shares one set of
intermediates. Pass `OBJROOT=` and `SYMROOT=` pointing somewhere of your own to keep
a command-line build apart from Xcode's.

Tests must not sleep or wait on the clock: poll for the condition a fixed number of
times (`JotteryTests/TestWaiting.swift`).

## Run on a device

Build the **Release** configuration for a phone or tablet:

```sh
xcodebuild build \
  -project Jottery.xcodeproj \
  -scheme Jottery \
  -configuration Release \
  -destination 'generic/platform=iOS' \
  -allowProvisioningUpdates
```

then install the built `Jottery.app` with Xcode's Devices window or
`xcrun devicectl device install app`.

Why Release: Runestone stops the app on purpose in Debug builds when it is asked
about text it hasn't laid out yet (`RedBlackTree.node(containingLocation:)`), and
Release builds return nothing there and carry on. With Runestone 0.5.2 a Debug
build stopped the first time you pasted or dictated into a note. With the commit
used now, neither did when tried on an iPhone Duo in December 2026, but the stop
is still in Runestone's code, and Runestone is much faster in Release. See also
the note in the root `TESTING.md`.

### Runestone

The editor is [Runestone](https://github.com/simonbs/Runestone). Its newest
release, 0.5.2 (March 2026), has the Debug stop described above, and upstream has
made several hundred changes since without a release. So the project file pins one
commit of its `main` branch (`kind = revision` in `project.pbxproj`), and
`Package.resolved` records the same commit. That version carries tree-sitter
itself, so tree-sitter is no longer a separate package.

To move to a newer commit, change the revision in the project file, run
`xcodebuild -resolvePackageDependencies`, run the tests, and try pasting and
dictating in a Debug build on a device. Go back to a version requirement when
upstream releases one.

The text view is made before the note's text is put into it. Until it has been,
`RunestoneEditorView` keeps it read-only and writes nothing back to the note
(`Coordinator.hasLoadedText`), so that nothing typed in that moment can replace
the note.

Signing uses automatic provisioning. The first device build needs an Apple account
signed in to Xcode, so that the app group is registered for your team.

## Building from a fork

Change these to your own before building for a device:

- The team: `DEVELOPMENT_TEAM` in the project's build settings (Signing &
  Capabilities in Xcode).
- The bundle identifiers: `com.jottery.ios` (app), `com.jottery.ios.JotteryShare`
  (extension) and `com.jottery.ios.tests` (tests). The extension's must stay a child
  of the app's.
- The app group `group.com.jottery.ios`, in three places that must agree:
  `Jottery.entitlements`, `JotteryShare.entitlements` and
  `Shared/SharedInboxStore.swift` (`appGroupIdentifier`).

The simulator needs none of this.

## Sealed sync

[Sealed sync](../docs/ARCHITECTURE.md#two-ways-to-sync) is off by default on a server, and the apps
have it from 1.9.0. A device that syncs asks the server once at each unlock, and as the settings
open, how its account is kept (`GET /v2/vault`, and a server without version 2 how many notes it
has). Where sealed sync is off, nothing comes of the answer: no screen shows anything new.

| Path | What it is |
| --- | --- |
| `Services/Sealed*.swift` | The sync itself, joining an account and moving one |
| `ViewModels/SyncedAccount*.swift` | What the account needs of the person, and what an answer starts |
| `ViewModels/AccountCards.swift` | Which cards the note list and the settings show for that |
| `Views/Account/` | The cards and dialogues. All their texts are in `Extensions/Strings+AccountSync.swift` |

A move or a joining asks iOS for background time when the app is left. When that runs out it
stops at a safe point, and goes on by itself once the app is open again. So does one that lost
its connection meanwhile. If the app was locked or closed, it goes on at the next unlock with the
password, and after Face ID a card offers that.

The tests sync against a server of their own. Some live through random lives of two or three devices,
of which CI runs more in a job of its own: [TESTING.md](../TESTING.md#sealed-sync) says how to run
others.

## The web-view pages

The Markdown preview, the calc editor, the outliner and the drawing canvas are single HTML files built
from `webview-bundles/` and shipped as they are in `webview-bundles/dist/`: Xcode
copies them into the app, it does not build them. After changing anything in
`webview-bundles/` (its sources or its `package-lock.json`), rebuild and commit
`dist`:

```sh
cd webview-bundles
npm ci
npm run build        # writes dist/ and stamps each page's Content-Security-Policy
npm run check:dist   # fails if dist/ is not what the sources build
git add dist
```

`draw.html` is the canvas for a drawing in a Markdown note and for the pages of a Drawing
note. The app opens it over the whole screen (`Views/Drawing/`), `DrawingSession` speaks
with it, and `OpenDrawing` decides where a saved drawing goes. A lock, or going to the
background, first asks the page for what is on it.

A Drawing note shows its pages (`DrawingNoteView`) in place of a text editor.
`DrawingPages` follows the note's page lines, which `DrawingNoteText` reads and writes,
and makes every change to them. On the canvas, going to another page saves the one
before it first. The page refuses to open another while it has strokes that aren't
stored (`busy` in `webview-bundles/src/bridge.ts`), so none can end up on the wrong one.

When two devices changed the drawings of one note, the conflict screen
(`ConflictResolutionView`) also offers "Keep both drawings". `DrawingMerge` works out the
merged note by the rules in `docs/drawing-merge-fixture.json`, which the web client
follows too and `DrawingMergeFixtureTests` runs.

The version browser (`VersionHistoryView`) opens a version in `VersionDetailView`, which
loads and decrypts its own content from the record it is given and shares none of it with
the list (an entry used to open blank). A Drawing version shows its pages
(`VersionPagesView`), with the changed ones marked by the rules in
`docs/drawing-version-fixture.json`, and a tapped page opens in Quick Look. A Markdown
version shows its preview (`VersionMarkdownView`), where external links still open. Both
use the version's own files: `VersionPictures` fetches those that the device lacks, and
they stay on it. A Preview/Text switch keeps the text within reach.

A double tap on the Pencil, or a squeeze, switches to the eraser, and from an eraser back
to the tool that was in the hand (`UIPencilInteraction` on the web view, then
`bridge.switchTool`). It follows the choice in Settings > Apple Pencil: "Off" does
nothing, "Switch Between Current Tool and Last Used" goes to the tool before, and the
palette choices switch to the eraser, because the canvas has no palette of its own to
show. A shortcut is run by the system, and the tool stays. The eraser is the one used
last, and a stroke that is being drawn keeps its tool. All of it goes with the tools to
the next page of a Drawing note.

Not there yet: Print and Share give a Drawing note's text rather than its pages.

`DrawingSnapshots` writes pictures of the canvas and the pages to a folder,
and is skipped unless you name one:

```sh
TEST_RUNNER_INK_SHOTS=/some/folder xcodebuild test … -only-testing:JotteryTests/DrawingSnapshots
```

The build stamps a hash of each page's script into its Content-Security-Policy, so a
rebuilt page carries a new policy. The Android app keeps its own copies of these
files (`android-native/app/src/main/assets/`), which have to be recopied when `dist`
changes.

## Strings

Every user-facing string is in `Jottery/Jottery/Localizable.xcstrings` (or
`InfoPlist.xcstrings` for the system's own prompts and the home-screen quick
actions, and `JotteryShare/Localizable.xcstrings` for the extension), in all 15
languages: de, el, en-GB, en-US, es, fr, it, ja, ko, nl, pl, pt, ru, tr, zh-Hans.
Code reads them through the accessors in `Jottery/Jottery/Extensions/Strings*.swift`.
A language that lacks a key shows the raw key rather than falling back to English,
and `LocalisationCatalogTests` checks the compiled tables for that.
