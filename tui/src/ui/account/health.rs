//! Vault Health: what isn't in step although the sync ended well, and what can be done about it.

use std::collections::BTreeSet;

use anyhow::{Context, Result};

use super::job::Task;
use super::texts::{device_name, held_text, say, say_count, stop_text, unverified_text};
use super::view::{kind_text, Deed, Row, Tone, View};
use super::{open, say_stopped, start, Dialog, Facts, Screen};
use crate::models::{get_note_title, Attachment};
use crate::repository::sealed::{HeldBackItem, ItemKind, SealedSyncRepository, UnverifiedItem};
use crate::repository::attachment::AttachmentRepository;
use crate::repository::{NoteRepository, SavedSearchRepository};
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync::{replace_with_own, FetchedAgain};
use crate::ui::app::App;

/// What the vault knows to be out of step
#[derive(Default)]
struct Findings {
    /// Without those that this device's copy is on its way over
    unverified: Vec<UnverifiedItem>,
    held: Vec<HeldBackItem>,
    unrecorded: usize,
}

fn find(app: &App) -> Result<Findings> {
    let Some(db) = &app.db else { return Ok(Findings::default()) };
    let sealed = SealedSyncRepository::new(db.connection());
    if !sealed.is_joined()? {
        return Ok(Findings::default());
    }
    Ok(Findings {
        unverified: sealed.unverified()?.into_iter().filter(|item| !item.is_replaced).collect(),
        held: sealed.held_back()?,
        unrecorded: sealed.unrecorded()?,
    })
}

pub(super) fn read_facts(app: &mut App) -> Result<()> {
    let Some(db) = &app.db else {
        app.account.facts = Facts::default();
        return Ok(());
    };
    let sealed = SealedSyncRepository::new(db.connection());
    let (password_case, is_password_owed) = match sealed.is_joined()? {
        true => (sealed.password_case()?, sealed.owes_keys()?),
        false => (None, false),
    };
    let found = find(app)?;
    let notes = NoteRepository::new(db.connection());
    let lost: BTreeSet<String> = std::mem::take(&mut app.account.facts.lost).into_iter().filter(|id| notes.exists(id).unwrap_or(true)).collect();
    let lacking = std::mem::take(&mut app.account.facts.lacking);

    // One that is out of step in two ways is one thing to look at
    let mut names: BTreeSet<(&str, &str)> = found.unverified.iter().map(|item| (item.kind.as_str(), item.id.as_str())).collect();
    names.extend(found.held.iter().map(|item| (item.kind.as_str(), item.id.as_str())));
    names.extend(lost.iter().chain(lacking.keys()).map(|id| (ItemKind::Note.as_str(), id.as_str())));
    let out_of_step = names.len() + found.unrecorded;
    let unsent = found.unverified.iter().filter(|item| item.kind == ItemKind::Note).map(|item| item.id.clone()).collect();
    app.account.facts = Facts { password_case, is_password_owed, unsent, out_of_step, lost, lacking };
    Ok(())
}

/// What something is called here, with its kind if that isn't a note
fn name_of(app: &App, kind: ItemKind, id: &str, note_id: Option<&str>) -> String {
    let title = (|| {
        let (conn, key) = (app.db.as_ref()?.connection(), app.key.as_ref()?);
        match kind {
            ItemKind::Note | ItemKind::Version => {
                let note_id = if kind == ItemKind::Note { id } else { note_id? };
                // One that is open in the list needs no second look
                match app.notes.iter().find(|note| note.id == note_id) {
                    Some(note) => Some(get_note_title(&note.content, &note.tags)),
                    None => NoteRepository::new(conn).get_if_readable(note_id, key).ok()?.map(|note| get_note_title(&note.content, &note.tags)),
                }
            }
            ItemKind::Search => SavedSearchRepository::new(conn).list(key).ok()?.into_iter().find(|search| search.id == id).map(|search| search.name.clone()),
            // The note knows the name of a file that isn't here
            ItemKind::File => AttachmentRepository::new(conn).filename(id, key).ok().flatten().or_else(|| {
                let note_id = note_id?;
                let of = |files: &[Attachment]| files.iter().find(|file| file.id == id).map(|file| file.filename.clone());
                match app.notes.iter().find(|note| note.id == note_id) {
                    Some(note) => of(&note.attachments),
                    None => of(&NoteRepository::new(conn).get_if_readable(note_id, key).ok()??.attachments),
                }
            }),
        }
    })();
    let title = device_name(title.as_deref()).unwrap_or_else(|| say("left.untitled"));
    match kind {
        ItemKind::Note => title,
        _ => format!("{}: {title}", kind_text(kind.as_str())),
    }
}

fn add_section(rows: &mut Vec<Row>, title: &str, hint: &str) {
    if !rows.is_empty() {
        rows.push(Row::default());
    }
    rows.push(Row { text: say(title), tone: Tone::Strong, ..Row::default() });
    rows.push(Row { text: say(hint), tone: Tone::Quiet, ..Row::default() });
}

