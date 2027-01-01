//! What the server has that this device doesn't, page by page. Each page is opened, applied and
//! let go before the next is asked for, and the cursor moves on with what it follows: a sync that
//! ends in between gets that page again, which changes nothing.

use std::collections::HashSet;

use anyhow::Result;

use super::files::may_have_arrived;
use super::{join, FetchedAgain};
use super::notes::{apply_note, Arrival, TheirNote};
use super::run::{Run, StopReason, SyncStopped};
use super::searches::apply_search;
use super::versions::{apply_version, apply_waiting};
use crate::repository::sealed::{ItemKind, NO_HEAD};
use crate::repository::sealed_state::HeldNote;
use crate::repository::sync::SyncRepository;
use crate::sealed_body::Body;
use crate::sealed_client::MAX_PAGE_ITEMS;
use crate::sealed_join_rules::ServerItem;
use crate::sealed_items::{stored_chain, OpeningRefusal, SealedItem, SealedItems};
use crate::sealed_replies::UnreadableItem;
use crate::ui::operations::sync::settle_held_deletions;

/// How many items are stored in one transaction. The user's own saves go in between two
const ITEMS_AT_ONCE: usize = 25;

/// How long a device goes by its cursor alone. What it has missed, for whatever reason, it then
/// finds
const DAYS_BETWEEN_FULL_PULLS: i64 = 30;

/// A server says at first how much is left. It may get more meanwhile, but a pull ends, whatever
/// it says later.
pub fn items_at_most(remaining: u64) -> u64 {
    remaining.saturating_mul(2).saturating_add(10_000)
}

/// Where a pull goes on from
struct Begun {
    cursor: String,
    /// It's one from the beginning. That, once begun, goes on from its own cursor until it
    /// reaches the end.
    is_whole: bool,
    /// How many of those there have been, by which it's told from the next
    full_pulls: i64,
}

fn begin(run: &mut Run<'_>) -> Result<Begun> {
    run.store(|run| {
        let device = run.sealed().device()?.ok_or(SyncStopped::from(StopReason::Left))?;
        let anew = |run: &mut Run<'_>| {
            run.sealed().begin_full_pull()?;
            Ok(Begun { cursor: String::new(), is_whole: true, full_pulls: device.full_pulls + 1 })
        };
        if std::mem::take(&mut run.is_full) {
            return anew(run);
        }
        let cursor = device.cursor.clone().unwrap_or_default();
        let full_pulls = device.full_pulls;
        match device.last_full_pull {
            // The clock may have been wrong then, or be now
            Some(last) if !device.is_pulling_all && (run.now() - last).abs() < chrono::Duration::days(DAYS_BETWEEN_FULL_PULLS) => {
                Ok(Begun { cursor, is_whole: false, full_pulls })
            }
            Some(_) if !device.is_pulling_all => anew(run),
            _ => Ok(Begun { cursor, is_whole: true, full_pulls }),
        }
    })
}

pub fn pull(run: &mut Run<'_>, on_page: &mut dyn FnMut(usize, u64)) -> Result<()> {
    let Begun { mut cursor, mut is_whole, mut full_pulls } = begin(run)?;
    let mut followed = HashSet::new();
    let mut seen = 0;
    let mut limit = None;
    loop {
        followed.insert(cursor.clone());
        let page = run.client.pull(&run.vault, &cursor, MAX_PAGE_ITEMS)?;
        // Each page may look right by itself while the server goes round in a circle
        if page.has_more && followed.contains(&page.next_cursor) {
            return Err(SyncStopped::from(StopReason::UnreadableReply).into());
        }
        let count = page.items.len() + page.unreadable.len();
        seen += count as u64;
        if seen > *limit.get_or_insert(items_at_most(page.remaining)) {
            return Err(SyncStopped::from(StopReason::UnreadableReply).into());
        }
        run.pull_answered()?;
        run.outcome.inbox_count = Some(page.inbox_count);
        run.brought.clear();
        apply_items(run, page.items)?;
        let goes_on = run.store(|run| {
            for item in &page.unreadable {
                record_unreadable(run, item)?;
            }
            let device = run.sealed().device()?.ok_or(SyncStopped::from(StopReason::Left))?;
            if device.full_pulls != full_pulls || device.cursor.unwrap_or_default() != cursor {
                return Ok(false);
            }
            run.sealed().set_cursor(Some(&page.next_cursor))?;
            for (kind, id) in std::mem::take(&mut run.brought) {
                run.sealed().mark_brought(kind, &id)?;
            }
            if !page.has_more {
                // One that was deleted here meanwhile and made again doesn't come from the server
                for note_id in run.sealed().notes_no_longer_waited_for()? {
                    apply_waiting(run, &note_id)?;
                }
                // Nothing the server says takes notes away at once: only now is it known how many
                let settled = settle_held_deletions(&run.notes(), run.now(), run.key)?;
                run.outcome.pulled += settled.applied;
                run.outcome.pulled_notes += settled.applied;
                run.outcome.held_deletions = settled.waiting;
                SyncRepository::new(run.conn).record_sealed_pull(run.now())?;
                if is_whole {
                    if run.is_joining {
                        join::finish(run)?;
                    } else {
                        run.has_more_to_push |= run.notes().send_what_nobody_has()?;
                    }
                    run.sealed().set_last_full_pull(run.now())?;
                }
            }
            Ok(true)
        })?;
        on_page(count, page.remaining);
        if !goes_on {
            // A restored backup has everything pulled from the beginning, also when it comes in
            // the middle of a pull
            Begun { cursor, is_whole, full_pulls } = begin(run)?;
            followed.clear();
            (seen, limit) = (0, None);
            continue;
        }
        if !page.has_more {
            return Ok(());
        }
        cursor = page.next_cursor;
    }
}

