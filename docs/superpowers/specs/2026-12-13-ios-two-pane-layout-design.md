# iOS: list beside the note on wide screens, common tasks in the bar

Date: 2026-12-13. Status: approved by the owner, 2026-12-13.

## Why

On iPhone Duo's inner display the note list can never stay open while switching
between notes. The system's split view shows the list as a drawer over the note,
and hides it as soon as a note is picked, even opened flat like a book where
there is plenty of room. Making a new note is only possible from the list, and
there is no way to step to the previous or next note. The owner wants the list
beside the note, as in the web client's default view, and the common tasks
always one tap away.

iPhone Duo is not a big iPhone or a small iPad, so each kind of screen is
designed here as its own case.

## What was observed on the device (iPhone Duo, iOS 27.2.1)

From a throwaway build (`spike/duo-gutter`) with an on-screen readout:

- Inner display: 951 × 669 pt held like a book, 669 × 951 pt held upright. Both
  size classes are regular in both. The outer display is compact width.
- `NavigationSplitView` with `.balanced` style and `columnVisibility = .all`
  starts with both columns, but the system sets the visibility to `.detailOnly`
  when a note is selected. The app cannot prevent this.
- The fold is a `.division` reserved region, 40 pt thick, centred. With
  `.includeInactive` it is always reported. Without that option it is reported
  only while the device is partly folded. That tells flat from partly folded.
- Held like a book the fold runs top to bottom and the system's bar is a
  vertical column on the trailing edge (the "gutter", about 84 pt wide). Held
  upright the fold runs side to side and the bar runs along the top.
- Ordinary toolbar items are what the system puts in the vertical bar. There is
  no placement API for it. `UITraitCollection.verticalBarEdge` says which edge.

## Goals

1. On wide screens the list sits beside the note and stays while notes are
   switched. It never covers the note.
2. The list can still be hidden and shown with a toggle, as now, in every wide
   layout. Hidden, the note takes the full width; it stays hidden until shown.
3. New note, previous note and next note are always in the bar when a note pane
   is showing, in every pose and on every device.
4. Regular iPhones and iPad get a deliberate layout from the same principles.

## Non-goals

- Laying out anything across a side-to-side fold (list above, note below).
- Arrangement views, or a preview on one page and source on the other.
- Reacting to the camera's occlusion region.
- Android, web and TUI.

## Anti-goals

- A drawer that overlays the note on a wide screen.
- Controls the app draws itself in the gutter. The bar stays the system's.
- Layout decided by device idiom, `UIScreen` or interface orientation. Use size
  classes, container geometry and reserved regions only.

## Layouts

"Wide" means regular horizontal size class. Everything else is "narrow".

| Screen | Layout |
|---|---|
| Duo, book, flat | Two panes. List about a quarter of the content width (240 pt of about 867), note the rest. |
| Duo, book, partly folded (fold active, top to bottom) | Two panes, divider on the fold's centre line: list on the left page, note on the right. As `FoldLayout` does today. |
| Duo, open upright | Two panes. List 240 pt (25% would be about 165 pt, too thin to read). The fold crosses both panes and is ignored. |
| Duo closed, regular iPhones | One pane at a time, as now: list, then note, with back. |
| iPad, both orientations | Two panes. List 25%, which the rule keeps between 240 and 360 pt. |

