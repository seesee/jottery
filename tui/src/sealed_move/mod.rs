//! Moving an account to a new sealed copy (docs/sync-protocol.md, "Moving an account"): one from before
//! sealed sync, or a sealed one that gets another key. This device reads the whole account from the
//! server, sends it sealed under a new key beside the copy in use, and then has the server switch. What
//! is deleted after that is gone for good, so the order of the steps is the protocol's: nothing is
//! forgotten before the server has the new one, and nothing is left behind unasked.
//!
//! It has the lock of a sync from its start to its end, so this device's own syncs don't change what it
//! reads. Writing goes on meanwhile, and goes up once the device has joined. Until the commit nothing
//! of the vault is changed, but for the copies of notes that the user asks for.
//!
//! It can be stopped anywhere, and called again: what is stored says where it was.

mod commit;
mod copies;
mod sending;
mod source;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use zeroize::Zeroizing;

use crate::crypto::sealed::{generate_sync_key, SyncKeys};
use crate::crypto::{CryptoService, EncryptedData, WRAPPING_ITERATIONS, WRAPPING_KDF_VERSION};
use crate::repository::attachment::AttachmentRepository;
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sealed_key::{KeyPurpose, PendingKey};
use crate::repository::sealed_move::{LeftReason, MoveRecord};
use crate::repository::sync::SyncRepository;
use crate::sealed_client::{MoveStart, SealedSyncError, VaultRef};
use crate::sealed_join_rules::Situation;
use crate::sealed_replies::{ItemRef, Mover, StartedMove, Vault, VaultState};
use crate::sealed_sync::lock::{self, SyncLock};
use crate::sealed_sync::run::{stop_for, StopReason, SyncStopped};
use crate::sealed_sync::{items_at_most, Joiner, JoinResult};
use crate::sealed_vault::{open_wrapped, reason_to_stop, AccountVault, Envelope, KeySent, Reading};
use crate::ui::operations::envelope::{check_server_key, may_replace_unreadable};
use crate::ui::operations::sync::{sync_vault, SyncLink};
use crate::crypto::sealed::SealedDataError;
use source::{Present as SourceOf, Source, SourcePage, UnknownKind};

// ---------------------------------------------------------------- What is asked

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovePurpose {
    /// Of an account from before sealed sync
    Upgrade,
    /// Of a sealed account
    ReplaceKey,
}

impl MovePurpose {
    fn of_key(self) -> KeyPurpose {
        match self {
            Self::Upgrade => KeyPurpose::Upgrade,
            Self::ReplaceKey => KeyPurpose::Replace,
        }
    }
}

/// Something in the state in which the user was shown it
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Agreed {
    pub name: ItemRef,
    pub entry: String,
}

pub struct MoveRequest<'a> {
    pub purpose: MovePurpose,
    /// The notes password that the account has now
    pub password: &'a str,
    /// For `ReplaceKey`: the one that the new key is for. Without it, the same
    pub new_password: Option<&'a str>,
    /// End another device's move, if nothing has been heard of it for a quarter of an hour
    pub take_over: bool,
    /// What the user was shown and agreed to leave behind (`LeftItem::agreed`). What has changed since
    /// is asked about again
    pub agreed: &'a [Agreed],
    /// Keep the notes among those that could have other ids, as copies under those
    pub copy_notes: bool,
}

impl MoveRequest<'_> {
    /// The password that the new key is for
    fn chosen(&self) -> &str {
        match self.purpose {
            MovePurpose::ReplaceKey => self.new_password.unwrap_or(self.password),
            MovePurpose::Upgrade => self.password,
        }
    }
}

/// The time that a move goes by. Tests have their own
pub trait Pace {
    /// Since whenever
    fn now(&self) -> Duration;
    /// Until the time is over, or the user stops it
    fn wait(&self, time: Duration, link: &SyncLink);
}

#[cfg_attr(test, allow(dead_code))] // Nobody waits in a test
pub struct RealPace(Instant);

impl RealPace {
    #[cfg_attr(test, allow(dead_code))]
    pub fn new() -> Self {
        Self(Instant::now())
    }
}

impl Pace for RealPace {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn wait(&self, time: Duration, link: &SyncLink) {
        const TICK: Duration = Duration::from_millis(50);
        let end = self.now() + time;
        while !link.is_cancelled() {
            let left = end.saturating_sub(self.now());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(TICK));
        }
    }
}

// ---------------------------------------------------------------- What comes of it

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// Of what the server counts: items, or only the notes of an account from before sealed sync
    pub read: u64,
    /// None where the server doesn't say
    pub of: Option<u64>,
    /// Items and files that the new copy has taken in this call
    pub sent: u64,
    pub files: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveEvent {
    /// At most four times a second
    Progress(Progress),
    /// The server can't be had, and is asked again after this long
    Waiting(Duration),
    /// It's being asked again
    Resumed,
    /// The account has moved, and this device joins it: how many items a page brought, and how many are left
    Joining { items: usize, left: u64 },
}