fn record_unreadable(run: &mut Run<'_>, item: &UnreadableItem) -> Result<()> {
    match (item.kind.as_deref().and_then(ItemKind::of), &item.id) {
        (Some(kind), Some(id)) if kind != ItemKind::File => {
            run.record_unverified(kind, id, item.rev.as_deref(), "unreadable")?;
            came_from_server(run, kind, id)
        }
        _ => {
            run.outcome.nameless += 1;
            Ok(())
        }
    }
}

type Opened = (SealedItem, ItemKind, Result<Option<Body>, OpeningRefusal>);

/// Items are opened outside the transaction, which reads what it goes by and decides.
fn apply_items(run: &mut Run<'_>, items: Vec<SealedItem>) -> Result<()> {
    let keys = run.keys.clone();
    let opener = SealedItems::new(run.key, &keys);
    let mut items = items.into_iter().peekable();
    while items.peek().is_some() {
        let opened: Vec<Opened> = items.by_ref()
            // One of a kind that a later client has added means nothing here, and is no fault
            .filter_map(|item| ItemKind::of(&item.kind).map(|kind| (item, kind)))
            .take(ITEMS_AT_ONCE)
            .map(|(item, kind)| {
                let body = opener.open(&item);
                (item, kind, body)
            })
            .collect();
        run.store(|run| opened.iter().try_for_each(|opened| apply_opened(run, opened).map(|_| ())))?;
    }
    Ok(())
}

/// Store an item that a server has, by the rules for its kind, in the caller's transaction. Says
/// whether it could be opened.
fn apply_opened(run: &mut Run<'_>, (item, kind, body): &Opened) -> Result<bool> {
    let (kind, id) = (*kind, item.id.as_str());
    let body = match body {
        Ok(Some(body)) => body,
        Ok(None) => return Ok(false),
        Err(refusal) => {
            (run.log)(&format!("Sealed sync - {} {id} can't be verified: {refusal}", kind.as_str()));
            run.record_unverified(kind, id, Some(&item.rev), &refusal.to_string())?;
            run.name_note(item)?;
            came_from_server(run, kind, id)?;
            return Ok(false);
        }
    };
    run.store_item(kind, id, Some(&item.rev), |run| {
        if run.is_joining {
            settle_first(run, kind, id, body)?;
        }
        match (kind, body) {
            (ItemKind::Version, Body::Version(body)) => apply_version(run, item, body)?,
            (ItemKind::Search, body) => apply_search(run, id, body, false)?,
            (ItemKind::Note, body) => {
                if let Body::Note(body) = body {
                    may_have_arrived(run, body.attachments.iter().map(|file| file.id.as_str()));
                }
                if let Some(theirs) = TheirNote::of(body) {
                    apply_note(run, id, theirs, &Arrival::default())?;
                }
            }
            _ => {}
        }
        // Also one that came with the answer to a push of this sync
        run.sealed().forget_bad_copy(kind, id)
    })?;
    run.name_note(item)?;
    came_from_server(run, kind, id)?;
    Ok(true)
}

