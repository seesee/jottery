//! The sync of a device that has joined a sealed account, for the app and the commands. They
//! know version 1's outcome and errors, so what `crate::sealed_sync` found is told in those.

use std::time::Instant;

use anyhow::{Error, Result};
use chrono::Utc;
use rusqlite::Connection;
use rust_i18n::t;

use super::sync::{credentials, sync_vault, SyncCancelled, SyncLink, SyncOutcome, SyncRefused, SyncReport, MAX_RETRY_AFTER_SECONDS};
use crate::crypto::CryptoService;
use crate::models::sync::InboxItem;
use crate::repository::account_answers::{AccountAnswers, Answer};
use crate::repository::attachment::AttachmentRepository;
use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::sealed_sync::run::{SealedOutcome, Start, StopReason, SyncStopped};
use crate::ui::app::App;
use crate::sealed_account::{look, unfinished, Looked, Need, OnPage};
use crate::sealed_move::MovePurpose;
use crate::sealed_sync::{fetch_missing_files, sync_sealed, Joiner, JoinResult, STORAGE_QUOTA};
use crate::ui::account::{texts::stop_text, LookFirst};

/// How long to wait for another sync of the same vault, and for a server that is busy and
/// doesn't say
const SECONDS_FOR_ANOTHER: u64 = 10;
const SECONDS_IF_BUSY: u64 = 60;

/// Sync, all over again from the beginning if `is_full`.
pub(super) fn sync_sealed_vault(
    conn: &Connection,
    crypto: &CryptoService,
    key: &[u8; 32],
    is_full: bool,
    log: &dyn Fn(&str),
    link: &SyncLink,
    now: Instant,
) -> Result<SyncReport> {
    let (endpoint, api_key) = credentials(conn, crypto, key)?;
    let start = Start { conn, key, link, log, clock: &Utc::now, endpoint: &endpoint, api_key: &api_key, is_full };
    let found = sync_sealed(start, &mut |stored, left| log(&format!("Sealed sync - Pulled {stored} items, {left} left")));
    report_of(conn, key, found, &endpoint, &api_key, log, link, now)
}

/// What a sync has to say, whoever ran it: one for its own sake, or a joining.
#[allow(clippy::too_many_arguments)]
fn report_of(
    conn: &Connection,
    key: &[u8; 32],
    found: SealedOutcome,
    endpoint: &str,
    api_key: &str,
    log: &dyn Fn(&str),
    link: &SyncLink,
    now: Instant,
) -> Result<SyncReport> {
    log(&format!(
        "Sealed sync - Pushed {}, pulled {}, {} conflicts, {} not verified, {} held back, {} lost by the server, {} without all files. Stopped: {:?}",
        found.pushed, found.pulled, found.conflicts.len(), found.unverified.len() + found.unrecorded + found.nameless, found.held_back.len(),
        found.lost_by_server.len(), found.lacking_files.as_ref().map_or(0, |notes| notes.len()) + found.incomplete_lists.len(), found.stopped,
    ));

    let inbox_items = match found.inbox_count {
        None => None,
        Some(0) => Some(Vec::new()),
        Some(_) => inbox(endpoint, api_key, log),
    };
    let outcome = in_known_terms(conn, key, &found, link, now);
    match found.stopped {
        Some(stop) if !(found.has_pulled && stop.is_passing()) => {
            let error = error_for(stop, found.error);
            Err(match outcome.too_large_message() {
                Some(too_large) if !error.is::<SyncCancelled>() => {
                    let message = format!("{error} {too_large}");
                    error.context(message)
                }
                _ => error,
            })
        }
        _ => Ok(SyncReport { outcome, inbox_items, server_key_stale: false, server_key_notice: None }),
    }
}

/// A sync that looked at the account first, as what it says can be told only once the app is back at it
pub struct Synced {
    pub(crate) looked: Option<Looked>,
    /// The move that this device had under way before, and how much it had agreed to leave behind
    pub(crate) before: Option<(MovePurpose, usize)>,
    /// None if nothing could be synced, as the user has to see to something first
    pub(crate) report: Option<Result<SyncReport>>,
}

/// A sync that had nothing to do, as the user has to see to something first. Nothing failed
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SyncHeld(pub String);

