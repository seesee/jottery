//! Input handling for conflict resolution modal

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use rust_i18n::t;
use std::time::Instant;

use crate::repository::Settled;
use crate::ui::app::App;
use crate::ui::operations::sync;
use crate::ui::state::ViewMode;

/// Send the outcome of a conflict on its way, rather than wait for the next sync.
fn sync_resolution(app: &mut App) {
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
}

/// Say what became of a choice.
fn show_outcome<T>(app: &mut App, settled: Result<Settled<T>>, done: String) {
    let message = match settled {
        Ok(Settled::Done(_)) => {
            sync_resolution(app);
            done
        }
        Ok(Settled::Gone) => t!("conflict.no_conflict").to_string(),
        // The screen shows the conflict as it is now, for another choice
        Ok(Settled::Changed) => {
            app.error = Some(t!("account_sync.conflict.changed").to_string());
            return;
        }
        Err(e) => {
            app.error = Some(format!("{}: {}", t!("conflict.resolve_failed"), e));
            return;
        }
    };
    app.sync_status = Some(message);
    app.sync_status_set_at = Some(Instant::now());
}

/// What can be chosen: with a deletion there is nothing to keep beside this note, and with a text that
/// can't be read nothing but this one.
pub fn choices(app: &App) -> Vec<(char, String)> {
    let is_deletion = app.conflict_data.as_ref().is_some_and(|conflict| conflict.is_deletion());
    let mut choices = vec![('1', t!("status_bar.keep_mine").to_string())];
    if is_deletion {
        choices.push(('2', t!("account_sync.conflict.accept_deletion").to_string()));
    } else if !app.conflict_server_unreadable {
        choices.push(('2', t!("status_bar.keep_server").to_string()));
        choices.push(('3', t!("status_bar.keep_both").to_string()));
    }
    choices
}

/// Handle key events in conflict resolution modal
pub fn handle_conflict_key(app: &mut App, key: KeyEvent) -> Result<()> {
    if let KeyCode::Char(number @ '1'..='3') = key.code {
        // A key that is held down, or pressed twice, answers no second question
        if app.is_key_held || !choices(app).iter().any(|(key, _)| *key == number) {
            return Ok(());
        }
    }
    match key.code {
        // Cancel - return to note list
        KeyCode::Esc | KeyCode::Char('q') => {
            app.view_mode = ViewMode::NoteList;
            app.conflict_note_id = None;
            app.conflict_data = None;
            app.conflict_local_content.clear();
            app.conflict_server_content.clear();
            app.conflict_local_tags.clear();
            app.conflict_server_tags.clear();
            app.conflict_local_scroll = 0;
            app.conflict_server_scroll = 0;
            app.conflict_focus_server = false;
        }

        // Keep Mine (local version)
        KeyCode::Char('1') => {
            let settled = sync::resolve_keep_local(app);
            show_outcome(app, settled, t!("conflict.resolved_mine").to_string());
        }

        // Keep Server (remote version)
        KeyCode::Char('2') => {
            let settled = sync::resolve_keep_server(app);
            show_outcome(app, settled, t!("conflict.resolved_server").to_string());
        }

        // Keep Both (create duplicate from server)
        KeyCode::Char('3') => {
            let settled = sync::resolve_keep_both(app);
            let message = match settled {
                // The server had deleted the note, so there was nothing to copy
                Ok(Settled::Done(None)) => t!("conflict.resolved_mine"),
                _ => t!("conflict.resolved_both"),
            };
            show_outcome(app, settled, message.to_string());
        }

        // Switch between panes
        KeyCode::Tab => {
            app.conflict_focus_server = !app.conflict_focus_server;
        }

        // Scroll down
        KeyCode::Char('j') | KeyCode::Down => {
            if app.conflict_focus_server {
                app.conflict_server_scroll = app.conflict_server_scroll.saturating_add(1);
            } else {
                app.conflict_local_scroll = app.conflict_local_scroll.saturating_add(1);
            }
        }

        // Scroll up
        KeyCode::Char('k') | KeyCode::Up => {
            if app.conflict_focus_server {
                app.conflict_server_scroll = app.conflict_server_scroll.saturating_sub(1);
            } else {
                app.conflict_local_scroll = app.conflict_local_scroll.saturating_sub(1);
            }
        }

        // Page down
        KeyCode::PageDown => {
            if app.conflict_focus_server {
                app.conflict_server_scroll = app.conflict_server_scroll.saturating_add(10);
            } else {
                app.conflict_local_scroll = app.conflict_local_scroll.saturating_add(10);
            }
        }

        // Page up
        KeyCode::PageUp => {
            if app.conflict_focus_server {
                app.conflict_server_scroll = app.conflict_server_scroll.saturating_sub(10);
            } else {
                app.conflict_local_scroll = app.conflict_local_scroll.saturating_sub(10);
            }
        }

        // Home - scroll to top
        KeyCode::Home => {
            if app.conflict_focus_server {
                app.conflict_server_scroll = 0;
            } else {
                app.conflict_local_scroll = 0;
            }
        }

        _ => {}
    }

    Ok(())
}
