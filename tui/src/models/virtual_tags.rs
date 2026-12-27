//! Virtual Tag System
//!
//! Virtual tags are special tags with prefixes that have semantic meaning.
//! They are stored with their prefix but displayed differently in the UI.
//!
//! Current virtual tags:
//! - t: or title: (title) - Custom note title
//!
//! Future virtual tags could include:
//! - d: (due date)
//! - p: (priority)
//! - etc.

use rust_i18n::t;

/// The canonical prefix for title tags (used when creating new tags)
#[allow(dead_code)]
pub const TITLE_TAG_PREFIX: &str = "t:";

/// All valid prefixes for title tags
pub const TITLE_TAG_PREFIXES: &[&str] = &["t:", "title:"];

/// Check if a tag is a title tag (matches any title prefix)
pub fn is_title_tag(tag: &str) -> bool {
    TITLE_TAG_PREFIXES.iter().any(|prefix| tag.starts_with(prefix))
}

/// Get the title value from a title tag, stripping the prefix
pub fn get_title_from_tag(tag: &str) -> Option<&str> {
    for prefix in TITLE_TAG_PREFIXES {
        if let Some(value) = tag.strip_prefix(prefix) {
            return Some(value);
        }
    }
    None
}

/// Check if a tag is a virtual tag
pub fn is_virtual_tag(tag: &str) -> bool {
    is_title_tag(tag)
}

/// Get regular (non-virtual) tags
pub fn get_regular_tags(tags: &[String]) -> Vec<&String> {
    tags.iter().filter(|t| !is_virtual_tag(t)).collect()
}

/// Get all virtual tags
#[allow(dead_code)]
pub fn get_virtual_tags(tags: &[String]) -> Vec<&String> {
    tags.iter().filter(|t| is_virtual_tag(t)).collect()
}

/// Whitespace as the title rule has it, which is JavaScript's: a byte order mark is, U+0085 isn't.
fn is_title_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// Trim a title, or a wiki link's reference to one.
pub fn trim_title(text: &str) -> &str {
    text.trim_matches(is_title_space)
}

