//! What each dialogue shows and asks. `input` carries out what its buttons stand for, and
//! `rendering` draws it, so that a dialogue is described in one place.

use std::collections::HashSet;

use rust_i18n::t;

use super::texts::{device_name, left_text, move_stop_text, say, say_count, size_text};
use super::{health, Dialog, Joining, Known, MoveView, Moving, Screen, Waiting};
use crate::vault::check_new_password;
use crate::sealed_account::{Need, PasswordFor};
use crate::sealed_move::{LeftItem, MovePurpose};
use crate::sealed_replies::ItemRef;
use crate::sealed_sync::run::StopReason;
use crate::ui::app::App;
use crate::ui::helpers::{format_date_short, format_datetime_full};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Plain,
    Quiet,
    Strong,
    Warning,
    Bad,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub tone: Tone,
    pub indent: usize,
    /// It can be selected, as the one with this number
    pub item: Option<usize>,
}

/// What a button, or the way out, does
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deed {
    Close,
    /// The upgrade isn't wanted now
    Later,
    GoAhead,
    Upgrade,
    CarryOn,
    GiveUp,
    Join,
    /// To the other way of settling two passwords, and back
    OtherWay,
    BackToPassword,
    UseOwn,
    KeepPaused,
    Upload,
    StopMove,
    Answer,
    TakeOver,
    Agree,
    /// The end of a move was seen
    EndMove,
    /// It was seen, and what is needed now comes next
    GoOn,
    CheckPassword,
    NewPassword,
    KeepPassword,
    ReplaceKey,
    FetchAgain,
    AskToReplace,
    ReplaceCopy,
    BackToHealth,
    Quit,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub title: String,
    pub tone: Tone,
    pub rows: Vec<Row>,
    /// What came of a button, or what kept it from that. It stays in sight
    pub notice: Vec<Row>,
    /// What is wrong with what was typed
    pub problem: Option<String>,
    /// What is typed in each, hidden
    pub fields: Vec<String>,
    /// Something to tick, and whether it is
    pub tick: Option<(String, bool)>,
    pub buttons: Vec<(String, Deed)>,
    /// The button that Enter in a field stands for
    pub main: usize,
    /// The one that has the focus at first if nothing is to type. The safe one
    pub first: usize,
    /// What Esc does. Nothing while something is done that can't be stopped
    pub escape: Option<Deed>,
}

impl View {
    fn titled(title: String) -> Self {
        Self { title, ..Self::default() }
    }

    fn row(mut self, text: impl Into<String>, tone: Tone) -> Self {
        self.add(text, tone);
        self
    }

    fn text(self, key: &str) -> Self {
        self.row(say(key), Tone::Plain)
    }

    /// A paragraph, with room above it
    fn add(&mut self, text: impl Into<String>, tone: Tone) {
        if !self.rows.is_empty() {
            self.rows.push(Row::default());
        }
        self.rows.push(Row { text: text.into(), tone, ..Row::default() });
    }

    /// Another line of the same paragraph
    fn go_on(&mut self, text: impl Into<String>, tone: Tone) {
        self.rows.push(Row { text: text.into(), tone, ..Row::default() });
    }

    fn field(mut self, key: &str) -> Self {
        self.fields.push(say(key));
        self
    }

    fn buttons<const N: usize>(mut self, buttons: [(&str, Deed); N]) -> Self {
        self.buttons = buttons.map(|(key, deed)| (say(key), deed)).into();
        self
    }

    fn escape(mut self, deed: Deed) -> Self {
        self.escape = Some(deed);
        self
    }

    pub fn places(&self) -> usize {
        self.fields.len() + usize::from(self.tick.is_some()) + self.buttons.len()
    }

    pub fn place(&self, focus: usize) -> Place {
        let ticks = usize::from(self.tick.is_some());
        match focus {
            at if at < self.fields.len() => Place::Field(at),
            at if at < self.fields.len() + ticks => Place::Tick,
            at if at < self.places() => Place::Button(at - self.fields.len() - ticks),
            _ => Place::Nothing,
        }
    }

