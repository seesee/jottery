//! What the account that this device syncs needs from the user, and what is done when they say so:
//! upgrading it, giving the password of a key that another device made, uploading again after the
//! server's notes were deleted. docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "What the
//! user sees". The app and the commands share it, and say in their own way what it finds.
//!
//! With a server that doesn't offer the new kind of sync nothing is needed, and nothing is stored. To
//! know that, the vault is asked for once after an unlock.

use anyhow::Result;
use rusqlite::Connection;

use crate::repository::account_answers::{AccountAnswers, Answer};
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sealed_key::KeyPurpose;
use crate::repository::sync::SyncRepository;
use crate::sealed_join_rules::Situation;
use crate::sealed_move::MovePurpose;
use crate::sealed_replies::{Mover, VaultState};
use crate::sealed_sync::lock;
use crate::sealed_sync::run::{stop_for, StopReason, SyncStopped};
use crate::sealed_sync::{in_turn, join, join_with_own_key, Joiner, JoinResult};
use crate::sealed_vault::{AccountVault, Envelope, FirstKey, Over, PasswordChanged, Reading};

/// So often a wrapped key that keeps changing is given anew
const KEY_ATTEMPTS: usize = 3;

/// What keeps this device from syncing, or is offered to it
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Need {
    /// Also if what there is sorts itself out with the next sync
    #[default]
    Nothing,
    /// The account is from before sealed sync, and the server lets it be upgraded
    Upgrade {
        /// The user hasn't said "Later" yet
        is_new: bool,
        /// This device can't know whether another has done it already
        never_synced: bool,
        /// Another device that is at it
        begun_by: Option<Mover>,
    },
    /// A move of this device's own that was stopped, or that the program was closed in
    Unfinished {
        purpose: MovePurpose,
        /// A commit of it was sent, and nobody knows what came of that
        may_be_done: bool,
    },
    /// The password that opens the account's key
    Password {
        why: PasswordFor,
        /// This device is in the account already, by an earlier key
        is_in: bool,
        /// It made the key that the account has, and can join with that
        has_own_key: bool,
        /// What kept the last try from its end
        trouble: Option<StopReason>,
        /// One was right, and the account has another key by now
        is_another: bool,
    },
    /// The notes on the server were deleted
    Emptied { is_paused: bool },
    /// The server was put back to an earlier state. `can_delete`: deleting its notes is the way out
    Behind { can_delete: bool },
    OldServer,
}

/// What the account's password is asked for
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordFor {
    /// Another device has upgraded the account
    Upgraded,
    /// The key that this device had isn't the account's any more
    Replaced,
    /// This device has given the account its key
    Own,
}

impl Need {
    /// Whether nothing can be synced until the user has seen to it
    pub fn holds_sync(&self) -> bool {
        match self {
            Need::Password { .. } | Need::Emptied { .. } | Need::Behind { .. } | Need::OldServer => true,
            Need::Nothing | Need::Upgrade { .. } | Need::Unfinished { .. } => false,
        }
    }
}

/// What a look at the account has found
#[derive(Debug)]
pub struct Looked {
    /// None if the server couldn't be asked, so that what was known stays
    pub need: Option<Need>,
    /// This device is in the account, and the server lets accounts move
    pub can_replace_key: bool,
    /// What came of it, if there was something to join, or a first key to give
    pub joined: Option<JoinResult>,
    /// Whose key that was
    pub why: Option<PasswordFor>,
    /// What kept it from its end
    pub stop: Option<SyncStopped>,
    pub error: Option<anyhow::Error>,
    /// Something was begun that a sync of version 1 would be in the way of
    is_under_way: bool,
}

impl Looked {
    fn at(need: Need) -> Self {
        Self { need: Some(need), can_replace_key: false, joined: None, why: None, stop: None, error: None, is_under_way: false }
    }

    fn stopped(error: anyhow::Error, is_under_way: bool) -> Self {
        Self { need: None, stop: Some(stop_for(&error)), error: Some(error), is_under_way, ..Self::at(Need::Nothing) }
    }

