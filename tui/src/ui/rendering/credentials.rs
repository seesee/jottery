//! Rendering for sync credentials screens

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use rust_i18n::t;

use crate::ui::app::App;

/// Render email input for registration status check
pub fn render_input_email_for_status(app: &App, frame: &mut Frame) {
    let size = frame.area();

    // Create centered modal (60% width, 30% height)
    let modal_width = (size.width as f32 * 0.6) as u16;
    let modal_height = (size.height as f32 * 0.3) as u16;
    let modal_x = (size.width - modal_width) / 2;
    let modal_y = (size.height - modal_height) / 2;

    let modal_area = ratatui::layout::Rect {
        x: modal_x,
        y: modal_y,
        width: modal_width,
        height: modal_height,
    };

    // Create background
    frame.render_widget(
        Block::default().style(Style::default().bg(app.color_scheme.background)),
        modal_area,
    );

    // Create border block
    let block = Block::default()
        .title(format!(" {} ", t!("sync.status.check_title")))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.color_scheme.title));

    // Split into content area and help area
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .split(block.inner(modal_area));

    // Render border
    frame.render_widget(block, modal_area);

    // Render instruction text
    let instruction = Paragraph::new(Line::from(Span::styled(
        t!("sync.status.enter_email"),
        Style::default().fg(app.color_scheme.accent),
    )));
    frame.render_widget(instruction, chunks[0]);

    // Render input field
    let input = Paragraph::new(Line::from(vec![
        Span::raw(&app.credential_input),
        Span::styled("█", Style::default().fg(app.color_scheme.title)), // Cursor
    ]))
    .style(Style::default().fg(app.color_scheme.foreground));

    frame.render_widget(input, chunks[1]);

    // Render help text
    // A refused entry says why, or Enter would just appear to do nothing
    let help = match &app.error {
        Some(error) => Paragraph::new(error.as_str())
            .style(Style::default().fg(app.color_scheme.error))
            .wrap(ratatui::widgets::Wrap { trim: true }),
        None => Paragraph::new(t!("help.enter_confirm_esc_cancel"))
            .style(Style::default().fg(app.color_scheme.muted)),
    }
    .alignment(Alignment::Center);

    frame.render_widget(help, chunks[2]);
}

/// Render registration status result
pub fn render_registration_status(app: &App, frame: &mut Frame, status_message: &str) {
    let size = frame.area();

    // Create centered modal (50% width, 30% height)
    let modal_width = (size.width as f32 * 0.5) as u16;
    let modal_height = (size.height as f32 * 0.3) as u16;
    let modal_x = (size.width - modal_width) / 2;
    let modal_y = (size.height - modal_height) / 2;

    let modal_area = ratatui::layout::Rect {
        x: modal_x,
        y: modal_y,
        width: modal_width,
        height: modal_height,
    };

    // Create background
    frame.render_widget(
        Block::default().style(Style::default().bg(app.color_scheme.background)),
        modal_area,
    );

    // Create border block
    let block = Block::default()
        .title(format!(" {} ", t!("sync.status.result_title")))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.color_scheme.title));

    // Split into content area and help area
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(3)])
        .split(block.inner(modal_area));

    // Render border
    frame.render_widget(block, modal_area);

    // Render status message
    let text = Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            status_message,
            Style::default().fg(app.color_scheme.accent),
        )),
    ])
    .alignment(Alignment::Center)
    .wrap(Wrap { trim: false })
    .style(Style::default().fg(app.color_scheme.foreground));

    frame.render_widget(text, chunks[0]);

    // Render help text
    let help = Paragraph::new(t!("help.press_esc_or_enter"))
        .alignment(Alignment::Center)
        .style(Style::default().fg(app.color_scheme.muted));

    frame.render_widget(help, chunks[1]);
}

/// Render registration endpoint input
pub fn render_register_input_endpoint(app: &App, frame: &mut Frame) {
    render_registration_input_modal(
        app,
        frame,
        &t!("register.title"),
        &t!("register.enter_endpoint"),
        &app.credential_input,
        false,
    );
}

/// Render registration email input
pub fn render_register_input_email(app: &App, frame: &mut Frame) {
    render_registration_input_modal(
        app,
        frame,
        &t!("register.title"),
        &t!("register.enter_email"),
        &app.credential_input,
        false,
    );
}

/// Render registration password input
pub fn render_register_input_password(app: &App, frame: &mut Frame) {
    // Check if this is a re-entry after approval (pending registration exists)
    let is_reentry = app.db.as_ref().and_then(|db| {
        let sync_repo = crate::repository::sync::SyncRepository::new(db.connection());
        sync_repo.get_metadata().ok().flatten()
    }).map(|m| m.pending_registration_email.is_some()).unwrap_or(false);

    let prompt = if is_reentry {
        t!("register.reenter_password")
    } else {
        t!("register.enter_password")
    };
    let prompt = format!("{}\n{}", prompt, t!("register.password_differs"));

    render_registration_input_modal(
        app,
        frame,
        &t!("register.title"),
        &prompt,
        &app.credential_input,
        true,
    );
}