    fn first_place(&self) -> usize {
        match self.fields.is_empty() {
            true => usize::from(self.tick.is_some()) + self.first,
            false => 0,
        }
    }

    pub fn items(&self) -> usize {
        self.rows.iter().filter_map(|row| row.item).max().map_or(0, |last| last + 1)
    }
}

/// What has the focus
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Field(usize),
    Tick,
    Button(usize),
    Nothing,
}

/// Put the focus where a dialogue begins: what is typed, or the safe button.
pub(super) fn focus_first(app: &mut App) {
    let first = build(app).map_or(0, |view| view.first_place());
    if let Some(dialog) = &mut app.account.dialog {
        dialog.focus = first;
    }
}

/// The open dialogue, or None
pub fn build(app: &App) -> Option<View> {
    let dialog = app.account.dialog.as_ref()?;
    let mut view = match &dialog.screen {
        Screen::NeverSynced => View { tone: Tone::Warning, first: 1, ..View::titled(say("upgrade.title")) }
            .row(say("upgrade.never_synced"), Tone::Strong)
            .buttons([("upgrade.go_ahead", Deed::GoAhead), ("upgrade.stop_here", Deed::Later)])
            .escape(Deed::Later),
        Screen::Upgrade => upgrade(app),
        Screen::CarryOn { purpose, may_be_done } => carry_on(app, *purpose, *may_be_done),
        Screen::Move => {
            let now = app.account.moving.as_ref()?;
            View { problem: wrong_before(&now.view), ..moving(app, now, dialog) }
        }
        Screen::Password => password(app),
        Screen::UseOwn { is_in } => match app.account.joining {
            Some(joining) => getting(joining),
            None => View { main: 1, ..View::titled(say("join.use_own")) }
                .text("join.use_own_hint")
                .field("join.device_password")
                .buttons([if *is_in { ("later", Deed::Close) } else { ("later", Deed::BackToPassword) }, ("join.use_own", Deed::UseOwn)])
                .escape(Deed::Close),
        },
        Screen::Upload => match app.account.joining {
            Some(joining) => getting(joining),
            None => View { main: 1, ..View::titled(say("emptied.title")) }
                .text("emptied.body")
                .row(say("safe"), Tone::Quiet)
                .row(say("emptied.password"), Tone::Plain)
                .field("notes_password")
                .buttons([("emptied.keep_paused", Deed::KeepPaused), ("emptied.upload", Deed::Upload)])
                .escape(Deed::Close),
        },
        Screen::Replace => replace(app),
        Screen::ChoosePassword => View::titled(say("replace.title"))
            .row(say("replace.choose"), Tone::Strong)
            .row(format!("{}: {}", say("replace.change"), say("replace.change_hint")), Tone::Plain)
            .row(format!("{}: {}", say("replace.keep"), say("replace.keep_hint")), Tone::Plain)
            .buttons([("replace.change", Deed::NewPassword), ("replace.keep", Deed::KeepPassword)])
            .escape(Deed::Close),
        Screen::NewPassword => new_password(app),
        Screen::Health => health::view(app, dialog),
        Screen::ReplaceItem => View { tone: Tone::Warning, ..View::titled(say("health.replace_title")) }
            .row(health::name_of_selected(app).unwrap_or_default(), Tone::Strong)
            .text("health.replace_message")
            .buttons([("later", Deed::BackToHealth), ("health.replace", Deed::ReplaceCopy)])
            .escape(Deed::BackToHealth),
        Screen::Quit => {
            // What is being given up doesn't go on by itself
            let is_given_up = app.account.moving.as_ref().is_some_and(|moving| matches!(moving.view, MoveView::GivingUp { .. }));
            View { tone: Tone::Warning, ..View::titled(say("quit.title")) }
                .text(if is_given_up { "move.not_given_up" } else { "quit.body" })
                .buttons([("quit.stay", Deed::Close), ("quit.go", Deed::Quit)])
                .escape(Deed::Close)
        }
    };
    view.problem = dialog.problem.clone().or(view.problem);
    if let Some(stop) = &dialog.stop {
        view.notice.push(Row { text: stop.title.clone(), tone: Tone::Bad, ..Row::default() });
        view.notice.push(Row { text: stop.body.clone(), ..Row::default() });
    }
    view.notice.extend(dialog.said.iter().map(|text| Row { text: text.clone(), tone: Tone::Strong, ..Row::default() }));
    if dialog.is_busy && app.account.joining.is_none() {
        let key = match dialog.screen {
            Screen::UseOwn { is_in: true } => "join.giving_own",
            Screen::Upload => "emptied.working",
            Screen::Health => "move.retrying",
            _ => "join.working",
        };
        view.notice.push(Row { text: say(key), tone: Tone::Strong, ..Row::default() });
        // Nobody can take back what is under way
        (view.fields, view.buttons, view.escape) = (Vec::new(), Vec::new(), None);
    }
    Some(view)
}

