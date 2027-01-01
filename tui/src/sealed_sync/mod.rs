//! The sync of a device that has joined a sealed account (docs/sync-protocol.md, version 2).
//! `ui::operations::sync` calls it in place of version 1's, which such a device never runs.
//!
//! A sync is up to three rounds of push, pull and files. It can end anywhere, by an error or by
//! the program being closed, and the next goes on from what is stored. A push that ends early
//! doesn't keep the pull from being made, unless the reason is the account or this device.

pub mod files;
mod join;
pub mod lock;
mod notes;
mod pull;
mod push;
mod records;
pub mod run;
mod searches;
mod versions;

use anyhow::Result;
use rusqlite::Connection;

pub use files::STORAGE_QUOTA;
#[cfg(test)]
pub use join::join_with;
pub use join::{in_turn, join, join_with_own_key, Joiner, JoinResult};
pub use lock::{LOCK_SUFFIX, NOTE_LOCK_SUFFIX};
pub use pull::items_at_most;
use run::{stop_for, Run, SealedOutcome, Start, StopReason};
#[cfg(test)]
use run::SyncStopped;

use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::repository::{atomically, NoteRepository, SavedSearchRepository};
use crate::sealed_client::{SealedSyncError, VaultRef};
use crate::sealed_vault::{AccountKey, Envelope, OpenedWith};

const MAX_ROUNDS: usize = 3;

/// Hold an account's sync key from now on, as a device that has nothing from before, or has compared
/// all of it.
#[cfg(test)]
pub fn join_account(conn: &Connection, key: &AccountKey, local_key: &[u8; 32]) -> Result<()> {
    let _alone = lock::alone(conn).ok_or_else(|| SyncStopped::from(StopReason::AlreadySyncing))?;
    atomically(conn, || enter(conn, key, local_key))
}

/// Hold the key, in the caller's transaction.
fn enter(conn: &Connection, key: &AccountKey, local_key: &[u8; 32]) -> Result<()> {
    let sealed = SealedSyncRepository::new(conn);
    sealed.join(&key.sync_key, key.generation, &key.key_id, key.key_updated_at.as_deref(), local_key)?;
    // The password may have been changed since the key opened
    let is_own_password = match &key.opened {
        OpenedWith::Own(envelope) => Envelope::now(conn)? == *envelope,
        OpenedWith::Another | OpenedWith::Unknown => false,
    };
    sealed.settle_password(&VaultRef { generation: key.generation, key_id: key.key_id.clone() }, is_own_password)
}

/// Sync, and say what came of it. `on_page` hears of each page that is stored, with how many
/// items it had and how many are left.
pub fn sync_sealed(start: Start<'_>, on_page: &mut dyn FnMut(usize, u64)) -> SealedOutcome {
    sync_with(start, |run| rounds(run, on_page))
}

/// Only fetch the files that notes name and this device lacks, also those that the server didn't
/// have when it was asked before.
pub fn fetch_missing_files(start: Start<'_>) -> SealedOutcome {
    sync_with(start, |run| {
        run.check_vault()?;
        run.link.refused_uploads().sealed_files.forget();
        files::fetch_files(run)
    })
}

/// What came of asking once more for something that is out of step
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchedAgain {
    Stored,
    /// The server has nothing by that name any more
    NotThere,
    Failed,
}

/// Ask the server once more for an item, or for a file that this device lacks. While this device joins
/// nothing is asked: that brings everything anyway.
pub fn fetch_again(start: Start<'_>, kind: ItemKind, id: &str) -> (FetchedAgain, SealedOutcome) {
    let mut found = FetchedAgain::Failed;
    let outcome = sync_with(start, |run| {
        run.check_vault()?;
        if run.is_joining {
            return Ok(());
        }
        found = if kind == ItemKind::File {
            run.link.refused_uploads().sealed_files.forget();
            files::fetch_files(run)?;
            let is_lacking = run.outcome.lacking_files.iter().flatten().any(|(_, files)| files.iter().any(|file| file == id));
            match run.given_up.contains(&(kind, id.to_string())) {
                true => FetchedAgain::Failed,
                false if is_lacking => FetchedAgain::NotThere,
                false => FetchedAgain::Stored,
            }
        } else {
            pull::pull_one(run, kind, id)?
        };
        Ok(())
    });
    (if outcome.stopped.is_some() { FetchedAgain::Failed } else { found }, outcome)
}

