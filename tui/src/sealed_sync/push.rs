//! What this device has that the server hasn't taken yet goes up: deletions by themselves, as
//! they make room, then files, then notes with their versions, then searches. An answer is about
//! what was sent, and the item here may have changed since, so it's stored for that token and no
//! other.
//!
//! Nothing says that a request was sent. If no answer comes, the next sync sends the same tokens
//! again, and the server takes them as what it has already.

use anyhow::Result;

use super::files::{files_to_send, send_files, send_named};
use super::notes::{apply_note, is_from_here, own_body, Arrival, TheirNote};
use super::pull::note_skipped;
use super::records::{is_held_now, CONTRADICTION, NO_HEAD};
use super::run::{stop_for, ItemName, Run, StopReason};
use super::searches::{apply_search, search_accepted};
use super::versions::version_accepted;
use crate::models::validation::is_uuid;
use crate::repository::sealed::{ItemKind, StoredDeletion};
use crate::repository::sealed_state::{has_same_contents, HeldNote};
use crate::repository::sealed_work::{Place, UnsentNote};
use crate::repository::StoredNote;
use crate::sealed_body::{Body, NoteBody};
use crate::sealed_client::counted_size;
use crate::sealed_items::{NoteRefusal, OutgoingItem, SealedItems, UnsendableItem};
use crate::sealed_replies::{PushOutcome, RefusedAs, ServersCopy, MAX_MISSING_BLOBS};

/// So that a crowd of small items isn't sealed all at once
const MAX_ITEMS_AT_ONCE: usize = 200;
/// The client cuts it for the server
const MAX_BYTES_AT_ONCE: usize = 4 * 1024 * 1024;

pub fn push(run: &mut Run<'_>) -> Result<()> {
    send_deletions(run)?;
    let files = files_to_send(run)?;
    send_files(run, &files)?;
    send_notes(run)?;

    let mut batch = Batch::default();
    for id in run.read(|| run.sealed().unsent_searches())? {
        if let Some(outgoing) = seal_now(run, ItemKind::Search, &id, true)? {
            batch.add(run, outgoing)?;
        }
    }
    batch.send(run)?;
    run.require_sense()
}

fn send_deletions(run: &mut Run<'_>) -> Result<()> {
    let mut batch = Batch { is_of_deletions: true, ..Default::default() };
    for (kind, id) in run.read(|| run.sealed().unsent_deletions())? {
        if !is_uuid(&id) {
            // No other device can have an item with such an id, so there is nobody to tell
            run.store(|run| match run.sealed().deletion(kind, &id)? {
                Some(deletion) => run.sealed().record_deletion(&StoredDeletion { sent: true, ..deletion }),
                None => Ok(()),
            })?;
        } else if let Some(outgoing) = seal_now(run, kind, &id, true)? {
            batch.add(run, outgoing)?;
        }
    }
    batch.send(run)
}

/// Each unsent note goes with its unsent versions, and the unsent versions of the others after
/// them.
fn send_notes(run: &mut Run<'_>) -> Result<()> {
    let mut batch = Batch::default();
    let mut with_versions = run.read(|| run.sealed().notes_with_unsent_versions())?.into_iter().peekable();
    let mut lists = Lists::default();
    let mut place = Place::start();
    // Both are in the order of the ids, so that none has to be looked for
    while let Some(notes) = run.read(|| run.sealed().unsent_notes(&mut place))? {
        for note in notes {
            while let Some(id) = with_versions.next_if(|id| *id < note.id) {
                send_versions(run, &mut batch, &id, false)?;
            }
            let goes = lists.complete(run, &note)? && match seal_now(run, ItemKind::Note, &note.id, true)? {
                Some(outgoing) => {
                    batch.add(run, outgoing)?;
                    true
                }
                None => false,
            };
            if with_versions.next_if(|id| *id == note.id).is_some() {
                send_versions(run, &mut batch, &note.id, goes)?;
            }
        }
    }
    for id in with_versions {
        send_versions(run, &mut batch, &id, false)?;
    }
    batch.send(run)
}

fn send_versions(run: &mut Run<'_>, batch: &mut Batch, note_id: &str, note_goes: bool) -> Result<()> {
    let ids = run.read(|| {
        let held = run.notes().held(note_id, run.key)?;
        if !note_goes && !is_on_server(run, &held) {
            return Ok(Vec::new());
        }
        run.versions().unsent_ids(note_id)
    })?;
    for id in ids {
        if let Some(outgoing) = seal_now(run, ItemKind::Version, &id, true)? {
            batch.add(run, outgoing)?;
        }
    }
    Ok(())
}