fn upgrade(app: &App) -> View {
    let mut view = View { main: 1, ..View::titled(say("upgrade.title")) };
    if let Need::Upgrade { begun_by: Some(mover), .. } = &app.account.need {
        view.add(begun(mover.device.as_deref()), Tone::Strong);
    }
    if app.account.stopped == Some(StopReason::UpdateRequired) {
        view.add(say("upgrade.refused"), Tone::Strong);
    }
    view = view.text("upgrade.body").row(say("upgrade.old_version"), Tone::Warning);
    if let Some(count) = count_notes(app) {
        view.add(say_count("replace.amount", count), Tone::Quiet);
    }
    lock_hint(app, view).field("notes_password").buttons([("later", Deed::Later), ("upgrade.start", Deed::Upgrade)]).escape(Deed::Later)
}

pub(super) fn begun(device: Option<&str>) -> String {
    match device_name(device) {
        Some(device) => t!("account_sync.upgrade.begun_on", device = device).to_string(),
        None => say("upgrade.begun"),
    }
}

fn count_notes(app: &App) -> Option<usize> {
    let count = crate::repository::NoteRepository::new(app.db.as_ref()?.connection()).count(false).ok()?;
    usize::try_from(count).ok().filter(|count| *count > 0)
}

/// Title and text of a move of this device's that waits
pub(super) fn unfinished_words(purpose: MovePurpose, may_be_done: bool) -> (String, String) {
    match (may_be_done, purpose) {
        (true, _) => (say("move.uncertain_title"), say("move.uncertain")),
        (_, MovePurpose::Upgrade) => (say("move.unfinished_upgrade"), say("move.unfinished")),
        (_, MovePurpose::ReplaceKey) => (say("move.unfinished_replace"), say("move.unfinished")),
    }
}

/// Nobody presses a key for as long as a move takes, and the vault still locks itself after its time. A
/// command has no such time
fn lock_hint(app: &App, view: View) -> View {
    if app.account.is_command { view } else { view.row(say("move.lock_hint"), Tone::Quiet) }
}

fn carry_on(app: &App, purpose: MovePurpose, may_be_done: bool) -> View {
    let (title, body) = unfinished_words(purpose, may_be_done);
    let mut view = View { main: 2, ..View::titled(title) }.row(body, Tone::Plain);
    if !may_be_done {
        view.add(say("move.give_up_hint"), Tone::Quiet);
    }
    lock_hint(app, view).field("notes_password").buttons([("later", Deed::Close), ("move.give_up", Deed::GiveUp), ("carry_on", Deed::CarryOn)]).escape(Deed::Close)
}

