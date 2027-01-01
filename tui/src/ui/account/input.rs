//! The keys of a dialogue about the account, and what its buttons do.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::job::{Password, Task};
use super::view::{build, problem_with, Deed, Place, View};
use super::*;
use crate::ui::operations::envelope;

/// Note a key as it is pressed. Returns whether it is held down, or was pressed twice by mistake.
pub fn note_key(app: &mut App, code: KeyCode, now: Instant) -> bool {
    let is_held = app.account.last_key.is_some_and(|(last, at)| last == code && now.saturating_duration_since(at) < HELD);
    app.account.last_key = Some((code, now));
    is_held
}

/// A key for the open dialogue, which covers everything else.
pub fn handle_dialog_key(app: &mut App, key: KeyEvent, is_held: bool) {
    let Some(view) = build(app) else { return close(app) };
    let Some(dialog) = &mut app.account.dialog else { return };
    // The key that opened it isn't meant for it for as long as it's held
    if is_held && dialog.opened_by == Some(key.code) {
        return;
    }
    dialog.opened_by = None;

    let places = view.places();
    let place = view.place(dialog.focus);
    let is_typed = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match (key.code, place) {
        (KeyCode::Tab, _) if places > 0 => dialog.focus = (dialog.focus + 1) % places,
        (KeyCode::BackTab, _) if places > 0 => dialog.focus = (dialog.focus + places - 1) % places,
        (KeyCode::PageDown, _) => turn(app, true),
        (KeyCode::PageUp, _) => turn(app, false),
        (KeyCode::Esc, _) => {
            if let (Some(deed), false) = (view.escape, is_held) {
                perform(app, deed);
            }
        }
        (KeyCode::Char(letter), Place::Field(at)) if is_typed => {
            dialog.problem = None;
            dialog.inputs[at].push(letter);
        }
        (KeyCode::Backspace, Place::Field(at)) => {
            dialog.problem = None;
            dialog.inputs[at].pop();
        }
        (KeyCode::Enter | KeyCode::Char(' '), Place::Tick) if !is_held => dialog.keeps_copies = !dialog.keeps_copies,
        (KeyCode::Enter, Place::Field(at)) if !is_held => match (0..view.fields.len()).find(|at| dialog.inputs[*at].is_empty()) {
            Some(empty) if empty != at => dialog.focus = empty,
            Some(_) => {}
            None => press(app, &view, view.main),
        },
        (KeyCode::Enter, Place::Button(at)) if !is_held => press(app, &view, at),
        (KeyCode::Left | KeyCode::Right, Place::Button(at)) => {
            let first = places - view.buttons.len();
            let to = if key.code == KeyCode::Right { (at + 1).min(view.buttons.len() - 1) } else { at.saturating_sub(1) };
            dialog.focus = first + to;
        }
        (KeyCode::Down, _) => go(app, &view, true),
        (KeyCode::Up, _) => go(app, &view, false),
        _ => {}
    }
}

/// Another item, or another line
fn go(app: &mut App, view: &View, is_down: bool) {
    let Some(dialog) = &mut app.account.dialog else { return };
    let step = |at: usize| if is_down { at + 1 } else { at.saturating_sub(1) };
    match view.items() {
        0 => dialog.scroll = Some(step(dialog.scroll.unwrap_or(0))),
        items => {
            dialog.scroll = None;
            dialog.selected = step(dialog.selected).min(items - 1);
        }
    }
}

fn turn(app: &mut App, is_down: bool) {
    const PAGE: usize = 8;
    if let Some(dialog) = &mut app.account.dialog {
        let at = dialog.scroll.unwrap_or(dialog.shown_from.get());
        dialog.scroll = Some(if is_down { at + PAGE } else { at.saturating_sub(PAGE) });
    }
}