/// Something that would be left behind
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftItem {
    /// No two have the same. Files have the kind `file`
    pub name: ItemRef,
    /// What the server has under that name now, as a hash
    pub entry: String,
    pub reason: LeftReason,
    /// What of it is to blame
    pub field: Option<String>,
    /// Of a file, the name that its note gives it
    pub title: Option<String>,
    /// When it was changed, made or deleted
    pub date: Option<DateTime<Utc>>,
    pub note_id: Option<String>,
    pub size: Option<u64>,
    /// It's a deletion, so its note is gone already
    pub is_gone: bool,
    /// This device has one that can be read, and sends it once it has joined
    pub is_held_here: bool,
    /// An earlier state of it goes along
    pub has_earlier: bool,
    /// `copy_notes` keeps it
    pub can_copy: bool,
    /// The copy that has it. One of an earlier state isn't named
    pub copied_to: Option<String>,
}

impl LeftItem {
    pub fn agreed(&self) -> Agreed {
        Agreed { name: self.name.clone(), entry: self.entry.clone() }
    }
}

/// Why a move has stopped, and can be gone on with
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveStop {
    /// What ends a sync too. `Locked` if the user stopped it
    Sync(StopReason),
    /// An upgrade of an account that this device is in
    AlreadyMoved,
    /// The account has no wrapped key, and this device has never synced it, so nothing says that it can read it
    NoKey,
    /// The account has no wrapped key, and this vault's own opens nothing that the server has
    ForeignKey,
    NoGenerationLeft,
    /// Another device changes the account, and the move doesn't get any further
    KeepsChanging,
    /// The server lacks something, whatever is sent to it
    CopyIncomplete,
    /// To be named in one request
    TooMuchLeft,
    /// The server said so, and then that it isn't
    NotCommitted,
}

#[derive(Debug)]
pub enum MoveResult {
    /// The account has the new copy. `join` says whether this device is in it. If not, this is to be called
    /// again: with this vault's password of now if it says `NeedsPassword`, and with the account's if it
    /// says `WrongPassword`. `may_hold_old_copies`: nothing says that the server has deleted what it had
    Done { join: JoinResult, left_behind: usize, may_hold_old_copies: bool },
    NeedsAgreement(Vec<LeftItem>),
    /// Another than was given, as another device has changed it. Everything is kept
    NeedsPassword,
    /// It opens nothing, or it's the one that this vault had before a change which the server has yet to get: then
    /// the vault's own is wanted
    WrongPassword,
    InProgress(Mover),
    TakenOver(Mover),
    /// The account has something that this version doesn't know
    UpdateApp,
    /// What the new copy takes so far
    OverQuota { copy_bytes: u64 },
    SwitchedOff,
    /// Another copy of the program is syncing, or moves the account itself. This call hasn't started a move or gone on
    /// with one. But it can have sent the key wrapped for a changed password, and synced, as any sync does
    SyncIsRunning,
    /// `may_be_done`: the commit was sent, and nothing says yet what came of it. Call this again, and it finds out
    /// Then the reason can also be one that has a result of its own, such as `OverQuota`, which would deny it
    Stopped { reason: MoveStop, retry_after: Option<Duration>, error: Option<anyhow::Error>, may_be_done: bool },
}

#[derive(Debug)]
pub struct MoveOutcome {
    pub result: MoveResult,
    /// Notes that this call has made or brought up to date. Whoever called reads them all again anyway
    #[allow(dead_code)]
    pub copied_notes: Vec<String>,
}

#[derive(Debug)]
pub enum GaveUp {
    /// The account is as it was, and nothing of the move is left here
    Done,
    /// It had gone through, so there is nothing to give up. `run_move` finishes it
    Committed,
    SyncIsRunning,
    #[allow(dead_code)] // Nothing goes on with it by itself, so nobody needs to know when
    Stopped { reason: MoveStop, retry_after: Option<Duration>, error: Option<anyhow::Error> },
}

// ---------------------------------------------------------------- Ends

/// What ends a move, from wherever it is
enum End {
    Said(Box<MoveResult>),
    Error(anyhow::Error),
}

type Ended<T> = Result<T, End>;

impl<E: Into<anyhow::Error>> From<E> for End {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

impl End {
    fn said(result: MoveResult) -> Self {
        Self::Said(Box::new(result))
    }

    fn stopped(reason: MoveStop) -> Self {
        Self::said(MoveResult::Stopped { reason, retry_after: None, error: None, may_be_done: false })
    }

    /// What the server said, or that it couldn't be had
    fn answer(&self) -> Option<SealedSyncError> {
        match self {
            Self::Error(error) => error.downcast_ref().copied(),
            Self::Said(_) => None,
        }
    }

