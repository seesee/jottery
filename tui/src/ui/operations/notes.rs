//! Note management operations (CRUD, versions, trash)

use anyhow::{Context, Result};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    crypto::EncryptedData,
    models::{add_tag, same_tag, Note, SyntaxLanguage},
    repository::{atomically, attachment::AttachmentRepository, History, NoteRepository, NoteVersionRepository},
};

use super::sync::NoteAsOpened;
use super::super::app::App;
use super::super::state::{AppState, InputMode, ViewMode};

/// Load notes from database, preserving current selection via persisted ID
///
/// Archived notes come too. The list shows one group or the other, and sync needs
/// to know about both.
pub fn load_notes(app: &mut App) -> Result<()> {
    if let (Some(db), Some(key)) = (&app.db, &app.key) {
        let repo = NoteRepository::new(db.connection());
        let list = repo.list_not_deleted(key)?;
        app.notes = list.notes;
        app.notes_loaded();

        // A count that grew is news, but not more than where a text went. It stays on the list's title.
        if list.unreadable > app.unreadable_notes {
            app.error.get_or_insert_with(|| t!("note.unreadable", count = list.unreadable).to_string());
        }
        app.unreadable_notes = list.unreadable;

        // Refresh caches
        app.refresh_all_tags_cache();
        app.invalidate_filter_cache();

        app.keep_selection_on_note();
    }
    Ok(())
}

/// Reload whichever list is showing: the bin holds different notes from the rest.
pub fn load_current_view(app: &mut App) -> Result<()> {
    if matches!(app.view_mode, ViewMode::RecycleBin) {
        load_deleted_notes(app)?;
        app.notes_loaded();
        app.keep_selection_on_note();
        return Ok(());
    }
    load_notes(app)
}

/// Change a note in the list and store it. The list has the change only once it's stored, or
/// a retry could find nothing left to change.
pub fn change_listed(
    app: &mut App,
    note_id: &str,
    history: History,
    change: impl FnOnce(&mut Note) -> Result<()>,
) -> Result<()> {
    let db = app.db.as_ref().context("Database not available")?;
    let key = app.key.as_ref().context("Key not available")?;
    let note = app.notes.iter_mut()
        .find(|note| note.id == note_id)
        .context("Note not found in memory")?;

    *note = NoteRepository::new(db.connection()).change(note, key, history, change)?;
    Ok(())
}

/// Save current note
///
/// An existing note saves whatever the buffer holds, empty included: clearing a note is
/// an edit like any other, and leaves a version behind. A new note with nothing in it
/// isn't a note.
///
/// A text that its note can't take any more, as that has gone or been locked or archived since it
/// was opened, goes into a new one, and the user is told.
pub fn save_note(app: &mut App) -> Result<()> {
    let result = write_open_note(app);
    app.save_failed = result.is_err();
    result
}

/// What was typed in an open note, encrypted with the vault's key, as a lock couldn't save it
pub struct KeptText {
    pub sealed: EncryptedData,
    /// Whether the user has tried to quit, and was told that it would be lost
    pub is_quitting_told: bool,
}

/// What is in there
#[derive(Serialize, Deserialize)]
struct OpenNote {
    id: Option<String>,
    text: String,
    tags: Vec<String>,
    syntax: SyntaxLanguage,
    opened: Option<Note>,
}

impl Drop for OpenNote {
    fn drop(&mut self) {
        self.text.zeroize();
        self.tags.zeroize();
        if let Some(note) = &mut self.opened {
            note.content.zeroize();
            note.tags.zeroize();
        }
    }
}

/// Keep what was typed over a lock, for `save_kept_text`. The buffers are the lock's to wipe.
pub fn keep_text(app: &mut App) -> Result<()> {
    let key = app.key.as_ref().context("Key not available")?;
    let open = OpenNote {
        id: app.editing_note_id.clone(),
        text: app.note_input.clone(),
        tags: app.current_tags.clone(),
        syntax: app.note_syntax,
        opened: app.opened_note.clone(),
    };
    let json = Zeroizing::new(serde_json::to_string(&open)?);
    app.kept_text = Some(KeptText { sealed: app.crypto.encrypt_text(&json, key)?, is_quitting_told: false });
    Ok(())
}

/// Save what a lock kept, now that the vault is open again. If it still can't be, the note is
/// open with it.
pub fn save_kept_text(app: &mut App) {
    let (Some(kept), Some(key)) = (&app.kept_text, &app.key) else {
        return;
    };
    let opened = app.crypto.decrypt_text(&kept.sealed, key).map(Zeroizing::new)
        .and_then(|json| Ok(serde_json::from_str::<OpenNote>(&json)?));
    let mut open = match opened {
        Ok(open) => open,
        Err(e) => {
            app.error = Some(t!("note.save_failed", error = e.to_string()).to_string());
            return;
        }
    };
    app.kept_text = None;
    app.editing_note_id = open.id.take();
    app.note_input = std::mem::take(&mut open.text);
    app.current_tags = std::mem::take(&mut open.tags);
    app.note_syntax = open.syntax;
    app.opened_note = open.opened.take();
    app.is_kept_text_open = true;

    match save_note(app) {
        Ok(()) => {
            app.editing_note_id = None;
            app.note_input.zeroize();
            app.current_tags.zeroize();
        }
        Err(e) => {
            app.error = Some(t!("note.save_failed", error = e.to_string()).to_string());
            app.state = AppState::NoteView;
            app.input_mode = InputMode::Normal;
        }
    }
}