    /// Whether a sync may follow
    pub fn lets_sync(&self) -> bool {
        !self.is_under_way && !self.need.as_ref().is_some_and(Need::holds_sync)
    }
}

/// Hears of each page that a joining stores
pub type OnPage<'p> = &'p mut dyn FnMut(usize, u64);

// ---------------------------------------------------------------- Looking

/// Find out what the account is to this device, do what needs no answer, and say what does.
///
/// `password` is the one that has unlocked the vault. It's tried on the account's key, and wraps the
/// first key of an account that has nothing yet. `is_unlock`: it has just been typed, so it's also
/// compared with the one that the account has.
pub fn look(joiner: &Joiner<'_>, password: Option<&str>, is_unlock: bool, on_page: OnPage<'_>) -> Looked {
    let mut is_under_way = false;
    look_at(joiner, password, is_unlock, on_page, &mut is_under_way).unwrap_or_else(|error| Looked::stopped(error, is_under_way))
}

fn look_at(joiner: &Joiner<'_>, password: Option<&str>, is_unlock: bool, on_page: OnPage<'_>, is_under_way: &mut bool) -> Result<Looked> {
    let Some(account) = AccountVault::connected(joiner.conn, joiner.key, joiner.link)? else {
        return Ok(Looked::at(Need::Nothing));
    };
    let sealed = SealedSyncRepository::new(joiner.conn);
    let reading = account.read_situation()?;
    let is_offered = reading.vault.as_ref().is_some_and(|vault| vault.sealed_sync);
    let (user_id, is_joined) = account.read(|| Ok((sealed.user_id()?, sealed.is_joined()?)))?;
    let highest = user_id.as_deref().map_or(Ok(0), |user_id| sealed.seen_generation(user_id))?;
    let answers = AccountAnswers::new(joiner.conn);
    let has_answered = |answer| user_id.as_deref().map_or(Ok(false), |user_id| answers.has(user_id, answer));

    // Of an account that was never sealed, on a server that doesn't offer it: that goes on as it always has
    let is_emptied = reading.situation == Situation::ServerEmpty && (is_offered || is_joined || highest > 0);
    if !is_emptied && has_answered(Answer::KeepPaused)? {
        answer(&account, user_id.as_deref(), Answer::KeepPaused, false)?;
    }
    let can_replace_key = reading.situation == Situation::Current && is_offered;
    let found = |need| Ok(Looked { can_replace_key, ..Looked::at(need) });

    if matches!(reading.situation, Situation::Current | Situation::NeedsUpgrade) {
        if let Some(need) = unfinished(joiner.conn, false)? {
            return found(need);
        }
    }
    match reading.situation {
        Situation::Current => {
            if let (true, Some(password)) = (is_unlock, password) {
                if let Err(error) = account.check_password(password) {
                    (joiner.log)(&format!("Sealed sync - The password can't be compared with the account's: {error:#}"));
                }
            }
            found(Need::Nothing)
        }
        Situation::NeedsKey | Situation::Committed => Ok(join_or_ask(joiner, &reading, is_joined, password, on_page)),
        Situation::NeedsUpgrade if !is_offered => found(Need::Nothing),
        Situation::NeedsUpgrade => found(Need::Upgrade {
            is_new: !has_answered(Answer::OfferPutOff)?,
            never_synced: !SyncRepository::new(joiner.conn).get_metadata()?.is_some_and(|metadata| metadata.last_sync_at.is_some()),
            begun_by: reading.vault.as_ref().and_then(|vault| vault.in_progress.as_ref()).filter(|other| !other.mine).map(Mover::from),
        }),
        Situation::NewAccount => {
            let (true, Some(password), true) = (is_offered, password, user_id.is_some()) else {
                return found(Need::Nothing);
            };
            *is_under_way = true;
            match give_first_key(joiner, &account, password, &mut *on_page)? {
                Given::Joined(result) => Ok(after(joiner.conn, PasswordFor::Own, result, true)),
                // Another device was first, whose key the same password may open
                Given::Taken(reading) if reading.vault.as_ref().is_some_and(|vault| matches!(vault.state, VaultState::Ready(_))) => {
                    Ok(join_or_ask(joiner, &reading, is_joined, Some(password), on_page))
                }
                Given::Taken(_) => {
                    *is_under_way = false;
                    found(Need::Nothing)
                }
            }
        }
        Situation::ServerEmpty if is_emptied => found(Need::Emptied { is_paused: has_answered(Answer::KeepPaused)? }),
        Situation::ServerEmpty => found(Need::Nothing),
        Situation::LowerGeneration => found(Need::Behind {
            can_delete: reading.vault.as_ref().is_some_and(|vault| vault.state != VaultState::Legacy),
        }),
        Situation::OldServer => found(if is_joined || highest > 0 { Need::OldServer } else { Need::Nothing }),
    }
}

