//! What a sync does with a saved search that a server has. As with a note, but nobody is asked:
//! of two changes the later wins. A deleted search keeps its row here, which says so.

use anyhow::Result;
use chrono::{DateTime, Utc};

use super::run::Run;
use crate::chain::{place_on, ChainItem};
use crate::crypto::sealed::new_token;
use crate::pull_rules::{decide_pull, PullAction, RemoteItem};
use crate::repository::sealed::ItemKind;
use crate::repository::sealed_state::HeldSearch;
use crate::repository::StoredSearch;
use crate::sealed_body::{as_read_back, Body, DeletionBody, SearchBody};
use crate::sealed_items::{stored_chain, SealedItems};

/// Runs in the caller's transaction. `is_answer` says that it came with a refused push.
pub fn apply_search(run: &mut Run<'_>, id: &str, body: &Body, is_answer: bool) -> Result<()> {
    let searches = run.searches();
    let held = searches.held(id, run.key)?;
    match body {
        Body::Search(body) => {
            let chain = stored_chain(&body.content_hash, &body.hash_chain);
            let Some(held) = held else {
                return take(run, body);
            };
            if held.token == body.content_hash {
                // What it lacked has arrived, if the answer to that was lost
                if held.is_only_missing || (!held.is_unsent && !says_the_same(run, &held.row, body)) {
                    return take(run, body);
                }
                return searches.mark_known(id, &held.token);
            }
            match decide_pull(&held.local(), &RemoteItem::Live { token: body.content_hash.clone(), chain: chain.clone() }) {
                PullAction::Take => take(run, body),
                PullAction::Push => push(run, held, &body.content_hash, is_answer),
                PullAction::Conflict if is_later(&held.row, body.modified_at) => rebase(run, held, &chain),
                PullAction::Conflict => take(run, body),
                // Those are for other states than a row and a live copy
                PullAction::Ignore | PullAction::Report | PullAction::Delete | PullAction::Rebase | PullAction::ResendDeletion => Ok(()),
            }
        }
        Body::Deletion(body) => {
            let chain = stored_chain(&body.content_hash, &body.hash_chain);
            let Some(held) = held else {
                return Ok(());
            };
            if held.token == body.content_hash {
                return searches.mark_known(id, &held.token);
            }
            // Deleted on both sides: the server's says it as well as this one
            if held.row.deleted {
                return delete(run, held, body, &chain);
            }
            match decide_pull(&held.local(), &RemoteItem::Gone { token: body.content_hash.clone(), chain: chain.clone() }) {
                PullAction::Delete => delete(run, held, body, &chain),
                PullAction::Rebase => rebase(run, held, &chain),
                PullAction::Push => push(run, held, &body.content_hash, is_answer),
                PullAction::Ignore | PullAction::Report | PullAction::Take | PullAction::Conflict | PullAction::ResendDeletion => Ok(()),
            }
        }
        Body::Note(_) | Body::Version(_) => Ok(()),
    }
}

fn says_the_same(run: &Run<'_>, own: &StoredSearch, theirs: &SearchBody) -> bool {
    // As another device would read it
    let own = SealedItems::new(run.key, &run.keys).body_of_search(own).ok().and_then(|own| as_read_back(&Body::Search(own)));
    let said = |body: &SearchBody| (body.name.clone(), body.query.clone(), body.order, body.deleted, body.extra.clone());
    matches!(own, Some(Body::Search(own)) if said(&own) == said(theirs))
}

/// On a tie the server's wins, and so it does over a date that can't be read.
fn is_later(own: &StoredSearch, theirs: DateTime<Utc>) -> bool {
    own.modified_at.parse::<DateTime<Utc>>().is_ok_and(|own| own > theirs)
}

fn take(run: &mut Run<'_>, body: &SearchBody) -> Result<()> {
    let keys = run.keys.clone();
    let taken = SealedItems::new(run.key, &keys).search_from(body, run.now())?;
    run.sealed().take_deletion(ItemKind::Search, &body.id)?;
    run.outcome.pulled += 1;
    run.searches().put(&taken)
}

/// The server is behind this device.
fn push(run: &mut Run<'_>, held: HeldSearch, token: &str, is_answer: bool) -> Result<()> {
    if held.is_unsent && held.accepted.as_deref() == Some(token) {
        run.has_more_to_push |= is_answer;
        return Ok(());
    }
    run.has_more_to_push = true;
    let (id, is_unchanged) = (held.row.id.clone(), !held.is_unsent || held.is_only_missing);
    run.searches().put(&StoredSearch {
        content_hash: Some(held.token),
        sync_hash: Some(token.to_string()),
        needs_sync: true,
        ..held.row
    })?;
    if is_unchanged { run.searches().mark_only_missing(&id) } else { Ok(()) }
}

/// This device's own goes on, on top of the server's side.
fn rebase(run: &mut Run<'_>, held: HeldSearch, their_chain: &[String]) -> Result<()> {
    let item = ChainItem { accepted_token: held.accepted.as_deref(), ..Default::default() };
    let revision = place_on(&item, their_chain, &new_token());
    run.has_more_to_push = true;
    run.searches().put(&StoredSearch {
        content_hash: Some(revision.content_hash),
        parent_hash: revision.parent_hash,
        hash_chain: Some(serde_json::to_string(&revision.hash_chain)?),
        sync_hash: their_chain.first().cloned(),
        needs_sync: true,
        ..held.row
    })
}

fn delete(run: &mut Run<'_>, held: HeldSearch, body: &DeletionBody, chain: &[String]) -> Result<()> {
    if !held.row.deleted {
        run.outcome.pulled += 1;
    }
    run.searches().put(&StoredSearch {
        deleted: true,
        deleted_at: held.row.deleted_at.clone().or(Some(body.deleted_at.to_rfc3339())),
        synced_at: Some(run.now().to_rfc3339()),
        needs_sync: false,
        content_hash: chain.first().cloned(),
        parent_hash: chain.get(1).cloned(),
        hash_chain: Some(serde_json::to_string(chain)?),
        sync_hash: chain.first().cloned(),
        ..held.row
    })
}

/// The server took a search that was pushed.
pub fn search_accepted(run: &mut Run<'_>, id: &str, token: &str) -> Result<()> {
    run.clear_records(ItemKind::Search, id)?;
    let Some(held) = run.searches().held(id, run.key)? else {
        return Ok(());
    };
    let is_same = held.token == token;
    if !is_same && !held.is_unsent {
        return Ok(());
    }
    run.searches().put(&StoredSearch {
        content_hash: Some(held.token),
        hash_chain: Some(serde_json::to_string(&held.chain)?),
        sync_hash: Some(token.to_string()),
        synced_at: Some(run.now().to_rfc3339()),
        needs_sync: !is_same,
        ..held.row
    })
}