/// Whether the server has a note, by what is known here. It only skips a version of one that it
/// doesn't have. A version may name files that its note's list lacks, so it waits until that is
/// complete.
fn is_on_server(run: &Run<'_>, held: &HeldNote) -> bool {
    let is_whole = held.row.as_ref().is_some_and(|row| row.attachments_complete);
    if held.is_in_conflict {
        return is_whole && held.conflict.as_ref().is_some_and(|conflict| is_from_here(conflict, run) && !conflict.is_deletion());
    }
    is_whole && held.accepted.is_some() && !held.is_deleted_elsewhere
}

// ---------------------------------------------------------------- Lists of files

/// Whether a note may name fewer files than the server's copy isn't always known
/// (`Note::attachments_complete`). It goes only once it is, or its files would be lost everywhere.
#[derive(Default)]
struct Lists {
    has_just_failed: bool,
    has_ended: bool,
}

impl Lists {
    /// Ask for the server's copy of such a note, and complete the list from that. Says whether
    /// the note may go. The others wait for the next sync, and are named in the outcome.
    fn complete(&mut self, run: &mut Run<'_>, note: &UnsentNote) -> Result<bool> {
        if note.has_whole_list {
            return Ok(true);
        }
        let is_done = self.ask(run, &note.id)?;
        if is_done {
            run.outcome.incomplete_lists.remove(&note.id);
        } else {
            run.outcome.incomplete_lists.insert(note.id.clone());
        }
        Ok(is_done)
    }

    fn ask(&mut self, run: &mut Run<'_>, id: &str) -> Result<bool> {
        let read = run.read(|| run.notes().held(id, run.key))?;
        let Some(note) = read.note else {
            // It has no body, which is what holds it back
            return Ok(read.row.is_none_or(|row| row.attachments_complete));
        };
        if note.attachments_complete {
            return Ok(true);
        }
        if self.has_ended || !run.asked_for_files.insert(id.to_string()) {
            return Ok(false);
        }
        let servers = match run.client.item(&run.vault, ItemKind::Note.as_str(), id) {
            Ok(item) => item,
            Err(error) => {
                let error = error.into();
                let stop = stop_for(&error);
                if !stop.is_passing() {
                    return Err(error);
                }
                run.go_on_without(stop);
                self.has_ended = self.has_just_failed || stop.reason == StopReason::Busy;
                self.has_just_failed = true;
                return Ok(false);
            }
        };
        self.has_just_failed = false;
        let Some(item) = servers else {
            run.store(|run| run.notes().vouch_for_files(&note, run.key))?;
            return Ok(true);
        };
        let keys = run.keys.clone();
        let body = match SealedItems::new(run.key, &keys).open(&item) {
            Ok(Some(body)) if TheirNote::of(&body).is_some() => body,
            Ok(_) => return Ok(false),
            Err(refusal) => {
                run.report_unverified(ItemKind::Note, id, Some(&item.rev), &refusal.to_string())?;
                return Ok(false);
            }
        };
        run.store(|run| {
            // The rules come first, as for any copy: completing the list is a change, and would
            // make a conflict of a note that only has to be taken
            run.store_item(ItemKind::Note, id, Some(&item.rev), |run| {
                let Some(theirs) = TheirNote::of(&body) else { return Ok(()) };
                apply_note(run, id, theirs, &Arrival { is_answer: true, ancestor: None })?;
                let held = run.notes().held(id, run.key)?;
                let Some(note) = held.note.filter(|_| held.is_unsent && !held.is_in_conflict) else {
                    return Ok(());
                };
                let files = match &body {
                    Body::Note(body) => body.attachments.as_slice(),
                    _ => &[],
                };
                run.notes().complete_files(&note, files, run.key)?;
                Ok(())
            })
        })?;
        let held = run.read(|| run.notes().held(id, run.key))?;
        Ok(held.row.is_none_or(|row| row.attachments_complete))
    }
}

// ---------------------------------------------------------------- Sealing