/// The label of a line that is exactly one `![label](target)` or `[label](attachment:...)`,
/// trimmed, or None for any other line. The grammar is in `docs/note-title-fixture.json`.
fn reference_label(line: &str) -> Option<String> {
    let is_image = line.starts_with("![");
    if !(is_image || line.starts_with('[')) || !line.ends_with(')') {
        return None;
    }

    // Every character that matters is ASCII, so bytes will do
    let bytes = line.as_bytes();
    let start = if is_image { 2 } else { 1 };
    let mut end = start;
    loop {
        match *bytes.get(end)? {
            b']' => break,
            // A bracket in a label has to be escaped
            b'[' => return None,
            b'\\' => end += 2,
            _ => end += 1,
        }
    }
    if bytes.get(end + 1) != Some(&b'(') {
        return None;
    }

    let target = end + 2;
    if !is_image && !bytes[target..].starts_with(b"attachment:") {
        return None;
    }

    // The last bracket closes the target, unless something closed it earlier
    let last = bytes.len() - 1;
    let mut depth = 1;
    let mut i = target;
    while i <= last {
        match bytes[i] {
            b'\\' => i += 1,
            b'(' => depth += 1,
            b')' if i == last => return Some(unescape_label(&line[start..end])),
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return None;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// A label with `\[`, `\]` and `\\` unescaped, trimmed
fn unescape_label(label: &str) -> String {
    let mut text = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.next_if(|next| c == '\\' && matches!(next, '[' | ']' | '\\')) {
            Some(escaped) => text.push(escaped),
            None => text.push(c),
        }
    }
    trim_title(&text).to_string()
}

/// A note's title, by the rule every client shares (`docs/note-title-fixture.json`).
///
/// The first `t:` or `title:` tag gives it, trimmed, if that isn't empty. Otherwise it is
/// the first line of the content that isn't blank, without a leading run of `#` or any
/// `*`, `_` or backtick. If that line is only a picture or attachment reference, the title
/// is its label instead, and an empty label moves on to the next line.
///
/// Empty when the note has none. Used for wiki links and sorting, and never shortened.
pub fn note_title(content: &str, tags: &[String]) -> String {
    if let Some(title) = tags.iter().find_map(|tag| get_title_from_tag(tag)) {
        let title = trim_title(title);
        if !title.is_empty() {
            return title.to_string();
        }
    }

    for line in content.lines() {
        let line = trim_title(line);
        if line.is_empty() {
            continue;
        }
        match reference_label(line) {
            // A reference with an empty label counts as an empty line
            Some(label) if label.is_empty() => continue,
            Some(label) => return label,
            None => {}
        }
        let unmarked: String = line.trim_start_matches('#')
            .chars()
            .filter(|c| !matches!(c, '*' | '_' | '`'))
            .collect();
        return trim_title(&unmarked).to_string();
    }
    String::new()
}

/// The title to show for a note: its title, or "Untitled" when it has none
pub fn get_note_title(content: &str, tags: &[String]) -> String {
    let title = note_title(content, tags);
    if title.is_empty() {
        t!("note.untitled").to_string()
    } else {
        title
    }
}

/// Check if note has custom title tag
#[allow(dead_code)]
pub fn has_custom_title(tags: &[String]) -> bool {
    tags.iter().any(|t| is_title_tag(t))
}

/// Get the title tag value (without prefix), or None
#[allow(dead_code)]
pub fn get_title_tag_value(tags: &[String]) -> Option<&str> {
    tags.iter()
        .find(|t| is_title_tag(t))
        .and_then(|t| get_title_from_tag(t))
}

/// Set title tag, removing existing title tags (both t: and title: prefixes).
/// Returns new tags. Always uses the canonical 't:' prefix for new tags.
#[allow(dead_code)]
pub fn set_title_tag(tags: &[String], title: &str) -> Vec<String> {
    let mut filtered: Vec<String> = tags
        .iter()
        .filter(|t| !is_title_tag(t))
        .cloned()
        .collect();

    if !title.trim().is_empty() {
        filtered.push(format!("{}{}", TITLE_TAG_PREFIX, title.trim()));
    }

    filtered
}

/// Remove title tag. Returns new tags.
#[allow(dead_code)]
pub fn remove_title_tag(tags: &[String]) -> Vec<String> {
    tags.iter()
        .filter(|t| !is_title_tag(t))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct TitleFixture {
        cases: Vec<TitleCase>,
    }

    #[derive(serde::Deserialize)]
    struct TitleCase {
        name: String,
        content: String,
        tags: Vec<String>,
        expected: String,
    }

    /// The cases every client runs, so a wiki link, the A-Z sort and the note list
    /// name a note the same way everywhere
    #[test]
    fn the_shared_title_fixture_passes() {
        let fixture: TitleFixture =
            serde_json::from_str(include_str!("../../../docs/note-title-fixture.json")).unwrap();
        let failures: Vec<String> = fixture.cases.iter()
            .filter_map(|case| {
                let found = note_title(&case.content, &case.tags);
                (found != case.expected).then(|| format!("{}: found {found:?}, expected {:?}", case.name, case.expected))
            })
            .collect();
        assert!(failures.is_empty(), "{} of {} cases fail:\n{}", failures.len(), fixture.cases.len(), failures.join("\n"));
    }

    #[test]
    fn test_is_title_tag() {
        // t: prefix
        assert!(is_title_tag("t:My Title"));
        assert!(is_title_tag("t:"));
        // title: prefix
        assert!(is_title_tag("title:My Title"));
        assert!(is_title_tag("title:"));
        // Not title tags
        assert!(!is_title_tag("project"));
        assert!(!is_title_tag("title"));
        assert!(!is_title_tag("t"));
    }

    #[test]
    fn test_is_virtual_tag() {
        assert!(is_virtual_tag("t:My Title"));
        assert!(is_virtual_tag("title:My Title"));
        assert!(!is_virtual_tag("project"));
    }

    #[test]
    fn test_get_title_from_tag() {
        assert_eq!(get_title_from_tag("t:My Title"), Some("My Title"));
        assert_eq!(get_title_from_tag("title:My Title"), Some("My Title"));
        assert_eq!(get_title_from_tag("t:"), Some(""));
        assert_eq!(get_title_from_tag("project"), None);
    }

    #[test]
    fn test_get_regular_tags() {
        let tags = vec![
            "project".to_string(),
            "t:My Title".to_string(),
            "work".to_string(),
        ];
        let regular = get_regular_tags(&tags);
        assert_eq!(regular.len(), 2);
        assert_eq!(regular[0], "project");
        assert_eq!(regular[1], "work");

        // Also works with title: prefix
        let tags2 = vec![
            "project".to_string(),
            "title:My Title".to_string(),
        ];
        let regular2 = get_regular_tags(&tags2);
        assert_eq!(regular2.len(), 1);
    }

    #[test]
    fn test_get_note_title_with_t_prefix() {
        let content = "First line content";
        let tags = vec!["t:Custom Title".to_string(), "work".to_string()];
        assert_eq!(get_note_title(content, &tags), "Custom Title");
    }

    #[test]
    fn test_get_note_title_with_title_prefix() {
        let content = "First line content";
        let tags = vec!["title:Custom Title".to_string(), "work".to_string()];
        assert_eq!(get_note_title(content, &tags), "Custom Title");
    }

    #[test]
    fn test_get_note_title_without_tag() {
        let content = "First line content\nSecond line";
        let tags = vec!["work".to_string()];
        assert_eq!(get_note_title(content, &tags), "First line content");
    }

    #[test]
    fn test_get_note_title_empty_tag() {
        let content = "First line content";
        let tags = vec!["t:".to_string()];
        assert_eq!(get_note_title(content, &tags), "First line content");
    }

    #[test]
    fn test_has_custom_title() {
        let tags_with_t = vec!["t:Title".to_string(), "work".to_string()];
        let tags_with_title = vec!["title:Title".to_string(), "work".to_string()];
        let tags_without = vec!["work".to_string()];
        assert!(has_custom_title(&tags_with_t));
        assert!(has_custom_title(&tags_with_title));
        assert!(!has_custom_title(&tags_without));
    }

    #[test]
    fn test_set_title_tag_replaces_t_prefix() {
        let tags = vec!["project".to_string(), "t:Old".to_string()];
        let new_tags = set_title_tag(&tags, "New Title");
        assert_eq!(new_tags.len(), 2);
        assert!(new_tags.contains(&"project".to_string()));
        assert!(new_tags.contains(&"t:New Title".to_string()));
    }

    #[test]
    fn test_set_title_tag_replaces_title_prefix() {
        let tags = vec!["project".to_string(), "title:Old".to_string()];
        let new_tags = set_title_tag(&tags, "New Title");
        assert_eq!(new_tags.len(), 2);
        assert!(new_tags.contains(&"project".to_string()));
        // Always uses canonical t: prefix
        assert!(new_tags.contains(&"t:New Title".to_string()));
    }

    #[test]
    fn test_set_title_tag_empty() {
        let tags = vec!["project".to_string(), "t:Old".to_string()];
        let new_tags = set_title_tag(&tags, "");
        assert_eq!(new_tags.len(), 1);
        assert_eq!(new_tags[0], "project");
    }

    #[test]
    fn test_remove_title_tag() {
        let tags = vec!["project".to_string(), "t:Title".to_string()];
        let new_tags = remove_title_tag(&tags);
        assert_eq!(new_tags.len(), 1);
        assert_eq!(new_tags[0], "project");

        // Also removes title: prefix
        let tags2 = vec!["project".to_string(), "title:Title".to_string()];
        let new_tags2 = remove_title_tag(&tags2);
        assert_eq!(new_tags2.len(), 1);
    }
}
