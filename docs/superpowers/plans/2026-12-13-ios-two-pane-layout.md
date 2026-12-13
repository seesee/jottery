# iOS Two-Pane Layout Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On wide screens the note list sits beside the note and stays while notes are switched; new, previous and next note are always in the bar.

**Architecture:** `MainView` chooses by horizontal size class. Narrow keeps a system navigation stack (list, then note). Wide uses our own `TwoPaneView`: the list pane and a `NavigationStack` holding the note, side by side, with the width from one pure rule in `PaneLayout`. Toolbar items stay ordinary SwiftUI toolbar items, which the system places in iPhone Duo's vertical bar.

**Tech Stack:** Swift 6, SwiftUI (iOS 27.2 SDK, Xcode 27.1+), Swift Testing/XCTest in `JotteryTests`.

**Spec:** `docs/superpowers/specs/2026-12-13-ios-two-pane-layout-design.md`

## Global Constraints

- Layout decisions use size classes, container geometry and reserved regions only. No device idiom, `UIScreen` or interface orientation.
- The app draws nothing in the gutter itself; the bar is the system's.
- List width rule: 25% of the container's width, clamped to 240…360 pt; with an active top-to-bottom fold the divider goes on the fold's centre line, if both sides are at least 240 pt.
- British English in comments, docs and en-GB strings. Every new string key goes in all 15 languages of `ios-native/Jottery/Jottery/Localizable.xcstrings` (a missing key shows the raw key) with an accessor in `Extensions/Strings.swift`.
- Tests must not depend on the wall clock or today's date, and must poll by attempt count, not sleep.
- Feature branch `feature/two-pane-layout`; commit after each task; commits end with the attribution line in force for the session.
- Test command (from `ios-native/Jottery`): `xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests/<Suite>`, with separate `OBJROOT`/`SYMROOT` on this machine.
- Device builds are `-configuration Release` (Runestone traps in Debug).

## Review Focus

1. Fold or unfold (wide ↔ narrow) with an unsaved edit in the editor: the edit must survive and be saved. Test in Task 5 (manual, on device) and Task 3 (state lives in `AppState`, not the container).
2. The open note is deleted, archived or filtered out while the list is hidden: previous/next disable, and the note pane falls back to "no note selected" rather than showing a stale note. Test in Task 2.
3. iPad narrow multitasking window (compact width on a wide device): one pane, and returning to full width restores two panes with the same selection. Checked in Task 6.
4. Select mode in the list pane on wide screens: the bulk toolbar and Done must still be reachable now that the list's tools are in a pane header. Checked in Task 4.
5. Hinge moving between flat and partly folded: the divider moves between 240 pt and the fold without losing scroll position or the keyboard. Checked in Task 5 on device.

---

### Task 1: Make the demo seed work again

The demo seed (`-demo-seed`, `DemoSeedService.runIfRequested`, called at `App/JotteryApp.swift:116`) stays on the welcome screen. Likely cause: since #156 the database opens on a background queue (`AppState.initialise()`, `isDatabaseReady`), and the seed runs before it is ready. Confirm before fixing.

**Files:**
- Modify: `ios-native/Jottery/Jottery/Services/DemoSeedService.swift`, `ios-native/Jottery/Jottery/App/JotteryApp.swift`
- Test: `ios-native/Jottery/JotteryTests/DemoSeedConfigTests.swift` (or a new `DemoSeedRunTests.swift`)

- [ ] **Step 1:** Reproduce: `./demo-generation/ios/capture-duo.sh --pose closed` and confirm `raw/iphone-duo-closed/01-list.png` shows the welcome screen. Find the cause with logging; write it down in the commit message.
- [ ] **Step 2:** Write a failing test that seeds against an `AppState` whose database becomes ready only after the seed is requested, and asserts the app ends unlocked with the demo notes loaded.
- [ ] **Step 3:** Fix at the cause (the seed waits for `isDatabaseReady`), run the test, then rerun the capture script and look at `01-list.png` and `02-editor.png`.
- [ ] **Step 4:** Commit: `fix(ios): demo seed waits for the database`.

### Task 2: Pure logic — pane width and previous/next