    fn is_unknown_kind(&self) -> bool {
        matches!(self, Self::Error(error) if error.is::<UnknownKind>())
    }
}

/// Whether to ask again after a while: it passes, and says nothing of what was asked
fn is_retried(error: SealedSyncError) -> bool {
    is_over_soon(SyncStopped::from(error).reason)
}

/// Whether a move that this has stopped carries on by itself. Every other reason waits for the person
pub fn is_over_soon(reason: StopReason) -> bool {
    matches!(reason, StopReason::Busy | StopReason::Offline | StopReason::TimedOut | StopReason::ServerError)
}

// ---------------------------------------------------------------- Limits

/// Requests that fail in a row for something that passes, before the move stops
const MAX_FAILURES: usize = 10;
/// So often a move is begun again that was lost, or that nobody has the key of
const MAX_STARTS: usize = 3;
const RETRY: Duration = Duration::from_secs(60);
const TIMED_OUT_RETRY: Duration = Duration::from_secs(15);
/// The server lets another device take over after fifteen minutes
const KEEP_ALIVE: Duration = Duration::from_secs(10 * 60);
const BETWEEN_PROGRESS: Duration = Duration::from_millis(250);
/// What a page of an old account starts at, and a server gives at most
const OLD_PAGE: usize = 500;
/// A server of version 1 counts only notes. No account has this many things for each, all in all
const MOST_FOR_A_NOTE: u64 = 100;

// ---------------------------------------------------------------- Running

/// What the account is encrypted with now, and the time of its wrapped key
struct Present {
    /// The text that it was found in, so that it takes long only once
    wrapped_key: Option<String>,
    key_updated_at: Option<String>,
    /// Of an account from before sealed sync
    master_key: Option<Zeroizing<[u8; 32]>>,
    /// The password opened it there. Otherwise it's this vault's own, which is taken for the account's
    is_proven: bool,
}

/// A wrapped key that a change of this vault's password is to replace
struct Owed {
    /// It's the very one that this vault last knew. Otherwise it has seen none
    is_known: bool,
}

struct Run<'a, 'e> {
    joiner: &'a Joiner<'a>,
    request: &'a MoveRequest<'a>,
    pace: &'a dyn Pace,
    on_event: &'e mut dyn FnMut(MoveEvent),
    account: Rc<AccountVault<'a>>,
    /// The same, which the user's stop doesn't end. For a commit: whether it was made has to be known
    sure: Rc<AccountVault<'a>>,
    user_id: String,
    failures: usize,
    present: Option<Present>,
    progress: Progress,
    told_at: Option<Duration>,
    /// When the server last took something
    active_at: Duration,
    copied_notes: Vec<String>,
    /// By the id of a note, what its copy was held against in this call
    copied: HashMap<String, String>,
    /// What the chosen password opened of this vault as the call began. None if it wasn't the vault's
    envelope: Option<Envelope>,
    /// The new key wrapped with that password, once in a call
    wrapped: Option<(VaultRef, String)>,
    /// A commit was sent, and what came of it isn't known, or its answer isn't borne out yet. Until the vault
    /// was read and is as it was before
    may_be_done: Rc<Cell<bool>>,
}

/// The pending key, which everything that is sent is sealed under
struct Pending {
    started: StartedMove,
    sync_key: Zeroizing<[u8; 32]>,
    keys: Rc<SyncKeys>,
}

impl Pending {
    fn new(started: StartedMove, sync_key: Zeroizing<[u8; 32]>) -> Self {
        let keys = Rc::new(SyncKeys::derive(&sync_key));
        Self { started, sync_key, keys }
    }

    fn vault(&self) -> VaultRef {
        VaultRef { generation: self.started.generation, key_id: self.keys.key_id().to_string() }
    }
}

/// A run that has a move
struct Moving<'r, 'a, 'e> {
    run: &'r mut Run<'a, 'e>,
    pending: Pending,
    source: Source<'a>,
    cursor: String,
    /// Named by the server as lacking in the copy, where this device's record didn't have them as sent
    sought: Vec<ItemRef>,
    /// Those of them that were found. Each counts once, or a server could have a move go on for ever
    found: HashSet<ItemRef>,
    has_read_again: bool,
}

/// Move the account that this device is connected to, or go on with that. Call it again after whatever
/// it says, with what it asks for.
pub fn run_move(joiner: &Joiner<'_>, request: &MoveRequest<'_>, pace: &dyn Pace, on_event: &mut dyn FnMut(MoveEvent)) -> MoveOutcome {
    let sure = joiner.link.that_is_not_stopped();
    let mut run = match Run::start(joiner, &sure, request, pace, on_event) {
        Ok(run) => run,
        Err(end) => return MoveOutcome { result: answer(joiner, end), copied_notes: Vec::new() },
    };
    let result = run.prepare().and_then(|()| match lock::alone(joiner.conn) {
        Some(turn) => {
            let ended = run.take_turn(&turn);
            run.settled(&turn, ended)
        }
        None => Ok(MoveResult::SyncIsRunning),
    });
    let copied_notes = std::mem::take(&mut run.copied_notes);
    let mut result = result.unwrap_or_else(|end| answer(joiner, end));
    // Also an earlier call's, for as long as the server can't be asked what came of it
    if let MoveResult::Stopped { may_be_done, .. } = &mut result {
        *may_be_done |= run.record().ok().flatten().is_some_and(|record| record.is_commit_sent);
    }
    MoveOutcome { result, copied_notes }
}

/// Whatever ends a move, as what the user can be told
fn answer(joiner: &Joiner<'_>, end: End) -> MoveResult {
    let error = match end {
        End::Said(result) => return *result,
        End::Error(error) if error.is::<UnknownKind>() => return MoveResult::UpdateApp,
        End::Error(error) => error,
    };
    let SyncStopped { reason, retry_after } = stop_for(&error);
    match reason {
        StopReason::OverQuota => MoveResult::OverQuota { copy_bytes: SealedSyncRepository::new(joiner.conn).copy_bytes().unwrap_or(0) },
        StopReason::SwitchedOff => MoveResult::SwitchedOff,
        reason => MoveResult::Stopped { reason: MoveStop::Sync(reason), retry_after, error: Some(error), may_be_done: false },
    }
}

