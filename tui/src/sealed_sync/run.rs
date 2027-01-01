//! One sync of a sealed account: what it was started with, what it has found so far, why it can
//! stop, and the one way in which it stores anything.
//!
//! Between any two requests or transactions the user may change a note, lock the vault or leave
//! the account, in this program or another copy of it. So a sync takes nothing for true: each
//! transaction reads again what it goes by.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::crypto::sealed::SyncKeys;
use crate::crypto::CryptoService;
use crate::repository::sealed::{HeldBackItem, ItemKind, SealedSyncRepository, UnverifiedItem};
use crate::repository::attachment::AttachmentRepository;
use crate::repository::sync::{AccountConnection, SyncRepository};
use crate::repository::{atomically, NoteRepository, NoteVersionRepository, SavedSearchRepository};
use crate::sealed_client::{SealedClient, SealedSyncError, VaultRef};
use crate::sealed_vault::{reason_to_stop, AccountVault, KeySent};
use crate::ui::operations::sync::{SyncCancelled, SyncLink};

// ---------------------------------------------------------------- Why a sync stops

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    // The account is not what this device joined
    /// The server was put back to before a move. This comes before every other reason
    LowerGeneration,
    /// Another device changed the key
    NeedsKey,
    /// The server has only notes from before sealed sync
    NeedsUpgrade,
    ServerEmpty,
    /// It has no key yet, see `AccountVault::put_first_key`
    NewAccount,
    /// The connection doesn't say whose the account is, as it's from before that was stored, and no
    /// key opens without it. Connecting again does
    UnknownUser,
    /// What the server has is no key that any password opens
    UnreadableKey,

    // The server doesn't let this device in, or doesn't sync
    OldServer,
    Revoked,
    Disabled,
    SwitchedOff,
    UpdateRequired,
    /// Another device has moved the account, or is doing so. Try again
    Moving,
    /// The server is at another address
    Redirected,

    // It can't take or give something just now: see `is_passing`
    OverQuota,
    Busy,
    Offline,
    TimedOut,
    ServerError,
    UnreadableReply,
    ReplyTooLarge,

    // On this device
    Locked,
    /// It left the account, or joined another
    Left,
    /// In this program or another copy of it
    AlreadySyncing,
    /// A fault of this device's own: see the error
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("sealed sync stopped: {reason:?}")]
pub struct SyncStopped {
    pub reason: StopReason,
    /// How long the server asked to be left alone
    pub retry_after: Option<Duration>,
}

impl From<StopReason> for SyncStopped {
    fn from(reason: StopReason) -> Self {
        Self { reason, retry_after: None }
    }
}

impl From<SealedSyncError> for SyncStopped {
    fn from(error: SealedSyncError) -> Self {
        use SealedSyncError as E;
        let reason = match error {
            E::VaultChanged | E::KeyChanged | E::MoveInProgress | E::MoveLost | E::CopyChanged | E::CopyIncomplete => StopReason::Moving,
            E::UpdateRequired => StopReason::UpdateRequired,
            E::StorageQuotaExceeded => StopReason::OverQuota,
            E::SealedSyncOff => StopReason::SwitchedOff,
            E::OldServer => StopReason::OldServer,
            E::Revoked => StopReason::Revoked,
            E::Disabled => StopReason::Disabled,
            // Where no item can be to blame, the server makes no sense
            E::TooLarge | E::BadRequest | E::Unexpected { .. } | E::UnreadableReply => StopReason::UnreadableReply,
            E::ReplyTooLarge => StopReason::ReplyTooLarge,
            E::Busy { .. } => StopReason::Busy,
            E::ServerError { .. } => StopReason::ServerError,
            E::TimedOut { .. } => StopReason::TimedOut,
            E::Offline | E::ConnectionLost => StopReason::Offline,
            E::Redirected => StopReason::Redirected,
            E::CannotAsk => StopReason::Failed,
            E::Cancelled => StopReason::Locked,
        };
        let retry_after = match error {
            E::Busy { retry_after } => Some(retry_after),
            E::TimedOut { retry_after } => retry_after,
            _ => None,
        };
        Self { reason, retry_after }
    }
}

impl SyncStopped {
    /// Whether it says nothing about the account or this device, so that only the step that it
    /// happened in need end
    pub fn is_passing(self) -> bool {
        use StopReason as R;
        matches!(
            self.reason,
            R::OverQuota | R::Busy | R::Offline | R::TimedOut | R::ServerError | R::UnreadableReply | R::ReplyTooLarge
        )
    }
}

