//! What a change stores on a device that hasn't joined, compared with pinned.txt. That was
//! written by the code from before there was one place for changes, and everybody runs this,
//! so a difference is a fault, not a reason to write it again. What was decided since is named
//! here, and only that is let through.

use std::fmt::Write as _;

use super::vault::{name_of, Rows, Vault, BINNINGS, CONFLICT, EDITED, EDITS, LONG, NO_CHANGES, OTHERS, PLAIN, UNHASHED};

const PINNED: &str = include_str!("pinned.txt");

/// What differs, a line for each column. A new row is given without its nulls and zeros.
fn difference(before: &Rows, after: &Rows) -> String {
    let has_row = |rows: &Rows, table: &str, id: &str| rows.keys().any(|key| key.0 == table && key.1 == id);
    let mut lines = String::new();
    let keys: std::collections::BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let mut gone = std::collections::BTreeSet::new();
    for key in keys {
        let (table, id, column) = key;
        match (before.get(key), after.get(key)) {
            (Some(was), Some(is)) if was != is => writeln!(lines, "  {table}[{id}].{column}: {was} -> {is}").unwrap(),
            (None, Some(is)) if is != "null" && is != "0" => writeln!(lines, "  + {table}[{id}].{column}: {is}").unwrap(),
            (Some(_), None) if !has_row(after, table, id) && gone.insert((table, id)) => {
                writeln!(lines, "  - {table}[{id}]").unwrap();
            }
            _ => {}
        }
    }
    lines
}

fn everything() -> String {
    let mut text = String::new();
    let mut run = |change: &str, id: &str, make: fn(&mut Vault, &str)| {
        let mut vault = Vault::new();
        let before = vault.rows();
        make(&mut vault, id);
        let about = if id.is_empty() { String::new() } else { format!(" ({})", name_of(id)) };
        write!(text, "{change}{about}\n{}\n", difference(&before, &vault.rows())).unwrap();
    };
    for (change, make) in EDITS.iter().chain(BINNINGS).chain(NO_CHANGES) {
        for id in [PLAIN, EDITED, UNHASHED, LONG, CONFLICT] {
            run(change, id, *make);
        }
    }
    for (change, id, make) in OTHERS {
        run(change, id, *make);
    }
    text
}

/// What was decided since: these also put into the history what would be in none. "Keep mine" does
/// it with the server's side, as on web and iOS, and an import with what the file replaces.
const KEEPS_MORE: [&str; 4] = ["keep mine (", "import over it (", "import something newer (", "import one that is in the bin ("];

/// The rest of what such a change stores
fn without_the_version_it_adds(stored: &str) -> String {
    let (added, rest): (Vec<&str>, Vec<&str>) = stored.lines().partition(|line| line.starts_with("  + note_versions["));
    assert!(added.iter().any(|line| line.contains(".content: ")), "{stored}");
    rest.join("\n")
}

/// This now dates its deletions when their notes went into the bin, as it runs before the first sync and
/// another device may have taken one out.
const CLEARS_THE_BIN: &str = "purge what was binned here (";

fn as_if_deleted_now(stored: &str) -> String {
    let dated = |line: &str| {
        let (column, date) = line.split_once(".deleted_at: ").filter(|(column, _)| column.starts_with("  + note_deletions["))?;
        assert_ne!(date, "\"now\"", "{stored}");
        Some(format!("{column}.deleted_at: \"now\""))
    };
    stored.lines().map(|line| dated(line).unwrap_or_else(|| line.to_string())).collect::<Vec<_>>().join("\n")
}

#[test]
fn a_device_that_has_not_joined_stores_what_it_always_did() {
    let stored = everything();
    if let Ok(path) = std::env::var("JOTTERY_WRITE_PINNED") {
        std::fs::write(path, &stored).unwrap();
    }

    let pinned: Vec<&str> = PINNED.split("\n\n").collect();
    let stored: Vec<&str> = stored.split("\n\n").collect();
    for (is, was) in stored.iter().zip(&pinned) {
        let keeps_more = KEEPS_MORE.iter().any(|change| is.starts_with(change));
        let is = if keeps_more { without_the_version_it_adds(is) } else { is.to_string() };
        let is = if is.starts_with(CLEARS_THE_BIN) { as_if_deleted_now(&is) } else { is };
        assert!(is == *was, "What was always stored:\n{was}\n\nWhat is stored now:\n{is}");
    }
    assert_eq!(stored.len(), pinned.len());
}
