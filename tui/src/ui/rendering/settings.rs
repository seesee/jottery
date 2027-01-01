//! Rendering for the settings screen

use std::cell::Cell;
use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use rust_i18n::t;

use crate::password_storage::StorageBackendType;
use crate::ui::account;
use crate::ui::app::App;
use crate::ui::rendering::modal::render_confirmation_modal;
use crate::ui::state::InputMode;

/// Render settings screen
pub fn render_settings(app: &App, frame: &mut Frame) {
    let size = frame.area();

    let mode_text = match app.input_mode {
        InputMode::SettingsEdit => format!(" [{}]", t!("screen.settings_edit")),
        InputMode::PasswordVerify => format!(" [{}]", t!("screen.settings_password")),
        _ => String::new(),
    };

    let block = Block::default()
        .title(format!("{}{} - {}", t!("settings.title"), mode_text, t!("screen.settings_keys")))
        .borders(Borders::ALL)
        .style(Style::default().fg(app.color_scheme.success));

    // Helper to create field line with selection indicator
    let field_line = |index: usize, label: String, value: String| -> Line {
        let selected = index == app.selected_setting;
        let editing = selected && matches!(app.input_mode, InputMode::SettingsEdit);
        let password_verify = selected && matches!(app.input_mode, InputMode::PasswordVerify);

        let display_value = if password_verify && index == 7 {
            // Show masked password input for remember password verification
            format!("{}_{}", "*".repeat(app.setting_input.len()), if app.setting_input.is_empty() { format!(" ({})", t!("password.enter")) } else { String::new() })
        } else if editing && (index == 0 || index == 3 || index == 5 || index == 6) {
            // Show input buffer for editable fields (language, auto-lock, sync endpoint, auto-sync interval)
            format!("{}_", app.setting_input)
        } else {
            value
        };

        let prefix = if selected { SELECTED } else { "  " };
        let label_style = if selected {
            Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let value_style = if editing || password_verify {
            Style::default().fg(app.color_scheme.success).add_modifier(Modifier::BOLD)
        } else if selected {
            Style::default().fg(app.color_scheme.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(app.color_scheme.accent)
        };

        Line::from(vec![
            Span::styled(prefix, label_style),
            Span::styled(label, label_style),
            Span::styled(display_value, value_style),
        ])
    };

    // Check sync state from database: pending registration and API key presence
    let metadata = app.db.as_ref().and_then(|db| {
        let sync_repo = crate::repository::sync::SyncRepository::new(db.connection());
        sync_repo.get_metadata().ok().flatten()
    });

    let pending_registration: Option<(String, String)> = metadata.as_ref().and_then(|m| {
        let email = m.pending_registration_email.as_ref()?;
        if !m.sync_endpoint.is_empty() && m.api_key.is_none() {
            Some((m.sync_endpoint.clone(), email.clone()))
        } else {
            None
        }
    });

    let has_valid_api_key = metadata.as_ref().map(|m| {
        m.api_key.as_ref().is_some_and(|k| !k.starts_with("PLAINTEXT:") && !k.starts_with("ENCRYPTED:"))
    }).unwrap_or(false);

    // Determine sync endpoint display value
    let sync_endpoint_display = if let Some((ref endpoint, ref email)) = pending_registration {
        format!("{} ({}: {})", endpoint, t!("register.pending_status"), email)
    } else if let Some(ref endpoint) = app.settings.sync_endpoint {
        endpoint.clone()
    } else if let Some(ref m) = metadata {
        if !m.sync_endpoint.is_empty() {
            m.sync_endpoint.clone()
        } else {
            String::from("-")
        }
    } else {
        String::from("-")
    };

    // Notes with a change the server hasn't had yet
    let pending_count = app.db.as_ref()
        .and_then(|db| crate::repository::NoteRepository::new(db.connection()).count_pending().ok())
        .unwrap_or(0);

    // What the account needs comes before what can be set
    let mut all_lines = account::rendering::settings_lines(app, size.width.saturating_sub(2));
    let mut settings_text = vec![
        Line::from(vec![
            Span::styled(t!("settings.title"), Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(""),
        field_line(0, format!("{}:              ", t!("settings.language")), format!("{} ({})",
            if app.settings.language == crate::models::AUTO_LANGUAGE { t!("settings.language_auto").to_string() } else { app.settings.language.clone() },
            t!("settings.press_enter_cycle"))),
        field_line(1, format!("{}:          ", t!("settings.color_scheme")), format!("{} ({})", app.settings.theme, t!("settings.press_enter_cycle"))),
        field_line(2, format!("{}:            ", t!("settings.sort_order")), format!("{} ({})", app.settings.sort_order, t!("settings.press_enter_cycle"))),
        field_line(3, format!("{}:     ", t!("settings.auto_lock")), format!("{} {}", app.settings.auto_lock_timeout, t!("settings.minutes"))),
        Line::from(""),
        Line::from(vec![
            Span::styled(t!("settings.sync"), Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(""),
        field_line(4, format!("{}:          ", t!("settings.sync_enabled")), format!("{} ({})", if app.settings.sync_enabled { t!("common.yes") } else { t!("common.no") }, t!("settings.press_enter_toggle"))),
        field_line(5, format!("{}:         ", t!("settings.sync_endpoint")), sync_endpoint_display),
        field_line(6, format!("{}:    ", t!("settings.auto_sync_interval")), format!("{} {} (0 = {})", app.settings.auto_sync_interval_minutes, t!("settings.minutes"), t!("settings.disabled"))),
        Line::styled(format!("  {}", t!("settings.pending_count", count = pending_count)), Style::default().fg(app.color_scheme.muted)),
        Line::from(""),
        Line::from(vec![
            Span::styled(t!("help.general"), Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(""),
        field_line(7, format!("{}:     ", t!("password.remember")), if app.settings.remember_password {
            // Show storage backend type when enabled
            let backend_label = match app.password_storage.backend_type() {
                StorageBackendType::Keychain => t!("password.storage_keychain"),
                StorageBackendType::File => t!("password.storage_file"),
            };
            format!("{} - {} ({})", t!("common.yes"), backend_label, t!("settings.press_enter_toggle"))
        } else {
            format!("{} ({})", t!("common.no"), t!("settings.press_enter_toggle"))
        }),
        field_line(8, format!("{}:     ", t!("settings.default_note_type")), format!("{} ({})", app.settings.default_note_type, t!("settings.press_enter_cycle"))),
    ];

    // Add security warning when remember password is enabled (different based on backend)
    if app.settings.remember_password {
        let (warning_text, warning_style) = match app.password_storage.backend_type() {
            StorageBackendType::Keychain => (
                format!("    ✓  {}", t!("password.remember_keychain_info")),
                Style::default().fg(app.color_scheme.success),
            ),
            StorageBackendType::File => (
                format!("    ⚠  {}", t!("password.remember_warning")),
                Style::default().fg(app.color_scheme.warning),
            ),
        };
        settings_text.push(Line::from(vec![
            Span::styled(warning_text, warning_style),
        ]));
    }

    settings_text.extend(vec![
        Line::from(""),
        Line::from(""),
        Line::from(vec![
            Span::styled(format!("{}: ", t!("settings.instructions")), Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(format!("  • {}", t!("settings.instructions_navigation"))),
        Line::from(format!("  • {}", t!("settings.instructions_edit"))),
        Line::from(format!("  • {}", t!("settings.instructions_text"))),
        Line::from(format!("  • {}", t!("settings.instructions_toggle"))),
        Line::from(format!("  • {}", t!("settings.instructions_remember"))),
    ]);

    // Add sync-related instructions based on sync state
    let sync_configured = app.settings.sync_endpoint.is_some() && has_valid_api_key;
    let has_pending = pending_registration.is_some();
    let has_endpoint_no_key = app.settings.sync_endpoint.is_some() && !has_valid_api_key && !has_pending;

    if sync_configured {
        // Fully configured - show sync operations
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_sync"))));
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_force_sync"))));
    }

    settings_text.extend(account::rendering::settings_keys(app));

    settings_text.push(Line::from(""));
    settings_text.push(Line::from(vec![
        Span::styled(format!("{}: ", t!("settings.sync")), Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)),
    ]));

    if sync_configured {
        // Fully configured - show sync options
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_disconnect"))));
    } else if has_pending {
        // Pending registration - show resume and clear options
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_register"))));
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_disconnect"))));
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_status"))));
    } else if has_endpoint_no_key {
        // Has endpoint but no API key - need to register
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_register"))));
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_disconnect"))));
    } else {
        // Not configured - show setup options
        settings_text.push(Line::from(format!("  • {}", t!("settings.instructions_register"))));
    }

    // Add status and error messages if present
    all_lines.append(&mut settings_text);

    // Show user portal link if sync endpoint is configured
    if let Some(endpoint) = &app.settings.sync_endpoint {
        all_lines.push(Line::from(""));
        all_lines.push(Line::from(vec![
            Span::styled(format!("{}: ", t!("settings.user_portal")), Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{}/user", endpoint), Style::default().fg(app.color_scheme.accent)),
        ]));
    }

    // What is being done and what went wrong stay in sight, whatever is above them
    let inner = block.inner(size);
    frame.render_widget(block, size);
    let messages = Paragraph::new(messages_of(app)).wrap(Wrap { trim: false });
    let messages_height = (messages.line_count(inner.width) as u16).min(inner.height.saturating_sub(MIN_FIELD_ROWS));
    let [fields, below] = Layout::vertical([Constraint::Min(0), Constraint::Length(messages_height)]).areas(inner);
    frame.render_widget(messages, below);

    let rows_of = |lines: &[Line<'_>]| Paragraph::new(lines.to_vec()).wrap(Wrap { trim: false }).line_count(fields.width);
    let selected = all_lines.iter().position(|line| line.spans.first().is_some_and(|span| span.content == SELECTED)).unwrap_or(0);
    // The first one brings the heading above it along
    let above = if app.selected_setting == 0 { 0 } else { rows_of(&all_lines[..selected]) };
    let below = rows_of(&all_lines[..=selected]);
    let scroll = app.settings_scroll.to_show(above..below, rows_of(&all_lines), fields.height as usize);

    // Where the next letter goes
    if matches!(app.input_mode, InputMode::SettingsEdit) && [3, 5, 6].contains(&app.selected_setting) {
        let x = (all_lines[selected].width() as u16).saturating_sub(1).min(fields.width.saturating_sub(1));
        frame.set_cursor_position((fields.x + x, fields.y + (below - 1 - scroll) as u16));
    }
    frame.render_widget(Paragraph::new(all_lines).wrap(Wrap { trim: false }).scroll((scroll as u16, 0)), fields);

    if app.show_disconnect_confirm {
        let conflicts = app.conflict_note_ids.len();
        let warning = if conflicts > 0 {
            t!("sync.disconnect_conflicts", count = conflicts)
        } else {
            t!("sync.disconnect_warning")
        };

        render_confirmation_modal(
            frame,
            size,
            &t!("sync.disconnect_title"),
            vec![
                Line::from(t!("sync.disconnect_confirm").to_string())
                    .style(Style::default().fg(app.color_scheme.foreground)),
                Line::from(warning.to_string())
                    .style(Style::default().fg(app.color_scheme.muted)),
            ],
            app.color_scheme.error,
            &app.color_scheme,
            96,
            7,
        );
    }
}

/// What marks the selected field
const SELECTED: &str = "→ ";
/// So much is always left for the fields
const MIN_FIELD_ROWS: u16 = 6;

/// What a sync or a change has to say, and what went wrong
fn messages_of(app: &App) -> Vec<Line<'static>> {
    let of = |label: String, text: &str, colour| vec![Line::from(""), Line::from(vec![
        Span::styled(format!("{label}: "), Style::default().fg(colour).add_modifier(Modifier::BOLD)),
        Span::styled(text.to_string(), Style::default().fg(colour)),
    ])];
    let status = app.sync_status.as_ref().filter(|status| Some(*status) != app.error.as_ref());
    let status = status.map(|status| of(t!("status.synced").to_string(), status, app.color_scheme.success));
    let error = app.error.as_ref().map(|error| of(t!("error.generic").to_string(), error, app.color_scheme.error));
    status.into_iter().chain(error).flatten().collect()
}

/// How far the fields are scrolled. It follows the selected one, until the user turns a page
#[derive(Default)]
pub struct Scroll {
    top: Cell<usize>,
    is_turned: Cell<bool>,
    page: Cell<usize>,
}

impl Scroll {
    pub fn page(&self, pages: isize) {
        let rows = self.page.get().saturating_sub(2).max(1) as isize;
        self.top.set(self.top.get().saturating_add_signed(pages * rows));
        self.is_turned.set(true);
    }

    pub fn follow(&self) {
        self.is_turned.set(false);
    }

    /// The first row to show, of so many, in a window of this height
    fn to_show(&self, selected: Range<usize>, rows: usize, height: usize) -> usize {
        let mut top = self.top.get();
        if !self.is_turned.get() {
            top = top.max(selected.end.saturating_sub(height)).min(selected.start);
        }
        self.page.set(height);
        self.top.set(top.min(rows.saturating_sub(height)));
        self.top.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn the_sync_section_says_how_many_notes_are_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(dir.path().join("test.db"), None).unwrap();

        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| render_settings(&app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let shown: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol().to_string())
            .collect();

        assert!(shown.contains(&t!("settings.pending_count", count = 0).to_string()), "{shown}");
    }

    fn drawn(app: &App, (width, height): (u16, u16)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render_settings(app, frame)).unwrap();
        crate::test_support::text_of(terminal.backend().buffer())
    }

    /// The end of each, as a message that is cut off is as bad as none
    #[test]
    fn what_went_wrong_in_settings_is_seen_in_a_small_window_wherever_the_user_is() {
        let mut app = App::in_test_folder();
        app.settings.sync_endpoint = Some("https://notes.example.com".to_string());
        app.settings.remember_password = true;
        app.sync_status = Some("Something is being done just now, LAST-OF-STATUS".to_string());
        app.error = Some(format!("{} LAST-OF-ERROR", "The change of password needs room on the disk. ".repeat(4)));
        for size in [(80, 24), (100, 30), (160, 50)] {
            for selected in 0..=8 {
                app.selected_setting = selected;
                let shown = drawn(&app, size);
                for text in ["LAST-OF-STATUS", "LAST-OF-ERROR", "→ "] {
                    assert!(shown.contains(text), "{size:?}, field {selected}: {text}\n{shown}");
                }
            }
        }
    }

    #[test]
    fn the_rest_of_settings_can_be_read_in_a_small_window() {
        let mut app = App::in_test_folder();
        app.settings.sync_endpoint = Some("https://notes.example.com".to_string());
        let mut seen = drawn(&app, (80, 24));
        for _ in 0..3 {
            app.settings_scroll.page(1);
            seen.push_str(&drawn(&app, (80, 24)));
        }
        assert!(seen.contains("https://notes.example.com/user"), "{seen}");
        app.settings_scroll.page(-9);
        assert!(drawn(&app, (80, 24)).contains("→ "));
    }
}
