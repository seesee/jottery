//! Words on screen come from the locale files.
//!
//! The locale tests compare the locale files with each other, so they cannot see
//! a string that never reached one. This scans the rendering code for string
//! literals handed straight to a widget or to `format!` and fails on any that
//! contain a word. Key names ("Esc", "j/k") and symbols are allowed: they are
//! the same in every language.

use std::fs;
use std::path::Path;

/// Calls whose first argument is drawn on screen (or builds text that is)
const SINKS: &[&str] = &[
    "Span::styled(",
    "Span::raw(",
    "Line::from(",
    "Line::styled(",
    "Line::raw(",
    "Paragraph::new(",
    ".title(",
    "format!(",
];

/// Literals that name keys or are otherwise the same in every language
/// (and "/user", the path of the user portal under the sync endpoint)
const ALLOWED: &[&str] = &[
    "Esc", "Tab", "Enter", "Space", "n/Esc", "j/k", "n/a", "Shift", "Ctrl", "Jottery", "TUI", "KB", "MB", "/user",
];

/// The source of a file without its `#[cfg(test)]` module
fn without_tests(source: &str) -> &str {
    match source.find("#[cfg(test)]") {
        Some(at) => &source[..at],
        None => source,
    }
}

/// The string literal that starts right after `at` (which points at a `"`)
fn literal_at(text: &str, at: usize) -> Option<&str> {
    let rest = text.get(at..)?;
    let rest = rest.strip_prefix('"')?;
    let mut escaped = false;
    for (index, ch) in rest.char_indices() {
        match ch {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return Some(&rest[..index]),
            _ => escaped = false,
        }
    }
    None
}

/// Whether a literal holds a word a translator would have to translate
fn has_word(literal: &str) -> bool {
    // Drop format placeholders such as {} and {name}
    let mut plain = String::new();
    let mut depth = 0;
    for ch in literal.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => plain.push(ch),
            _ => {}
        }
    }
    let trimmed = plain.trim();
    if ALLOWED.contains(&trimmed) {
        return false;
    }
    plain
        .split(|c: char| !c.is_alphabetic())
        .any(|word| word.chars().count() >= 2 && !ALLOWED.contains(&word))
}

#[test]
fn rendering_code_draws_no_untranslated_words() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui/rendering");
    let mut found = Vec::new();

    let mut files: Vec<_> = fs::read_dir(&dir)
        .expect("rendering directory")
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no rendering files found in {}", dir.display());

    for path in files {
        let source = fs::read_to_string(&path).expect("readable source");
        let code = without_tests(&source);
        for sink in SINKS {
            let mut from = 0;
            while let Some(offset) = code[from..].find(sink) {
                let start = from + offset + sink.len();
                from = start;
                // Allow whitespace or a newline between the call and its literal
                let skipped = code[start..].len() - code[start..].trim_start().len();
                let Some(literal) = literal_at(code, start + skipped) else { continue };
                if has_word(literal) {
                    let line = code[..start].lines().count();
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    found.push(format!("{name}:{line}: {sink}\"{literal}\""));
                }
            }
        }
    }

    assert!(
        found.is_empty(),
        "interface text that bypasses t!() (add a key to all 14 locale files):\n{}",
        found.join("\n")
    );
}

#[test]
fn the_scanner_catches_a_literal_and_lets_keys_through() {
    assert!(has_word("Press Esc to close"));
    assert!(has_word("Tags: {}"));
    assert!(!has_word("Esc"));
    assert!(!has_word("{}: {}"));
    assert!(!has_word("  │  "));
    assert!(!has_word("j/k"));
}