/// A move of this device's own that can be gone on with. `is_offline`: nobody could be asked what
/// came of its commit, if it sent one.
pub fn unfinished(conn: &Connection, is_offline: bool) -> Result<Option<Need>> {
    let sealed = SealedSyncRepository::new(conn);
    let record = sealed.user_id()?.map(|user_id| sealed.move_record(&user_id)).transpose()?.flatten();
    Ok(record.and_then(|record| {
        let purpose = match record.purpose {
            KeyPurpose::First => return None,
            KeyPurpose::Upgrade => MovePurpose::Upgrade,
            KeyPurpose::Replace => MovePurpose::ReplaceKey,
        };
        Some(Need::Unfinished { purpose, may_be_done: is_offline && record.is_commit_sent })
    }))
}

fn join_or_ask(joiner: &Joiner<'_>, reading: &Reading, was_in: bool, password: Option<&str>, on_page: OnPage<'_>) -> Looked {
    let why = match reading.situation {
        Situation::Committed => PasswordFor::Own,
        _ if was_in => PasswordFor::Replaced,
        _ => PasswordFor::Upgraded,
    };
    after(joiner.conn, why, join(joiner, password, on_page), password.is_some())
}

/// What is left to ask after a joining, which is nothing if this device is in with the key of now
fn after(conn: &Connection, why: PasswordFor, result: JoinResult, had_password: bool) -> Looked {
    let need = need_after(conn, why, &result, had_password);
    let (stop, error) = match &result {
        JoinResult::SyncIsRunning => (Some(StopReason::AlreadySyncing.into()), None),
        JoinResult::Stopped { stop, .. } => (Some(*stop), None),
        _ => (None, None),
    };
    // What it would sync is in the joining already, or can't go on before the password is there
    Looked { stop, error, is_under_way: true, joined: Some(result), why: Some(why), need, ..Looked::at(Need::Nothing) }
}

/// None if nothing is known that wasn't before. `had_password`: there was one to try.
pub fn need_after(conn: &Connection, why: PasswordFor, result: &JoinResult, had_password: bool) -> Option<Need> {
    let ask = |is_in, has_own_key, trouble, is_another| Some(Need::Password { why, is_in, has_own_key, trouble, is_another });
    match *result {
        JoinResult::Joined { .. } | JoinResult::Stopped { is_in_now: true, .. } => Some(Need::Nothing),
        JoinResult::SyncIsRunning => ask(SealedSyncRepository::new(conn).is_joined().unwrap_or(false), false, None, false),
        JoinResult::WrongPassword { has_own_key, is_in } => ask(is_in, has_own_key, None, false),
        // One that was given has opened a key then
        JoinResult::NeedsPassword { has_own_key, is_in } => ask(is_in, has_own_key, None, is_in && had_password),
        JoinResult::Stopped { stop, has_own_key, is_in, .. } => ask(is_in, has_own_key, Some(stop.reason), false),
    }
}

// ---------------------------------------------------------------- What the user asks for

/// What came of something that takes this vault's own password
#[derive(Debug)]
pub enum OwnAnswer {
    Done(JoinResult),
    /// It isn't the one that unlocks this vault. Nothing was done
    WrongPassword,
    Stopped { stop: SyncStopped, error: anyhow::Error },
}