/// A joining whose password was right. It can be hidden
fn getting(joining: Joining) -> View {
    let mut view = View::titled(say("join.getting_title"));
    add_read(&mut view, Some(joining.read), Some(joining.read + joining.left));
    view.text("move.keep_open").buttons([("move.background", Deed::Close)]).escape(Deed::Close)
}

/// How far the reading is, as a bar and in numbers
fn add_read(view: &mut View, read: Option<u64>, of: Option<u64>) {
    const WIDTH: u64 = 30;
    let Some(read) = read else { return view.add(say("move.starting"), Tone::Plain) };
    match of.filter(|of| *of > 0) {
        Some(of) => {
            let read = read.min(of);
            let done = (WIDTH * read / of) as usize;
            view.add(format!("{}{}", "█".repeat(done), "░".repeat(WIDTH as usize - done)), Tone::Strong);
            view.go_on(t!("account_sync.move.read_of", read = read, of = of), Tone::Plain);
        }
        None => view.add(t!("account_sync.move.read", read = read), Tone::Plain),
    }
}

pub(super) fn password_words(why: PasswordFor, is_another: bool) -> String {
    say(match (is_another, why) {
        (true, _) => "join.almost",
        (_, PasswordFor::Upgraded) => "join.upgraded",
        (_, PasswordFor::Replaced) => "join.replaced",
        (_, PasswordFor::Own) => "join.own",
    })
}

fn password(app: &App) -> View {
    if let Some(joining) = app.account.joining {
        return getting(joining);
    }
    let (why, has_own_key, is_another) = match app.account.need {
        Need::Password { why, has_own_key, is_another, .. } => (why, has_own_key, is_another),
        _ => (PasswordFor::Replaced, false, false),
    };
    let mut view = View { main: 1, ..View::titled(say("join.title")) }
        .row(password_words(why, is_another), Tone::Plain)
        .row(say("join.new_password"), Tone::Quiet);
    if has_own_key {
        view.add(say("join.unknown"), Tone::Strong);
        view.go_on(say("join.use_own_hint"), Tone::Quiet);
    }
    view = view.field("notes_password").escape(Deed::Close);
    match has_own_key {
        true => view.buttons([("later", Deed::Close), ("carry_on", Deed::Join), ("join.use_own", Deed::OtherWay)]),
        false => view.buttons([("later", Deed::Close), ("carry_on", Deed::Join)]),
    }
}

fn waiting_text(waiting: Waiting) -> String {
    match waiting {
        Waiting::Seconds(seconds) => t!("account_sync.move.waiting", seconds = seconds).to_string(),
        Waiting::Retrying => say("move.retrying"),
    }
}

pub(super) fn move_title(purpose: MovePurpose) -> String {
    say(match purpose {
        MovePurpose::Upgrade => "move.upgrade_title",
        MovePurpose::ReplaceKey => "move.replace_title",
    })
}

/// The title of a move, as its dialogue and its card show it
pub(super) fn title_of(moving: &Moving) -> String {
    match &moving.view {
        MoveView::Running { .. } | MoveView::GaveUp => move_title(moving.purpose),
        MoveView::GivingUp { .. } => say("move.give_up_title"),
        MoveView::Password { .. } => say("move.password_title"),
        MoveView::Agree { .. } => say("left.title"),
        MoveView::Elsewhere { .. } => say("elsewhere.title"),
        MoveView::Lost { .. } => say("elsewhere.lost_title"),
        MoveView::NoteIsOpen => say("note_open.title"),
        MoveView::Stopped { reason, .. } => move_stop_text(*reason).title,
        MoveView::Done { .. } => say(match moving.purpose {
            MovePurpose::Upgrade => "move.upgrade_done",
            MovePurpose::ReplaceKey => "move.replace_done",
        }),
    }
}