/// A button, which does nothing before there is what it needs.
fn press(app: &mut App, view: &View, button: usize) {
    let Some(&(_, deed)) = view.buttons.get(button) else { return };
    let Some(dialog) = &mut app.account.dialog else { return };
    let needs_password = matches!(
        deed,
        Deed::Upgrade | Deed::CarryOn | Deed::Join | Deed::UseOwn | Deed::Upload | Deed::Answer | Deed::TakeOver | Deed::CheckPassword | Deed::ReplaceKey
    );
    if needs_password {
        if let Some(empty) = (0..view.fields.len()).find(|at| dialog.inputs[*at].is_empty()) {
            dialog.focus = empty;
            return;
        }
    }
    perform(app, deed);
}

/// What is typed in the dialogue, taken from it
fn take_password(app: &mut App) -> Password {
    app.account.dialog.as_mut().map(|dialog| std::mem::take(&mut dialog.inputs[0])).unwrap_or_default()
}

/// The password in the dialogue, if it's the one that unlocks this vault. Otherwise that is said there.
fn own_password(app: &mut App) -> Option<Password> {
    let password = take_password(app);
    if let Some(dialog) = &mut app.account.dialog {
        dialog.stop = None;
    }
    match is_vaults(app, &password)? {
        true => Some(password),
        false => {
            say_wrong(app, "join.wrong_here");
            None
        }
    }
}

pub(super) fn perform(app: &mut App, deed: Deed) {
    match deed {
        Deed::Close => close(app),
        Deed::Later => {
            if remember(app, Answer::OfferPutOff, true) {
                if let Need::Upgrade { is_new, .. } = &mut app.account.need {
                    *is_new = false;
                }
                close(app);
            }
        }
        Deed::GoAhead => open(app, Screen::Upgrade),
        Deed::Upgrade => {
            if let Some(password) = own_password(app) {
                begin_move(app, MovePurpose::Upgrade, password, false, false);
            }
        }
        Deed::CarryOn => {
            let Some(Screen::CarryOn { purpose, .. }) = app.account.dialog.as_ref().map(|dialog| dialog.screen.clone()) else { return };
            if let Some(password) = own_password(app) {
                begin_move(app, purpose, password, false, false);
            }
        }
        Deed::GiveUp => {
            if let Some(Screen::CarryOn { purpose, .. }) = app.account.dialog.as_ref().map(|dialog| dialog.screen.clone()) {
                give_up(app, purpose);
            }
        }
        Deed::Join => {
            let password = take_password(app);
            begin_joining(app, Task::Join { password });
        }
        Deed::OtherWay => open(app, Screen::UseOwn { is_in: false }),
        Deed::BackToPassword => open(app, Screen::Password),
        Deed::UseOwn => {
            if let Some(password) = own_password(app) {
                begin_joining(app, Task::UseOwn { password });
            }
        }
        Deed::KeepPaused => {
            if remember(app, Answer::KeepPaused, true) {
                if let Need::Emptied { is_paused } = &mut app.account.need {
                    *is_paused = true;
                }
                close(app);
            }
        }
        Deed::Upload => {
            if let Some(password) = own_password(app) {
                begin_joining(app, Task::Upload { password });
            }
        }
        Deed::StopMove => stop_moving(app),
        Deed::Answer => answer_password(app),
        Deed::TakeOver => {
            let Some(purpose) = app.account.moving.as_ref().map(|moving| moving.purpose) else { return };
            let has_new_password = app.account.moving.as_ref().is_some_and(|moving| moving.has_new_password);
            if let Some(password) = own_password(app) {
                begin_move(app, purpose, password, true, has_new_password);
            }
        }
        Deed::Agree => agree(app),
        Deed::EndMove => {
            app.account.moving = None;
            close(app);
        }
        Deed::GoOn => {
            app.account.moving = None;
            close(app);
            open_asked(app);
        }
        Deed::CheckPassword => {
            if let Some(password) = own_password(app) {
                open(app, Screen::ChoosePassword);
                if let Some(dialog) = &mut app.account.dialog {
                    dialog.checked = password;
                }
            }
        }
        Deed::NewPassword => {
            let checked = checked_password(app);
            open(app, Screen::NewPassword);
            if let Some(dialog) = &mut app.account.dialog {
                dialog.checked = checked;
            }
        }
        Deed::KeepPassword => {
            let password = checked_password(app);
            begin_move(app, MovePurpose::ReplaceKey, password, false, false);
        }
        Deed::ReplaceKey => replace_with_new_password(app),
        Deed::FetchAgain => health::fetch_again(app),
        Deed::AskToReplace => {
            let selected = app.account.dialog.as_ref().map_or(0, |dialog| dialog.selected);
            open(app, Screen::ReplaceItem);
            if let Some(dialog) = &mut app.account.dialog {
                dialog.selected = selected;
            }
        }
        Deed::ReplaceCopy => health::replace_selected(app),
        Deed::BackToHealth => open(app, Screen::Health),
        Deed::Quit => {
            // The text was saved as it was asked
            close(app);
            app.account.may_quit = true;
            app.state = AppState::Quit;
        }
    }
}

