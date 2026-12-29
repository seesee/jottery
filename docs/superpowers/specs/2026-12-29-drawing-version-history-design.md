# Drawings in version history: design

Date: 2026-12-29. Status: approved approach, awaiting approval of this document.

## Why

Every save of a drawing already makes a version of its note, on web and iOS, and each version records the drawing files it had. But both version browsers show a version as raw text, so a Drawing note's past reads as lines of `![Page 1](attachment:<uuid>)`. On iOS the entry opens to a blank screen. The owner wants to open the version browser and look at older versions of a drawing as pictures, and restore one.

## Goals

- A version of a Drawing note shows its pages as pictures, read-only, on web and iOS.
- A version of a Markdown note shows its preview, with its drawings and images inline.
- It is plain which pages a version changed.
- A page can be opened full size, read-only.
- A version's pictures that aren't on the device are fetched when the version is opened.
- An iOS history entry never opens blank.

## Non-goals

- History or restore of a single page. Restore stays whole-note, as it is.
- Editing from a version, or copying one page out of a version into the note.
- Any change to version records, the sync protocol, the server, or what makes a version.
- Pruning history, or freeing the storage that fetched files take.
- A diff of text versions.
- The TUI and Android.
- The known faults in history that are tracked separately: a web version whose replaced file never reached the server (`jottery-s2se`), the web "current" label (`jottery-31je`), version keys colliding across devices (`jottery-qx44`).

## Anti-goals

- Browsing must never change the note, its attachments list or its versions. Fetching a file to look at it may store that file on the device, and nothing else.
- A version must be drawn from its own attachment list, never the current note's. The same id can be absent from the note today.
- A picture that can't be had must not look like an empty page. It says what is wrong.
- The text of a version stays reachable and selectable: copying it is the only way to get text back from a version that can't be restored.

## What exists (found 2026-12-29)

- Web `NoteVersion` and iOS `NoteVersionRecord` both hold the version's content, its full attachment list and its `syntaxLanguage`. Nothing has to be added to them.
- A replaced drawing's file is kept on the device while any note or version lists it. The server keeps it while a stored version references it.
- Only restore fetches a version's missing files today: `repairAttachment` on web (`noteService.ts`), and the fetch inside `AppState.restoreVersion` on iOS.
- Web viewer: `VersionHistoryModal.svelte`, a `<pre>` of the content. Its reason label knows only `sync`; every other reason shows as "manual sync".
- iOS viewer: `VersionHistoryView.swift`. The list sets `previewContent` and `selectedVersion` together and the sheet reads `previewContent`, which nothing else in the view reads. That is the likely cause of the blank screen. Entries show raw reasons such as `pre-replace` (`jottery-2beo`). The empty state says history appears "after syncing", which is no longer true.
- Reusable on web: `drawingPages.ts` (`load` takes content and attachments; has `readOnly`), `DrawingPageThumbnail.svelte` (needs only an `Attachment`), `InkCanvasHost.svelte` (`readOnly`, zoom-only toolbar), `resolveAttachmentPreviews` (any container and attachment list; no edit button without `onEditDrawing`).
- Reusable on iOS: `DrawingNoteText.read`, `AppState.readDrawing(ref)`, `AttachmentThumbnails`, Quick Look as the read-only note uses it, `MarkdownPreviewView` (takes content and attachments; read-only with `editableDrawings` empty). `DrawingPages` and `DrawingNoteView` are tied to a stored note and can't show a version as they stand.

## Approaches

1. **Pictures in the version browser (chosen).** The existing browser shows a version as its pages or its preview. Fits both clients' present screens and reuses the thumbnails and read-only viewers. Its weakness is that a long note redrawn often gives many entries that differ by one page; marking the changed pages answers that.
2. **History per page.** A strip of one page's past pictures, restoring that page alone. Most direct for "what did this page look like", but new screens, a new kind of restore, and nothing for drawings in Markdown notes. Could be built later on the same loading code.
3. **Thumbnails beside the text.** Smallest, but still a file listing.

The owner chose 1, and accepted fetching on open and readable reason labels.

## Design

### What a version shows

A version's view has two forms, switched by a two-part control, **Preview** and **Text**:

- **Preview** is the default for a version whose `syntaxLanguage` is `drawing` or Markdown. Other versions have no control and show text, as now.
- **Text** is what both clients show today: the content, monospaced and selectable.

**A Drawing version's preview** is a grid of its pages, in the order of its text, each with its label, read by the rules of `docs/drawing-note-fixture.json`. A version with no pages says "This version has no pages". Lines that aren't pages are not shown in the preview; they are in Text.

**A Markdown version's preview** is the note's ordinary preview of the version's content, with attachments resolved from the version's list. No drawing in it offers editing, and note links and checkboxes do nothing.

**Opening a page**, by click, tap, Enter or Space: web shows it in the read-only canvas with zoom, inside the browser, with a way back to the grid. iOS shows the PNG in Quick Look, as a read-only Drawing note does. A page that isn't an ink drawing, or can't be read as one, is shown as its picture.