/// Where the text of an open note went
enum Written {
    /// `replaces_another`: a text that the user hadn't seen, which is in the history now
    There { note: Box<Note>, replaces_another: bool },
    /// Another device, or another copy of the program, has deleted, locked, archived or changed the
    /// note meanwhile. With what the user is told of it
    InNewNote(String, &'static str),
    /// The same, and nothing was left of it here as well
    Nowhere,
}

fn write_open_note(app: &mut App) -> Result<()> {
    if let (Some(db), Some(key)) = (&app.db, &app.key) {
        let repo = NoteRepository::new(db.connection());

        if let Some(note_id) = &app.editing_note_id {
            // Update existing note. A sync that deleted it has taken it off the list, but what
            // it was when it was opened is still known. The list can also be newer than that, and
            // what was typed is what differs from the note that the user saw
            let listed = app.notes.iter().find(|n| &n.id == note_id);
            let is_listed = listed.is_some();
            let opened = app.opened_note.as_ref().filter(|n| &n.id == note_id);
            let is_kept = app.is_kept_text_open;
            let note = &opened.or(listed).cloned().unwrap_or_else(|| Note::new(String::new()));

            // Opening a note and closing it again isn't an edit. Saving it anyway
            // would date it now, and let it beat a newer edit from elsewhere.
            let text = (note.content != app.note_input).then(|| app.note_input.clone());
            let tags = (note.tags != app.current_tags).then(|| app.current_tags.clone());
            if text.is_none() && tags.is_none() {
                return Ok(());
            }

            // Whether it's still there is asked in the transaction that stores the text
            let (note, typed) = (note.clone(), app.note_input.clone());
            let files = AttachmentRepository::new(db.connection());
            let written = atomically(db.connection(), || {
                let has_gone = !is_listed || repo.has_gone_since(&note)?;
                // One that can't be read, which would fail here each time, has gone too
                let stored = if has_gone { None } else { repo.get_if_readable(&note.id, key)? };
                let has_same = |stored: &Note| stored.content == typed && stored.tags == app.current_tags;
                let told = match &stored {
                    None => Some("note.deleted_saved_as_new"),
                    Some(stored) if NoteAsOpened::new(&note.id, Some(&note)).is_closed_by(stored.locked, stored.archived) => {
                        if has_same(stored) {
                            return Ok(Written::Nowhere);
                        }
                        Some("note.closed_saved_as_new")
                    }
                    Some(stored) if is_kept && text.is_some() && (stored.content != note.content || stored.tags != note.tags) => {
                        Some("note.changed_saved_as_new")
                    }
                    Some(_) => None,
                };
                let Some(told) = told else {
                    // What another copy of the program changed meanwhile stays, or is in the history
                    let shown = stored.as_ref().unwrap_or(&note);
                    let replaces_another = text.as_ref().is_some_and(|text| shown.content != note.content && shown.content != *text);
                    let tags = tags.map(|tags| if shown.tags == note.tags { tags } else { with_the_same_changes(&shown.tags, &note.tags, &tags) });
                    // The state before it goes into the history, so that it can be got back
                    return repo.change(shown, key, History::KeepAsSynced, |stored| {
                        if stored.locked || note.locked {
                            anyhow::bail!("{}", t!("note.locked_cannot_edit"));
                        }
                        if let Some(text) = text {
                            stored.content = text;
                        }
                        if let Some(tags) = tags {
                            stored.tags = tags;
                        }
                        // Only before the device joins can it have gone into the bin meanwhile
                        // and be here: the save brings it back
                        if !note.deleted {
                            stored.deleted = false;
                            stored.deleted_at = None;
                        }
                        stored.touch();
                        Ok(())
                    }).map(|stored| Written::There { note: Box::new(stored), replaces_another });
                };
                if typed.trim().is_empty() {
                    return Ok(Written::Nowhere);
                }
                let mut new = Note::new(typed);
                new.tags = app.current_tags.clone();
                new.syntax_language = note.syntax_language;
                // The text may show them. One that hasn't come yet can still, for as long as a note has it
                for file in note.attachments {
                    let is_to_come = stored.as_ref().is_some_and(|stored| stored.attachments.iter().any(|other| other.id == file.id));
                    if is_to_come || files.is_held(&file.id)? {
                        new.attachments.push(file);
                    }
                }
                repo.create(&new, key)?;
                Ok(Written::InNewNote(new.id, told))
            })?;
            app.is_kept_text_open = false;
            match written {
                Written::There { note: stored, replaces_another } => {
                    if let Some(listed) = app.notes.iter_mut().find(|n| n.id == stored.id) {
                        *listed = *stored;
                    }
                    if replaces_another {
                        note_saved(app);
                        app.error = Some(t!("note.changed_other_in_history").to_string());
                        return Ok(());
                    }
                }
                Written::InNewNote(id, told) => {
                    let new = repo.get(&id, key)?.context("Note not found")?;
                    app.notes.insert(0, new);
                    app.editing_note_id = Some(id);
                    note_saved(app);
                    // Where a failure is told, as that stays: the sync that starts now has the other line
                    app.error = Some(t!(told).to_string());
                    return Ok(());
                }
                Written::Nowhere => return Ok(()),
            }
        } else if !app.note_input.is_empty() {
            // Create new note
            let mut note = Note::new(app.note_input.clone());
            note.tags = app.current_tags.clone();
            note.set_syntax(app.settings.default_note_type);
            repo.create(&note, key)?;
            app.notes.insert(0, note);
        } else {
            return Ok(());
        }

        note_saved(app);
    }
    Ok(())
}

/// `tags` with what was added and removed between `before` and `after`
fn with_the_same_changes(tags: &[String], before: &[String], after: &[String]) -> Vec<String> {
    let removed: Vec<_> = before.iter().filter(|tag| !after.contains(tag)).collect();
    let mut tags: Vec<_> = tags.iter().filter(|tag| !removed.iter().any(|removed| same_tag(removed, tag))).cloned().collect();
    for added in after.iter().filter(|tag| !before.contains(tag)) {
        add_tag(&mut tags, added);
    }
    tags
}

fn note_saved(app: &mut App) {
    // Invalidate filter cache since notes changed
    app.invalidate_filter_cache();

    // Trigger sync to push changes to server
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
}

/// Go to the note a link points at. If the search hides it, the search goes.
pub fn follow_link(app: &mut App, target_note_id: String) {
    let position = |app: &App| app.filtered_notes().iter().position(|note| note.id == target_note_id);

    if position(app).is_none() {
        app.search_input.clear();
        app.invalidate_filter_cache();
        app.search_active = false;
    }

    if let Some(index) = position(app) {
        app.selected_note = index;
        app.selected_note_id = Some(target_note_id);
        app.preview_scroll_offset = 0;
        app.focused_panel = super::super::state::FocusedPanel::NoteContent;
    }
}

/// Move the keyboard to the next link on screen, coming back round to the first.
pub fn focus_next_link(app: &mut App) {
    let count = app.note_link_positions.len();
    if count == 0 {
        app.notify(t!("note.no_links").to_string());
        return;
    }

    app.selected_link = Some(app.selected_link.map_or(0, |index| (index + 1) % count));
}

/// Follow the link the keyboard is on, if it's on one.
pub fn follow_focused_link(app: &mut App) -> bool {
    let target = app.selected_link.take()
        .and_then(|index| app.note_link_positions.get(index))
        .map(|(note_id, ..)| note_id.clone());

    match target {
        Some(note_id) => {
            follow_link(app, note_id);
            true
        }
        None => false,
    }
}

/// What a terminal will reliably take through OSC 52, in bytes of text.
const MAX_CLIPBOARD_BYTES: usize = 100_000;

/// The escape sequence that asks the terminal to put `text` on the clipboard. It goes
/// through the terminal rather than a local clipboard, so it also works over SSH.
fn clipboard_sequence(text: &str) -> String {
    use base64::Engine as _;
    format!("\x1b]52;c;{}\x07", base64::engine::general_purpose::STANDARD.encode(text))
}

/// The note the list has highlighted.
fn highlighted_note(app: &App) -> Option<&Note> {
    app.filtered_notes().get(app.selected_note).copied()
}

/// Copy the highlighted note's text to the clipboard.
pub fn copy_selected(app: &mut App) -> Result<()> {
    let Some(note) = highlighted_note(app) else {
        return Ok(());
    };

    if note.content.len() > MAX_CLIPBOARD_BYTES {
        app.notify(t!("note.copy_too_large").to_string());
        return Ok(());
    }

    let content = note.content.clone();
    write_to_clipboard(&content)?;
    app.notify(t!("note.copied").to_string());
    Ok(())
}

/// A link to a note, as every client writes one: it shows the note's title
pub fn note_link(id: &str) -> String {
    format!("[](link:{id})")
}

/// Copy a link to the highlighted note, to paste into another
pub fn copy_link_to_selected(app: &mut App) -> Result<()> {
    let Some(note) = highlighted_note(app) else {
        return Ok(());
    };

    let link = note_link(&note.id);
    write_to_clipboard(&link)?;
    app.notify(t!("note.link_copied").to_string());
    Ok(())
}

/// Hand text to the terminal's clipboard through OSC 52
fn write_to_clipboard(text: &str) -> Result<()> {
    use std::io::Write as _;

    let mut stdout = std::io::stdout();
    stdout.write_all(clipboard_sequence(text).as_bytes())?;
    stdout.flush()?;
    Ok(())
}

/// Turn word wrap on or off for the highlighted note.
pub fn toggle_word_wrap(app: &mut App) -> Result<()> {
    let Some((note_id, wrapped)) = highlighted_note(app).map(|note| (note.id.clone(), !note.word_wrap)) else {
        return Ok(());
    };

    change_listed(app, &note_id, History::Unchanged, |note| {
        if note.locked {
            anyhow::bail!("{}", t!("note.locked_cannot_edit"));
        }
        note.word_wrap = wrapped;
        Ok(())
    })?;

    app.notify(if wrapped { t!("note.word_wrap_on") } else { t!("note.word_wrap_off") }.to_string());
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
    Ok(())
}

/// Make a new note out of the highlighted one, with everything but its history. The two
/// share attachments, as notes can. A locked original gives an unlocked copy, which is
/// the way to change what it says, and a pinned one an unpinned copy, as on the web.
pub fn duplicate_selected(app: &mut App) -> Result<()> {
    let Some(original) = highlighted_note(app).cloned() else {
        return Ok(());
    };

    let db = app.db.as_ref().context("Database not available")?;
    let key = app.key.as_ref().context("Key not available")?;
    let repo = NoteRepository::new(db.connection());
    let copy = atomically(db.connection(), || {
        let is_joined = repo.is_joined()?;
        // As it's stored by now, once joined: see `NoteRepository::change`
        let original = if is_joined { repo.get(&original.id, key)?.context("Note not found")? } else { original };

        let mut copy = Note::new(original.content);
        copy.tags = original.tags;
        copy.attachments = original.attachments;
        copy.attachments_complete = true;
        copy.word_wrap = original.word_wrap;
        copy.show_preview = original.show_preview;
        copy.syntax_language = original.syntax_language;
        copy.syntax_unknown = original.syntax_unknown;
        copy.color = original.color;
        if is_joined {
            copy.extra = original.extra;
        }
        repo.create(&copy, key)?;
        Ok(copy)
    })?;

    app.selected_note_id = Some(copy.id.clone());
    app.notes.push(copy);
    app.invalidate_filter_cache();
    app.keep_selection_on_note();

    app.notify(t!("note.duplicated").to_string());
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
    Ok(())
}

/// Open the note set up in `note_input` in $EDITOR, then save what comes back.
///
/// A failure leaves a message in `app.error`. If the editor ran but the save failed,
/// the edit stays in `note_input` and the note view opens on it, so the text can be
/// saved again rather than being lost when the list reloads.
pub fn edit_and_save(app: &mut App) {
    match super::attachments::edit_with_external_editor(app) {
        Ok(content) => save_edit(app, content),
        Err(e) => {
            app.error = Some(format!("{e:#}"));
            app.editing_note_id = None;
        }
    }
}

/// Save text that came back from the editor.
fn save_edit(app: &mut App, new_content: String) {
    app.note_input = new_content;
    if let Err(e) = save_note(app) {
        app.error = Some(t!("note.save_failed", error = e.to_string()).to_string());
        app.state = AppState::NoteView;
        app.input_mode = InputMode::Normal;
        return;
    }

    if let Err(e) = load_notes(app) {
        app.error = Some(t!("note.reload_failed", error = e.to_string()).to_string());
    }
    app.editing_note_id = None;
}

/// Load version history for a note
pub fn load_versions_for_note(app: &mut App, note_id: &str) -> Result<()> {
    let db = app.db.as_ref().context("Database not available")?;
    let key = app.key.as_ref().context("Key not available")?;

    let version_repo = NoteVersionRepository::new(db.connection());
    app.loaded_versions = version_repo.get_versions_for_note(note_id, key)?;
    app.versions_note_id = Some(note_id.to_string());
    app.selected_version = 0;

    Ok(())
}

/// Restore a specific version of a note, by its key: two can have the same number
pub fn restore_version(app: &mut App, version_key: &str) -> Result<()> {
    let db = app.db.as_ref().context("Database not available")?;
    let key = app.key.as_ref().context("Key not available")?;

    // Get the note ID from loaded versions context
    let note_id = app.versions_note_id.as_ref()
        .context("No note context for version restore")?
        .clone();

    // Get the version to restore
    let version_repo = NoteVersionRepository::new(db.connection());
    let version = version_repo.get_version_with_key(version_key, key)?
        .context(format!("Version {} not found", version_key))?;

    // A version pulled by an older build can still hold encrypted filenames
    let mut attachments = version.attachments;
    for attachment in &mut attachments {
        if let Ok(filename) = super::sync::filename_from_sync(&app.crypto, &attachment.filename, key) {
            attachment.filename = filename;
        }
    }

    // The current state goes into the history first
    change_listed(app, &note_id, History::KeepAsOfNow, |note| {
        note.content = version.content;
        note.tags = version.tags;
        note.attachments = attachments;
        // A version of a type this client doesn't know leaves the note's type as it is
        if let Some(language) = version.syntax_language {
            note.set_syntax(language);
        }
        note.word_wrap = version.word_wrap.unwrap_or(true);
        // The files bring their unknown fields. The note keeps its own
        note.extra.attachments.extend(version.extra.attachments);
        note.touch();
        Ok(())
    })?;

    // Reload versions to show the new snapshot
    load_versions_for_note(app, &note_id)?;

    Ok(())
}

/// Move a note in or out of the archive.
pub fn set_archived(app: &mut App, note_id: &str, archived: bool) -> Result<()> {
    change_listed(app, note_id, History::Unchanged, |note| {
        note.archived = archived;
        note.archived_at = archived.then(chrono::Utc::now);
        note.touch();
        Ok(())
    })?;

    app.invalidate_filter_cache();
    app.keep_selection_on_note();

    // Trigger sync to push the change to the server
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
    Ok(())
}

/// Archive the selected note, or bring it back if the archive is showing.
pub fn toggle_archive_selected(app: &mut App) {
    let filtered = app.filtered_notes();
    let Some(note) = filtered.get(app.selected_note) else {
        return;
    };
    let (note_id, locked, archived) = (note.id.clone(), note.locked, note.archived);

    if locked {
        app.notify(t!("note.locked_cannot_archive").to_string());
        return;
    }

    match set_archived(app, &note_id, !archived) {
        Ok(()) if archived => app.notify(t!("archive.unarchived").to_string()),
        Ok(()) => app.notify(t!("archive.archived").to_string()),
        Err(e) => app.error = Some(t!("archive.failed", error = e.to_string()).to_string()),
    }
}

/// Delete a note (soft delete). The highlight moves to the note that takes its place.
pub fn delete_note(app: &mut App, note_id: &str) -> Result<()> {
    if let Some(db) = &app.db {
        let key = app.key.as_ref().context("Key not available")?;
        NoteRepository::new(db.connection()).delete(note_id, key)?;
        app.notes.retain(|note| note.id != note_id);
        app.invalidate_filter_cache();
        app.keep_selection_on_note();

        // Trigger sync to push deletion to server
        if app.settings.sync_enabled {
            app.trigger_sync();
        }
    }
    Ok(())
}

/// Load deleted notes for recycle bin view
pub fn load_deleted_notes(app: &mut App) -> Result<()> {
    if let (Some(db), Some(key)) = (&app.db, &app.key) {
        let repo = NoteRepository::new(db.connection());
        app.notes = repo.get_deleted(key)?;
        app.invalidate_filter_cache();
    }
    Ok(())
}

/// Restore the note highlighted in the bin
pub fn restore_note(app: &mut App) -> Result<()> {
    // The bin is drawn from the filtered list, which isn't in the order of `notes`
    let Some(note_id) = app.filtered_notes().get(app.selected_note).map(|note| note.id.clone()) else {
        return Ok(());
    };

    change_listed(app, &note_id, History::Unchanged, |note| {
        note.restore();
        Ok(())
    })?;

    // Reload deleted notes to refresh the list
    load_deleted_notes(app)?;
    app.keep_selection_on_note();

    // Trigger sync to push restore to server
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
    Ok(())
}

/// Permanently delete all notes in recycle bin
pub fn empty_trash(app: &mut App) -> Result<()> {
    if let Some(db) = &app.db {
        let key = app.key.as_ref().context("Key not available")?;
        let count = NoteRepository::new(db.connection()).empty_trash(key)?;

        // Clear the notes list
        app.notes.clear();
        app.select_note_at(0);
        app.invalidate_filter_cache();

        app.notify(t!("note.bin_emptied", count = count).to_string());

        // The deletions reach the server and other devices with the next sync
        if app.settings.sync_enabled {
            app.trigger_sync();
        }
    }
    Ok(())
}

/// View note content in read-only mode using best available pager
///
/// This is a convenience wrapper around [`super::pager::view_with_pager`].
pub fn view_note_readonly(app: &mut App, content: &str, syntax: crate::models::SyntaxLanguage) -> Result<()> {
    super::pager::view_with_pager(app, content, syntax)
}

#[cfg(test)]
mod tests {
    use crate::ui::operations::sync::SyncOutcome;
    use super::*;
    use crate::db::Database;
    use crate::repository::VersionReason;
    use crate::ui::input::note_view::handle_note_view_key;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// An unlocked app holding one note, whose saves can be made to fail.
    fn unlocked_app() -> App {
        let mut app = App::in_test_folder();

        let key = crate::crypto::CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let note = Note::new("Original".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();

        app.editing_note_id = Some(note.id.clone());
        app.notes.push(note);
        app.db = Some(db);
        app.key = Some(key);
        app
    }

    fn break_saving(app: &App) {
        app.db.as_ref().unwrap().connection().execute_batch("DROP TABLE notes").unwrap();
    }

    fn press(app: &mut App, code: KeyCode) {
        handle_note_view_key(app, KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
    }

    fn stored_note(app: &App, id: &str) -> Note {
        let db = app.db.as_ref().unwrap();
        NoteRepository::new(db.connection()).get(id, app.key.as_ref().unwrap()).unwrap().unwrap()
    }

    #[test]
    fn archiving_keeps_the_note_and_moves_it_out_of_the_list() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();

        toggle_archive_selected(&mut app);

        assert!(app.filtered_notes().is_empty());
        let stored = stored_note(&app, &id);
        assert!(stored.archived);
        assert!(stored.archived_at.is_some());
    }

    #[test]
    fn archived_notes_show_in_archive_mode_after_a_reload() {
        let mut app = unlocked_app();
        toggle_archive_selected(&mut app);

        load_notes(&mut app).unwrap();
        assert!(app.filtered_notes().is_empty());

        app.archive_mode = true;
        app.invalidate_filter_cache();
        assert_eq!(app.filtered_notes().len(), 1);
    }

    #[test]
    fn a_note_comes_back_out_of_the_archive() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        toggle_archive_selected(&mut app);
        app.archive_mode = true;
        app.invalidate_filter_cache();

        toggle_archive_selected(&mut app);

        let stored = stored_note(&app, &id);
        assert!(!stored.archived);
        assert!(stored.archived_at.is_none());
    }

