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

    let constraints = vec![
        Constraint::Length(2),  // Tags display
        Constraint::Min(0),     // Note content
        Constraint::Length(3),  // Help text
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

    // Help text
    let help = match app.input_mode {
        InputMode::Normal | InputMode::Insert | InputMode::SettingsEdit | InputMode::PasswordVerify
            | InputMode::BulkAddTags | InputMode::BulkRemoveTags | InputMode::BulkSetColour | InputMode::BulkExportPath
            | InputMode::SaveSearchName => {
            Paragraph::new(t!("note.view_hint").to_string())
                .style(Style::default().fg(app.color_scheme.muted))
                .alignment(Alignment::Center)
        }
        InputMode::Tag => {
            Paragraph::new(t!("tags.edit_hint").to_string())
                .style(Style::default().fg(app.color_scheme.muted))
                .alignment(Alignment::Center)
        }
        InputMode::AttachmentPath => {
            Paragraph::new(t!("attachment.path_hint").to_string())
                .style(Style::default().fg(app.color_scheme.muted))
                .alignment(Alignment::Center)
        }
    };
    let help = match &app.error {
        Some(error) => Paragraph::new(vec![
            Line::styled(error.as_str(), Style::default().fg(app.color_scheme.error)),
            Line::styled(t!("note.save_retry_hint").to_string(), Style::default().fg(app.color_scheme.muted)),
        ])
        .alignment(Alignment::Center),
        None => help,
    };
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