pub(super) fn view(app: &App, dialog: &Dialog) -> View {
    let mut view = View { title: say("health.title"), ..View::default() };
    let found = match find(app) {
        Ok(found) => found,
        Err(error) => {
            app.debug_log(&format!("[Account] Vault Health can't be read: {error:#}"));
            let text = stop_text(StopReason::Failed);
            view.rows = vec![Row { text: text.title, tone: Tone::Bad, ..Row::default() }, Row { text: text.body, ..Row::default() }];
            Findings::default()
        }
    };
    let facts = &app.account.facts;
    let has_error = !view.rows.is_empty();
    let line = |text: String| Row { text: format!("• {text}"), indent: 1, ..Row::default() };

    if !found.unverified.is_empty() || found.unrecorded > 0 {
        add_section(&mut view.rows, "health.unverified_title", "health.unverified_hint");
        view.rows.extend(found.unverified.iter().enumerate().map(|(at, item)| Row {
            text: format!("{}: {}", name_of(app, item.kind, &item.id, item.note_id.as_deref()), unverified_text(&item.reason)),
            item: Some(at),
            ..Row::default()
        }));
        if found.unrecorded > 0 {
            view.rows.push(line(say_count("health.more", found.unrecorded)));
        }
    }
    if !found.held.is_empty() {
        add_section(&mut view.rows, "health.held_title", "health.held_hint");
        let reasons: BTreeSet<String> = found.held.iter().map(|item| held_text(&item.reason)).collect();
        for reason in reasons {
            let some: Vec<&HeldBackItem> = found.held.iter().filter(|item| held_text(&item.reason) == reason).collect();
            view.rows.push(Row { text: format!("{reason} ({})", some.len()), indent: 1, ..Row::default() });
            view.rows.extend(some.iter().map(|item| Row { indent: 3, ..line(name_of(app, item.kind, &item.id, None)) }));
        }
    }
    if !facts.lost.is_empty() {
        add_section(&mut view.rows, "health.lost_title", "health.lost_hint");
        view.rows.extend(facts.lost.iter().map(|id| line(name_of(app, ItemKind::Note, id, None))));
    }
    if !facts.lacking.is_empty() {
        add_section(&mut view.rows, "health.missing_title", "health.missing_hint");
        for (note_id, files) in &facts.lacking {
            view.rows.push(line(name_of(app, ItemKind::Note, note_id, None)));
            view.rows.extend(files.iter().map(|id| Row { indent: 3, ..line(name_of(app, ItemKind::File, id, Some(note_id))) }));
        }
    }
    if view.rows.is_empty() && !has_error {
        view.rows.push(Row { text: say("health.healthy"), ..Row::default() });
    }

    view.escape = Some(Deed::Close);
    view.buttons = vec![(say("close"), Deed::Close)];
    if let Some(item) = found.unverified.get(dialog.selected.min(found.unverified.len().saturating_sub(1))) {
        view.buttons.push((say("health.fetch_again"), Deed::FetchAgain));
        // A version or a file never changes, so there is nothing newer to put there
        if matches!(item.kind, ItemKind::Note | ItemKind::Search) {
            view.buttons.push((say("health.replace"), Deed::AskToReplace));
        }
    }
    view
}

fn selected(app: &App) -> Option<UnverifiedItem> {
    let mut unverified = find(app).ok()?.unverified;
    let at = app.account.dialog.as_ref()?.selected.min(unverified.len().checked_sub(1)?);
    Some(unverified.swap_remove(at))
}

pub(super) fn name_of_selected(app: &App) -> Option<String> {
    let item = selected(app)?;
    Some(name_of(app, item.kind, &item.id, item.note_id.as_deref()))
}

pub(super) fn fetch_again(app: &mut App) {
    let Some(item) = selected(app) else { return };
    if app.account.job.is_some() {
        return say_stopped(app, stop_text(StopReason::AlreadySyncing));
    }
    if let Some(dialog) = &mut app.account.dialog {
        dialog.is_busy = true;
        (dialog.stop, dialog.said) = (None, None);
    }
    if let Err(error) = start(app, Task::FetchAgain { kind: item.kind, id: item.id }) {
        say_stopped(app, super::texts::move_stop_text(super::job::stop_of(&error)));
    }
}

/// What came of it. The list shows the rest
pub(super) fn see_fetched(app: &mut App, found: FetchedAgain) {
    say_here(app, match found {
        FetchedAgain::Stored => "health.fetched",
        FetchedAgain::NotThere => "health.not_on_server",
        FetchedAgain::Failed => "health.not_fetched",
    });
}

/// Say what came of it in the dialogue, or in the status bar if that is closed.
fn say_here(app: &mut App, key: &str) {
    match &mut app.account.dialog {
        Some(dialog) => {
            dialog.is_busy = false;
            dialog.said = Some(say(key));
        }
        None => app.notify(say(key)),
    }
}

pub(super) fn replace_selected(app: &mut App) {
    let replaced = (|| {
        let (db, key) = (app.db.as_ref().context("The vault is locked")?, app.key.as_ref().context("The vault is locked")?);
        match selected(app) {
            Some(item) => replace_with_own(db.connection(), key, item.kind, &item.id),
            None => Ok(false),
        }
    })();
    open(app, Screen::Health);
    match replaced {
        Ok(is_replaced) => {
            say_here(app, if is_replaced { "health.replaced" } else { "health.no_copy" });
            super::read_facts(app);
            if is_replaced {
                app.sync_requested = Some(app.sync_requested.unwrap_or(false));
            }
        }
        Err(error) => {
            app.debug_log(&format!("[Account] The server's copy can't be replaced: {error:#}"));
            say_stopped(app, stop_text(StopReason::Failed));
        }
    }
}

/// What is said at a note whose changes don't leave this device
pub fn unsent_notice(app: &App, id: &str) -> Option<String> {
    app.account.facts.unsent.contains(id).then(|| format!("{} H: {}", say("note.unsent"), say("note.settle")))
}

pub fn open_unsent_notice(app: &App) -> Option<String> {
    unsent_notice(app, app.editing_note_id.as_ref()?)
}