/// Seal an item, or its deletion, as it is now, if it's still to be sent. One that is held back
/// or that this sync has given up isn't; `minds_records` is false for one that went up before in
/// this sync. One that no client could read is held back at once: no server has to say so.
fn seal_now(run: &mut Run<'_>, kind: ItemKind, id: &str, minds_records: bool) -> Result<Option<OutgoingItem>> {
    if run.given_up.contains(&(kind, id.to_string())) {
        return Ok(None);
    }
    let sealed = run.sealed();
    let (stored, held_back, replaced) = run.read(|| {
        Ok((read_unsent(run, kind, id)?, sealed.held_back_item(kind, id)?, sealed.replaced_rev(kind, id)?))
    })?;
    let Some((stored, token)) = stored else {
        return Ok(None);
    };
    if minds_records && is_held_now(held_back.as_ref(), Some(&token), run.now()) {
        return Ok(None);
    }
    let keys = run.keys.clone();
    let items = SealedItems::new(run.key, &keys);
    let outgoing = match &stored {
        Unsent::Note(note) => items.seal_note(note),
        Unsent::Version(version) => items.seal_version(version).map_err(NoteRefusal::from),
        Unsent::Search(search) => items.seal_search(search).map_err(NoteRefusal::from),
        Unsent::Deletion(deletion) => items.seal_deletion(deletion).map_err(NoteRefusal::from),
    };
    match outgoing {
        Ok(mut outgoing) => {
            // The user chose to put this device's copy over one that didn't open. The server
            // takes an item only over what it says that it follows
            outgoing.item.ancestors.extend(replaced.filter(|rev| !outgoing.item.ancestors.contains(rev)));
            Ok(Some(outgoing))
        }
        // Since the list was looked at. It goes with the next sync
        Err(NoteRefusal::FilesIncomplete { .. }) => Ok(None),
        Err(NoteRefusal::Unsendable(UnsendableItem { field, .. })) => {
            run.hold_back(kind, id, Some(&token), field)?;
            Ok(None)
        }
    }
}

enum Unsent {
    Note(Box<StoredNote>),
    Version(Box<crate::repository::StoredVersion>),
    Search(Box<crate::repository::StoredSearch>),
    Deletion(StoredDeletion),
}

/// What is stored of something that is still to go, with its token
fn read_unsent(run: &Run<'_>, kind: ItemKind, id: &str) -> Result<Option<(Unsent, String)>> {
    match kind {
        ItemKind::Note => {
            let held = run.notes().held(id, run.key)?;
            // One that waits for the user isn't sent
            if held.row.is_some() && held.is_unsent && !held.is_in_conflict {
                return Ok(held.row.map(|row| (Unsent::Note(Box::new(row)), held.token)));
            }
            if held.row.is_some() {
                return Ok(None);
            }
        }
        ItemKind::Version => {
            let held = run.versions().held(id, run.key)?.filter(|version| !version.is_sent);
            return Ok(held.map(|version| (Unsent::Version(Box::new(version.row)), version.token)));
        }
        ItemKind::Search => {
            if let Some(search) = run.searches().held(id, run.key)? {
                return Ok(search.is_unsent.then(|| (Unsent::Search(Box::new(search.row)), search.token)));
            }
        }
        ItemKind::File => return Ok(None),
    }
    let deletion = run.sealed().held_deletion(kind, id, run.key)?.filter(|deletion| !deletion.sent);
    Ok(deletion.map(|deletion| {
        let token = deletion.token.clone().unwrap_or_default();
        (Unsent::Deletion(deletion), token)
    }))
}

// ---------------------------------------------------------------- Sending

/// Send what is sealed a request's worth at a time, so that neither all of it nor all answers are
/// held at once.
#[derive(Default)]
struct Batch {
    items: Vec<OutgoingItem>,
    size: usize,
    /// If the server calls all of those bad, that doesn't say yet that it makes no sense: the
    /// answer to something else will
    is_of_deletions: bool,
}

impl Batch {
    fn add(&mut self, run: &mut Run<'_>, outgoing: OutgoingItem) -> Result<()> {
        let size = counted_size(&outgoing.item);
        if self.size + size > MAX_BYTES_AT_ONCE || self.items.len() >= MAX_ITEMS_AT_ONCE {
            self.send(run)?;
        }
        self.items.push(outgoing);
        self.size += size;
        Ok(())
    }

    fn send(&mut self, run: &mut Run<'_>) -> Result<()> {
        let items = std::mem::take(&mut self.items);
        self.size = 0;
        if items.is_empty() {
            return Ok(());
        }
        let headless = send_once(run, items)?;
        if !self.is_of_deletions {
            run.require_sense()?;
        }

        // Their answer had no room for the server's copy. By itself each has
        for ItemName { kind, id, .. } in headless {
            let Some(outgoing) = seal_now(run, kind, &id, false)? else { continue };
            if !send_once(run, vec![outgoing])?.is_empty() {
                run.give_up(kind, &id, None, NO_HEAD)?;
            }
        }
        Ok(())
    }
}

