//! Note info modal rendering
//!
//! Renders a modal showing detailed metadata about the currently selected note.

use ratatui::{
    layout::{Alignment, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};
use rust_i18n::t;
use unicode_width::UnicodeWidthStr;

use crate::models::Note;
use crate::ui::app::App;
use crate::ui::helpers::format_datetime_metadata;
use crate::ui::rendering::modal::centered_rect;

/// The labels down the left of the modal, as translation keys.
const LABELS: [&str; 12] = [
    "info.id", "editor.created", "editor.modified", "info.synced", "info.words", "info.syntax",
    "info.colour", "editor.tags", "ui.attachments", "info.status", "info.locked_at", "info.version",
];

/// Render the note info modal
///
/// Shows detailed metadata about the currently selected note including
/// timestamps, word count, tags, attachments, and status flags.
pub fn render_note_info(app: &App, frame: &mut Frame, size: Rect) {
    if !app.show_note_info {
        return;
    }

    let filtered = app.filtered_notes();
    if filtered.is_empty() || app.selected_note >= filtered.len() {
        return;
    }

    let note = filtered[app.selected_note];

    // Calculate modal size
    let modal_width = 70.min(size.width.saturating_sub(4));
    let modal_height = 20.min(size.height.saturating_sub(4));
    let modal_area = centered_rect(modal_width, modal_height, size);

    // Clear the background area
    frame.render_widget(Clear, modal_area);

    let modal_block = Block::default()
        .title(format!(" {} ", t!("note.info_title")))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.color_scheme.accent))
        .style(Style::default().bg(app.color_scheme.background));

    let info_lines = build_info_lines(note, app);

    let modal_paragraph = Paragraph::new(info_lines)
        .block(modal_block)
        .alignment(Alignment::Left);

    frame.render_widget(modal_paragraph, modal_area);
}

/// Build the info lines for the note metadata display
fn build_info_lines<'a>(note: &Note, app: &App) -> Vec<Line<'a>> {
    let mut info_lines = vec![Line::from("")];

    // Every label ends in a colon and is padded to the widest, in whatever language
    let label_width = LABELS.iter().map(|key| t!(*key).width()).max().unwrap_or(0) + 2;
    let label = |key: &str| {
        let text = format!("{}:", t!(key));
        let padding = label_width.saturating_sub(text.width());
        format!("{text}{}", " ".repeat(padding))
    };

    // Note ID (truncated)
    let id_display = crate::models::char_prefix(&note.id, 36).to_string();
    info_lines.push(Line::from(vec![
        Span::styled(label("info.id"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(id_display, Style::default().fg(app.color_scheme.foreground)),
    ]));

    // Created date (locale-aware)
    info_lines.push(Line::from(vec![
        Span::styled(label("editor.created"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(
            format_datetime_metadata(&note.created_at),
            Style::default().fg(app.color_scheme.foreground)
        ),
    ]));

    // Modified date (locale-aware)
    info_lines.push(Line::from(vec![
        Span::styled(label("editor.modified"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(
            format_datetime_metadata(&note.modified_at),
            Style::default().fg(app.color_scheme.foreground)
        ),
    ]));

    // Synced date (locale-aware)
    let synced_str = match &note.synced_at {
        Some(dt) => format_datetime_metadata(dt),
        None => t!("info.never").to_string(),
    };
    info_lines.push(Line::from(vec![
        Span::styled(label("info.synced"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(synced_str, Style::default().fg(app.color_scheme.foreground)),
    ]));

    info_lines.push(Line::from(""));

    // Word count / character count
    let word_count = note.content.split_whitespace().count();
    let char_count = note.content.chars().count();
    info_lines.push(Line::from(vec![
        Span::styled(label("info.words"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(format!("{}", word_count), Style::default().fg(app.color_scheme.foreground)),
        Span::styled(format!("  {}: ", t!("info.characters")), Style::default().fg(app.color_scheme.muted)),
        Span::styled(format!("{}", char_count), Style::default().fg(app.color_scheme.foreground)),
    ]));

    // Syntax language
    info_lines.push(Line::from(vec![
        Span::styled(label("info.syntax"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(note.syntax_name(), Style::default().fg(app.color_scheme.accent_secondary)),
    ]));

    // Colour
    let color_str = note.color.clone().unwrap_or_else(|| t!("info.none").to_string());
    info_lines.push(Line::from(vec![
        Span::styled(label("info.colour"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(color_str, Style::default().fg(app.color_scheme.foreground)),
    ]));

    info_lines.push(Line::from(""));

    // Tags count
    info_lines.push(Line::from(vec![
        Span::styled(label("editor.tags"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(format!("{}", note.tags.len()), Style::default().fg(app.color_scheme.foreground)),
    ]));

    // Attachments count
    info_lines.push(Line::from(vec![
        Span::styled(label("ui.attachments"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(format!("{}", note.attachments.len()), Style::default().fg(app.color_scheme.foreground)),
    ]));

    // Status flags
    let mut status_parts = Vec::new();
    if note.pinned { status_parts.push(format!("📌 {}", t!("info.pinned"))); }
    if note.archived { status_parts.push(format!("📦 {}", t!("info.archived"))); }
    if note.locked { status_parts.push(format!("🔒 {}", t!("info.locked"))); }
    let status_str = if status_parts.is_empty() {
        t!("info.none").to_string()
    } else {
        status_parts.join("  ")
    };
    info_lines.push(Line::from(vec![
        Span::styled(label("info.status"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(status_str, Style::default().fg(app.color_scheme.foreground)),
    ]));

    // Locked date (if locked, locale-aware)
    if note.locked {
        if let Some(locked_at) = &note.locked_at {
            info_lines.push(Line::from(vec![
                Span::styled(label("info.locked_at"), Style::default().fg(app.color_scheme.muted)),
                Span::styled(
                    format_datetime_metadata(locked_at),
                    Style::default().fg(app.color_scheme.foreground)
                ),
            ]));
        }
    }

    // Version
    info_lines.push(Line::from(vec![
        Span::styled(label("info.version"), Style::default().fg(app.color_scheme.muted)),
        Span::styled(format!("{}", note.version), Style::default().fg(app.color_scheme.foreground)),
    ]));

    info_lines.push(Line::from(""));
    info_lines.push(Line::styled(
        t!("info.close_hint").to_string(),
        Style::default().fg(app.color_scheme.muted)
    ));

    info_lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_of_an_unknown_type_shows_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(dir.path().join("test.db"), None).unwrap();
        let mut note = Note::new("Short".to_string());
        note.set_syntax_name("drawing");

        let shown: Vec<String> = build_info_lines(&note, &app).iter().map(|line| line.to_string()).collect();

        let label = format!("{}:", t!("info.syntax"));
        let line = shown.iter().find(|line| line.starts_with(&label)).unwrap();
        assert!(line.ends_with(" drawing"), "{line}");
    }
}
