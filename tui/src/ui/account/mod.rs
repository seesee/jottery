//! What an account needs from the user, as they see it: the line in the note list, the cards in
//! Settings and the dialogues, and what each of their buttons starts. What is needed is found by
//! `crate::sealed_account`, and what takes long runs in a `job`, so a dialogue can be hidden while the
//! writing goes on. docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "What the user sees".
//!
//! With a server that doesn't offer the new kind of sync none of it is ever shown.

pub mod cards;
pub mod command;
pub mod health;
pub mod input;
mod job;
pub mod rendering;
pub mod texts;
mod view;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use crossterm::event::KeyCode;
use zeroize::Zeroizing;

use crate::repository::account_answers::Answer;
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sealed_key::{KeyPurpose, PasswordCase};
use crate::sealed_account::{self, need_after, unfinished, Looked, Need, OwnAnswer, PasswordFor};
use crate::sealed_move::{is_over_soon, Agreed, GaveUp, LeftItem, MoveEvent, MoveOutcome, MovePurpose, MoveResult, MoveStop, Progress};
use crate::sealed_replies::ItemRef;
use crate::sealed_sync::run::{StopReason, SyncStopped};
use crate::sealed_sync::JoinResult;
use crate::sealed_vault::AccountVault;
use crate::ui::app::App;
use crate::ui::operations::sealed::{self, SyncHeld, Synced};
use crate::ui::operations::sync::{absorb_sync_changes, SyncLink, SyncOutcome, SyncReport};
use crate::ui::operations::{auth, notes, saved_searches};
use crate::ui::state::AppState;
use job::{is_passing, stop_of, End, Ended, Job, News, Password, Place, Task};
use texts::{say, Text};

/// The server lets another device take over after this long
const IDLE: chrono::Duration = chrono::Duration::minutes(15);
/// A key that comes again within this time is held down, or was pressed twice by mistake
const HELD: Duration = Duration::from_millis(700);

/// What a sync stopped over that the account has to be looked at for
const ASKS: [StopReason; 6] = [
    StopReason::LowerGeneration, StopReason::NeedsKey, StopReason::NeedsUpgrade, StopReason::ServerEmpty, StopReason::OldServer, StopReason::UpdateRequired,
];

/// Everything about the account that is only in memory. It goes as the vault locks.
#[derive(Default)]
pub struct AccountState {
    pub need: Need,
    pub can_replace_key: bool,
    /// The next sync looks at the account first
    pub is_look_due: bool,
    /// The password has just been typed, so it's compared with the account's
    is_check_due: bool,
    /// The vault's password has been tried on the account's key
    is_password_tried: bool,
    /// What ended the last sync
    pub stopped: Option<StopReason>,
    is_stop_dismissed: bool,
    pub facts: Facts,
    job: Option<Job>,
    pub moving: Option<Moving>,
    pub joining: Option<Joining>,
    /// How something ended, until that was seen
    pub told: Option<String>,
    pub dialog: Option<Dialog>,
    /// The person has said so while something was under way
    may_quit: bool,
    last_key: Option<(KeyCode, Instant)>,
    /// For a command, nothing begins that it isn't about
    is_command: bool,
}

impl AccountState {
    /// Whether something of the account's runs on a thread of its own
    pub fn is_at_work(&self) -> bool {
        self.job.is_some()
    }
}

/// What is stored about the account, as it was when it was last read
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub password_case: Option<PasswordCase>,
    /// The server still has the key under the old password
    pub is_password_owed: bool,
    /// Notes whose changes stay here, as the server's copy can't be verified
    pub unsent: BTreeSet<String>,
    pub out_of_step: usize,
    /// Since the unlock: notes that the server lost, and files that neither side has, by note
    pub lost: BTreeSet<String>,
    pub lacking: BTreeMap<String, Vec<String>>,
}

/// A joining whose password was right
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Joining {
    pub read: u64,
    pub left: u64,
}

/// An upgrade or a new key under way, or how it ended
pub struct Moving {
    pub purpose: MovePurpose,
    pub view: MoveView,
    password: Password,
    /// The account's, which isn't this vault's
    is_account: bool,
    shown: Option<Vec<LeftItem>>,
    agreed: Vec<Agreed>,
    left_behind: usize,
    /// The account has switched, and only this device is still to follow
    is_done: bool,
    /// The vault's password was changed for it
    has_new_password: bool,
    /// How it ended after all, as a sync found while the person was reading what was known before
    came_to: Option<MoveView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveView {
    Running { progress: Option<Progress>, joining: Joining, waiting: Option<Waiting>, is_stopping: bool },
    Password { is_account: bool, was_wrong: bool },
    /// `fresh`: what wasn't in the list that was shown before
    Agree { items: Vec<LeftItem>, fresh: Option<HashSet<ItemRef>> },
    Elsewhere { device: Option<String>, last_activity: Option<DateTime<Utc>>, can_take_over: bool },
    Lost { device: Option<String> },
    Stopped { reason: MoveStop, known: Option<Known>, copy_bytes: Option<u64> },
    NoteIsOpen,
    GivingUp { waiting: Option<Waiting>, is_stopping: bool },
    GaveUp,
    Done { left_behind: usize, may_hold_old_copies: bool, password_differs: bool },
}

/// The server can't be had
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    Seconds(u64),
    /// It's being asked again
    Retrying,
}

