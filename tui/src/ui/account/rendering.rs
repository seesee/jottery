//! Draws the dialogues, the line in the note list and the cards in Settings.

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph};
use ratatui::Frame;
use rust_i18n::t;

use super::cards::{all, can_replace_key, has_health, top};
use super::view::{build, Place, Row, Tone, View};
use super::{texts::say, Dialog};
use crate::ui::app::App;
use crate::ui::helpers::{display_width, truncate_to_width};
use crate::ui::rendering::modal::centered_rect;
use crate::ui::ColorScheme;

const WIDTH: u16 = 76;
/// Borders, and a column beside each
const SIDES: u16 = 4;
/// The text has this many lines at least, whatever is to type and to press
const LEAST_TEXT: usize = 2;

fn style_of(tone: Tone, scheme: &ColorScheme) -> Style {
    let plain = Style::default().fg(scheme.foreground);
    match tone {
        Tone::Plain | Tone::Quiet => plain,
        Tone::Strong | Tone::Warning | Tone::Bad => plain.add_modifier(Modifier::BOLD),
    }
}

/// Only the sign has the colour: the light schemes have some in which a sentence can hardly be read
pub fn sign_span(is_bad: bool, scheme: &ColorScheme) -> Span<'static> {
    Span::styled("⚠ ", Style::default().fg(if is_bad { scheme.error } else { scheme.warning }).add_modifier(Modifier::BOLD))
}

/// Said in a sign too, as colours say nothing to some
fn sign_of(tone: Tone) -> &'static str {
    match tone {
        Tone::Warning | Tone::Bad => "⚠ ",
        _ => "",
    }
}

/// Break a text into lines of this width: at spaces, and between characters that fill two columns
fn wrapped(text: &str, width: usize) -> Vec<String> {
    /// None of these begins a line
    const CLOSING: &str = "。、，．！？）」』：；ー";
    let is_wide = |letter: char| display_width(letter.encode_utf8(&mut [0; 4])) > 1;
    let mut lines = Vec::new();
    let mut line = String::new();
    // Where the line could end, and where the next one would begin
    let mut end: Option<(usize, usize)> = None;
    for letter in text.chars() {
        if is_wide(letter) && !CLOSING.contains(letter) && !line.is_empty() {
            end = Some((line.len(), line.len()));
        }
        line.push(letter);
        if display_width(line.trim_end()) > width.max(2) {
            let (until, from) = end.take().filter(|(until, _)| *until > 0).unwrap_or((line.len() - letter.len_utf8(), line.len() - letter.len_utf8()));
            let rest = line[from..].to_string();
            line.truncate(until);
            lines.push(std::mem::replace(&mut line, rest));
        }
        if letter == ' ' {
            end = Some((line.trim_end().len(), line.len()));
        }
    }
    lines.push(line.trim_end().to_string());
    lines
}

fn lines_of(row: &Row, width: usize, is_selected: bool, scheme: &ColorScheme) -> Vec<Line<'static>> {
    let mark = match row.item {
        Some(_) if is_selected => Span::raw("→ "),
        Some(_) => Span::raw("  "),
        None if sign_of(row.tone).is_empty() => Span::raw(""),
        None => sign_span(row.tone == Tone::Bad, scheme),
    };
    let style = if is_selected { Style::default().fg(scheme.accent).add_modifier(Modifier::BOLD) } else { style_of(row.tone, scheme) };
    let before = row.indent + display_width(&mark.content);
    wrapped(&row.text, width.saturating_sub(before)).into_iter().enumerate()
        .map(|(at, text)| {
            let start = if at == 0 { vec![Span::raw(" ".repeat(row.indent)), mark.clone()] } else { vec![Span::raw(" ".repeat(before))] };
            Line::from([start, vec![Span::raw(text)]].concat()).style(style)
        })
        .collect()
}