/// What the account has to be to this device. Anything else ends the move before it starts
fn misfit(purpose: MovePurpose, situation: Situation) -> Option<MoveStop> {
    let expected = match purpose {
        MovePurpose::Upgrade => Situation::NeedsUpgrade,
        MovePurpose::ReplaceKey => Situation::Current,
    };
    if situation == expected {
        return None;
    }
    Some(reason_to_stop(situation).map_or(MoveStop::AlreadyMoved, MoveStop::Sync))
}

impl<'a, 'e> Run<'a, 'e> {
    fn start(
        joiner: &'a Joiner<'a>, sure: &'a SyncLink, request: &'a MoveRequest<'a>, pace: &'a dyn Pace, on_event: &'e mut dyn FnMut(MoveEvent),
    ) -> Ended<Self> {
        let connected = |link| AccountVault::connected(joiner.conn, joiner.key, link)?.context(SyncStopped::from(StopReason::Left));
        let (account, sure) = (connected(joiner.link)?, connected(sure)?);
        if account.connection != sure.connection {
            return Err(SyncStopped::from(StopReason::Left).into());
        }
        let Some(user_id) = account.read(|| SealedSyncRepository::new(joiner.conn).user_id())? else {
            return Err(SyncStopped::from(StopReason::UnknownUser).into());
        };
        Ok(Self {
            joiner, request, pace, on_event, account: Rc::new(account), sure: Rc::new(sure), user_id, failures: 0, present: None,
            progress: Progress::default(), told_at: None, active_at: pace.now(), copied_notes: Vec::new(), copied: HashMap::new(),
            envelope: None, wrapped: None, may_be_done: Rc::default(),
        })
    }

