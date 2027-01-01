//! Joining a sealed account (docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "Joining").
//!
//! One transaction stores the account's key and has every row ready (`repository::joining`). From
//! then on this device is in the account, and `sealed_sync.joining` says that what it holds from
//! before is still to be compared. The sync that follows at once does that, or any later one if that
//! is stopped, and no password is needed for it: it pulls everything, settles what waited here
//! for each item as that is stored, and stores the last page together with what the account lacks.
//! Nothing goes up before that.
//!
//! All of it has the sync lock, so nothing of version 1 is under way.

use std::ops::ControlFlow;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;

use super::run::{stop_for, Run, SealedOutcome, Start, StopReason, SyncStopped};
use super::lock::{self, SyncLock};
use super::{enter, notes, sync_alone};
use crate::crypto::sealed::{SealedDataError, SyncKeys};
use crate::repository::joining::OldDeletionRow;
use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::repository::sync::SyncRepository;
use crate::sealed_body::NoteBody;
use crate::sealed_join_rules::{read_old_date, settle_old_deletion, OldDeletion, ServerItem, Situation};
use crate::sealed_client::VaultRef;
use crate::sealed_replies::{Vault, VaultState};
use crate::sealed_vault::{reason_to_stop, AccountKey, AccountVault, FirstKey, OpenedWith, PasswordChanged, Reading};
use crate::ui::operations::sync::{credentials, SyncLink};

/// So often the account can be given another key meanwhile, all of which the password opens
const MAX_TRIES: usize = 3;

/// A deletion dated later than this is by a clock that was wrong. It would win over every change that
/// is made for as long
const HOURS_AHEAD: i64 = 24;

/// This device, which is connected to the account
pub struct Joiner<'a> {
    pub conn: &'a Connection,
    pub key: &'a [u8; 32],
    pub link: &'a SyncLink,
    pub log: &'a dyn Fn(&str),
    pub clock: &'a dyn Fn() -> DateTime<Utc>,
}

/// What came of joining. `has_own_key`: this device made the account's key itself, and can join with
/// it without a password (`join_with_own_key`), also if what the server has of it can't be read. `is_in`:
/// this device is in the account all the same, maybe by a key that it has had since, and the next sync goes
/// on with what is left. Else nothing has changed. `is_in_now`: it's in with the key that the account has now,
/// as far as this has heard, so no password is needed for what is left.
#[derive(Debug)]
pub enum JoinResult {
    /// It's in the account, and everything from before is compared. `sync` says what was done for
    /// it. `has_other_password`: the account has another password than this vault, which keeps its own
    Joined { sync: Box<SealedOutcome>, has_other_password: bool },
    /// The account's. It can have been given another key while this device joined
    NeedsPassword { has_own_key: bool, is_in: bool },
    WrongPassword { has_own_key: bool, is_in: bool },
    SyncIsRunning,
    /// `sync` is the last that ran
    Stopped { stop: SyncStopped, error: Option<anyhow::Error>, sync: Option<Box<SealedOutcome>>, has_own_key: bool, is_in: bool, is_in_now: bool },
}

impl JoinResult {
    fn stopped(reason: StopReason) -> Self {
        Self::stopped_beside(reason, false)
    }

    fn stopped_beside(reason: StopReason, has_own_key: bool) -> Self {
        Self::Stopped { stop: reason.into(), error: None, sync: None, has_own_key, is_in: false, is_in_now: false }
    }
}

/// Hears of each page that is stored, as `sync_sealed` has it
type OnPage<'p> = &'p mut dyn FnMut(usize, u64);

/// Join the account that this device is connected to, or go on with that. `password` is the one that
/// the account's key is wrapped with. It needn't be this vault's.
pub fn join(joiner: &Joiner<'_>, password: Option<&str>, on_page: OnPage<'_>) -> JoinResult {
    alone(joiner, |turn| in_turn::join(turn, joiner, password, on_page))
}

/// Join with a key that this device has just given the account. If the password has been changed since
/// it was wrapped, the server is owed it under the new one.
#[cfg(test)]
pub fn join_with(joiner: &Joiner<'_>, key: &AccountKey, on_page: OnPage<'_>) -> JoinResult {
    alone(joiner, |turn| in_turn::join_with(turn, joiner, key, on_page))
}

