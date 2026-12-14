//! The search query language.
//!
//! One parser and one matcher, shared by the note list, the opposite-mode count and the
//! CLI. Every client follows the same rules, which are written down with test cases in
//! `docs/search-query-fixture.json`, so a saved search means the same thing everywhere.
//!
//! Supported:
//! - `#tag` has a tag containing this. `#a #b` needs both, `#a | #b` either
//! - `word` contains this. `a b` needs both, `a | b` either
//! - `"exact phrase"` contains these characters in this order
//! - `-word`, `-"a phrase"` doesn't contain this. `-#tag` doesn't have this tag
//! - `word*`, `*word` a word starts or ends with this. `*word*` contains it anywhere
//! - `has:attachment`; `archived`, `archived:true`, `archived:false` (whole words, outside quotes)
//! - `created:>DATE`, `created:<DATE`, `created:DATE..DATE`, and the same for `modified:`
//! - `words:>N`, `words:<N`, `words:N..N`
//! - `color:KEY`, `category:NAME` or `category:"TWO WORDS"`, either followed by `note` or
//!   `tag`. Two or more colours are ORed

use unicode_normalization::UnicodeNormalization;

use crate::models::{Note, UserSettings};
use crate::ui::regex;

/// Search modifiers parsed from query string
#[derive(Debug, Default)]
struct SearchModifiers {
    has_attachment: bool,
    archived: Option<bool>,
    created_after: Option<String>,
    created_before: Option<String>,
    modified_after: Option<String>,
    modified_before: Option<String>,
    word_count_min: Option<usize>,
    word_count_max: Option<usize>,
    colors: Vec<String>,           // Color keys to match
    color_target: ColorTarget,      // Where to look for colors
}

#[derive(Debug, Clone, PartialEq, Default)]
enum ColorTarget {
    #[default]
    Both,   // Match colors on notes or tags (default)
    Note,   // Match only note colors
    Tag,    // Match only tag colors
}

/// One thing a note can match.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchTerm {
    /// Anywhere in the content or tags
    Contains(String),
    /// A word starts with this
    Prefix(String),
    /// A word ends with this
    Suffix(String),
    /// A tag contains this
    Tag(String),
}

/// A token of the query, once modifiers are out of the way.
#[derive(Debug, Clone, PartialEq, Eq)]
enum QueryToken {
    Or,
    /// `archived`, `archived:true` or `archived:false`
    Archived(bool),
    Term(SearchTerm),
    ExcludeText(String),
    ExcludeTag(String),
}

/// A parsed query.
#[derive(Debug, Default)]
pub struct SearchQuery {
    /// Every group has to match, through any one of its terms
    groups: Vec<Vec<SearchTerm>>,
    exclude_text: Vec<String>,
    exclude_tags: Vec<String>,
    modifiers: SearchModifiers,
}

/// Fold case and normalise, the way every client compares text.
fn normalise(text: &str) -> String {
    text.nfc().collect::<String>().to_lowercase()
}

/// Classify a word by its wildcards. A word of only asterisks is a search for them.
fn classify_word(word: &str) -> SearchTerm {
    let value = normalise(word.trim_matches('*'));
    if value.is_empty() {
        return SearchTerm::Contains(word.to_string());
    }

    match (word.starts_with('*'), word.ends_with('*')) {
        (true, false) => SearchTerm::Suffix(value),
        (false, true) => SearchTerm::Prefix(value),
        _ => SearchTerm::Contains(value),
    }
}

fn tokenise_word(word: &str) -> QueryToken {
    // The archive modifier is these whole words and nothing else. The word "archive",
    // #archive, -archive and anything in quotes are searched for.
    match word.to_lowercase().as_str() {
        "archived" | "archived:true" => return QueryToken::Archived(true),
        "archived:false" => return QueryToken::Archived(false),
        _ => {}
    }
    if let Some(tag) = word.strip_prefix("-#").filter(|tag| !tag.is_empty()) {
        return QueryToken::ExcludeTag(normalise(tag));
    }
    if let Some(tag) = word.strip_prefix('#').filter(|tag| !tag.is_empty()) {
        return QueryToken::Term(SearchTerm::Tag(normalise(tag)));
    }
    if let Some(text) = word.strip_prefix('-').filter(|text| !text.is_empty()) {
        return QueryToken::ExcludeText(normalise(text));
    }
    QueryToken::Term(classify_word(word))
}