/// See `join::settle_first`. A version doesn't wait for anything.
fn settle_first(run: &mut Run<'_>, kind: ItemKind, id: &str, body: &Body) -> Result<()> {
    let (modified_at, token, chain) = match body {
        Body::Note(body) => (Some(body.modified_at), &body.content_hash, &body.hash_chain),
        Body::Search(body) => ((!body.deleted).then_some(body.modified_at), &body.content_hash, &body.hash_chain),
        Body::Deletion(body) => (None, &body.content_hash, &body.hash_chain),
        Body::Version(_) => return Ok(()),
    };
    let chain = stored_chain(token, chain);
    let modified_at = modified_at.map(|at| at.to_rfc3339());
    let server = modified_at.as_deref().map_or(ServerItem::Gone, |modified_at| ServerItem::Live { modified_at, chain: &chain });
    let note = match body {
        Body::Note(body) => Some(body),
        _ => None,
    };
    join::settle_first(run, kind, id, &server, &chain, note)
}

/// While this device joins, the server is known to have something under this id once the cursor is stored
/// that says so. What still waits here for it waits for something that can't be read, or couldn't be stored.
fn came_from_server(run: &mut Run<'_>, kind: ItemKind, id: &str) -> Result<()> {
    if !run.is_joining || !matches!(kind, ItemKind::Note | ItemKind::Search) {
        return Ok(());
    }
    join::settle_first(run, kind, id, &ServerItem::Unverified, &[], None)?;
    run.brought.push((kind, id.to_string()));
    Ok(())
}

/// Ask for one item again that couldn't be verified. If it can be now, it's stored by the rules of any pull.
pub fn pull_one(run: &mut Run<'_>, kind: ItemKind, id: &str) -> Result<FetchedAgain> {
    let Some(item) = run.client.item(&run.vault, kind.as_str(), id)? else {
        run.store(|run| run.sealed().forget_bad_copy(kind, id))?;
        return Ok(FetchedAgain::NotThere);
    };
    let keys = run.keys.clone();
    let body = SealedItems::new(run.key, &keys).open(&item);
    let is_stored = run.store(|run| apply_opened(run, &(item, kind, body)))? && !run.given_up.contains(&(kind, id.to_string()));
    Ok(if is_stored { FetchedAgain::Stored } else { FetchedAgain::Failed })
}

// ---------------------------------------------------------------- Notes that a server lost

/// The token of a note that is as the server took it, by what is stored here
fn clean_token(held: &HeldNote) -> Option<&String> {
    (held.row.is_some() && !held.is_unsent && !held.is_deleted_elsewhere).then_some(&held.token)
}

/// The server skipped a version, which it does if it lacks the note or holds its deletion. If it
/// has said since that it has the note, it contradicts itself. That is told, and the version goes
/// again with the next sync.
pub fn version_skipped(run: &mut Run<'_>, version: &SealedItem) -> Result<()> {
    let Some(note_id) = &version.note_id else { return Ok(()) };
    let held = run.notes().held(note_id, run.key)?;
    let Some(token) = clean_token(&held) else { return Ok(()) };
    match run.asked_for.get(note_id) {
        None => {
            run.skipped.insert(note_id.clone(), token.clone());
            return Ok(());
        }
        // What the server said was of another state
        Some(asked) if asked != token => return Ok(()),
        Some(_) => {}
    }
    run.given_up.insert((ItemKind::Version, version.id.clone()));
    if !run.sealed().report_unverified(ItemKind::Version, &version.id, None, NO_HEAD)? {
        run.outcome.unrecorded += 1;
    }
    run.name_note(version)
}

/// Ask for those notes. One that the server doesn't have goes up again as it is. This comes after
/// the pull, as that brings the deletion if there is one: marked as unsent before, a note that
/// was deleted elsewhere would look as if the server lacked it. A deletion that comes after the
/// server said so still wins, as nobody has edited the note.
pub fn ask_for_skipped(run: &mut Run<'_>) -> Result<()> {
    for (id, token) in std::mem::take(&mut run.skipped) {
        if clean_token(&run.read(|| run.notes().held(&id, run.key))?) != Some(&token) {
            continue;
        }
        run.asked_for.insert(id.clone(), token.clone());
        match run.client.item(&run.vault, ItemKind::Note.as_str(), &id)? {
            Some(item) => {
                apply_items(run, vec![item])?;
                run.has_more_to_push |= run.read(|| {
                    Ok(clean_token(&run.notes().held(&id, run.key)?).is_some() && !run.versions().unsent_ids(&id)?.is_empty())
                })?;
            }
            None => run.store(|run| {
                if clean_token(&run.notes().held(&id, run.key)?) != Some(&token) {
                    return Ok(());
                }
                run.has_more_to_push = true;
                run.notes().mark_unsent(&id, &token, None)
            })?,
        }
    }
    Ok(())
}
