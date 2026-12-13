# Jottery on iPhone Duo

Jottery is laid out for iPhone Duo as its own kind of device: neither a big phone
nor a small tablet.

## The device, in short

iPhone Duo folds. Closed, it has an outer display (about 466 × 678 pt, status bar
down the right-hand edge). Open, it has an inner display (about 669 × 951 pt) with
a fold down the middle.

- **Size classes.** The outer display behaves like an iPhone: compact width. The
  inner display is regular in both directions, so split views show their sidebars.
  The inner display ignores supported interface orientations.
- **iOS 27.1 SDK.** Apps built with it fill both displays edge to edge, with
  toolbars and tab bars laid out vertically under the status bar. Older SDKs get a
  letterboxed window.
- **Reserved regions.** The fold and the cameras are reserved regions:
  `.division` and `.occlusion`. They're queried with
  `GeometryProxy.reservedRegions(kind:)` in SwiftUI or `UIView.reservedRegions(kind:)`
  in UIKit, on iOS 27.1 and later. When the device is partly folded, like a book,
  content across the fold is hard to read and controls on it are hard to reach.
- **Apple's checklist:**
  - Avoid `UIScreen.main`, the interface idiom and interface orientation for layout.
  - Use size classes, container geometry and standard navigation.

Sources: Apple's [Prepare for iPhone Duo](https://developer.apple.com/iphone-duo/prepare/)
page and its tech talks, and the iOS 27.2 SDK headers.

## What the device actually does

Measured on a real iPhone Duo (iOS 27.2.1), December 2026:

- The inner display is 951 × 669 pt held like a book and 669 × 951 pt held upright,
  regular in both directions either way. Held like a book the fold runs top to
  bottom and the system's bar is a column down the trailing edge (about 84 pt).
  Held upright the fold runs side to side and the bar runs along the top.
- The fold is a 40 pt `.division` region. Asked for with `.includeInactive` it is
  always reported; without, only while the device is partly folded. That is how
  the app tells flat from partly folded.
- Ordinary toolbar items are what the system puts in the vertical bar. There is no
  placement for it. `UITraitCollection.verticalBarEdge` says whether there is one.
- `NavigationSplitView` shows its sidebar as a drawer over the detail, and sets the
  visibility to detail-only when a note is picked, whatever style and visibility
  the app asks for. The list can't be kept open with it.
- The keyboard is safe area. With it up, an upright screen leaves a space wider
  than tall, so "which way is it held" has to be judged from the whole size
  (`PaneLayout.wholeSize`).

## How Jottery lays out

Design: `docs/superpowers/specs/2026-12-13-ios-two-pane-layout-design.md`.

- **Closed (outer display), and any narrow screen:** the list, then the note.
- **Open, either way round, and iPad:** the list beside the note (`TwoPaneView`),
  never over it. It stays while notes are switched, and can be hidden and shown.
  - Flat: the list takes a quarter of the width, between 240 and 360 pt
    (`PaneLayout`). The divider can be dragged wider.
  - Partly folded like a book: the divider goes on the fold (`FoldLayout`), so
    neither pane spans it.
  - The dragged width and whether the list is hidden are each remembered
    separately for the screen held like a book and held upright.
- **The bar:** new note, previous and next are always there beside a note. Down
  the side (closed, and like a book) the note's menu leads them; along the top it
  trails. On a phone without a vertical bar, previous and next are in the menu.

All of it was checked on the device, including folding and unfolding with an
unsaved edit, and moving the hinge with the keyboard up.

## Screenshots

`screenshots/closed/` holds the outer display. `screenshots/open/` holds the inner
display, once captured (it hasn't been: see below). To recapture both:

```bash
./demo-generation/ios/capture-duo.sh --pose both
```

The open pose can't be set from the command line. The script waits until you open
the iPhone Duo in Device Hub (`DeviceHub.app` inside Xcode), then captures the inner
display automatically. Turning a display's power off with `simctl io screenConfig`
does *not* open the device. It leaves that display asleep until the simulator is
rebooted.

## Not done yet

- **Screenshots of the open poses.** They need the device opening by hand in Device
  Hub while the script waits.
- **A fold running side to side** (held upright, partly folded like a laptop). The
  panes ignore it and both span it.
- **Arrangement views** (`ArrangementView`), for example a note's preview on one
  page and its source on the other.
- **Reacting to the occlusion region** (the inner camera), only relevant while it's
  active.