/// Why an error ends a sync. One that isn't known here is a fault of this device's own.
pub fn stop_for(error: &anyhow::Error) -> SyncStopped {
    if let Some(stop) = error.downcast_ref::<SyncStopped>() {
        return *stop;
    }
    if let Some(error) = error.downcast_ref::<SealedSyncError>() {
        return (*error).into();
    }
    if error.is::<SyncCancelled>() { StopReason::Locked.into() } else { StopReason::Failed.into() }
}

// ---------------------------------------------------------------- What came of it

#[derive(Debug, Default)]
pub struct SealedOutcome {
    /// Why it wasn't all done. None if it was
    pub stopped: Option<SyncStopped>,
    /// Everything that the server had was pulled, whatever became of the rest
    pub has_pulled: bool,
    /// It came to its end with something still to go up, which the next sync takes
    pub has_work_left: bool,
    /// Notes, searches, versions and deletions that the server took
    pub pushed: usize,
    /// And how many of those are notes
    pub pushed_notes: usize,
    /// Items that are stored differently now
    pub pulled: usize,
    /// And how many of those are notes
    pub pulled_notes: usize,
    /// Notes that this sync put into a conflict, or whose conflict has another side now
    pub conflicts: BTreeSet<String>,
    /// Notes the server says to delete, waiting for the user to confirm
    pub held_deletions: usize,
    /// Notes that the server had taken as they were here, and then had no trace of. This
    /// device's side is in their history, or the note in the bin
    pub lost_by_server: BTreeSet<String>,
    /// Notes that wait until it's known which files they have
    pub incomplete_lists: BTreeSet<String>,
    /// Entries of a page that were no items, and have no name to be recorded under
    pub nameless: usize,
    /// Everything that is known not to be in step, from earlier syncs too
    pub unverified: Vec<UnverifiedItem>,
    /// How many more of those there are than are recorded
    pub unrecorded: usize,
    pub held_back: Vec<HeldBackItem>,
    /// Notes with files that neither this device nor the server has. None if it wasn't looked at
    pub lacking_files: Option<BTreeMap<String, Vec<String>>>,
    pub inbox_count: Option<u64>,
    /// What went wrong on this device, if that is why it stopped
    pub error: Option<anyhow::Error>,
}

/// An item by the token it had. What it holds is read again when it's needed, as it can be large
/// and change
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemName {
    pub kind: ItemKind,
    pub id: String,
    pub token: String,
}

/// Something the server called bad by itself
pub struct Accused {
    pub kind: ItemKind,
    pub id: String,
    pub token: Option<String>,
}

pub struct Run<'a> {
    pub conn: &'a Connection,
    pub key: &'a [u8; 32],
    pub link: &'a SyncLink,
    pub crypto: CryptoService,
    pub log: &'a dyn Fn(&str),
    clock: &'a dyn Fn() -> DateTime<Utc>,
    pub client: Rc<SealedClient>,
    pub vault: VaultRef,
    pub keys: Rc<SyncKeys>,
    /// Tells this joining from another
    pub joining: String,
    connection: AccountConnection,
    pub outcome: SealedOutcome,
    /// What this device holds from before it joined is still to be compared, which the next pull does
    pub is_joining: bool,
    /// Notes and searches in the page that is being stored, while this device joins
    pub brought: Vec<(ItemKind, String)>,
    /// The next pull is to be from the beginning
    pub is_full: bool,
    /// Items and files not to be tried again in this sync, as it could only end the same way
    pub given_up: HashSet<(ItemKind, String)>,
    /// Whether something is to go up in another round
    pub has_more_to_push: bool,
    /// Files the server says it lacks, though items that it has name them
    pub missing: BTreeSet<String>,
    /// Files sent in this sync. A server that lacks one all the same gets it from the next
    pub sent_files: HashSet<String>,
    /// Files whose upload had no end, or one that says nothing about them. That counts once a
    /// later request gets through
    pub lost_uploads: Vec<(String, &'static str)>,
    /// No more files are sent, or fetched, in this sync
    pub has_ended_sending: bool,
    pub has_ended_fetching: bool,
    /// What was taken by an answer that had no room for all the files that are missing. Sent
    /// again, it says the rest
    pub ask_again: Vec<ItemName>,
    /// Clean notes, each with its token, of which the server skipped a version: it may not have
    /// the note
    pub skipped: BTreeMap<String, String>,
    /// Those that it was asked for, each with its token then, and notes asked for for their files
    pub asked_for: HashMap<String, String>,
    pub asked_for_files: HashSet<String>,
    /// Items the server called bad. They are only to blame if it takes something else
    pub accused: Vec<Accused>,
    /// Whether it has taken anything in this sync
    pub makes_sense: bool,
}