/// Join with the key that this device made for the account, where the server has it under a password
/// that nobody here knows. This vault keeps its own.
pub fn join_with_own_key(joiner: &Joiner<'_>, on_page: OnPage<'_>) -> JoinResult {
    alone(joiner, |turn| in_turn::join_with_own_key(turn, joiner, on_page))
}

fn alone(joiner: &Joiner<'_>, join: impl FnOnce(&SyncLock) -> JoinResult) -> JoinResult {
    lock::alone(joiner.conn).map_or(JoinResult::SyncIsRunning, |turn| join(&turn))
}

/// The same three for who has the lock of a sync already, as a move has
pub mod in_turn {
    use super::*;

    pub fn join(_turn: &SyncLock, joiner: &Joiner<'_>, password: Option<&str>, on_page: OnPage<'_>) -> JoinResult {
        until_joined(joiner, on_page, |account, reading| enter_with_password(account, reading, password))
    }

    pub fn join_with(_turn: &SyncLock, joiner: &Joiner<'_>, key: &AccountKey, on_page: OnPage<'_>) -> JoinResult {
        until_joined(joiner, on_page, |account, reading| {
            let Some(vault) = ready(reading) else {
                return Ok(ControlFlow::Break(stopped_by(reading.situation)));
            };
            if vault != (key.generation, key.key_id.as_str()) {
                return Ok(ControlFlow::Break(JoinResult::stopped_beside(StopReason::Moving, account.has_own_key(reading)?)));
            }
            begin(account, reading, key)
        })
    }

    pub fn join_with_own_key(_turn: &SyncLock, joiner: &Joiner<'_>, on_page: OnPage<'_>) -> JoinResult {
        until_joined(joiner, on_page, |account, reading| match account.own_key(reading)? {
            Some(key) => begin(account, reading, &key),
            None if reading.situation == Situation::Committed => Ok(ControlFlow::Break(JoinResult::NeedsPassword { has_own_key: false, is_in: false })),
            None => Ok(ControlFlow::Break(stopped_by(reading.situation))),
        })
    }
}

// ---------------------------------------------------------------- Getting in

/// Breaks with what keeps this device from entering the account
type Entered = Result<ControlFlow<JoinResult>>;