/// What is certain of a move that ended early
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// The account has switched
    Done,
    MayBeDone,
    /// Nothing was switched, and it can be gone on with
    Kept,
    NotGivenUp,
}

impl MoveView {
    fn running() -> Self {
        Self::Running { progress: None, joining: Joining::default(), waiting: None, is_stopping: false }
    }

    pub fn is_under_way(&self) -> bool {
        matches!(self, Self::Running { .. } | Self::GivingUp { .. })
    }

    /// Nothing is left to answer
    fn is_end(&self) -> bool {
        !self.is_under_way() && !matches!(self, Self::Password { .. } | Self::Agree { .. })
    }
}

/// Which dialogue is open
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// Before the upgrade, on a device that can't know whether another has done it
    NeverSynced,
    Upgrade,
    CarryOn { purpose: MovePurpose, may_be_done: bool },
    Move,
    /// The account's
    Password,
    /// Give the account this device's. `is_in`: it syncs already
    UseOwn { is_in: bool },
    Upload,
    Replace,
    ChoosePassword,
    NewPassword,
    Health,
    ReplaceItem,
    Quit,
}

pub struct Dialog {
    pub screen: Screen,
    pub inputs: [Password; 2],
    /// A field, then the box to tick, then a button
    pub focus: usize,
    /// How many lines down. None to show what is selected
    pub scroll: Option<usize>,
    /// The first line that was shown last
    pub shown_from: Cell<usize>,
    /// Said at the field
    pub problem: Option<String>,
    pub stop: Option<Text>,
    /// What came of a button
    pub said: Option<String>,
    /// It can't be left just now
    pub is_busy: bool,
    pub keeps_copies: bool,
    pub selected: usize,
    /// What was typed a step before
    checked: Password,
    /// The key that opened it, until another is pressed
    opened_by: Option<KeyCode>,
}

impl Dialog {
    fn new(screen: Screen) -> Self {
        Self {
            screen, inputs: Default::default(), focus: 0, scroll: None, shown_from: Cell::new(0), problem: None, stop: None, said: None, is_busy: false, keeps_copies: true, selected: 0,
            checked: Password::default(), opened_by: None,
        }
    }
}

// ---------------------------------------------------------------- Dialogues

pub fn open(app: &mut App, screen: Screen) {
    let mut dialog = Dialog::new(screen);
    dialog.opened_by = app.account.last_key.map(|(code, _)| code);
    app.account.dialog = Some(dialog);
    view::focus_first(app);
}

fn close(app: &mut App) {
    app.account.dialog = None;
}

fn is_open(app: &App, screen: &Screen) -> bool {
    app.account.dialog.as_ref().is_some_and(|dialog| &dialog.screen == screen)
}

/// Say at the field of the open dialogue that what was typed is wrong.
fn say_wrong(app: &mut App, key: &str) {
    if let Some(dialog) = &mut app.account.dialog {
        dialog.problem = Some(say(key));
        dialog.inputs = Default::default();
        dialog.focus = 0;
        dialog.is_busy = false;
    }
}

fn say_stopped(app: &mut App, text: Text) {
    match &mut app.account.dialog {
        Some(dialog) => {
            dialog.stop = Some(text);
            dialog.is_busy = false;
        }
        None => app.error = Some(text.title),
    }
}

/// What the key `u` opens: what runs or has ended, else what is needed.
pub fn open_asked(app: &mut App) {
    if app.account.moving.is_some() {
        return open(app, Screen::Move);
    }
    if app.account.joining.is_some() {
        return open(app, Screen::Password);
    }
    if app.account.told.take().is_some() {
        return;
    }
    match app.account.need {
        Need::Upgrade { never_synced: true, .. } => open(app, Screen::NeverSynced),
        Need::Upgrade { .. } => open(app, Screen::Upgrade),
        Need::Unfinished { purpose, may_be_done } => open(app, Screen::CarryOn { purpose, may_be_done }),
        Need::Password { trouble, .. } => {
            open(app, Screen::Password);
            if let (Some(dialog), Some(reason)) = (&mut app.account.dialog, trouble) {
                dialog.stop = Some(texts::stop_text(reason));
            }
        }
        Need::Emptied { .. } => open(app, Screen::Upload),
        Need::Nothing | Need::Behind { .. } | Need::OldServer => {
            app.account.is_stop_dismissed = true;
            if matches!(app.state, AppState::NoteList) {
                let previous = Box::new(std::mem::replace(&mut app.state, AppState::Quit));
                app.state = AppState::Settings { previous };
                app.selected_setting = 0;
                app.settings_scroll = Default::default();
            }
        }
    }
}

// ---------------------------------------------------------------- What is known

