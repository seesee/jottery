//! `jottery upgrade-sync`, `jottery replace-key`, and what `jottery sync` says of an account. They go the way
//! of the dialogues, with the same texts, and somebody at a terminal instead of keys.

use anyhow::Result;
use rust_i18n::t;

use super::input::perform;
pub use super::job::Password;
use super::texts::say_count;
use super::view::{build, unfinished_words, Deed, View};
use super::*;
use crate::ui::operations::sync::perform_sync;

/// Who runs a command
pub trait Person {
    /// What is so, or is about to happen
    fn say(&mut self, line: &str);
    /// Why it didn't
    fn warn(&mut self, line: &str);
    /// How far it is. The last one is replaced
    fn progress(&mut self, line: &str);
    /// A password, without showing it. None if there is nobody to ask, or nothing more to read
    fn password(&mut self, prompt: &str) -> Result<Option<Password>>;
    /// None if there is nobody to ask
    fn agrees(&mut self, question: &str) -> Result<Option<bool>>;
    /// A moment, while something works
    fn wait(&mut self);
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Begin without a question. It agrees to leaving nothing behind
    pub yes: bool,
    pub leave_behind: bool,
    pub keep_copies: bool,
    pub take_over: bool,
    /// Replace the notes password too
    pub new_password: bool,
}

/// So many wrong passwords end a command
const TRIES: usize = 3;

pub fn name_of(purpose: MovePurpose) -> &'static str {
    match purpose {
        MovePurpose::Upgrade => "jottery upgrade-sync",
        MovePurpose::ReplaceKey => "jottery replace-key",
    }
}

/// Have the first sync of a command look at the account, with the password that opened the vault.
pub fn prepare(app: &mut App, password: &Password) {
    app.account.is_command = true;
    app.unlock_password = Some(password.clone());
    expect_look(app, true);
}

/// Upgrade the account, or replace its key. Returns whether that is done.
pub fn run(app: &mut App, purpose: MovePurpose, password: Password, options: Options, person: &mut dyn Person) -> Result<bool> {
    prepare(app, &password);
    let synced = perform_sync(app, false);
    match (app.account.need.clone(), purpose) {
        (Need::Upgrade { never_synced, .. }, MovePurpose::Upgrade) => {
            if never_synced {
                explain(app, Screen::NeverSynced, person);
            }
            explain(app, Screen::Upgrade, person);
        }
        (Need::Unfinished { purpose: begun, may_be_done }, _) => {
            let (title, body) = unfinished_words(begun, may_be_done);
            if begun != purpose {
                person.warn(&title);
                person.warn(&run_this(begun));
                return Ok(false);
            }
            person.say(&title);
            person.say(&body);
        }
        (Need::Nothing, MovePurpose::ReplaceKey) if app.account.can_replace_key => explain(app, Screen::Replace, person),
        (Need::Nothing, MovePurpose::Upgrade) if cards::has_health(app) => {
            person.say(&texts::move_stop_text(MoveStop::AlreadyMoved).title);
            return Ok(true);
        }
        (Need::Nothing, _) => {
            match synced {
                Err(error) => person.warn(&format!("{}: {error}", t!("sync.failed", error = ""))),
                Ok(_) => {
                    let text = texts::stop_text(StopReason::SwitchedOff);
                    person.warn(&text.title);
                    person.warn(&text.body);
                }
            }
            return Ok(false);
        }
        (Need::Upgrade { .. }, MovePurpose::ReplaceKey) => {
            person.warn(&t!("account_sync.cli.can_upgrade", command = name_of(MovePurpose::Upgrade)));
            return Ok(false);
        }
        _ => {
            what_is_needed(app).iter().for_each(|line| person.warn(line));
            return Ok(false);
        }
    }

    let new = if options.new_password { Some(new_password(app, person)?) } else { None };
    if let Some(None) = new {
        return Ok(false);
    }
    if !options.yes {
        match person.agrees(&say("cli.carry_on"))? {
            Some(true) => {}
            Some(false) => return Ok(false),
            None => {
                person.warn(&say("cli.need_yes"));
                return Ok(false);
            }
        }
    }
    match new.flatten() {
        Some(new) => {
            open(app, Screen::NewPassword);
            if let Some(dialog) = &mut app.account.dialog {
                dialog.checked = password.clone();
                dialog.inputs = [new.clone(), new.clone()];
            }
            perform(app, Deed::ReplaceKey);
            if app.account.moving.is_none() {
                say_problem(app, person);
                return Ok(false);
            }
            go(app, new, options, person)
        }
        None => {
            open(app, Screen::Move);
            begin_move(app, purpose, password.clone(), false, false);
            go(app, password, options, person)
        }
    }
}

