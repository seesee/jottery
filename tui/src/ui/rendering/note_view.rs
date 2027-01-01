//! Rendering for the note view (single note editing/preview)

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use rust_i18n::t;
use unicode_width::UnicodeWidthStr;

use crate::ui::app::App;
use crate::ui::state::InputMode;

/// Render note view
pub fn render_note_view(app: &App, frame: &mut Frame) {
    let size = frame.area();

    let mode_text = match app.input_mode {
        InputMode::Normal => t!("screen.mode_preview"),
        InputMode::Tag => t!("screen.mode_tag"),
        InputMode::AttachmentPath => t!("screen.mode_attachment"),
        InputMode::Insert | InputMode::SettingsEdit | InputMode::PasswordVerify
            | InputMode::BulkAddTags | InputMode::BulkRemoveTags | InputMode::BulkSetColour | InputMode::BulkExportPath
            | InputMode::SaveSearchName => t!("screen.mode_preview"), // Should not happen in note view
    };

    let block = Block::default()
        .title(t!("screen.note_title", mode = mode_text).to_string())
        .borders(Borders::ALL);

    // Help text, all of it: what is said of a note can be longer than a line
    let hint = match app.input_mode {
        _ if app.save_failed => t!("note.save_retry_hint"),
        InputMode::Normal | InputMode::Insert | InputMode::SettingsEdit | InputMode::PasswordVerify
            | InputMode::BulkAddTags | InputMode::BulkRemoveTags | InputMode::BulkSetColour | InputMode::BulkExportPath
            | InputMode::SaveSearchName => t!("note.view_hint"),
        InputMode::Tag => t!("tags.edit_hint"),
        InputMode::AttachmentPath => t!("attachment.path_hint"),
    };
    let mut help: Vec<Line> = app.error.iter()
        .map(|error| Line::styled(error.as_str(), Style::default().fg(app.color_scheme.error)))
        .collect();
    if let (Some(notice), InputMode::Normal) = (crate::ui::account::health::open_unsent_notice(app), &app.input_mode) {
        help.push(Line::from(vec![crate::ui::account::rendering::sign_span(false, &app.color_scheme), ratatui::text::Span::raw(notice)]));
    }
    help.push(Line::styled(hint.to_string(), Style::default().fg(app.color_scheme.muted)));
    let help = Paragraph::new(help).alignment(Alignment::Center).wrap(Wrap { trim: true });
    let help_height = (help.line_count(size.width.saturating_sub(2)) as u16).clamp(3, (size.height / 2).max(3));

    let constraints = vec![
        Constraint::Length(2),  // Tags display
        Constraint::Min(0),     // Note content
        Constraint::Length(help_height),
    ];

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints(constraints)
        .split(size);

    // Render tags
    let tags_label = t!("editor.tags");
    let tags_text = if app.current_tags.is_empty() {
        if matches!(app.input_mode, InputMode::Tag) {
            format!("{tags_label}: {}_", app.tag_input)
        } else {
            format!("{tags_label}: {}", t!("tags.none_hint"))
        }
    } else if matches!(app.input_mode, InputMode::Tag) {
        format!("{tags_label}: {} {}_",
            app.current_tags.iter().map(|t| format!("#{}", t)).collect::<Vec<_>>().join(" "),
            app.tag_input
        )
    } else {
        format!("{tags_label}: {}",
            app.current_tags.iter().map(|t| format!("#{}", t)).collect::<Vec<_>>().join(" ")
        )
    };

    let tags_style = if matches!(app.input_mode, InputMode::Tag) {
        Style::default().fg(app.color_scheme.accent)
    } else {
        Style::default().fg(app.color_scheme.accent_secondary)
    };

    let tags = Paragraph::new(tags_text)
        .style(tags_style);
    frame.render_widget(tags, chunks[0]);

    // Render note content with syntax highlighting
    let highlighted_text = app.syntax_highlighter.highlight(&app.note_input, app.note_syntax);
    let text = Paragraph::new(highlighted_text)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(text, chunks[1]);

    frame.render_widget(help, chunks[2]);

    // Show cursor
    if let InputMode::Tag = app.input_mode {
        // Cursor after tag input
        let tag_prefix_len = if app.current_tags.is_empty() {
            format!("{tags_label}: ").width()
        } else {
            format!("{tags_label}: {} ",
                app.current_tags.iter().map(|t| format!("#{}", t)).collect::<Vec<_>>().join(" ")
            ).width()
        };

        frame.set_cursor_position((
            chunks[0].x + tag_prefix_len as u16 + app.tag_input.width() as u16,
            chunks[0].y,
        ));
    }
}