/// Everything that a sync is run with
pub(crate) struct Syncing<'a> {
    pub conn: &'a Connection,
    pub crypto: &'a CryptoService,
    pub key: &'a [u8; 32],
    pub force: bool,
    pub log: &'a dyn Fn(&str),
    pub link: &'a SyncLink,
    pub now: Instant,
}

/// Look at the account if that is due, and sync unless it has to wait for the user. What the look had
/// to join is a sync of its own.
pub(crate) fn look_and_sync(syncing: &Syncing<'_>, first: Option<&LookFirst>, on_page: OnPage<'_>) -> Synced {
    let &Syncing { conn, crypto, key, force, log, link, now } = syncing;
    let sync = || sync_vault(conn, crypto, key, force, log, link, now);
    let Some(first) = first else {
        return Synced { looked: None, before: None, report: Some(sync()) };
    };
    let before = move_under_way(conn);
    let joiner = Joiner { conn, key, link, log, clock: &Utc::now };
    let mut looked = look(&joiner, first.password.as_ref().map(|password| password.as_str()), first.is_unlock, on_page);
    log(&format!("Account - It needs {:?}, stopped: {:?}", looked.need, looked.stop));

    let joined = match &mut looked.joined {
        Some(JoinResult::Joined { sync, .. }) => Some(std::mem::take(sync)),
        Some(JoinResult::Stopped { sync, is_in_now: true, .. }) => sync.take(),
        _ => None,
    };
    let is_held = !looked.lets_sync() || looked.need.is_none() && (first.holds_sync || keeps_paused(conn));
    let report = match joined {
        Some(found) => Some(credentials(conn, crypto, key).and_then(|(endpoint, api_key)| {
            report_of(conn, key, *found, &endpoint, &api_key, log, link, now)
        })),
        None => (!is_held).then(sync),
    };
    Synced { looked: Some(looked), before, report }
}

fn keeps_paused(conn: &Connection) -> bool {
    let user_id = SealedSyncRepository::new(conn).user_id().ok().flatten();
    user_id.is_some_and(|user_id| AccountAnswers::new(conn).has(&user_id, Answer::KeepPaused).unwrap_or(false))
}

fn move_under_way(conn: &Connection) -> Option<(MovePurpose, usize)> {
    let Need::Unfinished { purpose, .. } = unfinished(conn, false).ok()?? else { return None };
    Some((purpose, SealedSyncRepository::new(conn).left_rows().map_or(0, |rows| rows.len())))
}

/// That another device has changed the password, if the user is still to hear of it. Only whoever
/// shows it takes it, at the moment of showing it: what a sync finds can be dropped before that.
pub(crate) fn take_password_notice(app: &App) -> Option<String> {
    let sealed = SealedSyncRepository::new(app.db.as_ref()?.connection());
    let is_taken = sealed.take_password_elsewhere()
        .inspect_err(|e| app.debug_log(&format!("Sealed sync - The notice about the password can't be read: {e:#}")))
        .unwrap_or(false);
    is_taken.then(|| t!("envelope.password_changed_elsewhere").to_string())
}

/// What waits in the inbox. It's no part of the sealed account, and keeps its own route. None if
/// it can't be had now, so that what is on screen stays.
fn inbox(endpoint: &str, api_key: &str, log: &dyn Fn(&str)) -> Option<Vec<InboxItem>> {
    crate::api::inbox_items(endpoint, api_key)
        .inspect_err(|e| log(&format!("Sealed sync - The inbox can't be read: {e:#}")))
        .ok()
}