fn until_joined(joiner: &Joiner<'_>, on_page: OnPage<'_>, enter_it: impl FnMut(&AccountVault<'_>, &Reading) -> Entered) -> JoinResult {
    let mut last = None;
    let result = try_joining(joiner, on_page, enter_it, &mut last).unwrap_or_else(|error| {
        let stop = stop_for(&error);
        JoinResult::Stopped { stop, error: Some(error), sync: None, has_own_key: false, is_in: false, is_in_now: false }
    });
    // It may be in by a key that the account had until just now, or before this was called
    let is_in = SealedSyncRepository::new(joiner.conn).is_joined().unwrap_or(last.is_some());
    match result {
        JoinResult::NeedsPassword { has_own_key, .. } => JoinResult::NeedsPassword { has_own_key, is_in },
        JoinResult::WrongPassword { has_own_key, .. } => JoinResult::WrongPassword { has_own_key, is_in },
        JoinResult::Stopped { stop, error, sync, has_own_key, is_in_now, .. } => {
            JoinResult::Stopped { stop, error, sync: sync.or(last), has_own_key, is_in, is_in_now: is_in && is_in_now }
        }
        result @ (JoinResult::Joined { .. } | JoinResult::SyncIsRunning) => result,
    }
}

fn try_joining(
    joiner: &Joiner<'_>, on_page: OnPage<'_>, mut enter_it: impl FnMut(&AccountVault<'_>, &Reading) -> Entered,
    last: &mut Option<Box<SealedOutcome>>,
) -> Result<JoinResult> {
    let sealed = SealedSyncRepository::new(joiner.conn);
    let mut tries = 1;
    loop {
        // Again each time, as somebody may have connected this device anew
        let Some(account) = AccountVault::connected(joiner.conn, joiner.key, joiner.link)? else {
            return Ok(JoinResult::stopped(StopReason::Left));
        };
        if sealed.user_id()?.is_none() {
            return Ok(JoinResult::stopped(StopReason::UnknownUser));
        }
        let reading = account.read_situation()?;
        if tries > MAX_TRIES {
            return Ok(JoinResult::NeedsPassword { has_own_key: account.has_own_key(&reading)?, is_in: true });
        }
        if reading.situation != Situation::Current {
            if let ControlFlow::Break(refusal) = enter_it(&account, &reading)? {
                return Ok(match refusal {
                    // For the key before this one it was right
                    JoinResult::WrongPassword { has_own_key, is_in } if tries > 1 => JoinResult::NeedsPassword { has_own_key, is_in },
                    refusal => refusal,
                });
            }
        }
        let (endpoint, api_key) = credentials(joiner.conn, &crate::crypto::CryptoService::new(), joiner.key)?;
        let Joiner { conn, key, link, log, clock } = *joiner;
        let start = Start { conn, key, link, log, clock, endpoint: &endpoint, api_key: &api_key, is_full: false };
        let sync = sync_alone(start, |run| super::rounds(run, &mut *on_page));
        let needs_key = sync.stopped.is_some_and(|stop| stop.reason == StopReason::NeedsKey);
        if !needs_key {
            return result_of(&sealed, sync);
        }
        *last = Some(Box::new(sync));
        tries += 1;
    }
}

fn result_of(sealed: &SealedSyncRepository<'_>, sync: SealedOutcome) -> Result<JoinResult> {
    if sealed.is_joined()? && !sealed.is_joining()? {
        return Ok(JoinResult::Joined { has_other_password: sealed.has_other_password()?, sync: Box::new(sync) });
    }
    let stop = sync.stopped.unwrap_or(StopReason::Left.into());
    // The sync had the vault before it did anything else, or it would have said that the account is another
    let is_another = [StopReason::NeedsKey, StopReason::NeedsUpgrade, StopReason::ServerEmpty, StopReason::NewAccount, StopReason::LowerGeneration, StopReason::Moving];
    let is_in_now = !is_another.contains(&stop.reason);
    Ok(JoinResult::Stopped { stop, error: None, sync: Some(Box::new(sync)), has_own_key: false, is_in: false, is_in_now })
}

fn stopped_by(situation: Situation) -> JoinResult {
    JoinResult::stopped(reason_to_stop(situation).unwrap_or(StopReason::Moving))
}

/// The vault's name, if it has a key that this device can join with
fn ready(reading: &Reading) -> Option<(u64, &str)> {
    match (&reading.situation, &reading.vault) {
        (Situation::NeedsKey | Situation::Committed, Some(Vault { state: VaultState::Ready(key), generation, .. })) => Some((*generation, &key.key_id)),
        _ => None,
    }
}

/// Store the key, with which this device is in the account, and have every row ready for the pull
fn begin(account: &AccountVault<'_>, reading: &Reading, key: &AccountKey) -> Entered {
    let keys = SyncKeys::derive(&key.sync_key);
    account.store(|| {
        drop_owed_to_others_password(account.conn, reading, key)?;
        enter(account.conn, key, account.local_key)?;
        SealedSyncRepository::new(account.conn).begin_joining(&keys)
    })?;
    Ok(ControlFlow::Continue(()))
}

/// The account is under a password that this vault never had. If the vault's own is changed just before this
/// device is in, that isn't to go over it: nobody has told the user yet that the two differ.
fn drop_owed_to_others_password(conn: &Connection, reading: &Reading, key: &AccountKey) -> Result<()> {
    let sealed = SealedSyncRepository::new(conn);
    let Some(VaultState::Ready(there)) = reading.vault.as_ref().map(|vault| &vault.state) else {
        return Ok(());
    };
    if matches!(key.opened, OpenedWith::Own(_)) || sealed.is_own_wrapping(&there.wrapped_key)? {
        return Ok(());
    }
    sealed.drop_owed_to(&VaultRef { generation: key.generation, key_id: key.key_id.clone() })
}

fn enter_with_password(account: &AccountVault<'_>, reading: &Reading, password: Option<&str>) -> Entered {
    let Some(vault) = reading.vault.as_ref().filter(|_| ready(reading).is_some()) else {
        return Ok(ControlFlow::Break(stopped_by(reading.situation)));
    };
    let has_own_key = account.has_own_key(reading)?;
    let Some(password) = password else {
        return Ok(ControlFlow::Break(JoinResult::NeedsPassword { has_own_key, is_in: false }));
    };
    let wrong = || Ok(ControlFlow::Break(JoinResult::WrongPassword { has_own_key, is_in: false }));
    let error = match account.open_account_key(vault, password) {
        Ok(key) => return begin(account, reading, &key),
        Err(error) => error,
    };
    match error.downcast_ref::<SealedDataError>() {
        None => return Err(error),
        Some(SealedDataError::WrongPassword) if has_own_key => {}
        Some(SealedDataError::WrongPassword) => return wrong(),
        Some(_) => return Ok(ControlFlow::Break(JoinResult::stopped_beside(StopReason::UnreadableKey, has_own_key))),
    }
    // This vault's password, changed since this device gave the account its key. It is given that
    // again under this one
    match account.own_key_or_not(account.read_situation()?, password) {
        Ok(FirstKey::Stored(key)) if matches!(key.opened, OpenedWith::Own(_)) => begin(account, reading, &key),
        Ok(FirstKey::Stored(_) | FirstKey::NeedsPassword(_)) => wrong(),
        Ok(FirstKey::NotEmpty(reading)) => Ok(ControlFlow::Break(stopped_by(reading.situation))),
        Err(error) if error.is::<PasswordChanged>() => wrong(),
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------- While the pull goes on

/// Settle what waited here from before for an item that the pull brought, so that the rules of any
/// pull can go on with it, in the transaction that stores the item. `chain` is the server's, or none if
/// what it has can't be verified, and `body` what it says of a note that isn't deleted.
pub fn settle_first(run: &mut Run<'_>, kind: ItemKind, id: &str, server: &ServerItem<'_>, chain: &[String], body: Option<&NoteBody>) -> Result<()> {
    if kind == ItemKind::Note {
        notes::end_old_conflict(run, id, chain, body)?;
    }
    for deletion in run.sealed().old_deletions(Some(id))?.into_iter().filter(|deletion| deletion.kind == kind) {
        settle_deletion(run, &deletion, server)?;
    }
    Ok(())
}

fn settle_deletion(run: &mut Run<'_>, deletion: &OldDeletionRow, server: &ServerItem<'_>) -> Result<()> {
    let sealed = run.sealed();
    let deleted_at = read_old_date(&deletion.deleted_at);
    let is_ahead = deleted_at.is_some_and(|at| at > run.now() + Duration::hours(HOURS_AHEAD));
    let settled = if is_ahead || sealed.is_here_again(deletion)? {
        OldDeletion::Drop
    } else {
        settle_old_deletion(deletion.kind, &deletion.id, &deletion.deleted_at, server, &run.keys)
    };
    match (settled, deleted_at) {
        (OldDeletion::Send { chain }, Some(at)) => {
            let accepted = match server {
                ServerItem::Live { chain, .. } => chain.first().map(String::as_str),
                _ => None,
            };
            run.has_more_to_push = true;
            sealed.send_old_deletion(deletion, &chain, at, accepted)
        }
        _ => sealed.drop_old_deletion(deletion),
    }
}

/// The end of the pull, in the transaction that stores its last page: what the account lacks is to go
/// up, and with that this device has joined.
pub fn finish(run: &mut Run<'_>) -> Result<()> {
    for id in SyncRepository::new(run.conn).get_conflict_note_ids()? {
        notes::end_old_conflict(run, &id, &[], None)?;
    }
    for deletion in run.sealed().old_deletions(None)? {
        settle_deletion(run, &deletion, &ServerItem::Absent)?;
    }
    run.has_more_to_push |= run.sealed().finish_joining(run.now(), run.key)?;
    run.is_joining = false;
    Ok(())
}