/// As the vault has been unlocked, or connected to a server: the first sync finds out what the account is.
pub fn expect_look(app: &mut App, is_unlock: bool) {
    app.account.is_look_due = true;
    app.account.is_check_due = is_unlock;
    app.account.is_password_tried = false;
    read_facts(app);
}

/// For a sync that is about to start: whether it looks at the account first, and how.
pub fn look_first(app: &App) -> Option<LookFirst> {
    let account = &app.account;
    (account.is_look_due || account.need != Need::Nothing).then(|| LookFirst {
        // It has been tried on the key that the account has
        password: app.unlock_password.clone().filter(|_| !(account.is_password_tried && matches!(account.need, Need::Password { trouble: None, .. }))),
        is_unlock: account.is_check_due,
        holds_sync: account.need.holds_sync(),
    })
}

pub struct LookFirst {
    pub password: Option<Password>,
    pub is_unlock: bool,
    /// What was asked for before holds the sync. So it does if nobody can say whether that still stands
    pub holds_sync: bool,
}

/// Take in what a look has found. `before`: the move that this device had under way, and what it left behind.
fn take_look(app: &mut App, mut looked: Looked, before: Option<(MovePurpose, usize)>) {
    let Some(mut need) = looked.need.take() else {
        // Nobody could be asked, and a move of its own can be stored
        if app.account.need == Need::Nothing {
            app.account.need = stored_need(app, true);
        }
        return;
    };
    let is_in = matches!(looked.joined, Some(JoinResult::Joined { .. } | JoinResult::Stopped { is_in_now: true, .. }));
    app.account.is_look_due = false;
    app.account.is_check_due = false;
    app.account.is_password_tried = true;
    app.account.can_replace_key = looked.can_replace_key || is_in;
    if !need.holds_sync() && app.account.stopped.is_some_and(|reason| ASKS.contains(&reason) && reason != StopReason::UpdateRequired) {
        app.account.stopped = None;
    }
    // What today's sync brings meanwhile proves nothing
    let was_new_here = matches!(app.account.need, Need::Upgrade { never_synced: true, .. });
    if let Need::Upgrade { never_synced, .. } = &mut need {
        *never_synced |= was_new_here;
    }
    // It stays the second one that is asked for. This look had none to try
    if let (Need::Password { is_another: true, .. }, Need::Password { is_another, trouble: None, .. }) = (&app.account.need, &mut need) {
        *is_another = true;
    }
    app.account.need = need;
    read_facts(app);
    // The program was closed as the server switched, or nobody knew whether it had, and this device has just followed
    if let (Some((purpose, left_behind)), Some(PasswordFor::Own), true) = (before, looked.why, is_in) {
        let password_differs = matches!(looked.joined, Some(JoinResult::Joined { has_other_password: true, .. }));
        say_done(app, purpose, MoveView::Done { left_behind, may_hold_old_copies: false, password_differs });
    }
    // A button fewer, and the focus would be on none
    if view::build(app).zip(app.account.dialog.as_ref()).is_some_and(|(view, dialog)| dialog.focus >= view.places()) {
        view::focus_first(app);
    }
    go_on_after_unlock(app);
}

/// A move is done after all, as a sync has found.
fn say_done(app: &mut App, purpose: MovePurpose, done: MoveView) {
    let is_open = is_open(app, &Screen::Move);
    match &mut app.account.moving {
        None => app.account.moving = Some(Moving::ended(purpose, done)),
        Some(moving) => match moving.view {
            // That it had switched can be the answer to somebody who wanted to give it up, and they are to read that first
            MoveView::Stopped { known: Some(Known::Done), .. } if is_open => moving.came_to = Some(done),
            MoveView::Stopped { known: Some(Known::MayBeDone | Known::Done), .. } => show(app, done),
            _ => {}
        },
    }
}

/// Close what the person has read of a move, or say what came of it since.
fn end_reading(app: &mut App) {
    match app.account.moving.as_mut().and_then(|moving| moving.came_to.take()) {
        Some(done) => show(app, done),
        None => {
            app.account.moving = None;
            close(app);
        }
    }
}

fn stored_need(app: &App, is_offline: bool) -> Need {
    app.db.as_ref().and_then(|db| unfinished(db.connection(), is_offline).ok().flatten()).unwrap_or_default()
}

/// What this device had begun goes on by itself, unless the person had stopped it.
fn go_on_after_unlock(app: &mut App) {
    let Need::Unfinished { purpose, .. } = app.account.need else { return };
    if app.account.is_command || app.account.job.is_some() || app.account.moving.is_some() || app.is_editing() || has_answered(app, Answer::MoveStopped) {
        return;
    }
    if let Some(password) = app.unlock_password.clone() {
        begin_move(app, purpose, password, false, false);
    }
}