fn tokenise_query(query: &str) -> Vec<QueryToken> {
    let mut tokens = Vec::new();
    let mut rest = query.trim_start();

    while let Some(first) = rest.chars().next() {
        if first == '|' {
            tokens.push(QueryToken::Or);
            rest = rest[1..].trim_start();
            continue;
        }

        let negated_phrase = rest.starts_with("-\"");
        if first == '"' || negated_phrase {
            // An unclosed quote runs to the end of the query, so a phrase can be typed
            // and searched for before the closing quote is reached
            let body = &rest[if negated_phrase { 2 } else { 1 }..];
            let (phrase, after) = body.split_once('"').unwrap_or((body, ""));
            let value = normalise(phrase);

            if !value.is_empty() {
                tokens.push(if negated_phrase {
                    QueryToken::ExcludeText(value)
                } else {
                    QueryToken::Term(SearchTerm::Contains(value))
                });
            }
            rest = after.trim_start();
            continue;
        }

        let end = rest.find(|c: char| c.is_whitespace() || c == '|').unwrap_or(rest.len());
        tokens.push(tokenise_word(&rest[..end]));
        rest = rest[end..].trim_start();
    }

    tokens
}

impl SearchQuery {
    /// Parse a query. A modifier is taken out first, then what's left is tokenised.
    pub fn parse(query: &str, settings: &UserSettings) -> Self {
        let (modifiers, remaining) = take_modifiers(&query.to_lowercase(), settings);

        let mut parsed = Self { modifiers, ..Default::default() };
        let mut join_to_last_group = false;

        for token in tokenise_query(&remaining) {
            match token {
                QueryToken::Or => join_to_last_group = !parsed.groups.is_empty(),
                // A modifier, not a term: it takes no part in the groups around it
                QueryToken::Archived(archived) => parsed.modifiers.archived = Some(archived),
                QueryToken::Term(term) => {
                    match parsed.groups.last_mut().filter(|_| join_to_last_group) {
                        Some(group) => group.push(term),
                        None => parsed.groups.push(vec![term]),
                    }
                    join_to_last_group = false;
                }
                // An exclusion always applies, so it ends any OR group
                QueryToken::ExcludeText(value) => {
                    parsed.exclude_text.push(value);
                    join_to_last_group = false;
                }
                QueryToken::ExcludeTag(value) => {
                    parsed.exclude_tags.push(value);
                    join_to_last_group = false;
                }
            }
        }

        parsed
    }

    /// What the query says about the archive, if anything.
    pub fn archived(&self) -> Option<bool> {
        self.modifiers.archived
    }

    /// Whether a note matches everything except the archive, which the caller decides
    /// from `archived` and the mode it's in.
    pub fn matches(&self, note: &Note, settings: &UserSettings) -> bool {
        self.matches_modifiers(note)
            && self.matches_colour(note, settings)
            && self.matches_text(note)
    }

    fn matches_modifiers(&self, note: &Note) -> bool {
        let modifiers = &self.modifiers;

        if modifiers.has_attachment && note.attachments.is_empty() {
            return false;
        }

        let created = note.created_at.format("%Y-%m-%d").to_string();
        let modified = note.modified_at.format("%Y-%m-%d").to_string();

        if modifiers.created_after.as_ref().is_some_and(|date| created < *date)
            || modifiers.created_before.as_ref().is_some_and(|date| created > *date)
            || modifiers.modified_after.as_ref().is_some_and(|date| modified < *date)
            || modifiers.modified_before.as_ref().is_some_and(|date| modified > *date)
        {
            return false;
        }

        if modifiers.word_count_min.is_some() || modifiers.word_count_max.is_some() {
            let word_count = note.content.split_whitespace().count();
            if modifiers.word_count_min.is_some_and(|min| word_count < min)
                || modifiers.word_count_max.is_some_and(|max| word_count > max)
            {
                return false;
            }
        }

        true
    }