/// Gives what was refused without the server's copy.
fn send_once(run: &mut Run<'_>, items: Vec<OutgoingItem>) -> Result<Vec<ItemName>> {
    let client = run.client.clone();
    let vault = run.vault.clone();
    let mut headless = Vec::new();
    for outcome in client.push_items(&vault, items.into_iter()) {
        settle(run, outcome?, &mut headless)?;
    }
    Ok(headless)
}

fn kind_of(outgoing: &OutgoingItem) -> ItemKind {
    ItemKind::of(&outgoing.item.kind).unwrap_or(ItemKind::Note) // It was made here
}

fn name_of(outgoing: &OutgoingItem) -> ItemName {
    ItemName { kind: kind_of(outgoing), id: outgoing.item.id.clone(), token: outgoing.token.clone() }
}

fn settle(run: &mut Run<'_>, outcome: PushOutcome, headless: &mut Vec<ItemName>) -> Result<()> {
    let PushOutcome { accepted, rejected, skipped, refused, missing_blobs } = outcome;
    run.got_through()?;
    for (outgoing, refused_as) in refused {
        let (kind, id, token) = (kind_of(&outgoing), &outgoing.item.id, Some(outgoing.token.as_str()));
        match refused_as {
            RefusedAs::TooLarge => run.hold_back(kind, id, token, "too_large")?,
            RefusedAs::BadRequest => run.accuse(kind, id, token)?,
        }
    }
    if !(accepted.is_empty() && rejected.is_empty() && skipped.is_empty()) {
        run.hold_accused()?;
    }

    if !(accepted.is_empty() && skipped.is_empty()) {
        run.store(|run| {
            // With the acceptances, as nothing says it again once those are stored
            for id in &missing_blobs {
                run.files().mark_owed(id)?;
            }
            for (outgoing, rev) in &accepted {
                // A version that lost its id to another says nothing about its own files
                let may_lack_more = missing_blobs.len() >= MAX_MISSING_BLOBS && !outgoing.item.blobs.is_empty() && *rev == outgoing.item.rev;
                if may_lack_more {
                    run.ask_again.push(name_of(outgoing));
                } else {
                    item_accepted(run, outgoing, rev)?;
                }
            }
            for outgoing in &skipped {
                if let Some(note_id) = &outgoing.item.note_id {
                    note_skipped(run, note_id)?;
                }
            }
            Ok(())
        })?;
        run.missing.extend(missing_blobs);
    }

    for (outgoing, servers) in rejected {
        match servers {
            ServersCopy::NotGiven => headless.push(name_of(&outgoing)),
            servers => apply_head(run, &outgoing, servers)?,
        }
        if run.given_up.contains(&(kind_of(&outgoing), outgoing.item.id.clone())) {
            run.store(|run| run.name_note(&outgoing.item))?;
        }
    }
    Ok(())
}

/// Send the files that the answers to the pushes named. If an answer had no room for all, the
/// same items are pushed again, which changes nothing there, and say the rest, until nothing is
/// left that this device can send. Until then they aren't marked as taken.
pub fn send_missing(run: &mut Run<'_>) -> Result<()> {
    let mut is_first = true;
    loop {
        let sent = send_named(run)?;
        let names = std::mem::take(&mut run.ask_again);
        if names.is_empty() {
            return Ok(());
        }
        // At first in any case, as files that went up before the push may have been among them
        if sent > 0 || is_first {
            is_first = false;
            let mut batch = Batch::default();
            for name in names {
                if let Some(outgoing) = seal_now(run, name.kind, &name.id, false)? {
                    batch.add(run, outgoing)?;
                }
            }
            batch.send(run)?;
            continue;
        }
        for name in names {
            // One that was changed since goes up as such
            if let Some(outgoing) = seal_now(run, name.kind, &name.id, false)?.filter(|outgoing| outgoing.token == name.token) {
                run.store(|run| item_accepted(run, &outgoing, &outgoing.item.rev))?;
            }
        }
    }
}

// ---------------------------------------------------------------- Taken by the server

/// Store that the server took an item, in the caller's transaction.
fn item_accepted(run: &mut Run<'_>, pushed: &OutgoingItem, rev: &str) -> Result<()> {
    let kind = kind_of(pushed);
    run.outcome.pushed += 1;
    run.outcome.pushed_notes += (kind == ItemKind::Note && !pushed.item.gone) as usize;
    run.store_item(kind, &pushed.item.id, Some(&pushed.item.rev), |run| match kind {
        _ if pushed.item.gone => deletion_accepted(run, kind, pushed),
        ItemKind::Version => version_accepted(run, pushed, rev),
        ItemKind::Search => search_accepted(run, &pushed.item.id, &pushed.token),
        ItemKind::Note | ItemKind::File => note_accepted(run, pushed),
    })
}