One rule covers the wide cases, on every device: list width = 25% of the content
width, clamped to 240…360 pt (240 is today's `FoldLayout.minimumListWidth`),
unless an active top-to-bottom fold is present, in which case the divider goes
on the fold (subject to that minimum either side). "Content width" is the width
of the two-pane container itself, whatever the system leaves it beside the
gutter. The unit tests encode this rule; the two numbers can be tuned on the
device.

With the list hidden the note has the full width, including across an active
fold: the owner chose to hide it.

## The bar

- **Note pane** (wide and narrow): hide/show list (wide only), new note,
  previous, next, and the note's existing ⋯ menu. On narrow screens the system's
  back button is there as now.
- **List pane, wide**: its own tools (saved searches, inbox, sort, its ⋯ menu,
  search) are on the list pane itself, in a header, not in the system bar, so
  the gutter holds one fixed set. New note is not repeated there: it is in the
  bar.
- **List, narrow**: the system bar holds new note first, then the list's tools
  as now.
- **No note open, wide**: the note pane shows the "no note selected" state and
  the bar still has hide/show list and new note; previous and next are disabled.
- The floating `+` over the list is removed everywhere.
- **New note from the archive view** switches the list back to Notes, so the new
  note is in the list shown. In select mode, new note is disabled.
- **Room in the bar.** Where the system's bar is vertical (the Duo, either
  display: `verticalBarEdge` is not `.unspecified`) and on wide screens, all of
  the note pane's buttons are visible. On a regular iPhone the top bar has room
  for back, the title, new note and ⋯ only, so previous and next are the
  first items in the ⋯ menu there (the owner's decision).

Previous and next step through the list as shown: the current search, sort and
archive mode (`filteredNotes`). They are disabled at the ends and do not wrap.
If the open note is not in the list as shown (a search excludes it), both are
disabled. They flush the editor's unsaved edit the same way picking a note in
the list does.

Hardware keyboard: previous and next get shortcuts in `JotteryCommands`
(builder's call; ⌥⌘↑ and ⌥⌘↓ suggested), listed with the others.

## Approaches considered

1. **Keep `NavigationSplitView` and coax it** (`.balanced`, forcing visibility
   back to `.all`). Rejected: the system hides the list on selection on the Duo
   and the app can't tell that from the user's own toggle, and the list width
   can't be set to 25% reliably.
2. **Our own two-pane container on wide screens, the system's navigation stack
   on narrow ones** (chosen, by the owner). Full control of visibility and
   width. Costs: the list's toolbar has to become a pane header on wide screens,
   and the pane transition, search field and keyboard focus need doing by hand.
3. **Custom buttons drawn in the gutter.** Rejected: fights the system, and
   breaks when the bar moves to the other edge or to the top.

## Decided by the owner

- The list beside the note, never over it, on wide screens.
- The hide/show toggle stays in every wide layout.
- 25/75 when flat like a book; split on the fold when partly folded.
- New note moves into the bar; the floating `+` goes.
- List tools on the list pane.
- On a regular iPhone, previous and next live in the ⋯ menu.

## My calls (not the owner's)

- One width rule with a 240 pt floor for every device, rather than a true 25%
  (about 217 pt) on the Duo held flat, or a separate floor for iPad.
- New note from the archive switches back to Notes; disabled in select mode.

- Wide/narrow is decided by horizontal size class alone.
- The list's hidden/shown state is remembered across launches, per device.
- Previous/next don't wrap and are disabled when the note isn't in the list.
- iPad's clamp (280…360 pt).
- New strings go in all 15 iOS languages (a missing key shows the raw key).

## Left to the builder

- The container's structure (for example an `HStack` of two `NavigationStack`s,
  or one stack hosting the note with the list as a sibling), so long as each
  pane keeps standard navigation, swipe actions, search and sheets.
- Animation of hide/show, and of the divider moving as the hinge moves.
- Keeping state across fold/unfold and wide/narrow changes: selected note, an
  unsaved edit in progress, scroll position, search text, select mode.
- Where the search field goes in the list pane header.

## Build order

The custom container has not been seen on the device: the spike only tried
`NavigationSplitView`. So the first step is a second throwaway build on the
owner's Duo answering: does the vertical bar still appear when the note's
navigation stack fills only part of the window, where does its width come from,
and do five items fit in it without overflowing. If the answers break the
structure above, come back to the owner before going on.

## Verification

- Unit tests for the width rule (flat, active fold, upright, iPad sizes, too
  narrow either side) and for previous/next (ends, search, archive, note not in
  list).
- On the owner's Duo, as a Release build: all four poses, hide/show in each,
  fold and unfold with an unsaved edit.
- Simulators: a regular iPhone, an iPad in both orientations and in a narrow
  multitasking window (which is compact, so one pane).
- The demo seed (`-demo-seed`) no longer gets past the welcome screen, so the
  screenshot scripts capture nothing useful. Fix it first: it is needed for the
  checks above. Then recapture `docs/iphone-duo/screenshots` and update
  `docs/iphone-duo/README.md`.

## Separate from this

The paste crash was a Debug-only trap in Runestone; Release builds are
unaffected. The crash audit's four findings (oversized shared files, a `nan`
Retry-After, large pasted photos, duplicate import-error ids) go in their own
PR.
