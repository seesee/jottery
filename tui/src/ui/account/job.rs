//! What takes long, on a thread of its own: joining, moving the account, giving a move up. One at a
//! time, with its own connection to the vault and the turn of a sync. It ends as the vault locks.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use zeroize::Zeroizing;

use crate::crypto::CryptoService;
use crate::db::Database;
use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::sealed_account::{upload_again, use_own_password, OwnAnswer};
use crate::sealed_move::{give_up_move, run_move, Agreed, GaveUp, MoveEvent, MoveOutcome, MovePurpose, MoveRequest, MoveResult, MoveStop, Pace};
use crate::sealed_sync::lock::while_no_note_is_open;
use crate::sealed_sync::run::{stop_for, Start, StopReason};
use crate::sealed_sync::{fetch_again, join, FetchedAgain, Joiner, JoinResult};
use crate::sealed_vault::Envelope;
use crate::ui::operations::sync::{credentials, SyncLink};

/// So often, and so far apart, another sync of this vault is waited for
const MAX_WAITS: usize = 60;
const BETWEEN_WAITS: Duration = Duration::from_secs(1);

pub type Password = Zeroizing<String>;

pub enum Task {
    /// With the password of the account
    Join { password: Password },
    /// Make this vault's the account's
    UseOwn { password: Password },
    /// To an account that was emptied
    Upload { password: Password },
    Move { purpose: MovePurpose, password: Password, is_account: bool, take_over: bool, agreed: Vec<Agreed>, copy_notes: bool },
    GiveUp,
    FetchAgain { kind: ItemKind, id: String },
}

impl Task {
    fn password(&self) -> Option<&Password> {
        match self {
            Task::Join { password } | Task::UseOwn { password } | Task::Upload { password } | Task::Move { password, .. } => Some(password),
            Task::GiveUp | Task::FetchAgain { .. } => None,
        }
    }
}

pub enum News {
    /// A page of a joining was stored: how many items, and how many are left. So its password was right
    Page(usize, u64),
    Move(MoveEvent),
    Ended(Box<End>),
}

pub struct End {
    pub what: Ended,
    /// The password that it was given is the one that unlocks this vault
    pub is_vaults: bool,
}

pub enum Ended {
    Joined(JoinResult),
    Own(OwnAnswer),
    /// Nothing was begun: the password isn't this vault's
    NotTheVaults,
    /// Nothing was begun: a note is open, here or in another copy of the program
    NoteIsOpen,
    Moved(MoveOutcome),
    GaveUp(GaveUp),
    /// There is no move to give up any more
    NothingToGiveUp,
    Fetched(FetchedAgain),
    Failed(anyhow::Error),
}

/// What a thread needs to work on the vault by itself
pub struct Place {
    pub db_path: PathBuf,
    pub file_password: Password,
    pub key: Zeroizing<[u8; 32]>,
    pub link: SyncLink,
    pub debug_log: Option<Arc<Mutex<std::fs::File>>>,
}

pub struct Job {
    receiver: Receiver<News>,
    cancelled: Arc<AtomicBool>,
    pub is_stopping: bool,
}

impl Job {
    /// Begin, on a thread if `is_apart`. Otherwise it's over when this returns.
    pub fn start(place: Place, task: Task, is_apart: bool) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let cancelled = place.link.cancelled.clone();
        if is_apart {
            std::thread::Builder::new().name("account".to_string()).spawn(move || run(&place, &task, &sender)).context("Failed to start the thread")?;
        } else {
            run(&place, &task, &sender);
        }
        Ok(Self { receiver, cancelled, is_stopping: false })
    }

    /// What has come of it since this was last asked
    pub fn news(&self) -> Vec<News> {
        let mut news = Vec::new();
        loop {
            match self.receiver.try_recv() {
                Ok(one) => {
                    let is_over = matches!(one, News::Ended(_));
                    news.push(one);
                    if is_over {
                        return news;
                    }
                }
                Err(TryRecvError::Empty) => return news,
                Err(TryRecvError::Disconnected) => {
                    let what = Ended::Failed(anyhow::anyhow!("The thread is gone"));
                    news.push(News::Ended(Box::new(End { what, is_vaults: false })));
                    return news;
                }
            }
        }
    }

    /// Have it end as soon as it can. It still says how it ended.
    pub fn stop(&mut self) {
        self.is_stopping = true;
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Wait for its end as the program ends, but no longer than this.
    pub fn wait(&self, patience: Duration) {
        while let Ok(news) = self.receiver.recv_timeout(patience) {
            if matches!(news, News::Ended(_)) {
                return;
            }
        }
    }
}