/// Render registration pending approval screen
pub fn render_register_pending_approval(app: &App, frame: &mut Frame, email: &str) {
    let size = frame.area();

    let modal_width = (size.width as f32 * 0.6) as u16;
    let modal_height = (size.height as f32 * 0.4) as u16;
    let modal_x = (size.width - modal_width) / 2;
    let modal_y = (size.height - modal_height) / 2;

    let modal_area = ratatui::layout::Rect {
        x: modal_x,
        y: modal_y,
        width: modal_width,
        height: modal_height,
    };

    frame.render_widget(
        Block::default().style(Style::default().bg(app.color_scheme.background)),
        modal_area,
    );

    let block = Block::default()
        .title(format!(" {} ", t!("register.pending_title")))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.color_scheme.title));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(3)])
        .split(block.inner(modal_area));

    frame.render_widget(block, modal_area);

    let text = Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            t!("register.pending_message"),
            Style::default().fg(app.color_scheme.accent),
        )),
        Line::from(""),
        Line::from(Span::styled(
            format!("{}: {}", t!("common.email"), email),
            Style::default().fg(app.color_scheme.foreground),
        )),
        Line::from(""),
        Line::from(Span::styled(
            t!("register.pending_instructions"),
            Style::default().fg(app.color_scheme.muted),
        )),
    ])
    .alignment(Alignment::Center)
    .wrap(Wrap { trim: false });

    frame.render_widget(text, chunks[0]);

    let help = Paragraph::new(t!("register.pending_help"))
        .alignment(Alignment::Center)
        .style(Style::default().fg(app.color_scheme.muted));

    frame.render_widget(help, chunks[1]);
}

/// Render registration device name input
pub fn render_register_input_device_name(app: &App, frame: &mut Frame) {
    render_registration_input_modal(
        app,
        frame,
        &t!("register.device_title"),
        &t!("register.enter_device_name"),
        &app.credential_input,
        false,
    );
}

/// Render change password modal
pub fn render_change_password(app: &App, frame: &mut Frame, step: &str) {
    let title = t!("password.change_title").to_string();
    let instruction = match step {
        "current" => t!("password.change_enter_current").to_string(),
        "new" => t!("password.change_enter_new").to_string(),
        "confirm" => t!("password.change_confirm_new").to_string(),
        _ => t!("password.enter").to_string(),
    };
    let note = crate::ui::account::cards::about_new_password(app).unwrap_or_else(|| t!("password.change_keeps_key").to_string());
    draw_input_modal(app, frame, &title, &instruction, &app.credential_input, true, Some(&note));
}

/// Helper to render a registration input modal
fn render_registration_input_modal(
    app: &App,
    frame: &mut Frame,
    title: &str,
    instruction: &str,
    input: &str,
    is_password: bool,
) {
    draw_input_modal(app, frame, title, instruction, input, is_password, None);
}

/// Draw an input modal, with a note above the keys if there's something to say.
fn draw_input_modal(
    app: &App,
    frame: &mut Frame,
    title: &str,
    instruction: &str,
    input: &str,
    is_password: bool,
    note: Option<&str>,
) {
    let size = frame.area();

    let modal_width = (size.width as f32 * 0.6) as u16;
    // A note of any length is shown whole
    let keys = t!("help.enter_confirm_esc_cancel");
    let help = Paragraph::new(ratatui::text::Text::from_iter(note.map(|note| Line::styled(note, Style::default().fg(app.color_scheme.foreground))).into_iter().chain([Line::from(keys.to_string())])))
        .alignment(Alignment::Center)
        .wrap(ratatui::widgets::Wrap { trim: true })
        .style(Style::default().fg(app.color_scheme.muted));
    let help_height = (help.line_count(modal_width.saturating_sub(2)) as u16).max(3);
    let modal_height = ((size.height as f32 * 0.35) as u16).max(help_height + 5).min(size.height);
    let modal_x = (size.width - modal_width) / 2;
    let modal_y = (size.height - modal_height) / 2;

    let modal_area = ratatui::layout::Rect {
        x: modal_x,
        y: modal_y,
        width: modal_width,
        height: modal_height,
    };

    frame.render_widget(
        Block::default().style(Style::default().bg(app.color_scheme.background)),
        modal_area,
    );

    let block = Block::default()
        .title(format!(" {} ", title))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.color_scheme.title));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(help_height),
        ])
        .split(block.inner(modal_area));

    frame.render_widget(block, modal_area);

    let instruction_widget = Paragraph::new(instruction.to_string())
        .style(Style::default().fg(app.color_scheme.accent));
    frame.render_widget(instruction_widget, chunks[0]);

    let display_value = if is_password {
        format!("{}█", "*".repeat(input.len()))
    } else {
        format!("{}█", input)
    };

    let input_widget = Paragraph::new(Line::from(vec![
        Span::styled(display_value, Style::default().fg(app.color_scheme.foreground)),
    ]))
    .style(Style::default().fg(app.color_scheme.foreground));

    frame.render_widget(input_widget, chunks[1]);

    frame.render_widget(help, chunks[2]);
}