/// What is certain of a move that has ended early, if anything is
fn known_text(known: Known) -> String {
    say(match known {
        Known::Done => "move.switched",
        Known::MayBeDone => "move.may_be_done",
        Known::Kept => "move.stopped",
        Known::NotGivenUp => "move.not_given_up",
    })
}

/// Of a password that a move had taken. It stays so until another is given
fn wrong_before(view: &MoveView) -> Option<String> {
    match view {
        MoveView::Password { is_account, was_wrong: true } => Some(say(if *is_account { "join.wrong" } else { "join.wrong_here" })),
        _ => None,
    }
}

fn moving(app: &App, moving: &Moving, dialog: &Dialog) -> View {
    let end = |view: View| match app.account.need.is_answerable() {
        true => View { first: 1, ..view.buttons([("close", Deed::EndMove), ("carry_on", Deed::GoOn)]).escape(Deed::EndMove) },
        false => view.buttons([("close", Deed::EndMove)]).escape(Deed::EndMove),
    };
    let only_close = |view: View| view.buttons([("close", Deed::EndMove)]).escape(Deed::EndMove);
    let under_way = |view: View, is_stopping: bool| match is_stopping {
        true => view.row(say("move.stopping"), Tone::Strong).buttons([("move.background", Deed::Close)]).escape(Deed::Close),
        false => View { first: 1, ..view.buttons([("move.stop", Deed::StopMove), ("move.background", Deed::Close)]).escape(Deed::Close) },
    };
    let mut view = View::titled(title_of(moving));
    view = match &moving.view {
        MoveView::Running { progress, joining, waiting, is_stopping } => {
            if *joining != Joining::default() {
                // The account has switched, and this device follows
                view.add(say("join.getting_title"), Tone::Strong);
                add_read(&mut view, Some(joining.read), Some(joining.read + joining.left));
            } else {
                add_read(&mut view, progress.as_ref().map(|progress| progress.read), progress.as_ref().and_then(|progress| progress.of));
                if let Some(progress) = progress {
                    view.go_on(t!("account_sync.move.sent", sent = progress.sent), Tone::Plain);
                    view.go_on(t!("account_sync.move.files", files = progress.files), Tone::Plain);
                }
            }
            if let Some(waiting) = waiting {
                view.add(waiting_text(*waiting), Tone::Warning);
            }
            under_way(lock_hint(app, view.text("move.keep_open")).row(say("move.stop_hint"), Tone::Quiet), *is_stopping)
        }
        MoveView::GivingUp { waiting, is_stopping } => {
            view = view.text("move.giving_up");
            if let Some(waiting) = waiting {
                view.add(waiting_text(*waiting), Tone::Warning);
            }
            under_way(view, *is_stopping)
        }
        MoveView::Password { is_account, .. } => View { main: 1, ..view }
            .text(if *is_account { "move.account_password" } else { "move.vault_password" })
            .field("notes_password")
            .buttons([("left.not_now", Deed::StopMove), ("carry_on", Deed::Answer)])
            .escape(Deed::Close),
        MoveView::Agree { items, fresh } => agree(view, moving.purpose, items, fresh.as_ref(), dialog),
        MoveView::Elsewhere { device, last_activity, can_take_over } => {
            view.add(match device {
                Some(device) => t!("account_sync.elsewhere.body", device = device).to_string(),
                None => say("elsewhere.unnamed"),
            }, Tone::Plain);
            if let Some(last) = last_activity {
                view.go_on(t!("account_sync.elsewhere.last_seen", time = format_datetime_full(last)), Tone::Quiet);
            }
            match can_take_over {
                true => View { main: 1, ..view }
                    .text("elsewhere.take_over_hint")
                    .text("elsewhere.password")
                    .field("notes_password")
                    .buttons([("close", Deed::EndMove), ("elsewhere.take_over", Deed::TakeOver)])
                    .escape(Deed::EndMove),
                false => only_close(view.text("elsewhere.wait")),
            }
        }
        MoveView::Lost { device } => {
            let device = device.clone().unwrap_or_else(|| say("elsewhere.another_device"));
            only_close(view.row(t!("account_sync.elsewhere.lost", device = device), Tone::Plain))
        }
        MoveView::NoteIsOpen => end(view.text("note_open.body")),
        MoveView::Stopped { reason, known, copy_bytes } => {
            view.add(move_stop_text(*reason).body, Tone::Plain);
            if let Some(known) = known {
                view.add(known_text(*known), Tone::Plain);
            }
            if let Some(bytes) = copy_bytes {
                view.add(t!("account_sync.move.room_used", size = size_text(*bytes)), Tone::Quiet);
            }
            end(view)
        }
        MoveView::GaveUp => only_close(view.text("move.gave_up")),
        MoveView::Done { left_behind, may_hold_old_copies, password_differs } => {
            let is_upgrade = moving.purpose == MovePurpose::Upgrade;
            view = view.text(if is_upgrade { "move.upgrade_done_body" } else { "move.replace_done_body" });
            if let (false, Some(url)) = (is_upgrade, devices_page(app)) {
                view.add(format!("{}: {url}", say("replace.open_devices")), Tone::Quiet);
            }
            if *password_differs {
                view.add(say("join.done_differs"), Tone::Warning);
            }
            if *left_behind > 0 {
                view.add(say_count("move.left_behind", *left_behind), Tone::Plain);
            }
            if *may_hold_old_copies {
                view.add(say("move.old_copies"), Tone::Quiet);
            }
            only_close(view)
        }
    };
    if moving.says_password_changed() {
        view.add(say("move.password_changed"), Tone::Warning);
    }
    view
}