/// Take in what a sync has found of the account. What it did is then told as any sync's.
pub fn take_synced(app: &mut App, synced: Synced) -> Result<SyncReport> {
    let Synced { looked, before, report } = synced;
    let has_looked = looked.is_some();
    if app.account.job.is_none() {
        app.account.joining = None;
    }
    let stop = looked.as_ref().and_then(|looked| looked.stop);
    if let Some(looked) = looked {
        if let Some(error) = &looked.error {
            app.debug_log(&format!("[Account] The look ended early: {error:#}"));
        }
        take_look(app, looked, before);
    }
    let Some(report) = report else {
        if let Some(why) = cards::why_held(app) {
            return Err(SyncHeld(why).into());
        }
        // It was given a key, or was about to be, and that didn't get to its end
        let stop = stop.unwrap_or(StopReason::Locked.into());
        see_sync(app, Some(stop.reason), has_looked);
        return Err(sealed::error_for(stop, None));
    };
    let stopped = match &report {
        Ok(report) => {
            see_outcome(app, &report.outcome);
            report.outcome.stopped
        }
        Err(error) => error.downcast_ref::<SyncStopped>().map(|stop| stop.reason),
    };
    see_sync(app, stopped, has_looked);
    report
}

/// How a sync ended. `has_looked`: the account was looked at before it.
fn see_sync(app: &mut App, stopped: Option<StopReason>, has_looked: bool) {
    let is_new = stopped.is_some() && app.account.stopped != stopped;
    app.account.stopped = stopped.filter(|reason| !is_passing(*reason));
    if is_new {
        app.account.is_stop_dismissed = false;
    }
    // It says something else once that is known, such as that another device has upgraded
    if is_new && !has_looked && stopped.is_some_and(|reason| ASKS.contains(&reason)) {
        app.account.is_look_due = true;
        app.sync_requested = Some(app.sync_requested.unwrap_or(false));
    }
    read_facts(app);
}

/// Note what a sync says only once.
fn see_outcome(app: &mut App, outcome: &SyncOutcome) {
    let facts = &mut app.account.facts;
    facts.lost.extend(outcome.lost_notes.iter().cloned());
    if let Some(lacking) = &outcome.lacking_files {
        facts.lacking = lacking.clone();
    }
}

/// Read again what is stored about the account. What can't be read stays as it was.
pub fn read_facts(app: &mut App) {
    if let Err(error) = health::read_facts(app) {
        app.debug_log(&format!("[Account] What is stored can't be read: {error:#}"));
    }
}

fn has_answered(app: &App, answer: Answer) -> bool {
    let Some(db) = &app.db else { return false };
    let Ok(Some(user_id)) = SealedSyncRepository::new(db.connection()).user_id() else { return false };
    crate::repository::account_answers::AccountAnswers::new(db.connection()).has(&user_id, answer).unwrap_or(false)
}

/// Store an answer. If that fails it's told as an error, and the question stays.
fn remember(app: &mut App, answer: Answer, is_so: bool) -> bool {
    let link = SyncLink::default();
    let stored = (|| {
        let (db, key) = (app.db.as_ref().context("The vault is locked")?, app.key.as_ref().context("The vault is locked")?);
        let user_id = SealedSyncRepository::new(db.connection()).user_id()?;
        let account = AccountVault::connected(db.connection(), key, &link)?.context("Syncing is off")?;
        sealed_account::answer(&account, user_id.as_deref(), answer, is_so)
    })();
    if let Err(error) = &stored {
        app.debug_log(&format!("[Account] An answer can't be stored: {error:#}"));
        say_stopped(app, texts::move_stop_text(stop_of(error)));
    }
    stored.is_ok()
}

// ---------------------------------------------------------------- Work

/// Whether something runs that a sync would be in the way of, or that one would change the answer to.
pub fn holds_syncs(app: &App) -> bool {
    app.account.job.is_some() || app.account.moving.as_ref().is_some_and(|moving| moving.is_done && !moving.view.is_end())
}

/// Whether quitting now would stop something halfway.
fn is_halfway(app: &App) -> bool {
    app.account.joining.is_some() || app.account.moving.as_ref().is_some_and(|moving| moving.view.is_under_way())
}

/// Ask before the program ends in the middle of something. False if it may end, as it may if it's told
/// to once more while it asks.
pub fn asks_before_quitting(app: &mut App) -> bool {
    if app.account.may_quit || is_open(app, &Screen::Quit) || !is_halfway(app) {
        return false;
    }
    open(app, Screen::Quit);
    true
}

/// Give what runs a moment to end as the program does. What it stored goes on at the next unlock.
pub fn wait_at_the_end(app: &mut App, patience: Duration) {
    if let Some(job) = &mut app.account.job {
        job.stop();
        job.wait(patience);
    }
}

fn start(app: &mut App, task: Task) -> Result<()> {
    let key = app.key.context("The vault is locked")?;
    let file_password = app.unlock_password.clone().context("The vault is locked")?;
    let link = SyncLink::of(app, app.sync_in_background);
    let place = Place { db_path: app.db_path.clone(), file_password, key: Zeroizing::new(key), link, debug_log: app.debug_log.clone() };
    app.account.job = Some(Job::start(place, task, app.sync_in_background)?);
    Ok(())
}

