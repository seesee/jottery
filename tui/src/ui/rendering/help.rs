//! Rendering for the help screen

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use rust_i18n::t;
use unicode_width::UnicodeWidthStr;

use crate::ui::app::App;
use crate::ui::state::AppState;

/// Helper struct for help screen entries with separate key bindings and descriptions
struct HelpEntry {
    key_binding: String,
    description: String,
}

impl HelpEntry {
    fn new(key_i18n: &str, desc_i18n: &str) -> Self {
        Self {
            key_binding: t!(key_i18n).to_string(),
            description: t!(desc_i18n).to_string(),
        }
    }
}

/// Every section of the help screen: its title, then each row's key and description,
/// all as translation keys. Kept as data so that a test can compare it with the key
/// handlers.
const SECTIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "help.unlock_screen",
        &[
            ("help.type_password_key", "help.type_password_desc"),
            ("help.enter_to_unlock_key", "help.enter_to_unlock_desc"),
            ("help.tab_to_switch_key", "help.tab_to_switch_desc"),
            ("help.backspace_key", "help.backspace_desc"),
            ("help.ctrl_r_remember_key", "help.ctrl_r_remember_desc"),
            ("help.ctrl_q_esc_key", "help.ctrl_q_esc_desc"),
        ],
    ),
    (
        "help.note_list",
        &[
            ("help.slash_search_key", "help.slash_search_desc"),
            ("help.y_sync_key", "help.y_sync_desc"),
            ("help.Y_force_sync_key", "help.Y_force_sync_desc"),
            ("help.s_settings_key", "help.s_settings_desc"),
            ("help.n_new_key", "help.n_new_desc"),
            ("help.i_enter_open_key", "help.i_enter_open_desc"),
            ("help.d_delete_key", "help.d_delete_desc"),
            ("help.p_pin_key", "help.p_pin_desc"),
            ("help.t_tags_key", "help.t_tags_desc"),
            ("help.r_recycle_key", "help.r_recycle_desc"),
            ("help.z_archive_key", "help.z_archive_desc"),
            ("help.shift_a_archive_key", "help.shift_a_archive_desc"),
            ("help.a_unarchive_key", "help.a_unarchive_desc"),
            ("help.L_lock_key", "help.L_lock_desc"),
            ("help.ctrl_l_lock_key", "help.ctrl_l_lock_desc"),
            ("help.I_info_key", "help.I_info_desc"),
            ("help.v_versions_key", "help.v_versions_desc"),
            ("account_sync.help.account_key", "account_sync.help.account"),
            ("account_sync.help.health_key", "account_sync.health.title"),
            ("help.x_conflict_key", "help.x_conflict_desc"),
            ("help.b_inbox_key", "help.b_inbox_desc"),
            ("help.g_saved_key", "help.g_saved_desc"),
            ("help.D_duplicate_key", "help.D_duplicate_desc"),
            ("help.o_copy_key", "help.o_copy_desc"),
            ("help.O_copy_link_key", "help.O_copy_link_desc"),
            ("help.w_wrap_key", "help.w_wrap_desc"),
            ("help.l_link_key", "help.l_link_desc"),
            ("help.bracket_cycle_key", "help.bracket_cycle_desc"),
            ("help.color_cycle_key", "help.color_cycle_desc"),
            ("help.j_down_key", "help.j_down_desc"),
            ("help.k_up_key", "help.k_up_desc"),
            ("help.pageup_pagedown_key", "help.pageup_pagedown_desc"),
            ("help.ctrl_scroll_key", "help.ctrl_scroll_desc"),
            ("help.mouse_scroll_key", "help.mouse_scroll_desc"),
            ("help.question_help_key", "help.question_help_desc"),
            ("help.q_quit_key", "help.q_quit_desc"),
        ],
    ),
    (
        "help.search_mode",
        &[
            ("help.type_search_key", "help.type_search_desc"),
            ("help.search_tag_key", "help.search_tag_desc"),
            ("help.search_exclude_key", "help.search_exclude_desc"),
            ("help.search_and_key", "help.search_and_desc"),
            ("help.search_or_key", "help.search_or_desc"),
            ("help.search_phrase_key", "help.search_phrase_desc"),
            ("help.search_wildcard_key", "help.search_wildcard_desc"),
            ("help.search_exclude_tag_key", "help.search_exclude_tag_desc"),
            ("help.search_attachment_key", "help.search_attachment_desc"),
            ("help.search_archived_key", "help.search_archived_desc"),
            ("help.search_created_key", "help.search_created_desc"),
            ("help.search_modified_key", "help.search_modified_desc"),
            ("help.search_words_key", "help.search_words_desc"),
            ("help.search_color_key", "help.search_color_desc"),
            ("help.search_color_note_key", "help.search_color_note_desc"),
            ("help.search_color_tag_key", "help.search_color_tag_desc"),
            ("help.search_category_key", "help.search_category_desc"),
            ("help.enter_open_editor_key", "help.enter_open_editor_desc"),
            ("help.esc_exit_search_key", "help.esc_exit_search_desc"),
            ("help.arrows_navigate_key", "help.arrows_navigate_desc"),
            ("help.tab_search_key", "help.tab_search_desc"),
            ("help.search_tag_complete_key", "help.search_tag_complete_desc"),
            ("help.pageup_pagedown_key", "help.pageup_pagedown_desc"),
            ("help.ctrl_scroll_key", "help.ctrl_scroll_desc"),
            ("help.ctrl_s_save_search_key", "help.ctrl_s_save_search_desc"),
            ("help.ctrl_p_history_key", "help.ctrl_p_history_desc"),
        ],
    ),
    (
        "help.note_preview_view",
        &[
            ("help.enter_e_edit_key", "help.enter_e_edit_desc"),
            ("help.t_tag_mode_key", "help.t_tag_mode_desc"),
            ("account_sync.help.health_key", "account_sync.health.title"),
            ("help.question_help_key", "help.question_help_desc"),
            ("help.q_esc_save_key", "help.q_esc_save_desc"),
        ],
    ),
    (
        "help.note_preview_tag",
        &[
            ("help.type_tag_key", "help.type_tag_desc"),
            ("help.enter_add_tag_key", "help.enter_add_tag_desc"),
            ("help.backspace_remove_key", "help.backspace_remove_desc"),
            ("help.backspace_delete_key", "help.backspace_delete_desc"),
            ("help.esc_normal_key", "help.esc_normal_desc"),
        ],
    ),
    (
        "help.settings",
        &[
            ("help.jk_navigate_key", "help.jk_navigate_desc"),
            ("help.enter_edit_key", "help.enter_edit_desc"),
            ("help.settings_back_key", "help.settings_back_desc"),
            ("help.enter_save_key", "help.enter_save_desc"),
            ("help.esc_cancel_key", "help.esc_cancel_desc"),
            ("help.settings_sync_key", "help.settings_sync_desc"),
            ("help.settings_register_key", "help.settings_register_desc"),
            ("help.settings_status_key", "help.settings_status_desc"),
            ("help.settings_disconnect_key", "help.settings_disconnect_desc"),
            ("help.settings_password_key", "help.settings_password_desc"),
            ("help.pageup_pagedown_key", "account_sync.help.scroll"),
            ("account_sync.help.account_key", "account_sync.help.account"),
            ("account_sync.help.own_key", "account_sync.join.use_own"),
            ("account_sync.help.replace_key", "account_sync.replace.title"),
            ("account_sync.help.health_key", "account_sync.health.title"),
            ("help.s_q_close_key", "help.s_q_close_desc"),
        ],
    ),
    (
        "help.attachments",
        &[
            ("help.tab_focus_attachment_key", "help.tab_focus_attachment_desc"),
            ("help.plus_add_attachment_key", "help.plus_add_attachment_desc"),
            ("help.S_save_attachment_key", "help.S_save_attachment_desc"),
            ("help.a_attachments_key", "help.a_attachments_desc"),
            ("help.number_attachment_key", "help.number_attachment_desc"),
            ("help.shift_jk_attachment_key", "help.shift_jk_attachment_desc"),
            ("help.X_remove_attachment_key", "help.X_remove_attachment_desc"),
            ("help.note_images_key", "help.note_images_desc"),
        ],
    ),
    (
        "help.multi_select",
        &[
            ("help.space_select_key", "help.space_select_desc"),
            ("help.shift_v_range_key", "help.shift_v_range_desc"),
            ("help.ctrl_a_all_key", "help.ctrl_a_all_desc"),
            ("help.multi_t_tags_key", "help.multi_t_tags_desc"),
            ("help.multi_remove_tags_key", "help.multi_remove_tags_desc"),
            ("help.multi_colour_key", "help.multi_colour_desc"),
            ("help.multi_d_delete_key", "help.multi_d_delete_desc"),
            ("help.multi_z_archive_key", "help.multi_z_archive_desc"),
            ("help.multi_c_combine_key", "help.multi_c_combine_desc"),
            ("help.multi_e_export_key", "help.multi_e_export_desc"),
            ("help.esc_clear_key", "help.esc_clear_desc"),
        ],
    ),
    (
        "help.recycle_bin",
        &[
            ("help.r_restore_key", "help.r_restore_desc"),
            ("help.E_empty_key", "help.E_empty_desc"),
            ("help.esc_q_back_key", "help.esc_q_back_desc"),
        ],
    ),
    (
        "help.version_history",
        &[
            ("help.jk_navigate_key", "help.move_selection_desc"),
            ("help.shift_jk_attachment_key", "help.conflict_scroll_desc"),
            ("help.enter_restore_version_key", "help.enter_restore_version_desc"),
            ("help.esc_q_back_key", "help.esc_q_back_desc"),
        ],
    ),
    (
        "help.conflict",
        &[
            ("help.conflict_mine_key", "help.conflict_mine_desc"),
            ("help.conflict_server_key", "help.conflict_server_desc"),
            ("help.conflict_both_key", "help.conflict_both_desc"),
            ("help.conflict_tab_key", "help.conflict_tab_desc"),
            ("help.conflict_scroll_key", "help.conflict_scroll_desc"),
            ("help.esc_q_back_key", "help.esc_q_back_desc"),
        ],
    ),
    (
        "help.inbox",
        &[
            ("help.jk_navigate_key", "help.move_selection_desc"),
            ("help.inbox_accept_key", "help.inbox_accept_desc"),
            ("help.inbox_accept_all_key", "help.inbox_accept_all_desc"),
            ("help.inbox_delete_key", "help.inbox_delete_desc"),
            ("help.inbox_delete_all_key", "help.inbox_delete_all_desc"),
            ("help.esc_q_back_key", "help.esc_q_back_desc"),
        ],
    ),
    (
        "help.saved_searches",
        &[
            ("help.jk_navigate_key", "help.move_selection_desc"),
            ("help.saved_run_key", "help.saved_run_desc"),
            ("help.saved_delete_key", "help.saved_delete_desc"),
            ("help.esc_q_back_key", "help.esc_q_back_desc"),
        ],
    ),
    (
        "help.mouse",
        &[
            ("help.click_note_key", "help.click_note_desc"),
            ("help.click_tag_key", "help.click_tag_desc"),
            ("help.click_tags_key", "help.click_tags_desc"),
            ("help.scroll_key", "help.scroll_desc"),
        ],
    ),
    (
        "help.global",
        &[
            ("help.question_global_key", "help.question_global_desc"),
            ("help.ctrl_c_quit_key", "help.ctrl_c_quit_desc"),
        ],
    ),
];