/// What becomes of what can't be converted, the worst first
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Gone from the server as soon as the key is replaced
    Lost,
    OldOnly,
    Copy,
    Here,
    Gone,
}

const FATES: [Fate; 5] = [Fate::Lost, Fate::OldOnly, Fate::Copy, Fate::Here, Fate::Gone];

fn fate_of(item: &LeftItem, purpose: MovePurpose) -> Fate {
    if item.is_gone {
        Fate::Gone
    } else if item.can_copy || item.copied_to.is_some() {
        Fate::Copy
    } else if item.is_held_here {
        Fate::Here
    } else if purpose == MovePurpose::Upgrade {
        Fate::OldOnly
    } else {
        Fate::Lost
    }
}

pub(crate) fn kind_text(kind: &str) -> String {
    say(match kind {
        "note" => "kind.note",
        "version" => "kind.version",
        "search" => "kind.search",
        _ => "kind.file",
    })
}

/// The list of what can't be converted, in lines: what becomes of it, and each with its title, kind,
/// date and reason. Also for the commands.
pub(crate) fn left_lines(items: &[LeftItem], purpose: MovePurpose, fresh: Option<&HashSet<ItemRef>>) -> Vec<Row> {
    let mut rows = Vec::new();
    for fate in FATES {
        let some: Vec<&LeftItem> = items.iter().filter(|item| fate_of(item, purpose) == fate).collect();
        if some.is_empty() {
            continue;
        }
        let (title, hint) = match fate {
            Fate::Lost => ("left.lost", Some("left.lost_hint")),
            Fate::OldOnly => ("left.old_only", Some("left.old_only_hint")),
            Fate::Copy => ("left.copy", Some("left.copy_hint")),
            Fate::Here => ("left.here", None),
            Fate::Gone => ("left.gone", None),
        };
        rows.push(Row::default());
        rows.push(Row { text: format!("{} ({})", say(title), some.len()), tone: Tone::Strong, ..Row::default() });
        rows.extend(hint.map(|hint| Row { text: say(hint), tone: Tone::Quiet, ..Row::default() }));
        for item in some {
            let is_new = fresh.is_some_and(|fresh| fresh.contains(&item.name));
            let title = device_name(item.title.as_deref()).unwrap_or_else(|| say("left.untitled"));
            let mark = if is_new { format!("[{}] ", say("left.new")) } else { String::new() };
            rows.push(Row { text: format!("• {mark}{title}"), tone: if is_new { Tone::Warning } else { Tone::Plain }, indent: 1, item: None });
            let mut about = vec![kind_text(&item.name.kind)];
            about.extend(item.date.as_ref().map(format_date_short));
            about.push(left_text(item.reason));
            about.extend(item.has_earlier.then(|| say("left.earlier")));
            about.extend(item.copied_to.is_some().then(|| say("left.copied")));
            rows.push(Row { text: about.join(" · "), tone: Tone::Quiet, indent: 3, item: None });
        }
    }
    rows
}