    fn matches_colour(&self, note: &Note, settings: &UserSettings) -> bool {
        let colours = &self.modifiers.colors;
        if colours.is_empty() {
            return true;
        }

        let is_wanted = |colour: &str| colours.iter().any(|key| key.eq_ignore_ascii_case(colour));
        let note_has_colour = note.color.as_deref().is_some_and(is_wanted);
        let tag_has_colour = || note.tags.iter().any(|tag| settings.get_tag_color(tag).is_some_and(|c| is_wanted(&c)));

        match self.modifiers.color_target {
            ColorTarget::Note => note_has_colour,
            ColorTarget::Tag => tag_has_colour(),
            ColorTarget::Both => note_has_colour || tag_has_colour(),
        }
    }

    fn matches_text(&self, note: &Note) -> bool {
        let content = normalise(&note.content);
        let tags: Vec<String> = note.tags.iter().map(|tag| normalise(tag)).collect();

        if self.exclude_text.iter().any(|term| content.contains(term.as_str()))
            || self.exclude_tags.iter().any(|term| tags.iter().any(|tag| tag.contains(term.as_str())))
        {
            return false;
        }

        let text = format!("{content} {}", tags.join(" "));
        let words: Vec<&str> = regex!(r"[\s\p{P}]+").split(&text).filter(|word| !word.is_empty()).collect();

        self.groups.iter().all(|group| group.iter().any(|term| match term {
            SearchTerm::Contains(value) => text.contains(value.as_str()),
            SearchTerm::Prefix(value) => words.iter().any(|word| word.starts_with(value.as_str())),
            SearchTerm::Suffix(value) => words.iter().any(|word| word.ends_with(value.as_str())),
            SearchTerm::Tag(value) => tags.iter().any(|tag| tag.contains(value.as_str())),
        }))
    }
}

/// Take one kind of modifier out of the query: every match of `pattern` is handed to
/// `found` and removed. Returns whether there was any.
fn take_all(query: &mut String, pattern: &regex::Regex, mut found: impl FnMut(&regex::Captures)) -> bool {
    let mut any = false;
    for caps in pattern.captures_iter(query) {
        found(&caps);
        any = true;
    }
    if any {
        *query = pattern.replace_all(query, " ").into_owned();
    }
    any
}

/// Take the first match of `pattern` out of the query and hand it to `found`.
fn take_first(query: &mut String, pattern: &regex::Regex, found: impl FnOnce(&regex::Captures)) -> bool {
    let Some(caps) = pattern.captures(query) else { return false };
    found(&caps);
    *query = pattern.replace(query, " ").into_owned();
    true
}

/// A date modifier: a range, or else an after and a before bound.
fn take_dates(
    query: &mut String,
    range: &regex::Regex,
    after_pattern: &regex::Regex,
    before_pattern: &regex::Regex,
    after: &mut Option<String>,
    before: &mut Option<String>,
) {
    if take_first(query, range, |caps| {
        *after = Some(caps[1].to_string());
        *before = Some(caps[2].to_string());
    }) {
        return;
    }
    take_first(query, after_pattern, |caps| *after = Some(caps[1].to_string()));
    take_first(query, before_pattern, |caps| *before = Some(caps[1].to_string()));
}

/// The colour keys of the categories named. A name that is no category is left out.
fn category_keys(names: &[String], settings: &UserSettings) -> Vec<String> {
    names.iter()
        .filter_map(|name| settings.get_color_key_by_display_name(&normalise(name.trim())))
        .collect()
}