/// Render the help screen showing all keyboard shortcuts
pub fn render_help(app: &mut App, frame: &mut Frame) {
    let size = frame.area();

    // Get current scroll offset
    let scroll_offset = if let AppState::Help { scroll_offset, .. } = &app.state {
        *scroll_offset
    } else {
        0
    };

    let block = Block::default()
        .title(format!("{} - {} ({})", t!("help.title"), t!("help.subtitle"), t!("help.scroll_hint")))
        .borders(Borders::ALL)
        .style(Style::default().fg(app.color_scheme.accent));

    // Keys that do nothing without an account of the kind that has them
    let has_account = crate::ui::account::cards::is_used(app);
    let sections: Vec<(&str, Vec<HelpEntry>)> = SECTIONS
        .iter()
        .map(|(title, entries)| (*title, entries.iter().filter(|(key, _)| has_account || !key.starts_with("account_sync.")).map(|(key, desc)| HelpEntry::new(key, desc)).collect()))
        .collect();

    // Determine if we should use 2-column layout (terminal width > 100)
    let use_two_columns = size.width > 100;

    // Calculate maximum key binding width across all sections
    let max_key_width = sections
        .iter()
        .flat_map(|(_, entries)| entries)
        .map(|entry| entry.key_binding.width())
        .max()
        .unwrap_or(0);

    if use_two_columns {
        // Split sections into two columns
        let mid = sections.len().div_ceil(2);
        let (left_sections, right_sections) = sections.split_at(mid);

        // Create horizontal layout
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(size);

        // Build left column text
        let left_text = build_column_text(left_sections, max_key_width, app);

        // Build right column text
        let right_text = build_column_text(right_sections, max_key_width, app);

        // Render both columns
        let left_block = Block::default()
            .title(format!("{} - {}", t!("help.title"), t!("help.subtitle")))
            .borders(Borders::ALL)
            .style(Style::default().fg(app.color_scheme.accent));

        let right_block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().fg(app.color_scheme.accent));

        let left_paragraph = Paragraph::new(left_text)
            .block(left_block)
            .wrap(Wrap { trim: false });

        let right_paragraph = Paragraph::new(right_text)
            .block(right_block)
            .wrap(Wrap { trim: false });

        // They scroll together, as far as the longer one needs
        let furthest = super::furthest_scroll(&left_paragraph, chunks[0]).max(super::furthest_scroll(&right_paragraph, chunks[1]));
        let offset = scroll_offset.min(furthest);
        keep_help_scroll(app, offset);

        frame.render_widget(left_paragraph.scroll((super::scroll_rows(offset), 0)), chunks[0]);
        frame.render_widget(right_paragraph.scroll((super::scroll_rows(offset), 0)), chunks[1]);
    } else {
        // Single column layout with scrolling
        let help_text = build_column_text(&sections, max_key_width, app);

        let paragraph = Paragraph::new(help_text)
            .block(block)
            .wrap(Wrap { trim: false });

        let offset = scroll_offset.min(super::furthest_scroll(&paragraph, size));
        keep_help_scroll(app, offset);

        frame.render_widget(paragraph.scroll((super::scroll_rows(offset), 0)), size);
    }
}