    fn sealed(&self) -> SealedSyncRepository<'a> {
        SealedSyncRepository::new(self.joiner.conn)
    }

    /// Ask, and ask again after a wait for as long as it fails for something that passes. Every request of
    /// a move can be sent twice. None is sent once syncing is off, or this device has left the account.
    fn ask<T>(&mut self, ask: impl FnMut(&AccountVault<'a>) -> Result<T>) -> Ended<T> {
        let account = self.account.clone();
        self.ask_by(&account, ask)
    }

    fn ask_by<T>(&mut self, account: &AccountVault<'a>, mut ask: impl FnMut(&AccountVault<'a>) -> Result<T>) -> Ended<T> {
        loop {
            account.require_sync_on()?;
            let error = match ask(account) {
                Ok(reply) => {
                    self.failures = 0;
                    return Ok(reply);
                }
                Err(error) => error,
            };
            let Some(passing) = error.downcast_ref::<SealedSyncError>().copied().filter(|error| is_retried(*error)) else {
                return Err(error.into());
            };
            self.failures += 1;
            if self.failures >= MAX_FAILURES {
                return Err(error.into());
            }
            let stop = SyncStopped::from(passing);
            let time = stop.retry_after.unwrap_or(if stop.reason == StopReason::TimedOut { TIMED_OUT_RETRY } else { RETRY });
            (self.on_event)(MoveEvent::Waiting(time));
            self.pace.wait(time, self.joiner.link);
            if self.joiner.link.is_cancelled() {
                return Err(SealedSyncError::Cancelled.into());
            }
            (self.on_event)(MoveEvent::Resumed);
        }
    }

    fn tell(&mut self, is_last: bool) {
        let now = self.pace.now();
        if is_last || self.told_at.is_none_or(|told_at| now.saturating_sub(told_at) >= BETWEEN_PROGRESS) {
            self.told_at = Some(now);
            (self.on_event)(MoveEvent::Progress(self.progress));
        }
    }

    // ------------------------------------------------------------ Whether this device can

    fn read_account(&mut self) -> Ended<Reading> {
        let found = self.ask(|account| account.read_situation())?;
        self.has_moved(&found);
        Ok(found)
    }

    /// Before this device's turn: the password is right, and as little as possible of its own is still to
    /// go up. It's no reason to stop if a sync fails.
    fn prepare(&mut self) -> Ended<()> {
        self.envelope = Envelope::opened_by(self.joiner.conn, self.request.chosen(), self.joiner.key)?;
        self.send_owed_old_key()?;
        // A sync, or another copy of the program, can send it at any moment, and what was read before that is out of
        // date. So this looks before it reads, and again for a change that came meanwhile
        let was_owed = self.sealed().owed_to_own_vault()?.is_some();
        let mut found = self.read_account()?;
        let is_to_replace = found.situation == Situation::Current && self.request.purpose == MovePurpose::ReplaceKey;
        if is_to_replace && (was_owed || self.sealed().owed_to_own_vault()?.is_some()) {
            self.send_owed_key()?;
            found = self.read_account()?;
        }
        if found.situation == Situation::Committed || misfit(self.request.purpose, found.situation).is_some() {
            return Ok(());
        }
        if let Some(vault) = &found.vault {
            self.open_present(vault)?;
        }
        let Joiner { conn, key, link, log, .. } = *self.joiner;
        let _ = sync_vault(conn, &CryptoService::new(), key, false, log, link, Instant::now());
        // What that would have told is for the next one to tell
        link.refused_uploads().forget_told();
        Ok(())
    }

    /// A change of password whose request failed, or that came while this device had the turn, as in an earlier
    /// move: the account's old key is still under the last one, and the user can't be expected to know that.
    fn send_owed_old_key(&self) -> Result<()> {
        let Joiner { conn, key, link, log, .. } = *self.joiner;
        if self.request.purpose == MovePurpose::Upgrade && self.is_old_key_owed()? && self.is_vaults_password(self.request.password)? {
            if let Err(error) = check_server_key(conn, &CryptoService::new(), key, self.request.password, link, log) {
                log(&format!("[Move] The account's wrapped key is still owed: {error}"));
            }
        }
        Ok(())
    }

    /// The same of a sealed account. Until the server has it, the password that was given up opens the key
    /// there, and the one that was typed doesn't. So nothing is replaced before that. If another device has
    /// changed it since, nothing is owed any more, and that one's password is wanted.
    fn send_owed_key(&mut self) -> Ended<()> {
        let password = self.request.password;
        let is_vaults = self.is_vaults_password(password)?;
        match self.ask(|account| account.send_owed_key(is_vaults.then_some(password)))? {
            KeySent::StillOwed if is_vaults => Err(End::stopped(MoveStop::KeepsChanging)),
            KeySent::StillOwed => Err(End::said(MoveResult::WrongPassword)),
            KeySent::Nothing | KeySent::Stored | KeySent::PasswordElsewhere | KeySent::VaultChanged(_) => Ok(()),
        }
    }

    fn is_old_key_owed(&self) -> Result<bool> {
        Ok(SyncRepository::new(self.joiner.conn).get_metadata()?.is_some_and(|metadata| metadata.server_key_stale))
    }

    /// Whether a change of this vault's password is to replace this text
    fn owed_for(&self, old_key: &str) -> Result<Option<Owed>> {
        let Some(metadata) = SyncRepository::new(self.joiner.conn).get_metadata()?.filter(|metadata| metadata.server_key_stale) else {
            return Ok(None);
        };
        let hash = CryptoService::new().hash(old_key);
        Ok(may_replace_unreadable(&metadata, Some(&hash)).then(|| Owed { is_known: metadata.server_key_seen.is_some() }))
    }

    fn has_synced(&self) -> Result<bool> {
        Ok(SyncRepository::new(self.joiner.conn).get_metadata()?.is_some_and(|metadata| metadata.last_sync_at.is_some()))
    }

    fn is_vaults_password(&self, password: &str) -> Result<bool> {
        Ok(Envelope::opened_by(self.joiner.conn, password, self.joiner.key)?.is_some())
    }

    /// The vault's own is no mistake: another device has changed the account's.
    fn refuse_password(&self) -> End {
        match self.is_vaults_password(self.request.password) {
            Ok(true) => End::said(MoveResult::NeedsPassword),
            Ok(false) => End::said(MoveResult::WrongPassword),
            Err(error) => End::Error(error),
        }
    }

    /// See to it that the password opens what the account has now. Nothing is sent before that is known.
    fn open_present(&mut self, vault: &Vault) -> Ended<()> {
        if self.request.purpose == MovePurpose::ReplaceKey {
            let VaultState::Ready(key) = &vault.state else {
                return Err(SyncStopped::from(StopReason::NeedsKey).into());
            };
            // The password changed just now, and what the server has is under the one that was given up
            if self.present.is_none() && self.sealed().owed_to_own_vault()?.is_some() && !self.is_vaults_password(self.request.password)? {
                return Err(End::said(MoveResult::WrongPassword));
            }
            if !self.is_known_key(&key.wrapped_key)? {
                let named = VaultRef { generation: vault.generation, key_id: key.key_id.clone() };
                match open_wrapped(&key.wrapped_key, self.request.password, &self.user_id, &named) {
                    Ok(_) => {}
                    Err(SealedDataError::WrongPassword) => return Err(self.refuse_password()),
                    Err(_) => return Err(SyncStopped::from(StopReason::UnreadableKey).into()),
                }
            }
            self.present = Some(Present { wrapped_key: Some(key.wrapped_key.clone()), key_updated_at: Some(key.updated_at.clone()), master_key: None, is_proven: true });
            return Ok(());
        }

        let was_owed = self.is_old_key_owed()?;
        let Some(found) = self.ask(|account| Ok(account.client.old_wrapped_key()?))? else {
            // The notes are then under the master key of whoever has synced them
            if !self.is_vaults_password(self.request.password)? {
                return Err(End::said(MoveResult::WrongPassword));
            }
            if !self.has_synced()? {
                return Err(End::stopped(MoveStop::NoKey));
            }
            let master_key = Some(Zeroizing::new(*self.joiner.key));
            self.present = Some(Present { wrapped_key: None, key_updated_at: None, master_key, is_proven: false });
            return Ok(());
        };
        if let Some(present) = self.present.as_mut().filter(|present| present.wrapped_key.as_ref() == Some(&found.blob)) {
            present.key_updated_at = found.updated_at;
            return Ok(());
        }
        if (found.kdf_version, found.kdf_iterations) != (u64::from(WRAPPING_KDF_VERSION), u64::from(WRAPPING_ITERATIONS)) {
            return Err(SyncStopped::from(StopReason::UnreadableKey).into());
        }
        let Ok(wrapped) = serde_json::from_str::<EncryptedData>(&found.blob) else {
            return Err(SyncStopped::from(StopReason::UnreadableKey).into());
        };
        if was_owed && !self.is_old_key_owed()? {
            // Another copy of the program has just sent it, so this can be the text from before
            return self.open_present(vault);
        }
        let crypto = CryptoService::new();
        let wrapping_key = Zeroizing::new(crypto.derive_wrapping_key(self.request.password, &self.user_id)?);
        let opened = crypto.unwrap_master_key(&wrapping_key, &wrapped).ok().map(Zeroizing::new);
        let (master_key, is_proven) = match (opened, self.owed_for(&found.blob)?) {
            (Some(key), None) => (key, true),
            (None, None) => return Err(self.refuse_password()),
            // What the vault had before opens it, or something else was typed. The account would stay under that
            // for good, though its user has changed it
            (_, Some(_)) if !self.is_vaults_password(self.request.password)? => return Err(End::said(MoveResult::WrongPassword)),
            (Some(key), Some(_)) => (key, true),
            // The server doesn't take the change, and may never do so again. By all that is known it's this vault's key that
            // is wrapped there. But releases up to 1.6.2 noted another device's too, so it has to open something first
            (None, Some(Owed { is_known })) if is_known || self.has_synced()? => (Zeroizing::new(*self.joiner.key), false),
            (None, Some(_)) => return Err(End::stopped(MoveStop::NoKey)),
        };
        self.present = Some(Present { wrapped_key: Some(found.blob), key_updated_at: found.updated_at, master_key: Some(master_key), is_proven });
        Ok(())
    }

    /// The text that the password has opened in this call, or one that this device has sent itself meanwhile,
    /// after a change of its password. The new key then needs a password of its own: one that was chosen, or
    /// the changed one, if that is known.
    fn is_known_key(&self, wrapped_key: &str) -> Result<bool> {
        let Some(present) = &self.present else {
            return Ok(false);
        };
        if present.wrapped_key.as_deref() == Some(wrapped_key) {
            return Ok(true);
        }
        let sealed = self.sealed();
        let owes_pending = || Ok::<_, anyhow::Error>(sealed.vault_to_come()?.map(|vault| sealed.owed_key(&vault)).transpose()?.flatten().is_some());
        Ok(sealed.is_own_wrapping(wrapped_key)? && (self.request.new_password.is_some() || owes_pending()?))
    }

    fn source_of(&self, vault: &Vault, to: Rc<SyncKeys>) -> Ended<Source<'a>> {
        let sealed = self.sealed();
        let present = match &vault.state {
            VaultState::Ready(key) => {
                let device = sealed.device()?.filter(|device| device.key_id == key.key_id);
                let (Some(_), Some(sync_key)) = (device, sealed.sync_key(self.joiner.key)?) else {
                    return Err(SyncStopped::from(StopReason::Left).into());
                };
                SourceOf::Ready { vault: VaultRef { generation: vault.generation, key_id: key.key_id.clone() }, keys: SyncKeys::derive(&sync_key) }
            }
            _ => {
                let own = Zeroizing::new(*self.joiner.key);
                let accounts = self.present.as_ref().and_then(|present| present.master_key.clone()).filter(|key| *key != own);
                SourceOf::Old {
                    keys: accounts.into_iter().chain([own]).collect(),
                    own_files: AttachmentRepository::new(self.joiner.conn).list_ids()?,
                }
            }
        };
        Ok(Source::new(present, self.joiner.key, to))
    }

    // ------------------------------------------------------------ From the start to the commit

    fn record(&self) -> Result<Option<MoveRecord>> {
        self.sealed().move_record(&self.user_id)
    }

    /// Forget the move and its key. Only once the vault was read, and doesn't name that key.
    fn discard(&self, record: &MoveRecord) -> Result<()> {
        self.account.store(|| self.sealed().discard_move(&self.user_id, &record.key_id))
    }

    fn take_turn(&mut self, turn: &SyncLock) -> Ended<MoveResult> {
        let mut has_lost = false;
        for is_first in (0..MAX_STARTS).map(|tries| tries == 0) {
            let take_over = self.request.take_over && is_first;
            // Before anything is thrown away or started, also after a move that was lost
            let found = self.read_account()?;
            if found.situation == Situation::Committed {
                let commit = if self.may_be_done.get() { commit::Commit::Own } else { commit::Commit::FoundAgain };
                return self.finish(turn, &found, commit);
            }
            let record = self.record()?;
            let misfit = misfit(self.request.purpose, found.situation);
            let Some(vault) = found.vault.as_ref().filter(|_| misfit.is_none()) else {
                // Of a server that was put back, or is of another version, this says nothing for good
                if matches!(found.situation, Situation::NeedsKey | Situation::ServerEmpty | Situation::NewAccount) {
                    record.iter().try_for_each(|record| self.discard(record))?;
                }
                return Err(End::stopped(misfit.unwrap_or(MoveStop::Sync(StopReason::OldServer))));
            };
            if let Some(other) = vault.in_progress.as_ref().filter(|other| !other.mine && (record.is_some() || has_lost) && !take_over) {
                record.iter().try_for_each(|record| self.discard(record))?;
                return Ok(MoveResult::TakenOver(other.into()));
            }
            self.open_present(vault)?;

            let end = match self.begin(vault, take_over).and_then(|(pending, cursor)| {
                let source = self.source_of(vault, pending.keys.clone())?;
                Moving { run: self, pending, source, cursor, sought: Vec::new(), found: HashSet::new(), has_read_again: false }.carry_out(turn)
            }) {
                Ok(result) => return Ok(result),
                Err(end) => end,
            };
            if let Some(left) = self.record()?.filter(|_| end.is_unknown_kind()) {
                // Another version of the app reads it differently, so it starts afresh. But a commit from before
                // can have got there only now, and then the key is the account's
                if !self.end_move(&left.move_id)? && self.read_account()?.situation == Situation::Committed {
                    has_lost = true;
                    continue;
                }
                self.discard(&left)?;
            }
            if !matches!(end.answer(), Some(SealedSyncError::MoveLost | SealedSyncError::VaultChanged | SealedSyncError::UpdateRequired)) {
                return Err(end);
            }
            has_lost = true;
        }
        Err(End::stopped(MoveStop::KeepsChanging))
    }

    fn start_move(&mut self, take_over: bool) -> Ended<StartedMove> {
        let started = self.ask(|account| Ok(account.client.start_move(take_over)?)).map_err(|end| match end.answer() {
            Some(SealedSyncError::BadRequest) => End::stopped(MoveStop::NoGenerationLeft),
            _ => end,
        })?;
        match started {
            MoveStart::Started(started) => Ok(started),
            MoveStart::ByAnother(mover) => Err(End::said(MoveResult::InProgress(mover))),
        }
    }

    /// Whether there was one to end. One that is gone already is as good.
    fn end_move(&mut self, move_id: &str) -> Ended<bool> {
        match self.ask(|account| Ok(account.client.end_move(move_id)?)) {
            Ok(()) => Ok(true),
            Err(end) if end.answer() == Some(SealedSyncError::MoveLost) => Ok(false),
            Err(end) => Err(end),
        }
    }

    /// None if there is none, or it's damaged: nothing that was sent opens without it.
    fn open_pending(&self) -> Result<Option<PendingKey>> {
        self.sealed().pending_key(&self.user_id, self.joiner.key).or_else(|error| if error.is::<rusqlite::Error>() { Err(error) } else { Ok(None) })
    }

    /// Steps 1 to 3: a move of this device's, the key that belongs to it, and how far it has come
    fn begin(&mut self, vault: &Vault, take_over: bool) -> Ended<(Pending, String)> {
        let purpose = self.request.purpose;
        // Where it's known to be the account's key, it's the right one, whatever became of the notes
        if self.present.as_ref().is_some_and(|present| !present.is_proven) && self.record()?.is_none() {
            let source = self.source_of(vault, Rc::new(SyncKeys::derive(&generate_sync_key())))?;
            if !self.opens_anything(&source)? {
                return Err(End::stopped(MoveStop::ForeignKey));
            }
        }
        for tries in 1..=MAX_STARTS {
            let started = self.start_move(take_over && tries == 1)?;
            if started.generation <= vault.generation {
                return Err(SealedSyncError::UnreadableReply.into());
            }
            self.active_at = self.pace.now();

            let record = self.record()?;
            let is_its = |record: &MoveRecord| {
                record.purpose == purpose.of_key() && (record.move_id.as_str(), record.generation) == (started.move_id.as_str(), started.generation)
            };
            if let Some(record) = record.as_ref().filter(|record| is_its(record)) {
                if let Some(pending) = self.open_pending()? {
                    return Ok((Pending::new(started, pending.sync_key), record.cursor.clone()));
                }
            }
            if record.is_some() && misfit(purpose, self.read_account()?.situation).is_some() {
                // A commit from before got there since the vault was read, and the account has the key that is held here
                self.end_move(&started.move_id)?;
                return Err(SealedSyncError::VaultChanged.into());
            }
            // Its key is damaged, and makes room for another
            record.iter().filter(|record| is_its(record)).try_for_each(|record| self.discard(record))?;

            let list = self.ask(|account| Ok(account.client.list_move(None)?))?;
            if list.as_ref().is_some_and(|list| list.started.move_id == started.move_id && list.items.is_empty() && list.blobs.is_empty()) {
                if let Some(pending) = self.keep_new_key(started)? {
                    return Ok((pending, String::new()));
                }
                continue; // Another copy of the program has it by now, so its key is there
            }
            if tries == MAX_STARTS {
                break;
            }
            // What is there was sealed under a key that nobody has any more
            if list.is_some() {
                self.end_move(&started.move_id)?;
            }
        }
        Err(SealedSyncError::UnreadableReply.into())
    }

    /// Before anything is sent that only this key opens. None if there is one for this move already
    fn keep_new_key(&self, started: StartedMove) -> Result<Option<Pending>> {
        let pending = Pending::new(started, generate_sync_key());
        let stored = PendingKey {
            user_id: self.user_id.clone(),
            purpose: self.request.purpose.of_key(),
            sync_key: pending.sync_key.clone(),
            generation: pending.started.generation,
            move_id: Some(pending.started.move_id.clone()),
        };
        let is_kept = self.account.store(|| self.sealed().save_pending_key(&stored, self.joiner.key))?;
        Ok(is_kept.then_some(pending))
    }

    // ------------------------------------------------------------ Pages

    fn page(&mut self, source: &Source<'a>, cursor: &str, known_files: &[String], size: &mut usize) -> Ended<SourcePage> {
        if let SourceOf::Ready { vault, .. } = &source.present {
            let page = self.ask(|account| Ok(account.client.pull(vault, cursor, crate::sealed_client::MAX_PAGE_ITEMS)?))?;
            return Ok(source.sealed_page(page)?);
        }
        loop {
            match self.ask(|account| Ok(account.client.old_page(cursor, *size, known_files)?)) {
                Ok(page) => return Ok(source.old_page(page)?),
                // It brings files too, of notes that this device doesn't have
                Err(end) if end.answer() == Some(SealedSyncError::ReplyTooLarge) && *size > 1 => *size = (*size / 8).max(1),
                Err(end) => return Err(end),
            }
        }
    }

    /// Whether a key opens anything that the server holds, or there is nothing to open. If not, it's another
    /// account's, and a move would leave everything behind.
    fn opens_anything(&mut self, source: &Source<'a>) -> Ended<bool> {
        let mut has_any = false;
        let mut pages = Pages::from(String::new(), source, Vec::new());
        while let Some(page) = pages.next(self, source)? {
            for item in page.items.iter().filter(|item| !item.is_gone) {
                has_any = true;
                if source.seal(item).map_or_else(|refused| refused.trouble.reason != LeftReason::Unreadable, |_| true) {
                    return Ok(true);
                }
            }
        }
        Ok(!has_any)
    }
}