fn sync_with<'a>(start: Start<'a>, work: impl FnOnce(&mut Run<'a>) -> Result<()>) -> SealedOutcome {
    let Some(_alone) = lock::alone(start.conn) else {
        return SealedOutcome { stopped: Some(StopReason::AlreadySyncing.into()), ..Default::default() };
    };
    sync_alone(start, work)
}

/// The same for who has the lock already
fn sync_alone<'a>(start: Start<'a>, work: impl FnOnce(&mut Run<'a>) -> Result<()>) -> SealedOutcome {
    let mut run = match Run::start(start) {
        Ok(run) => run,
        Err(error) => return stopped_by(SealedOutcome::default(), None, error),
    };
    if let Err(error) = work(&mut run) {
        let outcome = std::mem::take(&mut run.outcome);
        run.outcome = stopped_by(outcome, Some(&run), error);
    }
    // What is known not to be in step is told however the sync ended, but not of another account
    let has_left = run.outcome.stopped.is_some_and(|stop| stop.reason == StopReason::Left);
    if !has_left && !run.link.is_cancelled() {
        if let Err(error) = run.read_records() {
            (run.log)(&format!("Sealed sync - what isn't in step can't be read: {error:#}"));
        }
    }
    run.outcome
}

fn stopped_by(mut outcome: SealedOutcome, run: Option<&Run<'_>>, error: anyhow::Error) -> SealedOutcome {
    // A server that says its vault is another now is asked which, as that may be nothing that
    // passes
    let is_moved = matches!(error.downcast_ref(), Some(SealedSyncError::VaultChanged | SealedSyncError::KeyChanged));
    let stop = match run.filter(|_| is_moved).map(|run| run.check_vault()) {
        Some(Err(later)) => stop_for(&later),
        _ => stop_for(&error),
    };
    // A full account is what the user can do something about, so nothing that passes hides that
    let is_full = outcome.stopped.is_some_and(|before| before.reason == StopReason::OverQuota);
    if !(is_full && stop.is_passing()) {
        outcome.stopped = Some(stop);
    }
    outcome.error = Some(error);
    outcome
}

/// Whether a step got to its end. What only it ended for is named in the outcome.
fn got(run: &mut Run<'_>, step: impl FnOnce(&mut Run<'_>) -> Result<()>) -> Result<bool> {
    let Err(error) = step(run) else {
        return Ok(true);
    };
    let stop = stop_for(&error);
    if !stop.is_passing() {
        return Err(error);
    }
    run.go_on_without(stop);
    Ok(false)
}

fn rounds(run: &mut Run<'_>, on_page: &mut dyn FnMut(usize, u64)) -> Result<()> {
    run.check_vault()?;
    if run.is_full {
        run.link.refused_uploads().sealed_files.forget();
    }
    got(run, |run| run.send_owed_key())?;
    if run.is_joining {
        // Until all that the server has is here, nobody knows what may go up
        pull::pull(run, on_page)?;
        run.outcome.has_pulled = true;
    }
    for _ in 0..MAX_ROUNDS {
        run.has_more_to_push = false;
        let is_pushed = got(run, push::push)?;
        pull::pull(run, on_page)?;
        run.outcome.has_pulled = true;
        got(run, pull::ask_for_skipped)?;
        files::fetch_files(run)?;
        if !is_pushed || !got(run, push::send_missing)? || !run.has_more_to_push {
            run.has_more_to_push = false; // What is left then has a reason, which is told
            break;
        }
    }
    run.outcome.has_work_left = run.has_more_to_push;
    files::remove_freed(run)
}

/// Have this device's copy go up over one of the server's that can't be verified, as the user
/// chose. It becomes a change of its own, so that every device takes it. False if there is
/// nothing here to put there, or the note waits in a conflict, or nothing is wrong with it. While this
/// device joins too: what it holds is still to be compared.
pub fn replace_with_own(conn: &Connection, key: &[u8; 32], kind: ItemKind, id: &str) -> Result<bool> {
    atomically(conn, || {
        let sealed = SealedSyncRepository::new(conn);
        if sealed.is_joining()? || !sealed.unverified()?.iter().any(|item| item.kind == kind && item.id == id && item.rev.is_some()) {
            return Ok(false);
        }
        let is_changed = match kind {
            ItemKind::Note => NoteRepository::new(conn).put_forward(id, key)?,
            ItemKind::Search => SavedSearchRepository::new(conn).put_forward(id, key)?,
            // Those never change
            ItemKind::Version | ItemKind::File => false,
        };
        if is_changed {
            sealed.mark_replaced(kind, id)?;
        }
        Ok(is_changed)
    })
}