impl Drop for Job {
    /// Nobody hears of it any more
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

fn run(place: &Place, task: &Task, sender: &Sender<News>) {
    let (what, is_vaults) = done(place, task, sender).unwrap_or_else(|error| (Ended::Failed(error), false));
    let _ = sender.send(News::Ended(Box::new(End { what, is_vaults })));
}

fn done(place: &Place, task: &Task, sender: &Sender<News>) -> Result<(Ended, bool)> {
    let db = Database::open_another(&place.db_path, &place.file_password)?;
    let conn = db.connection();
    let log = |message: &str| crate::ui::app::write_debug_log(&place.debug_log, message);
    let (key, link) = (&*place.key, &place.link);
    let joiner = Joiner { conn, key, link, log: &log, clock: &Utc::now };
    let pace = pace();
    let pace = &*pace;
    let on_page = &mut |stored: usize, left: u64| {
        let _ = sender.send(News::Page(stored, left));
    };

    let is_vaults = match task.password() {
        Some(password) => Envelope::opened_by(conn, password, key)?.is_some(),
        None => false,
    };
    let what = match task {
        Task::Join { password } => {
            Ended::Joined(in_turn_soon(pace, link, |result| matches!(result, JoinResult::SyncIsRunning), || join(&joiner, Some(password), on_page)))
        }
        Task::UseOwn { .. } | Task::Upload { .. } | Task::Move { is_account: false, .. } if !is_vaults => Ended::NotTheVaults,
        Task::UseOwn { password } => Ended::Own(in_turn_soon(pace, link, own_is_waiting, || use_own_password(&joiner, password, on_page))),
        Task::Upload { password } => Ended::Own(in_turn_soon(pace, link, own_is_waiting, || upload_again(&joiner, password, on_page))),
        Task::Move { purpose, password, take_over, agreed, copy_notes, .. } => {
            if while_no_note_is_open(conn).is_none() {
                return Ok((Ended::NoteIsOpen, is_vaults));
            }
            let request = MoveRequest { purpose: *purpose, password, new_password: None, take_over: *take_over, agreed, copy_notes: *copy_notes };
            let on_event = &mut |event| {
                let _ = sender.send(News::Move(event));
            };
            Ended::Moved(in_turn_soon(pace, link, |outcome: &MoveOutcome| matches!(outcome.result, MoveResult::SyncIsRunning), || {
                run_move(&joiner, &request, pace, on_event)
            }))
        }
        Task::GiveUp => {
            let sealed = SealedSyncRepository::new(conn);
            let Some(record) = sealed.user_id()?.map(|user_id| sealed.move_record(&user_id)).transpose()?.flatten() else {
                return Ok((Ended::NothingToGiveUp, false));
            };
            let on_event = &mut |event| {
                let _ = sender.send(News::Move(event));
            };
            Ended::GaveUp(in_turn_soon(pace, link, |result| matches!(result, GaveUp::SyncIsRunning), || {
                give_up_move(&joiner, &record.move_id, pace, on_event)
            }))
        }
        Task::FetchAgain { kind, id } => {
            let (endpoint, api_key) = credentials(conn, &CryptoService::new(), key)?;
            Ended::Fetched(in_turn_soon(pace, link, |_| false, || {
                let start = Start { conn, key, link, log: &log, clock: &Utc::now, endpoint: &endpoint, api_key: &api_key, is_full: false };
                let (found, outcome) = fetch_again(start, *kind, id);
                log(&format!("Sealed sync - Asked for {} {id} again: {found:?}, {:?}", kind.as_str(), outcome.stopped));
                found
            }))
        }
    };
    Ok((what, is_vaults))
}

fn own_is_waiting(answer: &OwnAnswer) -> bool {
    matches!(answer, OwnAnswer::Done(JoinResult::SyncIsRunning))
}

/// Do something that needs the turn of a sync as soon as it can be had.
fn in_turn_soon<T>(pace: &dyn Pace, link: &SyncLink, is_waiting: impl Fn(&T) -> bool, mut run: impl FnMut() -> T) -> T {
    for _ in 0..MAX_WAITS {
        let result = run();
        if !is_waiting(&result) || link.is_cancelled() {
            return result;
        }
        pace.wait(BETWEEN_WAITS, link);
    }
    run()
}

/// Whatever ended something, as what the user can be told
pub fn stop_of(error: &anyhow::Error) -> MoveStop {
    MoveStop::Sync(stop_for(error).reason)
}

/// What isn't told, as it's the user's own doing or is over by itself
pub fn is_passing(reason: StopReason) -> bool {
    matches!(reason, StopReason::Locked | StopReason::Left | StopReason::AlreadySyncing)
}

#[cfg(not(test))]
fn pace() -> Box<dyn Pace> {
    Box::new(crate::sealed_move::RealPace::new())
}

/// Nobody waits in a test
#[cfg(test)]
fn pace() -> Box<dyn Pace> {
    #[derive(Default)]
    struct NoWait(std::cell::Cell<Duration>);
    impl Pace for NoWait {
        fn now(&self) -> Duration {
            self.0.get()
        }
        fn wait(&self, time: Duration, _: &SyncLink) {
            self.0.set(self.0.get() + time);
        }
    }
    Box::new(NoWait::default())
}