/// The pages after a cursor, which come to an end whatever the server says
struct Pages {
    next: Option<String>,
    followed: HashSet<String>,
    seen: u64,
    limit: Option<u64>,
    known_files: Vec<String>,
    size: usize,
}

impl Pages {
    /// `sent_files`: those that the new copy has, so that they needn't come along again
    fn from(cursor: String, source: &Source<'_>, sent_files: Vec<String>) -> Self {
        let mut known_files = sent_files;
        if let SourceOf::Old { own_files, .. } = &source.present {
            known_files.extend(own_files.iter().cloned());
        }
        known_files.sort_unstable();
        known_files.dedup();
        Self { next: Some(cursor), followed: HashSet::new(), seen: 0, limit: None, known_files, size: OLD_PAGE }
    }

    fn next<'a>(&mut self, run: &mut Run<'a, '_>, source: &Source<'a>) -> Ended<Option<SourcePage>> {
        let Some(cursor) = self.next.take() else {
            return Ok(None);
        };
        // Each page has to lead on: a server could have a move go round for ever
        if !self.followed.insert(cursor.clone()) {
            return Err(SealedSyncError::UnreadableReply.into());
        }
        let page = run.page(source, &cursor, &self.known_files, &mut self.size)?;
        let for_each = if source.counts_notes_only() { MOST_FOR_A_NOTE } else { 1 };
        let limit = *self.limit.get_or_insert_with(|| items_at_most(page.remaining.unwrap_or(0).saturating_add(page.counted)).saturating_mul(for_each));
        self.seen += page.items.len() as u64;
        if self.seen > limit {
            return Err(SealedSyncError::UnreadableReply.into());
        }
        self.next = page.has_more.then(|| page.next_cursor.clone());
        Ok(Some(page))
    }
}