/// Follow a move to its end, and answer what it asks.
fn go(app: &mut App, own: Password, options: Options, person: &mut dyn Person) -> Result<bool> {
    let mut tries = 0;
    let mut has_taken_over = false;
    loop {
        while app.account.is_at_work() {
            poll(app);
            if let (Some(view), true) = (build(app), app.account.is_at_work()) {
                person.progress(&in_one_line(&view));
                person.wait();
            }
        }
        person.progress("");
        let (Some(moving), Some(view)) = (view_of(app), build(app)) else { return Ok(false) };
        match moving {
            MoveView::Done { .. } => {
                print(&view, |line| person.say(line));
                return Ok(true);
            }
            MoveView::Password { .. } => {
                print(&view, |line| person.warn(line));
                let password = if tries < TRIES { person.password(&say("notes_password"))? } else { None };
                tries += 1;
                let Some(password) = password else {
                    stop_moving(app);
                    return Ok(end(app, person));
                };
                answer(app, password, Deed::Answer);
            }
            MoveView::Agree { items, .. } => {
                print(&view, |line| person.warn(line));
                if !options.leave_behind {
                    stop_moving(app);
                    person.warn("");
                    person.warn(&say("cli.leave_behind"));
                    if !options.keep_copies && items.iter().any(|item| item.can_copy) {
                        person.warn(&say("cli.keep_copies"));
                    }
                    return Ok(false);
                }
                if let Some(dialog) = &mut app.account.dialog {
                    dialog.keeps_copies = options.keep_copies;
                }
                perform(app, Deed::Agree);
            }
            MoveView::Elsewhere { can_take_over: true, .. } if options.take_over && !has_taken_over => {
                has_taken_over = true;
                answer(app, own.clone(), Deed::TakeOver);
            }
            MoveView::Elsewhere { can_take_over, .. } => {
                let asks = say("elsewhere.password");
                print(&view, |line| if line != asks { person.warn(line) });
                if can_take_over {
                    person.warn(&say("cli.take_over"));
                }
                return Ok(false);
            }
            _ => return Ok(end(app, person)),
        }
    }
}

/// Say how a move has stopped. It is never done then.
fn end(app: &mut App, person: &mut dyn Person) -> bool {
    if let Some(view) = build(app) {
        print(&view, |line| person.warn(line));
    }
    if matches!(view_of(app), Some(MoveView::Stopped { known: Some(_), .. })) {
        person.warn(&say("cli.again"));
    }
    false
}

/// Type a password into the dialogue, and press a button.
fn answer(app: &mut App, password: Password, deed: Deed) {
    if let Some(dialog) = &mut app.account.dialog {
        dialog.inputs[0] = password;
    }
    perform(app, deed);
}

/// The new password, typed twice. None if it isn't one
fn new_password(app: &mut App, person: &mut dyn Person) -> Result<Option<Password>> {
    explain(app, Screen::NewPassword, person);
    let first = person.password(&t!("password.change_enter_new"))?.unwrap_or_default();
    let second = person.password(&t!("password.change_confirm_new"))?.unwrap_or_default();
    Ok(match view::problem_with(&first, &second) {
        Some(problem) => {
            person.warn(&problem);
            None
        }
        None => Some(first),
    })
}

/// What a dialogue would say before its button is pressed
fn explain(app: &mut App, screen: Screen, person: &mut dyn Person) {
    open(app, screen);
    if let Some(view) = build(app) {
        print(&view, |line| person.say(line));
        person.say("");
    }
    close(app);
}

fn say_problem(app: &App, person: &mut dyn Person) {
    if let Some(error) = &app.error {
        person.warn(error);
    }
    if let Some(view) = build(app) {
        view.notice.iter().filter(|row| !row.text.is_empty()).for_each(|row| person.warn(&row.text));
    }
}

fn print(view: &View, mut line: impl FnMut(&str)) {
    line(&view.title);
    for row in view.rows.iter().chain(&view.notice) {
        line(&format!("{}{}", " ".repeat(row.indent), row.text));
    }
    if let Some(problem) = &view.problem {
        line(problem);
    }
}

/// How far a move is
fn in_one_line(view: &View) -> String {
    let left_out = [say("move.keep_open"), say("move.stop_hint")];
    let rows: Vec<&str> = view.rows.iter().map(|row| row.text.as_str()).filter(|text| !text.is_empty() && !left_out.iter().any(|out| out == text)).collect();
    rows.join(" · ")
}

fn view_of(app: &App) -> Option<MoveView> {
    app.account.moving.as_ref().map(|moving| moving.view.clone())
}

fn run_this(purpose: MovePurpose) -> String {
    t!("account_sync.cli.run", command = name_of(purpose)).to_string()
}

/// What keeps this vault from syncing, and which command or screen settles it
fn what_is_needed(app: &App) -> Vec<String> {
    let Some(card) = cards::need_card(app) else { return Vec::new() };
    let way = match &app.account.need {
        Need::Upgrade { .. } => t!("account_sync.cli.can_upgrade", command = name_of(MovePurpose::Upgrade)).to_string(),
        Need::Unfinished { purpose, .. } => run_this(*purpose),
        // It names its own
        Need::Behind { .. } | Need::OldServer => return [card.title].into_iter().chain(card.body).collect(),
        _ => say("cli.settle"),
    };
    [card.title].into_iter().chain(card.body).chain([way]).collect()
}

/// What `jottery sync` has to say beside its result: one line if it has synced
pub fn after_sync(app: &App, has_synced: bool) -> Vec<String> {
    if !has_synced {
        return what_is_needed(app);
    }
    match &app.account.need {
        Need::Upgrade { .. } => vec![t!("account_sync.cli.can_upgrade", command = name_of(MovePurpose::Upgrade)).to_string()],
        Need::Unfinished { purpose, may_be_done } => vec![format!("{}. {}", unfinished_words(*purpose, *may_be_done).0, run_this(*purpose))],
        _ if app.account.facts.out_of_step > 0 => {
            let count = say_count("attention.count", app.account.facts.out_of_step);
            vec![format!("{}. {count}. {}", say("attention.title"), say("cli.settle"))]
        }
        _ => Vec::new(),
    }
}