    /// Clearing a note used to look like success while the old text stayed and synced.
    #[test]
    fn clearing_a_note_saves_it_empty_and_keeps_a_version() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        let before = app.notes[0].content.clone();
        app.editing_note_id = Some(id.clone());
        app.current_tags = app.notes[0].tags.clone();
        app.note_input.clear();

        save_note(&mut app).unwrap();

        assert_eq!(stored_note(&app, &id).content, "");
        let db = app.db.as_ref().unwrap();
        let versions = NoteVersionRepository::new(db.connection())
            .get_versions_for_note(&id, app.key.as_ref().unwrap())
            .unwrap();
        assert!(versions.iter().any(|version| version.content == before));
    }

    #[test]
    fn a_new_note_with_nothing_in_it_is_not_a_note() {
        let mut app = unlocked_app();
        let count = app.notes.len();
        app.editing_note_id = None;
        app.note_input.clear();

        save_note(&mut app).unwrap();

        assert_eq!(app.notes.len(), count);
    }

    #[test]
    fn a_locked_note_refuses_a_save_and_keeps_its_text() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        let before = app.notes[0].content.clone();
        app.notes[0].locked = true;
        app.editing_note_id = Some(id.clone());
        app.current_tags = app.notes[0].tags.clone();
        app.note_input = "Changed through a side door".to_string();

