//! What the account needs or is at, outside the dialogues: one line above the status bar of the note
//! list, and all of it at the top of Settings.

use rust_i18n::t;

use super::texts::{password_text, say, say_count, stop_text, Text};
use super::view::{begun, password_words, title_of, unfinished_words, Tone};
use super::{Known, MoveView, Screen};
use crate::sealed_account::Need;
use crate::sealed_sync::run::StopReason;
use crate::ui::app::App;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Card {
    pub title: String,
    pub body: Vec<String>,
    pub tone: Tone,
    /// Each key, and what it does
    pub keys: Vec<(char, String)>,
}

impl Card {
    fn new(title: String, body: impl IntoIterator<Item = String>, tone: Tone) -> Self {
        Self { title, body: body.into_iter().collect(), tone, keys: Vec::new() }
    }

    fn key(mut self, key: char, action: &str) -> Self {
        self.keys.push((key, say(action)));
        self
    }
}

/// What keeps the next sync from doing anything, or needs the person. The rest is in Settings only
const URGENT: [StopReason; 3] = [StopReason::UpdateRequired, StopReason::Revoked, StopReason::OverQuota];

/// The one that the note list shows
pub fn top(app: &App) -> Option<Card> {
    let account = &app.account;
    if let Some(card) = move_card(app).or_else(|| joining_card(app)).or_else(|| told_card(app)) {
        return Some(card);
    }
    let is_refused = account.stopped == Some(StopReason::UpdateRequired);
    match &account.need {
        Need::Upgrade { is_new, .. } if *is_new || is_refused => need_card(app),
        Need::Unfinished { .. } | Need::Password { .. } | Need::Emptied { is_paused: false } | Need::Behind { .. } => need_card(app),
        Need::Nothing | Need::Upgrade { .. } | Need::Emptied { .. } | Need::OldServer => {
            account.stopped.filter(|reason| URGENT.contains(reason) && !account.is_stop_dismissed && account.need == Need::Nothing).map(stopped_card)
        }
    }
}

/// All that there is to say, for Settings
pub fn all(app: &App) -> Vec<Card> {
    let account = &app.account;
    let mut cards: Vec<Card> = [move_card(app), joining_card(app), told_card(app), need_card(app)].into_iter().flatten().collect();
    if account.need == Need::Nothing && account.moving.is_none() && account.joining.is_none() {
        cards.extend(account.stopped.map(stopped_card));
    }
    if let (Some(case), None) = (account.facts.password_case, account.joining) {
        let Text { title, body } = password_text(case);
        cards.push(Card::new(title, [body, say("password.fix_hint")], Tone::Warning).key('o', "join.use_own"));
    }
    if account.facts.is_password_owed {
        cards.push(Card::new(say("password.owed_title"), [say("password.owed")], Tone::Warning));
    }
    if account.facts.out_of_step > 0 && account.stopped.is_none() {
        cards.push(
            Card::new(say("attention.title"), [say_count("attention.count", account.facts.out_of_step)], Tone::Warning).key('H', "attention.show"),
        );
    }
    cards
}

fn move_card(app: &App) -> Option<Card> {
    let moving = app.account.moving.as_ref()?;
    let (body, tone, action) = match &moving.view {
        MoveView::Running { .. } | MoveView::GivingUp { .. } => (Some(say("move.waits")), Tone::Strong, "move.show"),
        MoveView::Password { .. } | MoveView::Agree { .. } => (Some(say("move.waits")), Tone::Warning, "move.show"),
        MoveView::Done { .. } | MoveView::GaveUp => (None, Tone::Strong, "move.show"),
        MoveView::Elsewhere { .. } | MoveView::Lost { .. } | MoveView::NoteIsOpen | MoveView::Stopped { .. } => (None, Tone::Warning, "move.show"),
    };
    let changed = moving.says_password_changed().then(|| say("move.password_changed"));
    let title = title_of(moving);
    // Syncs that do get through come and go, and it still waits. So that comes first, and then why it stopped
    let (title, body) = match (&moving.view, &app.account.need) {
        (MoveView::Stopped { known, .. }, Need::Unfinished { purpose, may_be_done }) if *known != Some(Known::Done) => {
            (unfinished_words(*purpose, *may_be_done || *known == Some(Known::MayBeDone)).0, Some(title))
        }
        _ => (title, body),
    };
    Some(Card::new(title, body.into_iter().chain(changed), tone).key('u', action))
}

fn joining_card(app: &App) -> Option<Card> {
    let joining = app.account.joining?;
    let of = joining.read + joining.left;
    let read = t!("account_sync.move.read_of", read = joining.read, of = of).to_string();
    Some(Card::new(say("join.getting_title"), [read, say("move.keep_open")], Tone::Strong).key('u', "move.show"))
}

/// How something ended while its dialogue was hidden
fn told_card(app: &App) -> Option<Card> {
    Some(Card::new(app.account.told.clone()?, [], Tone::Strong).key('u', "close"))
}