**Files:**
- Create: `ios-native/Jottery/Jottery/App/PaneLayout.swift`
- Modify: `ios-native/Jottery/Jottery/App/FoldLayout.swift` (add the active-fold query), `ios-native/Jottery/Jottery/ViewModels/AppState+List.swift`
- Test: `ios-native/Jottery/JotteryTests/PaneLayoutTests.swift`, `ios-native/Jottery/JotteryTests/NoteSteppingTests.swift`

**Interfaces (produces):**
- `enum PaneLayout { static let minimumListWidth: CGFloat = 240; static let maximumListWidth: CGFloat = 360; static func listWidth(containerWidth: CGFloat, activeFold: CGRect?) -> CGFloat }`
- `FoldLayout.activeVerticalFold(in proxy: GeometryProxy) -> CGRect?` — as `verticalFold(in:)` but without `.includeInactive`.
- `extension AppState { func adjacentNoteId(_ offset: Int) -> String?; func openAdjacentNote(_ offset: Int) }` — `openAdjacentNote` flushes the editor's edit with `saveEditorEdits(toNotes:)` and does nothing if that fails.
- `extension AppState { func createNoteFromBar() }` — leaves archive view (`showArchive = false`) first, then `createNote()`, reporting failure with `reportError`.

- [ ] **Step 1: Failing tests for `listWidth`** with these exact cases:
  - 867, no fold → 240 (25% is 216.75, floored)
  - 669, no fold → 240
  - 1194, no fold → 298.5
  - 1366, no fold → 341.5
  - 2000, no fold → 360
  - 867, fold `(455.5, 0, 40, 669)` → 476 (the fold's `midX`, rounded)
  - 500, fold `(240, 0, 40, 600)` → 260 (the fold's `midX`; both sides are at least 240)
  - 400, fold `(180, 0, 40, 600)` → falls back to the clamp (240), since the right side would be under 240
- [ ] **Step 2: Failing tests for stepping**, on an `AppState` with `filteredNotes` = [a, b, c]: selected b → previous a, next c; selected a → previous nil; selected c → next nil; no selection → both nil; selected note not in `filteredNotes` → both nil; `openAdjacentNote(1)` from b selects c; `createNoteFromBar()` with `showArchive == true` ends with `showArchive == false` and the new note selected.
- [ ] **Step 3:** Run both suites; expect compile failures.
- [ ] **Step 4:** Implement. Run; expect PASS. Also run `FoldLayoutTests`.
- [ ] **Step 5:** Commit: `feat(ios): pane width rule and previous/next note`.

### Task 3: Device spike of the container (throwaway, then decide)

The spec's build order: nobody has seen the gutter with a custom container.

**Files:** a scratch branch off this one; nothing from it is kept.

- [ ] **Step 1:** Minimal `HStack { NoteListView…; Divider(); NavigationStack { detail } }` in `MainView` for regular width, with five toolbar items on the detail (toggle, new, previous, next, ⋯) and the yellow readout from `spike/duo-gutter` (cherry-pick `SpikeReadout`).
- [ ] **Step 2:** Release build to the owner's Duo (`/private/tmp/claude-501/s/263578452930/scratchpad/duo-build.sh Release`). Ask the owner for screenshots: book flat, book partly folded, upright, closed.
- [ ] **Step 3:** Record the answers in the spec under "What was observed": does the vertical bar appear; whose width it takes; do five items fit; where the list pane's own navigation bar (if any) goes.
- [ ] **Step 4:** If the bar misbehaves (missing, overflowing, or claimed by the list pane), stop and take it to the owner. Otherwise go on.

### Task 4: `TwoPaneView` and the bars

**Files:**
- Create: `ios-native/Jottery/Jottery/App/TwoPaneView.swift` (container: geometry, width, divider, hide/show), `ios-native/Jottery/Jottery/Views/NoteBarItems.swift` (the note pane's toolbar content), `ios-native/Jottery/Jottery/Views/NoteListHeader.swift` (the list pane's tools on wide screens)
- Modify: `App/JotteryApp.swift` (`MainView`: narrow → `NavigationStack`, wide → `TwoPaneView`; remove `NavigationSplitView`, `FoldAlignedColumn`, `columnVisibility`), `Views/NoteListView.swift` (remove the floating `+`; take `placement: ListToolsPlacement` — `.systemBar` or `.paneHeader`), `Views/NoteEditorView.swift` (use `NoteBarItems`), `App/JotteryCommands.swift` (previous/next shortcuts ⌥⌘↑ / ⌥⌘↓), `Extensions/Strings.swift`, `Localizable.xcstrings`, `ViewModels/AppState+Settings.swift` (persisted `listPaneHidden: Bool`)
- Test: `ios-native/Jottery/JotteryTests/KeyboardCommandTests.swift` (the new shortcuts are in the listed set and unique), a strings test if one exists for key coverage, `JotteryTests/ListPaneSettingTests.swift`

**Interfaces:**
- Consumes: `PaneLayout.listWidth`, `FoldLayout.activeVerticalFold`, `AppState.openAdjacentNote`, `adjacentNoteId`, `createNoteFromBar`.
- Produces: `struct TwoPaneView: View` (no parameters; reads `AppState`), `struct NoteBarItems: ToolbarContent { let showsListToggle: Bool; let stepsInMenu: Bool }`, `AppState.listPaneHidden`.

Behaviour to build, from the spec's "The bar":
- Note pane bar: list toggle (wide only), new note, previous, next, then the existing ⋯ menu. With no note open: toggle and new note only, previous/next disabled.
- `stepsInMenu` is true when the width is narrow and the bar is not vertical (`verticalBarEdge == .unspecified`): previous and next are then the first two items of the ⋯ menu instead of bar buttons.
- Wide: the list's tools (saved searches, inbox, sort, its ⋯ menu) and search are in `NoteListHeader` on the pane; no new-note button there. Narrow: system bar with new note first.
- New note is disabled in select mode. `listRevealRequests` shows the list pane when hidden (wide) or pops to the list (narrow), as today.
- `listPaneHidden` persists (same store as the other settings) and survives relaunch.
- New string keys: `editor.previousNote`, `editor.nextNote`, `noteList.hideList`, `noteList.showList`.

- [ ] **Step 1:** Failing tests: shortcut set; `listPaneHidden` round-trips through settings; every new key exists in all 15 languages.
- [ ] **Step 2:** Implement `NoteBarItems` and the narrow path; run the app on the iPhone 17 simulator with the demo seed and screenshot list and note.
- [ ] **Step 3:** Implement `TwoPaneView` and `NoteListHeader`; screenshot on an iPad simulator, both orientations, list shown and hidden, select mode active (Review Focus 4).
- [ ] **Step 4:** Run the whole `JotteryTests` suite. Expect PASS.
- [ ] **Step 5:** Commit in logical pieces (strings; bar items; container).

### Task 5: On the owner's Duo

- [ ] **Step 1:** Release build to the device.
- [ ] **Step 2:** Owner checks, with screenshots: book flat (list about a quarter), partly folded (split on the fold), upright, closed; hide/show in each wide pose; ▲/▼ at the ends and during a search; new note from the archive; fold and unfold with an unsaved edit (Review Focus 1); hinge moving while typing (Review Focus 5).
- [ ] **Step 3:** Fix what they find; tune the two clamp numbers if asked; repeat.

### Task 6: Other devices, docs, PR

**Files:** `docs/iphone-duo/README.md`, `docs/iphone-duo/screenshots/`, `demo-generation/ios/capture-duo.sh` if needed, `TESTING.md` (device builds are Release, and why).

- [ ] **Step 1:** iPad simulator in a narrow multitasking window, then back to full width (Review Focus 3); a regular iPhone in landscape.
- [ ] **Step 2:** Recapture the Duo screenshots; update the README's plan and "Not done yet".
- [ ] **Step 3:** Delete `spike/duo-gutter` locally (ask the owner for any remote delete).
- [ ] **Step 4:** Full test suite, push, open the PR. Merge only when the owner says so.

## Out of this plan

The crash audit's four fixes go in a separate branch and PR (`fix/ios-crash-hardening`).