        assert!(save_note(&mut app).is_err());

        assert_eq!(stored_note(&app, &id).content, before);
    }

    /// Enter opens `$EDITOR` at once, and what comes back is saved before the note view shows
    #[test]
    fn a_text_from_the_editor_goes_into_a_new_note_if_its_own_was_closed_meanwhile() {
        for closed in ["locked", "archived"] {
            let mut app = unlocked_app();
            let id = app.notes[0].id.clone();
            app.current_tags = app.notes[0].tags.clone();
            // As another copy of the program does it while the editor has the terminal
            app.db.as_ref().unwrap().connection().execute_batch(&format!("UPDATE notes SET {closed} = 1")).unwrap();

            save_edit(&mut app, "Written in the editor".to_string());

            let old = stored_note(&app, &id);
            assert_eq!((old.content.as_str(), old.locked || old.archived), ("Original", true), "{closed}");
            let new: Vec<_> = app.notes.iter().filter(|note| note.id != id).map(|note| (note.content.as_str(), note.locked, note.archived)).collect();
            assert_eq!(new, [("Written in the editor", false, false)], "{closed}");
            assert_eq!(app.error.as_deref(), Some(t!("note.closed_saved_as_new").as_ref()), "{closed}");
            assert_eq!(app.editing_note_id, None);
        }
    }

    #[test]
    fn a_text_from_the_editor_says_that_another_one_went_into_the_history_meanwhile() {
        for is_changed in [false, true] {
            let mut app = unlocked_app();
            let (id, key) = (app.notes[0].id.clone(), *app.key.as_ref().unwrap());
            app.current_tags = app.notes[0].tags.clone();
            if is_changed {
                let repo = NoteRepository::new(app.db.as_ref().unwrap().connection());
                repo.change(&app.notes[0], &key, History::KeepAsSynced, |note| {
                    note.content = "From another copy of the program".to_string();
                    Ok(())
                }).unwrap();
            }

            save_edit(&mut app, "Written in the editor".to_string());

            assert_eq!(stored_note(&app, &id).content, "Written in the editor");
            let versions = crate::repository::NoteVersionRepository::new(app.db.as_ref().unwrap().connection()).get_versions_for_note(&id, &key).unwrap();
            assert_eq!(versions.iter().any(|version| version.content == "From another copy of the program"), is_changed);
            assert_eq!(app.error, is_changed.then(|| t!("note.changed_other_in_history").to_string()));
        }
    }

    /// The same for one that went into the bin: until the device joins, a save brings it back
    #[test]
    fn a_text_from_the_editor_brings_its_note_back_from_the_bin() {
        let mut app = unlocked_app();
        let (id, key) = (app.notes[0].id.clone(), *app.key.as_ref().unwrap());
        app.current_tags = app.notes[0].tags.clone();
        NoteRepository::new(app.db.as_ref().unwrap().connection()).delete(&id, &key).unwrap();

        save_edit(&mut app, "Written in the editor".to_string());

        let note = stored_note(&app, &id);
        assert_eq!((note.content.as_str(), note.deleted, note.deleted_at), ("Written in the editor", false, None));
        assert_eq!(app.notes.iter().map(|note| &note.id).collect::<Vec<_>>(), [&id]);
        assert_eq!(app.error, None);
    }

    #[test]
    fn the_keyboard_can_reach_and_follow_a_link() {
        let mut app = unlocked_app();
        let target = Note::new("The target".to_string());
        app.notes.push(target.clone());
        app.invalidate_filter_cache();
        app.note_link_positions = vec![
            ("elsewhere".to_string(), 2, 1, 5),
            (target.id.clone(), 3, 1, 5),
        ];

        focus_next_link(&mut app);
        assert_eq!(app.selected_link, Some(0));
        focus_next_link(&mut app);
        assert_eq!(app.selected_link, Some(1));

        assert!(follow_focused_link(&mut app));
        assert_eq!(app.selected_note_id.as_deref(), Some(target.id.as_str()));
        assert_eq!(app.selected_link, None);

        // Round again, then nothing to follow once it's been cleared
        assert!(!follow_focused_link(&mut app));
    }

    /// The form the Markdown renderer and the other clients read as a note link
    #[test]
    fn a_copied_link_is_one_the_renderer_follows() {
        let id = uuid::Uuid::new_v4().to_string();
        let target = Note::new("Target".to_string());
        let rendered = crate::ui::helpers::render_markdown_for_terminal(
            &note_link(&target.id),
            &crate::ui::syntax::SyntaxHighlighter::new(),
            &None,
            Some(|_: &str| Some("Target".to_string())),
        );
        assert_eq!(rendered.note_links[0].0, target.id);
        assert_eq!(note_link(&id), format!("[](link:{id})"));
    }

    #[test]
    fn the_clipboard_sequence_is_what_terminals_expect() {
        assert_eq!(clipboard_sequence("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn a_duplicate_keeps_everything_but_its_identity() {
        let mut app = unlocked_app();
        let original_id = app.notes[0].id.clone();
        app.notes[0].tags = vec!["kept".to_string()];
        app.notes[0].set_syntax(crate::models::SyntaxLanguage::Python);
        app.notes[0].color = Some("red".to_string());
        app.notes[0].word_wrap = false;
        app.notes[0].locked = true;
        app.notes[0].pinned = true;

        duplicate_selected(&mut app).unwrap();

        assert_eq!(app.notes.len(), 2);
        let copy = app.notes.iter().find(|note| note.id != original_id).unwrap().clone();
        assert_eq!(app.selected_note_id.as_deref(), Some(copy.id.as_str()));
        let stored = stored_note(&app, &copy.id);
        assert_eq!(stored.content, app.notes.iter().find(|n| n.id == original_id).unwrap().content);
        assert_eq!(stored.tags, ["kept"]);
        assert_eq!(stored.syntax_language, crate::models::SyntaxLanguage::Python);
        assert_eq!(stored.color.as_deref(), Some("red"));
        assert!(!stored.word_wrap);
        assert!(!stored.locked);
        // As on the other clients, a copy is never pinned
        assert!(!stored.pinned);
    }

    /// An archive is a change like any other: it moves the content hash on, so another
    /// device's edit made from the old hash is refused by the server rather than quietly
    /// undoing the archive
    #[test]
    fn archiving_and_unarchiving_move_the_hash_on() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        let before = stored_note(&app, &id);

        set_archived(&mut app, &id, true).unwrap();
        let archived = stored_note(&app, &id);
        assert!(archived.archived && archived.archived_at.is_some() && archived.needs_sync);
        assert_ne!(archived.content_hash, before.content_hash);
        assert_eq!(archived.parent_hash, before.content_hash);

        set_archived(&mut app, &id, false).unwrap();
        let unarchived = stored_note(&app, &id);
        assert!(!unarchived.archived && unarchived.archived_at.is_none());
        assert_eq!(unarchived.parent_hash, archived.content_hash);
        assert_eq!(unarchived.hash_chain.map(|chain| chain.len()), before.hash_chain.map(|chain| chain.len() + 2));
    }

    #[test]
    fn word_wrap_turns_off_and_on_again() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        assert!(app.notes[0].word_wrap);

        toggle_word_wrap(&mut app).unwrap();
        assert!(!stored_note(&app, &id).word_wrap);

        toggle_word_wrap(&mut app).unwrap();
        assert!(stored_note(&app, &id).word_wrap);
    }

    #[test]
    fn a_new_note_starts_as_the_default_type() {
        let mut app = unlocked_app();
        app.settings.default_note_type = crate::models::SyntaxLanguage::Python;
        app.editing_note_id = None;
        app.note_input = "print('hello')".to_string();
        app.current_tags.clear();

        save_note(&mut app).unwrap();

        assert_eq!(app.notes[0].syntax_language, crate::models::SyntaxLanguage::Python);
    }

    #[test]
    fn a_locked_note_stays_where_it_is() {
        let mut app = unlocked_app();
        app.notes[0].locked = true;
        let id = app.notes[0].id.clone();

        toggle_archive_selected(&mut app);

        assert!(!stored_note(&app, &id).archived);
    }

    #[test]
    fn archiving_a_note_changes_what_gets_pushed() {
        let mut app = unlocked_app();
        let before = app.notes[0].modified_at;
        let id = app.notes[0].id.clone();

        toggle_archive_selected(&mut app);

        assert!(stored_note(&app, &id).modified_at > before);
    }

    #[test]
    fn notes_that_cannot_be_read_are_mentioned() {
        let mut app = unlocked_app();
        let other_key = crate::crypto::CryptoService::new().generate_master_key();
        let db = app.db.as_ref().unwrap();
        NoteRepository::new(db.connection()).create(&Note::new("Elsewhere".to_string()), &other_key).unwrap();

        load_notes(&mut app).unwrap();

        assert_eq!(app.unreadable_notes, 1);
        assert!(app.error.is_some());
    }

    #[test]
    fn a_failed_save_keeps_the_edit_and_says_so() {
        let mut app = unlocked_app();
        break_saving(&app);

        save_edit(&mut app, "My edit".to_string());

        assert_eq!(app.note_input, "My edit");
        assert!(app.editing_note_id.is_some());
        assert!(matches!(app.state, AppState::NoteView));
        assert!(app.error.is_some());
    }

    /// Only the write fails here, after the note has been read and its version kept.
    #[test]
    fn retrying_a_failed_save_writes_the_edit() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        app.state = AppState::NoteView;
        app.note_input = "My edit".to_string();
        let run = |app: &App, sql: &str| app.db.as_ref().unwrap().connection().execute_batch(sql).unwrap();
        run(&app, "CREATE TRIGGER disk_full BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END");
        press(&mut app, KeyCode::Char('q'));
        assert!(app.save_failed);

        run(&app, "DROP TRIGGER disk_full");
        press(&mut app, KeyCode::Char('q'));

        assert_eq!(stored_note(&app, &id).content, "My edit");
    }

    #[test]
    fn a_successful_save_leaves_nothing_behind() {
        let mut app = unlocked_app();

        save_edit(&mut app, "My edit".to_string());

        assert_eq!(app.notes[0].content, "My edit");
        assert!(app.editing_note_id.is_none());
        assert!(app.error.is_none());
    }

    #[test]
    fn saving_from_the_note_view_stays_put_when_it_fails() {
        let mut app = unlocked_app();
        app.state = AppState::NoteView;
        app.note_input = "My edit".to_string();
        break_saving(&app);

        press(&mut app, KeyCode::Char('q'));

        assert!(matches!(app.state, AppState::NoteView));
        assert_eq!(app.note_input, "My edit");
        assert!(app.error.is_some());
    }

    #[test]
    fn escape_gives_up_on_an_edit_that_will_not_save() {
        let mut app = unlocked_app();
        app.state = AppState::NoteView;
        app.note_input = "My edit".to_string();
        break_saving(&app);

        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Esc);

        assert!(matches!(app.state, AppState::NoteList));
        assert!(app.error.is_none());
    }

    /// A sync can finish while a note is open, and what it says isn't about the edit.
    #[test]
    fn a_sync_notice_does_not_make_escape_discard_the_edit() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        app.state = AppState::NoteView;
        app.note_input = "My edit".to_string();
        let outcome = SyncOutcome { skipped: 1, quota_exceeded: true, ..Default::default() };
        crate::ui::operations::sync::report_finished_sync(&mut app, &outcome, false, None);
        assert!(app.error.is_some());

        press(&mut app, KeyCode::Esc);

        assert_eq!(stored_note(&app, &id).content, "My edit");
        assert!(matches!(app.state, AppState::NoteList));
    }

    /// Text saved after a failure isn't at the mercy of the next Esc either.
    #[test]
    fn a_save_that_works_again_ends_the_failure() {
        let mut app = unlocked_app();
        app.save_failed = true;

        save_edit(&mut app, "My edit".to_string());

        assert!(!app.save_failed);
    }

    #[test]
    fn an_edit_keeps_the_text_before_it_though_its_number_is_taken() {
        let mut app = unlocked_app();
        let (id, before) = (app.notes[0].id.clone(), app.notes[0].content.clone());
        let key = app.key.unwrap();
        {
            let repo = NoteVersionRepository::new(app.db.as_ref().unwrap().connection());
            let other = Note { content: "From another device".to_string(), ..app.notes[0].clone() };
            repo.create_version(&other, chrono::Utc::now(), VersionReason::Sync, &key).unwrap();
        }

        save_edit(&mut app, "My edit".to_string());

        load_versions_for_note(&mut app, &id).unwrap();
        let mut history: Vec<&str> = app.loaded_versions.iter().map(|version| version.content.as_str()).collect();
        history.sort();
        let mut expected = ["From another device", before.as_str()];
        expected.sort();
        assert_eq!(history, expected);
    }

    /// Two devices can each make a version 2, and the list shows both.
    #[test]
    fn restoring_one_of_two_versions_with_the_same_number_takes_the_chosen_one() {
        let mut app = unlocked_app();
        let id = app.notes[0].id.clone();
        let key = app.key.unwrap();
        {
            let repo = NoteVersionRepository::new(app.db.as_ref().unwrap().connection());
            let original = Note { version: 2, ..app.notes[0].clone() };
            repo.create_version(&original, chrono::Utc::now(), VersionReason::Sync, &key).unwrap();
            let mut other = repo.get_versions_for_note(&id, &key).unwrap().remove(0);
            other.version_key = uuid::Uuid::new_v4().to_string();
            other.content = "From another device".to_string();
            repo.insert_version_from_sync(&other, &key).unwrap();
        }
        load_versions_for_note(&mut app, &id).unwrap();
        assert_eq!(app.loaded_versions.len(), 2);
        let chosen = app.loaded_versions.iter().find(|version| version.content == "From another device").unwrap();
        let version_key = chosen.version_key.clone();

        restore_version(&mut app, &version_key).unwrap();

        assert_eq!(stored_note(&app, &id).content, "From another device");
    }
}