/// What is needed. Not while something is being done about it
pub(super) fn need_card(app: &App) -> Option<Card> {
    let account = &app.account;
    if account.moving.is_some() || account.joining.is_some() {
        return None;
    }
    Some(match &account.need {
        Need::Nothing => return None,
        Need::Upgrade { begun_by, .. } => {
            let refused = (account.stopped == Some(StopReason::UpdateRequired)).then(|| say("upgrade.refused"));
            let begun = begun_by.as_ref().map(|mover| begun(mover.device.as_deref()));
            let tone = if refused.is_some() { Tone::Warning } else { Tone::Strong };
            Card::new(say("upgrade.title"), refused.into_iter().chain(begun).chain([say("upgrade.body")]), tone).key('u', "upgrade.start")
        }
        Need::Unfinished { purpose, may_be_done } => {
            let (title, body) = unfinished_words(*purpose, *may_be_done);
            Card::new(title, [body], Tone::Warning).key('u', "carry_on")
        }
        Need::Password { why, is_another, trouble, .. } => {
            let trouble = trouble.map(|reason| stop_text(reason).title);
            Card::new(say("join.title"), [password_words(*why, *is_another)].into_iter().chain(trouble), Tone::Warning).key('u', "join.enter")
        }
        Need::Emptied { is_paused } => {
            let body = if *is_paused { say("emptied.paused") } else { format!("{} {}", say("emptied.body"), say("safe")) };
            Card::new(say("emptied.title"), [body], if *is_paused { Tone::Plain } else { Tone::Warning }).key('u', "emptied.upload")
        }
        Need::Behind { can_delete } => {
            let Text { title, body } = stop_text(StopReason::LowerGeneration);
            let body = if *can_delete { body } else { say("stop.restored_before") };
            let command = can_delete.then(|| t!("account_sync.behind_command", command = DELETE_COMMAND).to_string());
            let card = Card::new(title, [body].into_iter().chain(command).chain([say("safe")]), Tone::Warning);
            if matches!(app.state, crate::ui::state::AppState::Settings { .. }) { card } else { card.key('u', "open_settings") }
        }
        Need::OldServer => {
            let Text { title, body } = stop_text(StopReason::OldServer);
            Card::new(title, [body, say("safe")], Tone::Warning)
        }
    })
}

/// Deletes the notes on the server, and nothing here
const DELETE_COMMAND: &str = "jottery account delete-notes --email <email>";

fn stopped_card(reason: StopReason) -> Card {
    let Text { title, body } = stop_text(reason);
    let card = Card::new(title, [body], Tone::Warning);
    if URGENT.contains(&reason) { card.key('u', "open_settings") } else { card }
}

/// What a sync that was asked for has to say where none may run: nothing has failed.
pub fn why_held(app: &App) -> Option<String> {
    if super::holds_syncs(app) || app.account.joining.is_some() {
        return Some(say("move.waits"));
    }
    app.account.need.holds_sync().then(|| need_card(app).map(|card| card.title)).flatten()
}

/// What a change of password has to wait for, as what runs was given the one of now
pub fn why_not_now(app: &App) -> Option<String> {
    (app.account.is_at_work() || app.account.joining.is_some()).then(|| stop_text(StopReason::AlreadySyncing).body)
}

/// What to know of a new password for an account that has an encryption key of its own, or None
pub fn about_new_password(app: &App) -> Option<String> {
    if !has_health(app) {
        return None;
    }
    let limits = say(if can_replace_key(app) { "password.limits_replace" } else { "password.limits" });
    let takes_over = app.account.facts.password_case.is_some().then(|| say("password.takes_over"));
    Some(takes_over.into_iter().chain([limits]).collect::<Vec<_>>().join(" "))
}

/// The keys of the cards in Settings. Returns whether it was one.
pub fn handle_settings_key(app: &mut App, key: char) -> bool {
    match key {
        'u' if all(app).iter().any(|card| card.keys.iter().any(|(key, _)| *key == 'u')) => super::open_asked(app),
        'o' if app.account.facts.password_case.is_some() && app.account.joining.is_none() => super::open(app, Screen::UseOwn { is_in: true }),
        'H' if has_health(app) => super::open(app, Screen::Health),
        'K' if can_replace_key(app) => super::open(app, Screen::Replace),
        _ => return false,
    }
    true
}

/// Whether any of this is there for the person, now or whenever something comes up
pub fn is_used(app: &App) -> bool {
    has_health(app) || !all(app).is_empty()
}

/// Only a device in a sealed account has anything there
pub fn has_health(app: &App) -> bool {
    app.db.as_ref().is_some_and(|db| crate::repository::sealed::SealedSyncRepository::new(db.connection()).is_joined().unwrap_or(false))
}

pub fn can_replace_key(app: &App) -> bool {
    let account = &app.account;
    account.can_replace_key && account.need == Need::Nothing && account.moving.is_none() && account.joining.is_none()
}
