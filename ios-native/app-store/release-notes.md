# App Store release notes — Jottery for iOS

Version-controlled copy for App Store Connect's **What's New in This Version**
field, so wording survives between submissions instead of being retyped.

## How the field behaves

- **First submission:** the field is not shown to users. App Store Connect may
  still accept text; it appears only once there is a previous version to compare
  against. Put the selling points in the app *description*, not here.
- **Updates:** shown on the product page and in the Updates tab. Apple rejects
  placeholder text such as "bug fixes and performance improvements" on its own
  (Guideline 2.3.12) — say what actually changed.

## Style

- Lead with what a user notices, not the internal cause.
- British English, matching the app's source language (`en-GB`). The app itself
  is translated into 15 languages, but this text is written in `en-GB` only.
- No version number in the body; App Store Connect shows it already.
- Skip anything invisible to users — refactors, test coverage, CI.

---

## Unreleased

Not yet submitted: the app has not been through App Store review in any
version, so the first submission will be whatever ships next, and the "What's
New" field is not shown for it. The project still says 1.3.1 (build 10301);
the version to submit under has not been chosen. iOS-visible changes since
1.3.1, for the description and for a later "since" summary:

```text
• Translated into 15 languages: English (UK and US), German, Greek, Spanish,
  French, Italian, Japanese, Korean, Dutch, Polish, Portuguese, Russian,
  Turkish and Simplified Chinese.
• The list beside the note on iPad and other wide screens, with a draggable
  divider.
• Links between notes, read-only notes, and copy, share and print for a note.
• Restore an encrypted backup when setting up, see when the last backup was
  made, and get a reminder to make one.
• A Vault Health screen that finds and repairs missing attachments.
• Browse tags with counts; tag colours and category names.
• Rename, edit and reorder saved searches; search suggestions.
• A formatting bar and quick commands in the editor; hardware keyboard
  shortcuts.
• Several attachments at once, by picker, drop or paste, with thumbnails.
• Pin, duplicate, colour, archive and delete from a note's row; Combine in the
  bulk actions.
• Create a sync account from the app, and an Account screen.
```

## 1.3.1 — 2026-11-04

Not submitted. iOS-visible changes over 1.3.0:

```text
• On iPhone Duo, the list and the note sit either side of the fold.
• Every password field has a show-password toggle.
• A vault can be merged into a sync account that uses a different key.
```

## 1.3.0 — 2026-09-05 and 1.2.5 — 2026-09-04

Not submitted. iOS-visible changes over 1.2.4:

```text
• The app switcher shows a cover instead of your notes.
• When an action on a note fails, the app says so.
• Large syncs over a poor connection keep their progress instead of starting
  again.
```

## 1.2.4 — 2026-08-02

Was to be the first App Store submission, which did not happen. No
iOS-visible changes over 1.2.3 (the version bump aligned the estate for a
web-only change).

## 1.2.3 — 2026-08-01

```text
• Sync now repairs missing attachments automatically: if an attachment
  previously failed to reach your server, your device re-sends it on the next
  sync, and attachments the server cannot supply no longer hold up syncing.
```

## 1.2.2 — 2026-08-01

No iOS-visible changes (vault health tooling for the web client, plus server
support it relies on). Nothing to paste.

## 1.2.1 — 2026-08-01

No iOS-visible changes (web fixes and dependency security updates). Nothing to
paste.

## 1.2.0 — 2026-07-25

```text
• You can now delete your sync account from the app, under Settings → Sync.
• Disconnecting sync now unlinks the device from your server, instead of only
  clearing it locally.
• Fixed a crash when a mistyped sync server address was entered during setup.
• Sync server addresses are now checked as you enter them, with a clear
  explanation when one cannot be used.
• Syncing over an unencrypted connection to a server on the internet is no
  longer permitted. Servers on your own network are unaffected.
• Added Privacy Policy and Support links, and the correct app version, to
  Settings.
```

### Note on the HTTPS change

The fifth bullet is a genuine behaviour change, not a fix: anyone syncing to a
public hostname over plain `http://` must switch that server to `https://`.
Servers reached by IP address, single-word hostname, or `.local` are unaffected,
which covers the self-hosted-on-a-LAN case. It is called out explicitly so the
change is not a surprise, and the app now explains the problem in-app when an
older stored address stops working.

Deliberately omitted, being invisible to users: the release-logging removal, the
privacy manifests, the renamed Settings section, the retired English (US) option
(untranslated and identical in practice), and the internal endpoint-validation
refactor.

## Checklist per submission

- [ ] Bump `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION`.
- [ ] Move the "Unreleased" block to a new dated section below, and start a
      fresh "Unreleased".
- [ ] Confirm every bullet is user-visible in the build being submitted.
- [ ] Paste into App Store Connect → the version → **What's New in This
      Version**.

## Released

Nothing has shipped to the App Store yet. 1.2.4 above is the pending first
submission — the "What's New" field is not shown to users on a first release,
so this file's text becomes relevant from the next update onward.