/// The dialogue that is open, over whatever is there
pub fn render_dialog(app: &App, frame: &mut Frame) {
    let (Some(view), Some(dialog)) = (build(app), &app.account.dialog) else { return };
    let scheme = &app.color_scheme;
    let area = frame.area();
    let width = WIDTH.min(area.width);
    let inside = usize::from(width.saturating_sub(SIDES)).max(1);

    let mut text = Vec::new();
    let mut selected = 0..0;
    let at = dialog.selected.min(view.items().saturating_sub(1));
    for row in &view.rows {
        let is_selected = row.item == Some(at);
        let lines = lines_of(row, inside, is_selected, scheme);
        if is_selected {
            selected = text.len()..text.len() + lines.len();
        }
        text.extend(lines);
    }
    let (below, cursor) = bottom(&view, dialog, inside, scheme);

    let height = (text.len() + below.len() + 2).min(usize::from(area.height));
    let room = height.saturating_sub(2);
    let shown = room.saturating_sub(below.len()).max(LEAST_TEXT.min(room));
    let furthest = text.len().saturating_sub(shown);
    let from = match dialog.scroll {
        Some(from) => from.min(furthest),
        // As far as the item that is selected, with what is above the first
        None if view.items() > 0 && at > 0 => selected.end.saturating_sub(shown).min(furthest),
        None => 0,
    };
    dialog.shown_from.set(from);

    let place = centered_rect(width, height as u16, area);
    // With the column before it, or a wide letter that reaches into the border would take it away
    let beside = u16::from(place.x > 0);
    frame.render_widget(Clear, Rect { x: place.x - beside, width: place.width + beside, ..place });
    let colour = match view.tone {
        Tone::Warning | Tone::Bad => scheme.warning,
        _ => scheme.accent,
    };
    let title = truncate_to_width(&format!("{}{}", sign_of(view.tone), view.title), inside.saturating_sub(2));
    let mut block = Block::default()
        .title(Line::styled(format!(" {title} "), Style::default().fg(scheme.title).add_modifier(Modifier::BOLD)))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(colour))
        .padding(Padding::horizontal(1))
        .style(Style::default().bg(scheme.background).fg(scheme.foreground));
    if furthest > 0 {
        let more = format!(" {}–{}/{} ↑↓ ", from + 1, (from + shown).min(text.len()), text.len());
        block = block.title_bottom(Line::styled(more, Style::default().fg(scheme.foreground)).right_aligned());
    }
    let inner = block.inner(place);
    frame.render_widget(block, place);
    let text: Vec<Line> = text.into_iter().skip(from).take(shown).collect();
    let text_height = (text.len() as u16).min(inner.height);
    frame.render_widget(Paragraph::new(text), Rect { height: text_height, ..inner });
    let rest = Rect { y: inner.y + text_height, height: inner.height - text_height, ..inner };
    frame.render_widget(Paragraph::new(below), rest);
    if let Some((x, y)) = cursor {
        if y < usize::from(rest.height) {
            frame.set_cursor_position((rest.x + (x as u16).min(rest.width.saturating_sub(1)), rest.y + y as u16));
        }
    }
}

/// What stays in sight however long the text is: what went wrong, what is typed, and the buttons.
/// With where the cursor is.
fn bottom(view: &View, dialog: &Dialog, width: usize, scheme: &ColorScheme) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
    let mut lines = Vec::new();
    let mut cursor = None;
    let focus = view.place(dialog.focus);
    if !view.notice.is_empty() {
        lines.push(Line::default());
        lines.extend(view.notice.iter().flat_map(|row| lines_of(row, width, false, scheme)));
    }
    for (at, label) in view.fields.iter().enumerate() {
        let is_focused = focus == Place::Field(at);
        lines.push(Line::default());
        let label = Row { text: label.clone(), tone: if is_focused { Tone::Strong } else { Tone::Plain }, ..Row::default() };
        lines.extend(lines_of(&label, width, false, scheme));
        // The end of a long one is what is being typed
        let typed = "*".repeat(dialog.inputs[at].chars().count().min(width.saturating_sub(3)));
        if is_focused {
            cursor = Some((2 + typed.len(), lines.len()));
        }
        lines.push(Line::styled(format!("{} {typed}", if is_focused { ">" } else { " " }), Style::default().fg(scheme.accent)));
    }
    if let Some(problem) = &view.problem {
        lines.extend(lines_of(&Row { text: problem.clone(), tone: Tone::Bad, ..Row::default() }, width, false, scheme));
    }
    let chosen = Style::default().fg(scheme.background).bg(scheme.accent).add_modifier(Modifier::BOLD);
    if let Some((label, is_ticked)) = &view.tick {
        lines.push(Line::default());
        let style = if focus == Place::Tick { chosen } else { Style::default().fg(scheme.foreground) };
        let mark = if focus == Place::Tick { "▶" } else { " " };
        for (at, text) in wrapped(label, width.saturating_sub(6)).into_iter().enumerate() {
            let start = if at > 0 { "      ".to_string() } else { format!("{mark} [{}] ", if *is_ticked { "✓" } else { " " }) };
            lines.push(Line::styled(format!("{start}{text}"), style));
        }
    }
    if !view.buttons.is_empty() {
        lines.push(Line::default());
        let mut row: Vec<Span> = Vec::new();
        let mut taken = 0;
        for (at, (label, _)) in view.buttons.iter().enumerate() {
            let is_focused = focus == Place::Button(at);
            let label = truncate_to_width(label, width.saturating_sub(6));
            let text = format!("{}[ {label} ]", if is_focused { "▶" } else { " " });
            let needs = display_width(&text) + 1;
            if taken > 0 && taken + needs > width {
                lines.push(Line::from(std::mem::take(&mut row)));
                taken = 0;
            }
            taken += needs;
            row.push(Span::styled(text, if is_focused { chosen } else { Style::default().fg(scheme.accent) }));
            row.push(Span::raw(" "));
        }
        lines.push(Line::from(row));
        let mut hints = vec![format!("Tab: {}", t!("status_bar.switch")), format!("Enter: {}", t!("status_bar.select"))];
        if view.escape.is_some() {
            hints.push(format!("Esc: {}", t!("status_bar.close")));
        }
        lines.push(Line::styled(truncate_to_width(&hints.join(" | "), width), Style::default().fg(scheme.foreground)));
    }
    (lines, cursor)
}