// ---------------------------------------------------------------- Giving up

/// End a move and delete its copy. A `run_move` that is under way has to be stopped first. This can be
/// stopped too, and then nothing is forgotten here.
pub fn give_up_move(joiner: &Joiner<'_>, move_id: &str, pace: &dyn Pace, on_event: &mut dyn FnMut(MoveEvent)) -> GaveUp {
    let Some(_turn) = lock::alone(joiner.conn) else {
        return GaveUp::SyncIsRunning;
    };
    let sure = joiner.link.that_is_not_stopped();
    let request = MoveRequest { purpose: MovePurpose::Upgrade, password: "", new_password: None, take_over: false, agreed: &[], copy_notes: false };
    let given_up = Run::start(joiner, &sure, &request, pace, on_event).and_then(|mut run| {
        // A commit can have been sent, and its reply lost
        if run.read_account()?.situation == Situation::Committed
            || !run.end_move(move_id)? && run.read_account()?.situation == Situation::Committed
        {
            return Ok(GaveUp::Committed);
        }
        if let Some(record) = run.record()?.filter(|record| record.move_id == move_id) {
            run.discard(&record)?;
        }
        Ok(GaveUp::Done)
    });
    given_up.unwrap_or_else(|end| match end {
        End::Error(error) => {
            let SyncStopped { reason, retry_after } = stop_for(&error);
            GaveUp::Stopped { reason: MoveStop::Sync(reason), retry_after, error: Some(error) }
        }
        End::Said(_) => GaveUp::Stopped { reason: MoveStop::Sync(StopReason::Failed), retry_after: None, error: None },
    })
}