fn own_answer(done: Result<Option<JoinResult>>) -> OwnAnswer {
    match done {
        Ok(Some(result)) => OwnAnswer::Done(result),
        Ok(None) => OwnAnswer::WrongPassword,
        Err(error) if error.is::<PasswordChanged>() => OwnAnswer::WrongPassword,
        Err(error) => OwnAnswer::Stopped { stop: stop_for(&error), error },
    }
}

/// Make this vault's password the account's, over whatever another device has given it. Only for the
/// button that says so: this is the one call that replaces a wrapped key which nobody here can open.
pub fn use_own_password(joiner: &Joiner<'_>, password: &str, on_page: OnPage<'_>) -> OwnAnswer {
    own_answer(own_password_given(joiner, password, on_page))
}

fn own_password_given(joiner: &Joiner<'_>, password: &str, on_page: OnPage<'_>) -> Result<Option<JoinResult>> {
    if Envelope::opened_by(joiner.conn, password, joiner.key)?.is_none() {
        return Ok(None);
    }
    let sealed = SealedSyncRepository::new(joiner.conn);
    let mut result = JoinResult::Joined { sync: Box::default(), has_other_password: false };
    if connected(joiner)?.read_situation()?.situation != Situation::Current {
        result = join_with_own_key(joiner, on_page);
        if !matches!(result, JoinResult::Joined { .. } | JoinResult::Stopped { is_in_now: true, .. }) {
            return Ok(Some(result));
        }
    }
    let account = connected(joiner)?;
    for _ in 0..KEY_ATTEMPTS {
        account.check_password(password)?;
        if sealed.password_case()?.is_none() {
            if let JoinResult::Joined { has_other_password, .. } = &mut result {
                *has_other_password = false;
            }
            return Ok(Some(result));
        }
        let seen = sealed.key_updated_at()?;
        account.rewrap_sync_key(password, seen.as_deref().map_or(Over::LastSeen, Over::Of))?;
    }
    anyhow::bail!("The account's key keeps changing")
}

/// Upload this device's notes to an account that was emptied. If another device was first, this one
/// joins what that made.
pub fn upload_again(joiner: &Joiner<'_>, password: &str, on_page: OnPage<'_>) -> OwnAnswer {
    own_answer(uploaded(joiner, password, on_page))
}

fn uploaded(joiner: &Joiner<'_>, password: &str, on_page: OnPage<'_>) -> Result<Option<JoinResult>> {
    if Envelope::opened_by(joiner.conn, password, joiner.key)?.is_none() {
        return Ok(None);
    }
    Ok(Some(match give_first_key(joiner, &connected(joiner)?, password, &mut *on_page)? {
        Given::Joined(result) => result,
        Given::Taken(_) => join(joiner, Some(password), on_page),
    }))
}

fn connected<'a>(joiner: &Joiner<'a>) -> Result<AccountVault<'a>> {
    AccountVault::connected(joiner.conn, joiner.key, joiner.link)?.ok_or_else(|| SyncStopped::from(StopReason::Left).into())
}

enum Given {
    Joined(JoinResult),
    /// The account isn't empty any more
    Taken(Reading),
}

/// In one turn with the joining, so that no other copy of the program makes one meanwhile.
fn give_first_key(joiner: &Joiner<'_>, account: &AccountVault<'_>, password: &str, on_page: OnPage<'_>) -> Result<Given> {
    let Some(turn) = lock::alone(joiner.conn) else {
        return Ok(Given::Joined(JoinResult::SyncIsRunning));
    };
    Ok(match account.put_first_key(password)? {
        FirstKey::Stored(key) => Given::Joined(in_turn::join_with(&turn, joiner, &key, on_page)),
        FirstKey::NeedsPassword(reading) | FirstKey::NotEmpty(reading) => Given::Taken(reading),
    })
}

/// Remember, or forget, what the user has answered. Only while this device is connected to the account
/// that they were asked about.
pub fn answer(account: &AccountVault<'_>, user_id: Option<&str>, answer: Answer, is_so: bool) -> Result<()> {
    let Some(user_id) = user_id else { return Ok(()) };
    account.store(|| AccountAnswers::new(account.conn).set(user_id, answer, is_so))
}