/// What the note list says above its status bar: one line, or a few where that isn't wide enough
pub fn notice(app: &App, width: u16) -> Vec<Line<'static>> {
    let Some(card) = top(app) else { return Vec::new() };
    let scheme = &app.color_scheme;
    let width = usize::from(width);
    let sign = (!sign_of(card.tone).is_empty()).then(|| sign_span(false, scheme));
    let before = if sign.is_some() { 2 } else { 0 };
    let bold = Style::default().fg(scheme.foreground).add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line> = wrapped(&card.title, width.saturating_sub(before)).into_iter().map(|text| Line::styled(text, bold)).collect();
    if let (Some(sign), Some(first)) = (sign, lines.first_mut()) {
        first.spans.insert(0, sign);
    }
    let Some((key, action)) = card.keys.first() else { return lines };
    let action = Span::styled(format!("{key}: {action}"), Style::default().fg(scheme.accent));
    match lines.last_mut().filter(|last| last.width() + 3 + action.width() <= width) {
        Some(last) => last.spans.extend([Span::styled(" | ", Style::default().fg(scheme.muted)), action]),
        None => lines.push(Line::from(action)),
    }
    lines
}

/// The cards for Settings, and what else can be done with the account
pub fn settings_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let scheme = &app.color_scheme;
    let mut lines = Vec::new();
    let keys = |keys: &[(char, String)]| {
        let text = keys.iter().map(|(key, action)| format!("{key}: {action}")).collect::<Vec<_>>().join(" | ");
        Line::styled(format!("  {text}"), Style::default().fg(scheme.accent).add_modifier(Modifier::BOLD))
    };
    for card in all(app) {
        let tone = if sign_of(card.tone).is_empty() { Tone::Strong } else { card.tone };
        lines.extend(lines_of(&Row { text: card.title, tone, ..Row::default() }, width.into(), false, scheme));
        for text in card.body {
            lines.extend(lines_of(&Row { text, indent: 2, ..Row::default() }, width.into(), false, scheme));
        }
        if !card.keys.is_empty() {
            lines.push(keys(&card.keys));
        }
        lines.push(Line::default());
    }
    lines
}

/// What can be done with a sealed account at any time, for the list of keys in Settings
pub fn settings_keys(app: &App) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if has_health(app) {
        lines.push(Line::from(format!("  • H: {}", say("health.title"))));
    }
    if can_replace_key(app) {
        lines.push(Line::from(format!("  • K: {}", say("replace.title"))));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_loses_nothing_as_it_is_broken_into_lines() {
        for (text, width) in [("one two three four", 9), ("unbreakableandlong", 5), ("あなたのメモは安全です。続けます", 10), ("", 4), ("a  b", 1)] {
            let lines = wrapped(text, width);
            let letters = |text: &str| text.chars().filter(|letter| !letter.is_whitespace()).collect::<String>();
            assert_eq!(letters(&lines.concat()), letters(text));
            assert!(lines.iter().all(|line| display_width(line) <= width.max(2)), "{lines:?}");
        }
        assert_eq!(wrapped("one two three four", 9), ["one two", "three", "four"]);
    }
}