/// Remember where the text really stopped, so the way back up starts from there.
fn keep_help_scroll(app: &mut App, offset: usize) {
    if let AppState::Help { scroll_offset, .. } = &mut app.state {
        *scroll_offset = offset;
    }
}

/// Build text for a column of help sections
fn build_column_text(
    sections: &[(&str, Vec<HelpEntry>)],
    max_key_width: usize,
    app: &App,
) -> Vec<Line<'static>> {
    let mut all_lines = Vec::new();

    for (section_title, entries) in sections {
        // Add section header (convert to owned string)
        all_lines.push(Line::from(vec![
            Span::styled(
                t!(*section_title).to_string(),
                Style::default().fg(app.color_scheme.title).add_modifier(Modifier::BOLD)
            ),
        ]));

        // Add entries with dynamic spacing (already owned via format!)
        for entry in entries {
            let spacing = " ".repeat(max_key_width.saturating_sub(entry.key_binding.width()) + 2);
            all_lines.push(Line::from(format!(
                "  {}{}{}",
                entry.key_binding,
                spacing,
                entry.description
            )));
        }

        // Add blank line after section (convert to owned)
        all_lines.push(Line::from("".to_string()));
    }

    all_lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn app_on_help(scroll_offset: usize) -> App {
        let mut app = App::in_test_folder();
        app.state = AppState::Help { previous: Box::new(AppState::NoteList), scroll_offset };
        app
    }

    fn help_screen(app: &mut App, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| render_help(app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn offset(app: &App) -> usize {
        match app.state {
            AppState::Help { scroll_offset, .. } => scroll_offset,
            _ => panic!("not on the help screen"),
        }
    }

    /// The keys a row of the help screen names, from its label: `Ctrl+d/u`, `j / ↓`,
    /// `Shift+V`, `Space`. A letter after `Shift+` counts as its capital.
    fn keys_named(label: &str) -> Vec<char> {
        let mut keys = Vec::new();
        // A label that is one character is that key, `/` included
        let mut whole = label.trim().chars();
        if let (Some(key), None) = (whole.next(), whole.next()) {
            return vec![key];
        }
        for word in label.split([' ', '/', ',']).filter(|word| !word.is_empty()) {
            let shifted = word.starts_with("Shift+");
            let name = match word.rsplit_once('+') {
                Some((_, name)) if !name.is_empty() => name,
                _ => word,
            };
            match name {
                "Space" => keys.push(' '),
                "1-9" => keys.extend('1'..='9'),
                _ => {
                    let mut letters = name.chars();
                    if let (Some(key), None) = (letters.next(), letters.next()) {
                        keys.push(if shifted { key.to_ascii_uppercase() } else { key });
                    }
                }
            }
        }
        keys
    }

    /// The character keys a handler acts on: every `KeyCode::Char('x')` outside its tests.
    fn keys_handled(source: &str) -> Vec<char> {
        let code = source.split("#[cfg(test)]").next().unwrap();
        let mut keys = Vec::new();
        for (index, _) in code.match_indices("KeyCode::Char('") {
            let mut rest = code[index + "KeyCode::Char('".len()..].chars();
            if let (Some(key), Some('\'')) = (rest.next(), rest.next()) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        if code.contains("'1'..='9'") {
            keys.extend('1'..='9');
        }
        keys
    }

    fn keys_in_sections(titles: &[&str]) -> Vec<char> {
        SECTIONS
            .iter()
            .filter(|(title, _)| titles.contains(title))
            .flat_map(|(_, rows)| rows.iter())
            .flat_map(|(key, _)| keys_named(&t!(*key, locale = "en-GB")))
            .collect()
    }

    /// A key that does something and isn't on the help screen is one nobody finds. Each
    /// handler is read for the keys it matches, and each must be named in a section that
    /// covers that screen.
    #[test]
    fn every_key_a_handler_takes_is_on_the_help_screen() {
        let screens: &[(&str, &str, &[&str])] = &[
            ("note_list.rs", include_str!("../input/note_list.rs"), &[
                "help.note_list", "help.attachments", "help.multi_select", "help.recycle_bin",
                "help.version_history", "help.global",
            ]),
            ("settings.rs", include_str!("../input/settings.rs"), &["help.settings"]),
            ("locked.rs", include_str!("../input/locked.rs"), &["help.unlock_screen"]),
            ("search.rs", include_str!("../input/search.rs"), &["help.search_mode", "help.note_list"]),
            ("note_view.rs", include_str!("../input/note_view.rs"), &["help.note_preview_view", "help.note_preview_tag"]),
            ("conflict.rs", include_str!("../input/conflict.rs"), &["help.conflict"]),
            ("inbox.rs", include_str!("../input/inbox.rs"), &["help.inbox"]),
            ("saved_searches.rs", include_str!("../input/saved_searches.rs"), &["help.saved_searches"]),
        ];

        let mut missing = Vec::new();
        for (file, source, sections) in screens {
            let documented = keys_in_sections(sections);
            for key in keys_handled(source) {
                // Answers to a question asked on screen, which shows them itself. In the
                // note list the same letters are keys in their own right
                let an_answer = matches!(key, 'y' | 'Y' | 'n' | 'N') && *file != "note_list.rs";
                if !documented.contains(&key) && !an_answer {
                    missing.push(format!("{file}: '{key}'"));
                }
            }
        }
        assert!(missing.is_empty(), "keys with no row on the help screen:\n{}", missing.join("\n"));
    }

    #[test]
    fn every_help_row_has_text_in_the_base_locale() {
        for (title, rows) in SECTIONS {
            assert_ne!(t!(*title, locale = "en-GB"), *title, "{title} has no translation");
            for (key, desc) in *rows {
                assert_ne!(t!(*key, locale = "en-GB"), *key, "{key} has no translation");
                assert_ne!(t!(*desc, locale = "en-GB"), *desc, "{desc} has no translation");
            }
        }
    }

    /// Arrows and non-Latin labels are wider or narrower than their bytes.
    #[test]
    fn descriptions_line_up_whatever_the_key_label_is_made_of() {
        let sections = vec![("help.note_list", vec![
            HelpEntry { key_binding: "k / ↑".to_string(), description: "up".to_string() },
            HelpEntry { key_binding: "Enter".to_string(), description: "open".to_string() },
        ])];
        let app = app_on_help(0);
        let lines = build_column_text(&sections, 5, &app);
        let column = |line: &Line| {
            let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
            let at = text.find("up").or_else(|| text.find("open")).unwrap();
            text[..at].width()
        };
        assert_eq!(column(&lines[1]), column(&lines[2]));
    }

    /// End asks for the very bottom by asking for everything.
    #[test]
    fn scrolling_to_the_end_stops_at_the_end() {
        for width in [80, 200] {
            let mut app = app_on_help(usize::MAX);

            let screen = help_screen(&mut app, width);

            assert!(offset(&app) > 0 && offset(&app) < 1000, "{}", offset(&app));
            let text = screen.chars().filter(|c| c.is_alphanumeric()).count();
            assert!(text > 100, "the screen is nearly blank:\n{screen}");
        }
    }

    #[test]
    fn the_way_back_up_starts_from_where_the_text_stopped() {
        let mut app = app_on_help(usize::MAX);
        help_screen(&mut app, 80);
        let bottom = offset(&app);

        let mut above = app_on_help(bottom - 1);
        help_screen(&mut above, 80);

        assert_eq!(offset(&above), bottom - 1);
    }
}
