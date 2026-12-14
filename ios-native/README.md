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
| `../webview-bundles/` | Source of the Markdown preview, calc and outliner pages the app shows in web views |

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
versions in `Package.resolved`; Runestone stays at 0.5.2 on purpose. Add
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

Why Release: Runestone 0.5.2 stops the app on purpose in Debug builds when it is
asked about text it hasn't laid out yet (`RedBlackTree.node(containingLocation:)`),
and pasting and dictation both ask. Release builds return nothing there and carry
on. A Debug build on a device therefore stops the first time you paste into a
note. See also the note in the root `TESTING.md`.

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

## The web-view pages

The Markdown preview, the calc editor and the outliner are single HTML files built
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