fn agree(
    mut view: View, purpose: MovePurpose, items: &[LeftItem], fresh: Option<&HashSet<ItemRef>>, dialog: &Dialog,
) -> View {
    view.add(say_count("left.intro", items.len()), Tone::Plain);
    if fresh.is_some() {
        view.add(say("left.grown"), Tone::Warning);
    }
    view.rows.extend(left_lines(items, purpose, fresh));
    let copies = items.iter().filter(|item| fate_of(item, purpose) == Fate::Copy).count();
    let keeps = dialog.keeps_copies && copies > 0;
    if copies > 0 {
        view.tick = Some((format!("{} ({copies})", say("left.keep_copies")), dialog.keeps_copies));
    }
    let stays = items.len() - if keeps { copies } else { 0 };
    let agreed = say_count(if keeps { "left.agree_copies" } else { "left.agree" }, stays);
    view = view.buttons([("left.not_now", Deed::StopMove)]).escape(Deed::Close);
    view.buttons.push((agreed, Deed::Agree));
    view
}

impl Need {
    /// Whether there is a dialogue for it
    pub fn is_answerable(&self) -> bool {
        matches!(self, Need::Upgrade { .. } | Need::Unfinished { .. } | Need::Password { .. } | Need::Emptied { .. })
    }
}

/// Where the devices of the account are listed
fn devices_page(app: &App) -> Option<String> {
    app.settings.sync_endpoint.as_ref().map(|endpoint| format!("{}/user", endpoint.trim_end_matches('/')))
}

fn replace(app: &App) -> View {
    let mut view = View { main: 1, ..View::titled(say("replace.title")) }.text("replace.what");
    if !app.account.is_command {
        // Without room above it, as the whole has to go into a small window
        view.go_on(say("move.lock_hint"), Tone::Quiet);
    }
    view = view.text("replace.limits").text("replace.devices");
    if let Some(url) = devices_page(app) {
        view.go_on(format!("{}: {url}", say("replace.open_devices")), Tone::Quiet);
    }
    if let Some(count) = count_notes(app) {
        view.add(say_count("replace.amount", count), Tone::Quiet);
    }
    view.field("replace.current").buttons([("later", Deed::Close), ("replace.check", Deed::CheckPassword)]).escape(Deed::Close)
}

fn new_password(app: &App) -> View {
    let view = View { main: 1, ..View::titled(say("replace.title")) };
    let mut view = view.row(say("replace.change_hint"), Tone::Plain).row(say("password.limits"), Tone::Quiet);
    if app.account.facts.password_case.is_some() {
        view.add(say("password.takes_over"), Tone::Warning);
    }
    view.fields = vec![t!("password.change_enter_new").to_string(), t!("password.change_confirm_new").to_string()];
    view.buttons([("later", Deed::Close), ("replace.start", Deed::ReplaceKey)]).escape(Deed::Close)
}

/// What is wrong with a new password, before anything is done with it
pub(super) fn problem_with(new: &str, repeated: &str) -> Option<String> {
    if check_new_password(new).is_err() {
        return Some(t!("password.change_too_short").to_string());
    }
    (new != repeated).then(|| t!("password.change_mismatch").to_string())
}