fn checked_password(app: &mut App) -> Password {
    app.account.dialog.as_mut().map(|dialog| std::mem::take(&mut dialog.checked)).unwrap_or_default()
}

fn answer_password(app: &mut App) {
    let Some(MoveView::Password { is_account, .. }) = app.account.moving.as_ref().map(|moving| moving.view.clone()) else { return };
    let password = if is_account { Some(take_password(app)) } else { own_password(app) };
    let (Some(password), Some(moving)) = (password, &mut app.account.moving) else { return };
    moving.password = password;
    moving.is_account = is_account;
    step(app, false, false);
}

/// Agree to what is on the list, and to nothing that isn't.
fn agree(app: &mut App) {
    let keeps_copies = app.account.dialog.as_ref().is_some_and(|dialog| dialog.keeps_copies);
    let Some(moving) = &mut app.account.moving else { return };
    let MoveView::Agree { items, .. } = &moving.view else { return };
    let has_copies = items.iter().any(|item| item.can_copy || item.copied_to.is_some());
    let agreed: Vec<Agreed> = items.iter().map(LeftItem::agreed).filter(|item| !moving.agreed.contains(item)).collect();
    moving.agreed.extend(agreed);
    step(app, false, keeps_copies && has_copies);
}

/// First this vault gets the new password, and then the new key does.
fn replace_with_new_password(app: &mut App) {
    let Some(dialog) = &mut app.account.dialog else { return };
    dialog.stop = None;
    if let Some(problem) = problem_with(&dialog.inputs[0], &dialog.inputs[1]) {
        dialog.problem = Some(problem);
        dialog.inputs = Default::default();
        dialog.focus = 0;
        return;
    }
    if app.account.job.is_some() {
        return say_stopped(app, texts::stop_text(StopReason::AlreadySyncing));
    }
    let (current, new) = (std::mem::take(&mut dialog.checked), std::mem::take(&mut dialog.inputs[0]));
    dialog.inputs = Default::default();
    let Some(key) = app.key.map(Zeroizing::new) else { return };
    let changed = envelope::change_password(app, &current, &new, &key);
    if app.db.is_none() {
        // The vault couldn't be opened again after the failure
        app.lock();
        app.error = changed.err().map(|error| error.to_string());
        return;
    }
    // The password can have changed although something after it failed
    let checked = changed.as_ref().map_or_else(|_| auth::verify_password(app, &new), |()| Ok(true));
    let text = match (checked, changed) {
        (Ok(true), _) => {
            // What it says of the server's copy is over with the new key
            app.error = None;
            read_facts(app);
            return begin_move(app, MovePurpose::ReplaceKey, new, false, true);
        }
        (Err(error), _) => {
            app.debug_log(&format!("[Account] The new password can't be checked: {error:#}"));
            Text { title: say("password.uncertain_title"), body: say("password.uncertain") }
        }
        (Ok(false), changed) => Text {
            title: rust_i18n::t!("password.change_failed").to_string(), body: changed.err().map(|error| error.to_string()).unwrap_or_default(),
        },
    };
    say_stopped(app, text);
    if let Some(dialog) = &mut app.account.dialog {
        dialog.checked = current;
        dialog.focus = 0;
    }
}