const NOT_STORED: &str = "notStored";

fn is_about_the_database(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode as C;
    error.chain().filter_map(|cause| cause.downcast_ref::<rusqlite::Error>()).any(|error| {
        matches!(
            error.sqlite_error_code(),
            Some(
                C::DatabaseBusy | C::DatabaseLocked | C::DiskFull | C::SystemIoFailure | C::CannotOpen | C::ReadOnly
                    | C::OutOfMemory | C::DatabaseCorrupt | C::NotADatabase | C::PermissionDenied | C::OperationInterrupted
                    | C::FileLockingProtocolFailed
            )
        )
    })
}

/// Between two of these a sync only asks the server, or works with what it holds
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// Whatever the server has answered is not stored yet
    BeforeStoring,
    Stored,
    BeforeReading,
}

#[cfg(test)]
type AtPoint = Box<dyn FnMut(Point)>;

#[cfg(test)]
thread_local! {
    pub static AT_POINT: std::cell::RefCell<Option<AtPoint>> = const { std::cell::RefCell::new(None) };
}

/// Where something can come in between: tests stop the sync there, or change the vault.
pub fn pass(_point: Point) {
    #[cfg(test)]
    at_point(_point);
}

#[cfg(test)]
fn at_point(point: Point) {
    // Whatever is done there may sync in turn
    let act = AT_POINT.with(|at| at.borrow_mut().take());
    if let Some(mut act) = act {
        act(point);
        AT_POINT.with(|at| {
            at.borrow_mut().get_or_insert(act);
        });
    }
}

/// What a run is started with
#[derive(Clone, Copy)]
pub struct Start<'a> {
    pub conn: &'a Connection,
    pub key: &'a [u8; 32],
    pub link: &'a SyncLink,
    pub log: &'a dyn Fn(&str),
    /// The time, for what is only due after a while. Tests set it
    pub clock: &'a dyn Fn() -> DateTime<Utc>,
    pub endpoint: &'a str,
    pub api_key: &'a str,
    /// Pull everything from the beginning, as the user asks for
    pub is_full: bool,
}

impl<'a> Run<'a> {
    /// Start with the joining that is stored now. This asks the server nothing.
    pub fn start(start: Start<'a>) -> Result<Self> {
        let repo = SealedSyncRepository::new(start.conn);
        let transaction = Transaction::new_unchecked(start.conn, TransactionBehavior::Deferred)?;
        let connection = SyncRepository::new(start.conn).connection()?;
        let is_joining = repo.is_joining()?;
        let (device, joining, sync_key) = match (repo.device()?, repo.joining()?, repo.sync_key(start.key)?) {
            (Some(device), Some(joining), Some(sync_key)) => (device, joining, sync_key),
            _ => return Err(SyncStopped::from(StopReason::Left).into()),
        };
        drop(transaction);
        Ok(Self {
            conn: start.conn,
            key: start.key,
            link: start.link,
            crypto: CryptoService::new(),
            log: start.log,
            clock: start.clock,
            client: Rc::new(SealedClient::new(start.endpoint, start.api_key, start.link.cancelled.clone())?),
            vault: VaultRef { generation: device.generation, key_id: device.key_id },
            keys: Rc::new(SyncKeys::derive(&sync_key)),
            joining,
            connection,
            outcome: SealedOutcome::default(),
            is_joining,
            is_full: start.is_full,
            given_up: HashSet::new(),
            has_more_to_push: false,
            missing: BTreeSet::new(),
            sent_files: HashSet::new(),
            lost_uploads: Vec::new(),
            has_ended_sending: false,
            has_ended_fetching: false,
            ask_again: Vec::new(),
            skipped: BTreeMap::new(),
            brought: Vec::new(),
            asked_for: HashMap::new(),
            asked_for_files: HashSet::new(),
            accused: Vec::new(),
            makes_sense: false,
        })
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    // These borrow the connection, not the run, so that a run can be changed beside them
    pub fn sealed(&self) -> SealedSyncRepository<'a> {
        SealedSyncRepository::new(self.conn)
    }