/// Take the modifiers out of a lowercased query: what they ask for, and the query
/// that's left to search for. The archive modifier is not here: it is a whole word,
/// which only the tokeniser can tell (it knows what is inside quotes).
fn take_modifiers(query: &str, settings: &UserSettings) -> (SearchModifiers, String) {
    let mut modifiers = SearchModifiers::default();
    let mut rest = query.to_string();

    modifiers.has_attachment = take_all(&mut rest, regex!(r"\bhas:attachment\b"), |_| {});

    take_dates(
        &mut rest,
        regex!(r"\bcreated:(\d{4}-\d{2}-\d{2})\.\.(\d{4}-\d{2}-\d{2})\b"),
        regex!(r"\bcreated:>(\d{4}-\d{2}-\d{2})\b"),
        regex!(r"\bcreated:<(\d{4}-\d{2}-\d{2})\b"),
        &mut modifiers.created_after,
        &mut modifiers.created_before,
    );
    take_dates(
        &mut rest,
        regex!(r"\bmodified:(\d{4}-\d{2}-\d{2})\.\.(\d{4}-\d{2}-\d{2})\b"),
        regex!(r"\bmodified:>(\d{4}-\d{2}-\d{2})\b"),
        regex!(r"\bmodified:<(\d{4}-\d{2}-\d{2})\b"),
        &mut modifiers.modified_after,
        &mut modifiers.modified_before,
    );

    let mut words_min = None;
    let mut words_max = None;
    if !take_first(&mut rest, regex!(r"\bwords:(\d+)\.\.(\d+)\b"), |caps| {
        words_min = caps[1].parse().ok();
        words_max = caps[2].parse().ok();
    }) {
        take_first(&mut rest, regex!(r"\bwords:>(\d+)\b"), |caps| words_min = caps[1].parse().ok());
        take_first(&mut rest, regex!(r"\bwords:<(\d+)\b"), |caps| words_max = caps[1].parse().ok());
    }
    modifiers.word_count_min = words_min;
    modifiers.word_count_max = words_max;

    // color:KEY note, else color:KEY tag, else color:KEY. Every term of the kind found
    // is taken, and the colours named are ORed.
    let mut colour_target = None;
    let colour_kinds = [
        (regex!(r"\bcolou?r:([a-z0-9#]+)\s+note\b"), ColorTarget::Note),
        (regex!(r"\bcolou?r:([a-z0-9#]+)\s+tag\b"), ColorTarget::Tag),
        (regex!(r"\bcolou?r:([a-z0-9#]+)\b"), ColorTarget::Both),
    ];
    for (pattern, target) in colour_kinds {
        let mut keys = Vec::new();
        if take_all(&mut rest, pattern, |caps| keys.push(caps[1].to_string())) {
            modifiers.colors = keys;
            colour_target = Some(target);
            break;
        }
    }

    // category:NAME, where NAME is one word or a quoted name, then the same three kinds.
    // A category named replaces the colours above; a name that is no category is
    // still taken out, and filters nothing.
    let category_kinds = [
        (regex!(r#"\bcategory:(?:"([^"]*)"|([\p{L}\p{N}\p{M}_-]+))\s+note\b"#), ColorTarget::Note),
        (regex!(r#"\bcategory:(?:"([^"]*)"|([\p{L}\p{N}\p{M}_-]+))\s+tag\b"#), ColorTarget::Tag),
        (regex!(r#"\bcategory:(?:"([^"]*)"|([\p{L}\p{N}\p{M}_-]+))"#), ColorTarget::Both),
    ];
    for (pattern, target) in category_kinds {
        if target == ColorTarget::Both && colour_target.is_some() {
            break;
        }
        let mut names = Vec::new();
        let found = take_all(&mut rest, pattern, |caps| {
            let name = caps.get(1).or_else(|| caps.get(2)).map_or("", |m| m.as_str());
            names.push(name.to_string());
        });
        if found {
            let keys = category_keys(&names, settings);
            if !keys.is_empty() {
                modifiers.colors = keys;
                colour_target = Some(target);
            }
            break;
        }
    }

    modifiers.color_target = colour_target.unwrap_or_default();
    (modifiers, rest.split_whitespace().collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::settings::{ColorDefinition, ColorPalette};
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Fixture {
        settings: FixtureSettings,
        notes: Vec<FixtureNote>,
        cases: Vec<FixtureCase>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureSettings {
        color_palette: std::collections::HashMap<String, FixtureCategory>,
        tag_colors: std::collections::HashMap<String, String>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureCategory {
        display_name: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureNote {
        id: String,
        content: String,
        tags: Vec<String>,
        created_at: chrono::DateTime<chrono::Utc>,
        modified_at: chrono::DateTime<chrono::Utc>,
        color: Option<String>,
        #[serde(default)]
        attachment_count: usize,
        #[serde(default)]
        archived: bool,
    }

    #[derive(Deserialize)]
    struct FixtureCase {
        query: String,
        expected: Vec<String>,
    }

    /// The fixture's settings over the default palette: a key it doesn't list keeps
    /// no name, so its category is the key itself
    fn fixture_settings(fixture: &FixtureSettings) -> UserSettings {
        let mut palette = UserSettings::default_color_palette();
        for (key, category) in &fixture.color_palette {
            let definition = palette.get_mut(key).expect("the fixture names a default colour");
            definition.display_name = Some(category.display_name.clone());
        }
        UserSettings {
            color_palette: Some(palette),
            tag_colors: Some(fixture.tag_colors.clone()),
            ..UserSettings::default()
        }
    }

    fn fixture_note(entry: &FixtureNote) -> Note {
        let mut note = Note::new(entry.content.clone());
        note.tags = entry.tags.clone();
        note.created_at = entry.created_at;
        note.modified_at = entry.modified_at;
        note.color = entry.color.clone();
        note.archived = entry.archived;
        note.attachments = (0..entry.attachment_count)
            .map(|index| crate::models::Attachment {
                id: format!("{}-{index}", entry.id),
                filename: format!("file-{index}"),
                mime_type: "application/octet-stream".to_string(),
                size: 1,
                data: String::new(),
                thumbnail_data: None,
            })
            .collect();
        note
    }

    /// The cases every client runs, so a saved search means the same thing everywhere.
    /// Each is a search of the main note list: archived notes are left out unless the
    /// query asks for them, as the note list does.
    #[test]
    fn the_shared_query_fixture_passes() {
        let fixture: Fixture = serde_json::from_str(include_str!("../../docs/search-query-fixture.json")).unwrap();
        let settings = fixture_settings(&fixture.settings);

        let notes: Vec<(String, Note)> = fixture.notes.iter()
            .map(|entry| (entry.id.clone(), fixture_note(entry)))
            .collect();

        let mut failures = Vec::new();
        for case in &fixture.cases {
            let query = SearchQuery::parse(&case.query, &settings);
            let want_archived = query.archived().unwrap_or(false);
            let mut found: Vec<&str> = notes.iter()
                .filter(|(_, note)| note.archived == want_archived && query.matches(note, &settings))
                .map(|(id, _)| id.as_str())
                .collect();
            found.sort();
            let mut expected: Vec<&str> = case.expected.iter().map(String::as_str).collect();
            expected.sort();

            if found != expected {
                failures.push(format!("{:?}: found {found:?}, expected {expected:?}", case.query));
            }
        }

        assert!(failures.is_empty(), "{} of {} cases fail:\n{}", failures.len(), fixture.cases.len(), failures.join("\n"));
    }

    fn note_with(content: &str, tags: &[&str]) -> Note {
        let mut note = Note::new(content.to_string());
        note.tags = tags.iter().map(|tag| tag.to_string()).collect();
        note
    }

    fn matches(query: &str, note: &Note) -> bool {
        let settings = UserSettings::default();
        SearchQuery::parse(query, &settings).matches(note, &settings)
    }

    #[test]
    fn decomposed_text_matches_as_if_it_were_composed() {
        assert!(matches("café", &note_with("un cafe\u{301}", &[])));
    }

    #[test]
    fn archived_is_a_modifier_not_a_word() {
        let settings = UserSettings::default();

        assert_eq!(SearchQuery::parse("archived", &settings).archived(), Some(true));
        assert_eq!(SearchQuery::parse("archived:false dog", &settings).archived(), Some(false));
        assert_eq!(SearchQuery::parse("archive:yes", &settings).archived(), None);
        assert_eq!(SearchQuery::parse("\"archived\"", &settings).archived(), None);
        assert_eq!(SearchQuery::parse("#archived", &settings).archived(), None);
        assert_eq!(SearchQuery::parse("dog", &settings).archived(), None);

        assert!(matches("archived dog", &note_with("a dog", &[])));
    }

    #[test]
    fn modifiers_and_text_combine() {
        let mut note = note_with("one two three", &["work"]);
        note.created_at = "2024-06-01T00:00:00Z".parse().unwrap();

        assert!(matches("#work created:>2024-01-01", &note));
        assert!(!matches("#work created:>2025-01-01", &note));
        assert!(matches("words:>2 two", &note));
        assert!(!matches("words:<2 two", &note));
        assert!(!matches("has:attachment", &note));
    }

    fn settings_with_colours() -> UserSettings {
        let mut settings = UserSettings::default();
        let mut palette = ColorPalette::new();
        palette.insert("red".to_string(), ColorDefinition {
            light: "#ff0000".to_string(),
            dark: "#ff0000".to_string(),
            display_name: Some("Important".to_string()),
        });
        settings.color_palette = Some(palette);
        settings
    }

    #[test]
    fn a_colour_on_a_note_or_a_tag_counts() {
        let mut settings = settings_with_colours();
        settings.tag_colors = Some([("urgent".to_string(), "red".to_string())].into());

        let mut coloured = note_with("text", &[]);
        coloured.color = Some("red".to_string());
        let tagged = note_with("text", &["urgent"]);
        let plain = note_with("text", &[]);

        let query = SearchQuery::parse("color:red", &settings);
        assert!(query.matches(&coloured, &settings));
        assert!(query.matches(&tagged, &settings));
        assert!(!query.matches(&plain, &settings));

        let query = SearchQuery::parse("color:red note", &settings);
        assert!(query.matches(&coloured, &settings));
        assert!(!query.matches(&tagged, &settings));

        let query = SearchQuery::parse("color:red tag", &settings);
        assert!(!query.matches(&coloured, &settings));
        assert!(query.matches(&tagged, &settings));
    }

    #[test]
    fn test_parse_color_search_note_qualifier() {
        let modifiers = take_modifiers("color:blue note", &settings_with_colours()).0;

        assert_eq!(modifiers.colors, vec!["blue"]);
        assert_eq!(modifiers.color_target, ColorTarget::Note);
    }

    #[test]
    fn test_parse_category_search_simple() {
        let modifiers = take_modifiers("category:important", &settings_with_colours()).0;

        // "important" should map to "red" via display name
        assert_eq!(modifiers.colors, vec!["red"]);
        assert_eq!(modifiers.color_target, ColorTarget::Both);
    }

    #[test]
    fn test_parse_category_search_note_qualifier() {
        let modifiers = take_modifiers("category:important note", &settings_with_colours()).0;

        assert_eq!(modifiers.colors, vec!["red"]);
        assert_eq!(modifiers.color_target, ColorTarget::Note);
    }

    #[test]
    fn test_parse_category_search_tag_qualifier() {
        let modifiers = take_modifiers("category:important tag", &settings_with_colours()).0;

        assert_eq!(modifiers.colors, vec!["red"]);
        assert_eq!(modifiers.color_target, ColorTarget::Tag);
    }

    #[test]
    fn test_parse_category_search_invalid() {
        let modifiers = take_modifiers("category:nonexistent", &settings_with_colours()).0;

        // Should not find any colors for nonexistent category
        assert!(modifiers.colors.is_empty());
    }

    #[test]
    fn test_parse_single_color_modifier() {
        let modifiers = take_modifiers("color:red some text", &settings_with_colours()).0;

        // Should capture the color
        assert_eq!(modifiers.colors.len(), 1);
        assert_eq!(modifiers.colors[0], "red");
        assert_eq!(modifiers.color_target, ColorTarget::Both);
    }

    #[test]
    fn test_remove_modifiers_from_query() {
        let cleaned = take_modifiers("color:red important meeting", &settings_with_colours()).1;
        assert!(!cleaned.contains("color:red"));
        assert!(cleaned.contains("important"));
        assert!(cleaned.contains("meeting"));
    }

    #[test]
    fn test_remove_category_modifiers_from_query() {
        let cleaned = take_modifiers("category:important urgent task", &settings_with_colours()).1;
        assert!(!cleaned.contains("category:important"));
        assert!(cleaned.contains("urgent"));
        assert!(cleaned.contains("task"));
    }
}