fn note_accepted(run: &mut Run<'_>, pushed: &OutgoingItem) -> Result<()> {
    let (id, token, now) = (&pushed.item.id, &pushed.token, run.now());
    run.clear_records(ItemKind::Note, id)?;
    let held = run.notes().held(id, run.key)?;
    if let Some(deletion) = held.deletion {
        // Deleted for good since
        if !deletion.sent {
            run.sealed().record_deletion(&StoredDeletion { accepted_token: Some(token.clone()), ..deletion })?;
        }
        return Ok(());
    }
    if held.row.is_none() {
        return Ok(());
    }
    if held.is_in_conflict {
        return run.notes().mark_earlier_accepted(id, token, held.is_only_binned(), now);
    }
    if held.token == *token {
        return run.notes().mark_accepted(id, token, &held.chain, now);
    }
    if held.is_unsent {
        let is_only_binned = is_only_binned_since(run, pushed, &held);
        run.notes().mark_earlier_accepted(id, token, is_only_binned, now)?;
    }
    Ok(())
}

/// Whether nothing has been done to a note since it was pushed but to put it into the bin.
/// Another device's deletion may take that along.
fn is_only_binned_since(run: &Run<'_>, pushed: &OutgoingItem, held: &HeldNote) -> bool {
    let items = SealedItems::new(run.key, &run.keys);
    let Ok(Some(Body::Note(sent))) = items.open(&pushed.item) else {
        return false;
    };
    let Some(own) = held.row.as_ref().and_then(|row| own_body(run, &row.id)) else {
        return false;
    };
    let flags = |body: &NoteBody| (body.pinned, body.archived, body.locked);
    own.deleted && !sent.deleted && flags(&own) == flags(&sent) && has_same_contents(&own, &sent)
}

fn deletion_accepted(run: &mut Run<'_>, kind: ItemKind, pushed: &OutgoingItem) -> Result<()> {
    let (id, token) = (&pushed.item.id, &pushed.token);
    run.clear_records(kind, id)?;
    if kind == ItemKind::Search && run.searches().held(id, run.key)?.is_some() {
        return search_accepted(run, id, token);
    }
    if kind == ItemKind::Note {
        let held = run.notes().held(id, run.key)?;
        if held.row.is_some() {
            // An import brought it back meanwhile, on top of the deletion
            if held.is_unsent && held.chain.contains(token) {
                run.notes().mark_earlier_accepted(id, token, held.is_only_binned(), run.now())?;
            }
            return Ok(());
        }
    }
    let Some(deletion) = run.sealed().held_deletion(kind, id, run.key)? else {
        return Ok(());
    };
    if deletion.token.as_ref() == Some(token) {
        run.sealed().record_deletion(&StoredDeletion { sent: true, accepted_token: Some(token.clone()), ..deletion })
    } else if !deletion.sent {
        run.sealed().record_deletion(&StoredDeletion { accepted_token: Some(token.clone()), ..deletion })
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- Refused for what the server has

/// The server's copy goes through the same rules as one that is pulled.
fn apply_head(run: &mut Run<'_>, pushed: &OutgoingItem, servers: ServersCopy) -> Result<()> {
    let (kind, id) = (kind_of(pushed), pushed.item.id.as_str());
    let ServersCopy::Item { head, ancestor } = servers else {
        return run.give_up(kind, id, None, "unreadable");
    };
    let keys = run.keys.clone();
    let items = SealedItems::new(run.key, &keys);
    let body = match items.open(&head) {
        Ok(Some(body)) => body,
        Ok(None) => return run.give_up(kind, id, Some(&head.rev), "unreadable"),
        Err(refusal) => return run.give_up(kind, id, Some(&head.rev), &refusal.to_string()),
    };
    // It was told that the push is built on this very state, and refused it all the same
    if head.rev == pushed.item.rev || pushed.item.ancestors.contains(&head.rev) {
        return run.give_up(kind, id, Some(&head.rev), CONTRADICTION);
    }
    let ancestor = ancestor.and_then(|ancestor| match items.open(&ancestor) {
        Ok(Some(Body::Version(version))) => Some(version),
        _ => None,
    });
    run.store(|run| {
        run.store_item(kind, id, Some(&head.rev), |run| {
            match TheirNote::of(&body) {
                Some(theirs) if kind == ItemKind::Note => {
                    apply_note(run, id, theirs, &Arrival { is_answer: true, ancestor: ancestor.as_ref() })?;
                }
                _ => apply_search(run, id, &body, true)?,
            }
            run.clear_records(kind, id)
        })
    })
}