    pub fn notes(&self) -> NoteRepository<'a> {
        NoteRepository::new(self.conn)
    }

    pub fn versions(&self) -> NoteVersionRepository<'a> {
        NoteVersionRepository::new(self.conn)
    }

    pub fn files(&self) -> AttachmentRepository<'a> {
        AttachmentRepository::new(self.conn)
    }

    pub fn searches(&self) -> SavedSearchRepository<'a> {
        SavedSearchRepository::new(self.conn)
    }

    /// Ask for the vault, and go on only if it's the one this device has joined. A server that is
    /// behind this device comes first: whatever else it says is from before what's known here.
    pub fn check_vault(&self) -> Result<()> {
        match reason_to_stop(self.account().read_situation()?.situation) {
            Some(reason) => Err(SyncStopped::from(reason).into()),
            None => Ok(()),
        }
    }

    fn account(&self) -> AccountVault<'a> {
        AccountVault {
            conn: self.conn, local_key: self.key, link: self.link, client: self.client.clone(), connection: self.connection.clone(),
        }
    }

    /// Send what a change of password still owes the server. That another device was quicker is
    /// recorded, for the user to be told.
    pub fn send_owed_key(&self) -> Result<()> {
        match self.account().send_owed_key(None)? {
            KeySent::VaultChanged(situation) => {
                Err(SyncStopped::from(reason_to_stop(situation).unwrap_or(StopReason::Moving)).into())
            }
            KeySent::Nothing | KeySent::Stored | KeySent::StillOwed | KeySent::PasswordElsewhere => Ok(()),
        }
    }

    /// Go on without something, and name why in the outcome. Of several reasons, a full account
    /// is what the user can do something about.
    pub fn go_on_without(&mut self, stop: SyncStopped) {
        if self.outcome.stopped.is_none() || stop.reason == StopReason::OverQuota {
            self.outcome.stopped = Some(stop);
        }
    }

    fn require_joining(&self) -> Result<()> {
        if self.sealed().joining()?.as_ref() != Some(&self.joining) {
            return Err(SyncStopped::from(StopReason::Left).into());
        }
        Ok(())
    }

    /// The one way in which a sync stores anything: in one transaction, which first makes sure
    /// that this device is still in the account that the sync is of. No key press is handled
    /// meanwhile, so nothing else is to be done in here.
    pub fn store<T>(&mut self, write: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        pass(Point::BeforeStoring);
        let (link, conn) = (self.link, self.conn);
        let stored = link.write(|| {
            atomically(conn, || {
                self.require_joining()?;
                write(self)
            })
        });
        pass(Point::Stored);
        stored
    }

    /// Store what came of one item, in the caller's transaction. If something about that item
    /// alone can't be stored, nothing of it is, and it's recorded: it would come again with every
    /// sync, and keep everything behind it from ever coming. What is wrong with the database
    /// itself ends the sync.
    pub fn store_item(&mut self, kind: ItemKind, id: &str, rev: Option<&str>, write: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let conn = self.conn;
        conn.execute_batch("SAVEPOINT item")?;
        match write(self) {
            Ok(()) => conn.execute_batch("RELEASE item")?,
            Err(error) if is_about_the_database(&error) => return Err(error),
            Err(error) => {
                conn.execute_batch("ROLLBACK TO item; RELEASE item")?;
                (self.log)(&format!("Sealed sync - {} {id} can't be stored: {error:#}", kind.as_str()));
                self.given_up.insert((kind, id.to_string()));
                self.record_unverified(kind, id, rev, NOT_STORED)?;
            }
        }
        Ok(())
    }

    /// Read what belongs together, without keeping anybody from working.
    pub fn read<T>(&self, read: impl FnOnce() -> Result<T>) -> Result<T> {
        pass(Point::BeforeReading);
        if self.link.is_cancelled() {
            return Err(SyncCancelled.into());
        }
        let _transaction = Transaction::new_unchecked(self.conn, TransactionBehavior::Deferred)
            .context("The vault can't be read")?;
        self.require_joining()?;
        read()
    }
}