/// Deal with what has come of the work. Call it now and then. Returns whether the screen changes.
pub fn poll(app: &mut App) -> bool {
    let Some(news) = app.account.job.as_ref().map(Job::news) else { return false };
    let is_any = !news.is_empty();
    for one in news {
        match one {
            News::Page(stored, left) => see_page(app, stored, left),
            News::Move(event) => see_event(app, event),
            News::Ended(end) => {
                app.account.job = None;
                see_end(app, *end);
            }
        }
    }
    is_any
}

pub(super) fn see_page(app: &mut App, stored: usize, left: u64) {
    if app.account.joining.is_none() {
        // The password was right. Whether it's another than this vault's is known from now on
        read_facts(app);
    }
    let joining = app.account.joining.get_or_insert_default();
    joining.read += stored as u64;
    joining.left = left;
}

fn see_event(app: &mut App, event: MoveEvent) {
    let Some(moving) = &mut app.account.moving else { return };
    match (&mut moving.view, event) {
        (MoveView::Running { progress, waiting, .. }, MoveEvent::Progress(now)) => {
            *progress = Some(now);
            *waiting = None;
        }
        (MoveView::Running { joining, waiting, .. }, MoveEvent::Joining { items, left }) => {
            joining.read += items as u64;
            joining.left = left;
            *waiting = None;
        }
        (MoveView::Running { waiting, .. } | MoveView::GivingUp { waiting, .. }, MoveEvent::Waiting(time)) => *waiting = Some(Waiting::Seconds(time.as_secs().max(1))),
        (MoveView::Running { waiting, .. } | MoveView::GivingUp { waiting, .. }, MoveEvent::Resumed) => *waiting = Some(Waiting::Retrying),
        _ => {}
    }
}

fn see_end(app: &mut App, End { what, is_vaults }: End) {
    if matches!(&what, Ended::Failed(error) if auth::lock_if_password_changed(app, error)) {
        return;
    }
    if is_open(app, &Screen::Quit) {
        close(app);
    }
    // Whatever the answer, pages can have been stored, or copies made that no list shows
    if app.is_unlocked() {
        absorb_sync_changes(app);
        if let Err(error) = notes::load_current_view(app) {
            app.debug_log(&format!("[Account] Could not reload the notes: {error:#}"));
        }
        app.refresh_conflict_cache();
        saved_searches::reload(app);
        read_facts(app);
    }
    match what {
        Ended::Joined(result) => end_joining(app, result, false),
        Ended::Own(answer) => end_own(app, answer),
        Ended::NotTheVaults => match &app.account.moving {
            Some(_) => ask_password(app, false, true),
            None => say_wrong(app, "join.wrong_here"),
        },
        Ended::NoteIsOpen => show(app, MoveView::NoteIsOpen),
        Ended::Moved(outcome) => settle(app, outcome, is_vaults),
        Ended::GaveUp(result) => end_giving_up(app, result),
        Ended::NothingToGiveUp => {
            app.account.moving = None;
            close(app);
            look_again(app);
        }
        Ended::Fetched(found) => health::see_fetched(app, found),
        Ended::Failed(error) => {
            app.debug_log(&format!("[Account] Failed: {error:#}"));
            match &app.account.moving {
                Some(moving) if moving.view.is_under_way() => end_stopped(app, stop_of(&error), None, false),
                _ => say_ended(app, texts::move_stop_text(stop_of(&error))),
            }
        }
    }
}

/// Have the account looked at, and sync, as soon as nothing stands in the way.
fn look_again(app: &mut App) {
    app.account.is_look_due = true;
    app.sync_requested = Some(app.sync_requested.unwrap_or(false));
}

// ---------------------------------------------------------------- Joining

fn begin_joining(app: &mut App, task: Task) {
    if app.account.job.is_some() {
        return say_stopped(app, texts::stop_text(StopReason::AlreadySyncing));
    }
    if let Some(dialog) = &mut app.account.dialog {
        dialog.is_busy = true;
        dialog.problem = None;
        dialog.stop = None;
    }
    if let Err(error) = start(app, task) {
        say_stopped(app, texts::move_stop_text(stop_of(&error)));
    }
}

fn is_dialog_of_a_joining(app: &App) -> bool {
    app.account.dialog.as_ref().is_some_and(|dialog| matches!(dialog.screen, Screen::Password | Screen::UseOwn { .. } | Screen::Upload))
}

/// Say what ended something in the dialogue that had begun it. One about a password can be hidden by now,
/// and another one be open.
fn say_ended(app: &mut App, text: Text) {
    app.account.joining = None;
    let is_waited_for = app.account.dialog.as_ref().is_some_and(|dialog| dialog.is_busy);
    if is_waited_for || is_dialog_of_a_joining(app) { say_stopped(app, text) } else { app.account.told = Some(text.title) }
}