fn in_known_terms(conn: &Connection, key: &[u8; 32], found: &SealedOutcome, link: &SyncLink, now: Instant) -> SyncOutcome {
    let mut outcome = SyncOutcome {
        synced: found.pushed_notes + found.pulled_notes,
        rejected: found.conflicts.len(),
        deletions_held: found.held_deletions,
        has_work_left: found.has_work_left,
        stopped: found.stopped.map(|stop| stop.reason),
        lost_notes: found.lost_by_server.clone(),
        lacking_files: found.lacking_files.clone(),
        ..Default::default()
    };
    match found.stopped {
        Some(stop) if stop.reason == StopReason::OverQuota => outcome.quota_exceeded = true,
        Some(stop) if stop.is_passing() => {
            outcome.blob_failure = Some(error_for(stop, None).to_string());
            outcome.wait = (stop.reason == StopReason::Busy).then(|| seconds_to_wait(stop));
        }
        _ => {}
    }
    for item in &found.held_back {
        match item.kind {
            ItemKind::File if item.reason == STORAGE_QUOTA => outcome.quota_exceeded = true,
            ItemKind::File => {
                let name = AttachmentRepository::new(conn).filename(&item.id, key).ok().flatten();
                outcome.refuse_file(item.id.clone(), name.unwrap_or_else(|| item.id.clone()));
            }
            ItemKind::Note => outcome.refused_notes += 1,
            // The note they are of, or the search, is on this device, and nothing here says more
            ItemKind::Version | ItemKind::Search => {}
        }
    }

    // What stays out of step is known at every sync, and told again only after a while
    let mut known = outcome.refused_ids().clone();
    known.extend(found.unverified.iter().map(|item| format!("{} {} {:?}", item.kind.as_str(), item.id, item.rev)));
    if found.unrecorded > 0 {
        known.insert(format!("{} more", found.unrecorded));
    }
    let is_due = {
        let mut refusals = link.refused_uploads();
        !link.is_cancelled() && refusals.due(&known, outcome.refused_notes, now)
    };
    outcome.set_refusals_due(is_due);
    outcome.skipped = found.nameless + if is_due { found.unverified.len() + found.unrecorded } else { 0 };
    outcome
}

fn seconds_to_wait(stop: SyncStopped) -> u64 {
    stop.retry_after.map_or(SECONDS_IF_BUSY, |wait| wait.as_secs()).clamp(1, MAX_RETRY_AFTER_SECONDS)
}

/// What version 1 has for a reason, or the reason's own words. The reason itself stays in the error's chain.
pub(crate) fn error_for(stop: SyncStopped, error: Option<Error>) -> Error {
    let cause = match error {
        Some(error) if stop.reason == StopReason::Failed => return error,
        Some(error) => error.context(stop),
        None => stop.into(),
    };
    match stop.reason {
        StopReason::Locked | StopReason::Left => cause.context(SyncCancelled),
        StopReason::Revoked => cause.context(t!("sync.key_refused").to_string()),
        StopReason::Disabled => cause.context(SyncRefused::AccountDisabled(t!("sync.account_deactivated").to_string())),
        StopReason::OverQuota => cause.context(SyncRefused::QuotaExceeded(t!("sync.quota_exceeded").to_string())),
        StopReason::Busy => {
            let seconds = seconds_to_wait(stop);
            cause.context(SyncRefused::Wait { seconds, message: t!("sync.server_busy", seconds = seconds).to_string() })
        }
        StopReason::AlreadySyncing => {
            cause.context(SyncRefused::Wait { seconds: SECONDS_FOR_ANOTHER, message: t!("status.syncing").to_string() })
        }
        reason => cause.context(stop_text(reason).title),
    }
}

/// For a sync of version 1 while this device joins, or another copy of the program syncs a sealed
/// account.
pub(super) fn another_is_syncing() -> Error {
    error_for(StopReason::AlreadySyncing.into(), None)
}

/// A sync of version 1 that the server takes no more from this account.
pub(super) fn refused_old_sync() -> Error {
    error_for(StopReason::UpdateRequired.into(), None)
}

/// Whether a sync ended because another one has the vault, which may not send what was changed
/// last.
pub(super) fn is_another_syncing(error: &Error) -> bool {
    error.downcast_ref::<SyncStopped>().is_some_and(|stop| stop.reason == StopReason::AlreadySyncing)
}

/// Fetch the files that this vault lacks. What doesn't come for now is no error, as for version 1.
pub(super) fn fetch_files(conn: &Connection, crypto: &CryptoService, key: &[u8; 32], link: &SyncLink) -> Result<()> {
    let (endpoint, api_key) = credentials(conn, crypto, key)?;
    let start = Start { conn, key, link, log: &|_| {}, clock: &Utc::now, endpoint: &endpoint, api_key: &api_key, is_full: false };
    let found = fetch_missing_files(start);
    match found.stopped {
        Some(stop) if !stop.is_passing() => Err(error_for(stop, found.error)),
        _ => Ok(()),
    }
}