### Which pages changed

A page of a version is **changed** if its attachment id is not a page of the version before it (the next older one in the list), compared without regard to case. The oldest version marks nothing. A changed page carries a visible mark and the accessible name "Changed in this version". Above the grid, one line says how many pages changed and how many the version before had that this one lacks ("2 pages changed, 1 removed"); it is left out when both are zero.

"The version before" is the entry shown next below it in that client's own list. The two lists are ordered differently today (web by version number; iOS by time, and it also lists versions that exist only on the device), and neither order is changed here. So the clients agree on how two versions are compared, not on which two.

That comparison must be the same on both, so it is defined by cases in a new `docs/drawing-version-fixture.json` that web and iOS run: given two texts, which pages are marked and the two counts.

The Markdown preview marks nothing, and its pictures can't be opened full size: that is for the pages of a Drawing version only.

### Pictures that aren't on the device

Only the files a preview draws are fetched: the pages of a Drawing version, and the pictures and drawings a Markdown version's text shows with `![…](attachment:<id>)`. A version's other attachments (a PDF, a video) are not fetched, listed or offered for opening.

When a version is opened in Preview, each of those files that isn't on the device is fetched from the server, with the calls restore already uses. Until it arrives its place shows a progress indicator. Then:

- fetched: the picture, and the file stays on the device;
- not signed in to sync, or the server can't be reached: "Not on this device. Connect to the server to see it.";
- the server doesn't have it: "This drawing was never uploaded, and isn't on this device.".

Those three states are drawn in the place of a page in a Drawing version's grid. A Markdown preview keeps the states it has today for a picture that is missing, and is drawn again when a file arrives; one line above it says how many pictures couldn't be had and why, using the same two sentences. Neither preview renderer, nor the iOS preview page or its bridge, gains new states.

A failure affects only its own page. Closing the version, or switching to another, stops waiting for what hasn't arrived and shows nothing late. Each file is asked for once per opening of the browser.

A file that is on the device but can't be decrypted or read shows the existing "can't be shown" state of a page.

### Restore

Unchanged. Its button stays where it is in both clients, and works from either form.

### iOS

- The version's screen loads and decrypts its own content from the version it is given, and shows a failure to decrypt as it does now. No state is shared with the list for it.
- A new view shows a version's pages from its content and attachment list alone; `DrawingPages` and `DrawingNoteView` are not changed to carry versions.
- The empty state's description no longer mentions syncing.

### Reason labels, both clients

Each reason a version can carry gets a readable, translated label in place of the raw word:

| Reason | Label (en-GB) |
|---|---|
| `sync` | Synced |
| `manual-sync` | Saved |
| `pre-replace` | Before a drawing changed |
| `pre-overwrite` | Before being overwritten |
| `pre-restore` | Before a restore |
| `sync-conflict-resolved`, `conflict` | After a conflict was resolved |
| anything else | Saved |

Web writes `manual-sync` for every version it makes itself, whatever the cause, and that isn't changed here (it is part of what a version records). So history made on web reads "Saved", and the more exact labels appear on versions made by iOS.

(Two labels were corrected on 2026-12-29 after the web builder checked the code that writes them; `src/locales/en-GB.json` has the words both clients use.)

The builder checks each reason's meaning against the code that writes it before settling its words, and corrects this table if one is wrong.

### Words

Every new string goes into all 15 web locale files and the iOS String Catalog's 15 languages.

## Testing

- The fixture, run by both clients.
- Web: unit tests for the changed-page rule and the loading states; component tests for the modal (a Drawing version shows pages, Text still shows the text, a missing file says so, nothing is written to the note); one Playwright case that redraws a page, opens history, sees both pictures and restores the older one.
- iOS: tests that an opened entry shows its content (the blank-screen fault, failing first), that a Drawing version shows its pages from the version's own list when the note no longer has them, the loading states with a gated fetch, and the reason labels.
- Tests don't sleep or use the wall clock.

## Left to the builder

- Layout and the look of the mark, within each client's existing style and accessibility rules (web: no native controls; iOS: Dynamic Type, VoiceOver).
- Whether the web grid reuses `DrawingNoteEditor` with inert hooks or a smaller view of its own.
- How fetches are queued, and whether thumbnails for versions share the existing caches.
- Documentation: `docs/ARCHITECTURE.md` (parity matrix, cross-client rules), `CLAUDE.md` (the new fixture), `TESTING.md`, in-app help (en-GB and en-US), `ios-native/README.md`.

## Risks

- Fetched files add to local storage, and history is never pruned. Accepted for now; noted in the documentation.
- A web version can reference a file the server never had (`jottery-s2se`). It shows the "never uploaded" state on other devices. Not fixed here.
- Many versions of a many-page note mean many thumbnails. Pictures are made only for the version that is open.