/// Its dialogue says how it ended. If that is closed, the card does.
fn end_joining(app: &mut App, result: JoinResult, is_own: bool) {
    app.account.joining = None;
    let is_shown = is_dialog_of_a_joining(app);
    let why = match app.account.need {
        Need::Password { why, .. } => why,
        _ => PasswordFor::Replaced,
    };
    let need = app.db.as_ref().and_then(|db| need_after(db.connection(), why, &result, true));
    let over = match &result {
        JoinResult::Joined { .. } if is_own => Some("password.fixed"),
        JoinResult::Joined { has_other_password: true, .. } => Some("join.done_differs"),
        JoinResult::Joined { .. } => Some("join.done"),
        JoinResult::Stopped { is_in_now: true, .. } => Some("join.goes_on"),
        _ => None,
    };
    if let Some(need) = need {
        let was_emptied = matches!(app.account.need, Need::Emptied { .. });
        // Nothing was done if it's another sync that runs, or the server couldn't be asked
        let is_unchanged = matches!(result, JoinResult::SyncIsRunning) || was_emptied && matches!(result, JoinResult::Stopped { is_in: false, is_in_now: false, .. });
        if !is_unchanged {
            app.account.need = need;
        }
    }
    if let Some(key) = over {
        app.account.stopped = None;
        app.account.can_replace_key = true;
        if is_shown {
            close(app);
        }
        // Not in the status bar, where the next sync speaks
        app.account.told = Some(say(key));
        if let Some(db) = &app.db {
            // Whoever typed another password needn't be told that there is one
            let _ = SealedSyncRepository::new(db.connection()).take_password_elsewhere();
        }
    } else if is_shown {
        match result {
            JoinResult::WrongPassword { .. } => {
                to_password_screen(app);
                say_wrong(app, "join.wrong");
            }
            JoinResult::NeedsPassword { .. } => {
                to_password_screen(app);
                ask_once_more(app);
            }
            JoinResult::SyncIsRunning => say_stopped(app, texts::stop_text(StopReason::AlreadySyncing)),
            JoinResult::Stopped { stop, .. } => say_stopped(app, texts::stop_text(stop.reason)),
            JoinResult::Joined { .. } => {}
        }
    }
    look_again(app);
}

/// The password was right, and the key is another by now: the question itself says so.
fn ask_once_more(app: &mut App) {
    if let Some(dialog) = &mut app.account.dialog {
        dialog.is_busy = false;
        dialog.inputs = Default::default();
    }
}

/// After an upload that found a key of another device's, its password is what is asked for.
fn to_password_screen(app: &mut App) {
    if is_open(app, &Screen::Upload) {
        open(app, Screen::Password);
    }
}

fn end_own(app: &mut App, answer: OwnAnswer) {
    match answer {
        OwnAnswer::Done(result) => {
            let is_own = app.account.dialog.as_ref().is_some_and(|dialog| matches!(dialog.screen, Screen::UseOwn { .. }));
            end_joining(app, result, is_own);
        }
        OwnAnswer::WrongPassword => {
            app.account.joining = None;
            if is_dialog_of_a_joining(app) {
                say_wrong(app, "join.wrong_here");
            } else {
                // It was this vault's as it began, so this device is in, and only that is left
                app.account.told = Some(say("password.differs_title"));
            }
            look_again(app);
        }
        OwnAnswer::Stopped { stop, error } => {
            app.debug_log(&format!("[Account] Stopped: {error:#}"));
            say_ended(app, texts::stop_text(stop.reason));
            look_again(app);
        }
    }
}

// ---------------------------------------------------------------- Moving

impl Moving {
    fn new(purpose: MovePurpose, password: Password, has_new_password: bool) -> Self {
        Self {
            purpose, view: MoveView::running(), password, is_account: false, shown: None, agreed: Vec::new(), left_behind: 0, is_done: false, has_new_password,
            came_to: None,
        }
    }

    fn ended(purpose: MovePurpose, view: MoveView) -> Self {
        Self { view, ..Self::new(purpose, Password::default(), false) }
    }

    /// It came to nothing, and nobody may go back to the old password in good faith
    pub fn says_password_changed(&self) -> bool {
        self.has_new_password && !self.view.is_under_way() && !matches!(self.view, MoveView::Done { .. })
    }
}

/// Begin, or go on with what is stored, with this vault's own password.
fn begin_move(app: &mut App, purpose: MovePurpose, password: Password, take_over: bool, has_new_password: bool) {
    if app.account.job.is_some() {
        return say_stopped(app, texts::stop_text(StopReason::AlreadySyncing));
    }
    app.account.moving = Some(Moving::new(purpose, password, has_new_password));
    if is_dialog_of_a_move(app) {
        open(app, Screen::Move);
    }
    if app.is_editing() {
        return show(app, MoveView::NoteIsOpen);
    }
    // One that is stored as stopped wouldn't go on by itself after the program was closed in it
    remember(app, Answer::MoveStopped, false);
    step(app, take_over, false);
}

