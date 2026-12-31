//! What a sync does with the versions in a note's history. One never changes, and is known by
//! its id. All of it runs in the caller's transaction.

use anyhow::Result;

use super::run::Run;
use crate::chain::{resolve_version, HeldVersion, PulledVersion, VersionAction};
use crate::repository::sealed::ItemKind;
use crate::sealed_body::{Body, VersionBody};
use crate::sealed_items::{OutgoingItem, SealedItem, SealedItems};

/// Store a version that a server has. It may come before its note, and then waits for it.
pub fn apply_version(run: &mut Run<'_>, item: &SealedItem, body: &VersionBody) -> Result<()> {
    if !run.notes().exists(&body.note_id)? {
        return run.sealed().let_version_wait(&item.id, &body.note_id, &item.rev, &item.data);
    }
    store_version(run, body)
}

fn store_version(run: &mut Run<'_>, body: &VersionBody) -> Result<()> {
    let versions = run.versions();
    let held = versions.held(&body.version_key, run.key)?;
    let own = held.as_ref().map(|held| HeldVersion { id: &held.row.version_key, content_hash: Some(&held.token) });
    match resolve_version(own, PulledVersion { id: &body.version_key, content_hash: &body.content_hash }) {
        VersionAction::Ignore => {
            // One from a backup can have got another number there
            versions.set_number(&body.version_key, body.version)?;
            return versions.mark_pushed(std::slice::from_ref(&body.version_key));
        }
        VersionAction::Store => {}
        VersionAction::StoreAndRename => {
            versions.give_new_id(&body.version_key)?;
            run.has_more_to_push = true;
        }
    }
    let keys = run.keys.clone();
    versions.insert_from_server(&SealedItems::new(run.key, &keys).version_from(body, None)?)?;
    run.outcome.pulled += 1;
    Ok(())
}

/// A note has come, so the versions that waited for it go into its history.
pub fn apply_waiting(run: &mut Run<'_>, note_id: &str) -> Result<()> {
    let keys = run.keys.clone();
    let items = SealedItems::new(run.key, &keys);
    for (id, rev, data) in run.sealed().take_waiting_versions(note_id)? {
        let item = SealedItem {
            kind: ItemKind::Version.as_str().to_string(),
            id,
            note_id: Some(note_id.to_string()),
            rev,
            ancestors: Vec::new(),
            blobs: Vec::new(),
            gone: false,
            data,
        };
        // It opened when it came
        if let Ok(Some(Body::Version(body))) = items.open(&item) {
            store_version(run, &body)?;
        }
    }
    Ok(())
}

/// The server took a version that was pushed, or has another state under its id.
pub fn version_accepted(run: &mut Run<'_>, pushed: &OutgoingItem, rev: &str) -> Result<()> {
    let (versions, id) = (run.versions(), &pushed.item.id);
    run.clear_records(ItemKind::Version, id)?;
    // The id may be another version's by now
    if versions.held(id, run.key)?.is_none_or(|own| own.token != pushed.token) {
        return Ok(());
    }
    if rev == pushed.item.rev {
        return versions.mark_pushed(std::slice::from_ref(id));
    }
    run.has_more_to_push = true;
    versions.give_new_id(id)
}