fn is_dialog_of_a_move(app: &App) -> bool {
    use Screen::{CarryOn, ChoosePassword, Move, NewPassword, Replace, Upgrade};
    app.account.dialog.as_ref().is_some_and(|dialog| matches!(dialog.screen, Upgrade | CarryOn { .. } | Move | Replace | ChoosePassword | NewPassword))
}

/// The next step of the move that there is, with what was answered so far.
fn step(app: &mut App, take_over: bool, copy_notes: bool) {
    let Some(moving) = &app.account.moving else { return };
    let task = Task::Move {
        purpose: moving.purpose, password: moving.password.clone(), is_account: moving.is_account, take_over, agreed: moving.agreed.clone(), copy_notes,
    };
    show(app, MoveView::running());
    if let Err(error) = start(app, task) {
        end_stopped(app, stop_of(&error), None, false);
    }
}

/// Show another state of the move. What was typed for one step isn't for the next.
fn show(app: &mut App, view: MoveView) {
    let Some(moving) = &mut app.account.moving else { return };
    let is_other = std::mem::discriminant(&moving.view) != std::mem::discriminant(&view);
    moving.view = view;
    if is_other && is_open(app, &Screen::Move) {
        let opened_by = app.account.dialog.as_ref().and_then(|dialog| dialog.opened_by);
        open(app, Screen::Move);
        if let Some(dialog) = &mut app.account.dialog {
            dialog.opened_by = opened_by;
        }
    }
}

fn ask_password(app: &mut App, is_account: bool, was_wrong: bool) {
    show(app, MoveView::Password { is_account, was_wrong });
    if let Some(dialog) = app.account.dialog.as_mut().filter(|dialog| dialog.screen == Screen::Move) {
        dialog.inputs = Default::default();
    }
}

/// The first one was this vault's, which is no mistake of the person's. Typed where the account's is asked
/// for, it is.
fn ask_account_password(app: &mut App, was_refused: bool, is_vaults: bool) {
    let was_asked = app.account.moving.as_ref().is_some_and(|moving| moving.is_account);
    ask_password(app, true, if is_vaults { was_asked } else { was_refused });
}

/// The move is over for now, whatever it ended with.
fn end_move(app: &mut App, view: MoveView) {
    if let Some(moving) = &mut app.account.moving {
        moving.password = Password::default();
    }
    show(app, view);
    // What is known without the server, or what was needed before would be offered until that has answered
    app.account.need = stored_need(app, false);
    look_again(app);
}

/// What was there before is over by then, and nothing of it is kept
fn is_over(reason: MoveStop) -> bool {
    matches!(reason, MoveStop::AlreadyMoved | MoveStop::Sync(StopReason::NeedsKey | StopReason::ServerEmpty))
}

/// Of a server that is behind nobody knows what it will have
fn is_unknown(reason: MoveStop) -> bool {
    matches!(reason, MoveStop::Sync(StopReason::LowerGeneration | StopReason::OldServer))
}

fn end_stopped(app: &mut App, reason: MoveStop, copy_bytes: Option<u64>, may_be_done: bool) {
    let was_giving_up = matches!(app.account.moving.as_ref().map(|moving| &moving.view), Some(MoveView::GivingUp { .. }));
    let is_done = app.account.moving.as_ref().is_some_and(|moving| moving.is_done);
    // That it is stopped is the person's word too
    let goes_on = matches!(reason, MoveStop::Sync(reason) if is_over_soon(reason) || reason == StopReason::AlreadySyncing);
    if !is_done && !goes_on {
        remember(app, Answer::MoveStopped, true);
    }
    let record = app.db.as_ref().and_then(|db| {
        let sealed = SealedSyncRepository::new(db.connection());
        sealed.move_record(&sealed.user_id().ok()??).ok()?
    }).filter(|record| record.purpose != KeyPurpose::First);
    let known = if is_done {
        Some(Known::Done)
    } else if is_over(reason) {
        None
    } else if may_be_done || record.as_ref().is_some_and(|record| record.is_commit_sent) {
        Some(Known::MayBeDone)
    } else if was_giving_up {
        Some(Known::NotGivenUp)
    } else {
        (record.is_some() && !is_unknown(reason)).then_some(Known::Kept)
    };
    end_move(app, MoveView::Stopped { reason, known, copy_bytes });
}

fn settle(app: &mut App, MoveOutcome { result, .. }: MoveOutcome, is_vaults: bool) {
    match result {
        MoveResult::Done { join, left_behind, may_hold_old_copies } => {
            let Some(moving) = &mut app.account.moving else { return };
            moving.is_done = true;
            moving.left_behind = moving.left_behind.max(left_behind);
            let done = |password_differs| MoveView::Done { left_behind: left_behind.max(moving.left_behind), may_hold_old_copies, password_differs };
            match join {
                JoinResult::Joined { has_other_password, .. } => {
                    let view = done(has_other_password);
                    end_move(app, view);
                }
                // It has the key, so the next sync goes on with what is left
                JoinResult::Stopped { is_in_now: true, .. } => {
                    let view = done(false);
                    end_move(app, view);
                }
                JoinResult::NeedsPassword { .. } => ask_password(app, false, false),
                JoinResult::WrongPassword { .. } => ask_account_password(app, true, is_vaults),
                JoinResult::SyncIsRunning => end_stopped(app, StopReason::AlreadySyncing.into(), None, false),
                JoinResult::Stopped { stop, .. } => end_stopped(app, stop.reason.into(), None, false),
            }
        }
        MoveResult::NeedsAgreement(items) => {
            let Some(moving) = &mut app.account.moving else { return };
            let fresh = moving.shown.as_ref().map(|shown| {
                let before: HashSet<Agreed> = shown.iter().map(LeftItem::agreed).collect();
                items.iter().filter(|item| !before.contains(&item.agreed())).map(|item| item.name.clone()).collect()
            });
            moving.shown = Some(items.clone());
            show(app, MoveView::Agree { items, fresh });
        }
        MoveResult::NeedsPassword => ask_account_password(app, false, is_vaults),
        MoveResult::WrongPassword => ask_account_password(app, true, is_vaults),
        MoveResult::InProgress(mover) => {
            let is_idle = mover.last_activity.is_some_and(|last| Utc::now() - last >= IDLE);
            let view = MoveView::Elsewhere {
                // One that is no longer on the account doesn't finish it
                can_take_over: mover.device.is_none() || is_idle, device: texts::device_name(mover.device.as_deref()), last_activity: mover.last_activity,
            };
            remember(app, Answer::MoveStopped, true);
            end_move(app, view);
        }
        MoveResult::TakenOver(mover) => {
            remember(app, Answer::MoveStopped, true);
            end_move(app, MoveView::Lost { device: texts::device_name(mover.device.as_deref()) });
        }
        MoveResult::UpdateApp => end_stopped(app, StopReason::UpdateRequired.into(), None, false),
        MoveResult::SwitchedOff => end_stopped(app, StopReason::SwitchedOff.into(), None, false),
        MoveResult::OverQuota { copy_bytes } => end_stopped(app, StopReason::OverQuota.into(), Some(copy_bytes), false),
        MoveResult::SyncIsRunning => end_stopped(app, StopReason::AlreadySyncing.into(), None, false),
        MoveResult::Stopped { reason, error, may_be_done, .. } => {
            if let Some(error) = error {
                app.debug_log(&format!("[Account] The move stopped: {error:#}"));
            }
            end_stopped(app, reason, None, may_be_done);
        }
    }
}

/// Nothing is lost by it: what was prepared is kept.
fn stop_moving(app: &mut App) {
    match app.account.moving.as_mut().map(|moving| &mut moving.view) {
        Some(MoveView::Running { is_stopping, .. } | MoveView::GivingUp { is_stopping, .. }) => {
            *is_stopping = true;
            if let Some(job) = &mut app.account.job {
                job.stop();
            }
        }
        // It waits for an answer, so there is nothing to stop but that
        Some(_) => end_stopped(app, StopReason::Locked.into(), None, false),
        None => {}
    }
}

fn give_up(app: &mut App, purpose: MovePurpose) {
    if app.account.job.is_some() {
        return say_stopped(app, texts::stop_text(StopReason::AlreadySyncing));
    }
    app.account.moving = Some(Moving::ended(purpose, MoveView::GivingUp { waiting: None, is_stopping: false }));
    open(app, Screen::Move);
    // Until it is over, it isn't to go on by itself
    if !remember(app, Answer::MoveStopped, true) {
        app.account.moving = None;
        return;
    }
    if let Err(error) = start(app, Task::GiveUp) {
        end_stopped(app, stop_of(&error), None, false);
    }
}

fn end_giving_up(app: &mut App, result: GaveUp) {
    if matches!(result, GaveUp::Done | GaveUp::Committed) {
        remember(app, Answer::MoveStopped, false);
    }
    match result {
        GaveUp::Done => end_move(app, MoveView::GaveUp),
        GaveUp::Committed => {
            if let Some(moving) = &mut app.account.moving {
                moving.is_done = true;
            }
            end_stopped(app, StopReason::NeedsKey.into(), None, false);
        }
        GaveUp::SyncIsRunning => end_stopped(app, StopReason::AlreadySyncing.into(), None, false),
        GaveUp::Stopped { reason, error, .. } => {
            if let Some(error) = error {
                app.debug_log(&format!("[Account] Giving up stopped: {error:#}"));
            }
            end_stopped(app, reason, None, false);
        }
    }
}

impl From<StopReason> for MoveStop {
    fn from(reason: StopReason) -> Self {
        Self::Sync(reason)
    }
}

/// Check a password against this vault. An error is shown, and is no wrong password.
fn is_vaults(app: &mut App, password: &str) -> Option<bool> {
    match auth::verify_password(app, password) {
        Ok(is_right) => Some(is_right),
        Err(error) => {
            app.debug_log(&format!("[Account] The password can't be checked: {error:#}"));
            say_stopped(app, texts::stop_text(StopReason::Failed));
            None
        }
    }
}
