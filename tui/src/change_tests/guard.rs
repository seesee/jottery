//! Every place that writes a synced table, or calls something that stores a row as given, is
//! on one of these lists. A new one fails the tests: a change made on this device belongs in
//! `repository/change.rs`, and only what isn't one can be added here.

use std::collections::BTreeMap;
use std::path::Path;

use regex::Regex;

/// The SQL that writes notes, versions, deletions and saved searches
const STATEMENTS: &[(&str, &str, usize)] = &[
    // Changes made here
    ("repository/change.rs", "send_history_again_if_dropped", 1),
    ("repository/change.rs", "complete_files", 1),
    ("repository/change.rs", "delete", 2),
    ("repository/change.rs", "revise", 1),
    ("repository/change.rs", "record_deletions", 1),
    ("repository/change.rs", "refuse_held_deletions", 2),
    ("repository/change.rs", "set_created_at", 1),
    ("repository/change.rs", "start_days_in_bin", 1),
    ("repository/saved_search.rs", "insert", 1),
    ("repository/saved_search.rs", "revise", 1),
    ("repository/saved_search.rs", "delete", 1),
    ("repository/note_version.rs", "insert_snapshot", 1),
    // What the changes and the arrivals below are stored with
    ("repository/note.rs", "insert", 1),
    ("repository/note.rs", "store_as_given", 1),
    ("repository/note.rs", "remove_but_for_files", 2),
    ("repository/note_version.rs", "insert_version_from_sync", 1),
    ("repository/note_version.rs", "drop_replaced_like", 1),
    ("repository/saved_search.rs", "apply_stored", 1),
    ("repository/saved_search.rs", "set_sync_state", 1),
    ("repository/sealed.rs", "record_deletion", 1),
    ("repository/sealed.rs", "take_deletion", 1),
    // What a server said about them, or has or hasn't got
    ("repository/note.rs", "mark_pushed", 2),
    ("repository/note.rs", "keep_sent_date", 1),
    ("repository/note.rs", "hold_skipped_note", 1),
    ("repository/note.rs", "mark_undelivered_pending", 1),
    ("repository/note.rs", "mark_changed_since_last_sync", 1),
    ("repository/note.rs", "mark_deletions_synced", 1),
    ("repository/note.rs", "forget_deletions", 1),
    ("repository/note.rs", "apply_held_deletions", 2),
    ("repository/note.rs", "mark_arrived_in_bin", 1),
    ("repository/note.rs", "outlast_deletion", 2),
    ("repository/note_version.rs", "mark_pushed", 1),
    ("repository/note_version.rs", "mark_all_unpushed", 1),
    ("repository/saved_search.rs", "mark_pushed", 1),
    ("repository/saved_search.rs", "mark_all_pending", 1),
    ("repository/sealed.rs", "leave", 1),
    ("repository/sealed.rs", "forget_what_was_sent", 1),
    // Of the records beside them, by a name that is only known when it runs
    ("repository/sealed.rs", "forget_problems", 1),
    ("repository/sync.rs", "clear_all", 1),
    // The same of a sealed account
    ("repository/sealed_state.rs", "set_number", 1),
    ("repository/sealed_state.rs", "take_from_server", 2),
    ("repository/sealed_state.rs", "mark_accepted", 1),
    ("repository/sealed_state.rs", "mark_earlier_accepted", 1),
    ("repository/sealed_state.rs", "mark_known", 2),
    ("repository/sealed_state.rs", "mark_unsent", 1),
    ("repository/sealed_state.rs", "send_versions_again", 1),
    ("repository/restored.rs", "compare_restored", 1),
    ("repository/sealed_state.rs", "send_what_nobody_has", 3),
    ("repository/sealed_state.rs", "put_in_conflict", 1),
    ("repository/sealed_state.rs", "put_beside", 1),
    ("repository/sealed_state.rs", "rebase_on_deletion", 1),
    ("repository/sealed_state.rs", "bin_as_deleted", 1),
    ("repository/sealed_state.rs", "mark_files_complete", 1),
    ("repository/sealed_state.rs", "keep_in_history", 1),
    ("repository/sealed_state.rs", "insert_as_read", 1),
    ("repository/sealed_state.rs", "give_new_id", 1),
    ("repository/sealed_state.rs", "put", 1),
    // A hash for a note from before there were any, and the same text under another key
    ("repository/note.rs", "set_first_hash", 1),
    ("repository/rekey.rs", "rekey_text_columns", 1),
    ("repository/rekey.rs", "rekey_saved_searches", 1),
    // One of these is of sync keys, by a name that is only known when it runs
    ("repository/rekey.rs", "rekey_sealed_state", 2),
    // Only tests have these
    ("repository/note.rs", "hard_delete", 2),
    ("repository/note_version.rs", "delete_versions_for_note", 1),
    // As a device joins one with notes from before
    ("repository/joining.rs", "begin_joining", 2),
    ("repository/joining.rs", "prepare_notes", 1),
    ("repository/joining.rs", "prepare_searches", 1),
    ("repository/joining.rs", "mark_brought", 2),
    ("repository/joining.rs", "forget_brought", 2),
    ("repository/joining.rs", "drop_old_deletion", 1),
    ("repository/joining.rs", "finish_joining", 1),
    ("repository/joining.rs", "forget_only_missing", 2),
    ("repository/sealed_state.rs", "mark_only_missing", 1),
    ("repository/joining.rs", "leave_in_bin", 1),
];

/// Who calls the functions that store a row as it's given
const CALLS: &[(&str, &str, usize)] = &[
    ("repository/change.rs", "change", 2),
    ("repository/change.rs", "give_first_token", 1),
    ("repository/change.rs", "record_deletions", 1),
    ("repository/change.rs", "settle", 1),
    ("repository/change.rs", "settle_for_servers_side", 1),
    ("repository/change.rs", "settle_for_deletion", 1),
    ("repository/note.rs", "create", 1),
    // From a server
    ("ui/operations/sync.rs", "take_remote_note", 1),
    ("ui/operations/sync.rs", "create_remote_note", 1),
    ("ui/operations/sync.rs", "apply_remote_note", 1),
    ("ui/operations/sync.rs", "apply_remote_version", 1),
    ("ui/operations/sync.rs", "apply_remote_saved_searches", 1),
    ("ui/operations/sync.rs", "record_push", 1),
    ("ui/operations/sync.rs", "hold_remote_deletions", 1),
    ("ui/operations/sync.rs", "settle_held_deletions", 1),
    ("ui/operations/sync.rs", "apply_held_deletions", 1),
    ("ui/input/note_list.rs", "handle_note_list_key", 1),
    ("ui/operations/sync.rs", "with_hash", 1),
    // From the server of a sealed account, or by what it said
    ("repository/change.rs", "refuse_held_deletions", 1),
    ("repository/note.rs", "apply_held_deletions", 1),
    ("repository/sealed_state.rs", "bin_as_deleted", 1),
    ("repository/sealed_state.rs", "mark_unsent", 1),
    ("repository/sealed_state.rs", "rebase_on_deletion", 1),
    ("repository/sealed_state.rs", "take_from_server", 3),
    ("sealed_sync/notes.rs", "conflict", 1),
    ("sealed_sync/notes.rs", "delete", 1),
    ("sealed_sync/notes.rs", "ignore", 1),
    ("sealed_sync/notes.rs", "push", 1),
    ("sealed_sync/notes.rs", "rebase", 3),
    ("sealed_sync/notes.rs", "stand_beside", 1),
    ("sealed_sync/notes.rs", "resend_deletion", 1),
    ("sealed_sync/notes.rs", "take_over", 3),
    ("sealed_sync/notes.rs", "with_same_state", 3),
    ("sealed_sync/pull.rs", "ask_for_skipped", 1),
    ("sealed_sync/push.rs", "deletion_accepted", 3),
    ("sealed_sync/push.rs", "note_accepted", 4),
    ("sealed_sync/push.rs", "send_deletions", 1),
    ("sealed_sync/searches.rs", "apply_search", 2),
    ("sealed_sync/searches.rs", "take", 1),
    ("sealed_sync/versions.rs", "store_version", 2),
    ("sealed_sync/versions.rs", "version_accepted", 1),
    // As a device joins one with notes from before
    ("repository/joining.rs", "drop_old_deletion", 1),
    ("repository/joining.rs", "finish_joining", 1),
    ("repository/joining.rs", "part_open_conflicts", 1),
    ("repository/joining.rs", "send_old_deletion", 1),
    // A copy of a note that can't move as it is
    ("sealed_move/copies.rs", "try_to_keep_copy", 2),
    // From a backup
    ("backup.rs", "restore_backup", 5),
    ("repository/restored.rs", "restore_joined", 8),
    // A conflict settled on a device that hasn't joined
    ("ui/operations/sync.rs", "resolve_keep_local", 1),
    ("ui/operations/sync.rs", "resolve_keep_server", 1),
    ("ui/operations/sync.rs", "resolve_keep_both", 1),
];

const STORING_AS_GIVEN: &str = r"(store_as_given|create_as_given|insert_version_from_sync|apply_stored|set_sync_state|record_deletion|take_deletion|outlast_deletion|apply_held_deletions|set_first_hash|take_from_server|insert_from_server|insert_unless_kept|rebase_on_deletion|bin_as_deleted|mark_accepted|mark_earlier_accepted|mark_known|mark_unsent|send_versions_again|put_beside|put_in_conflict|keep_in_history|give_new_id)";

/// Rust source as its code, without strings and comments, and its strings. Both keep their
/// place, so that a string can be told to be in a function.
fn code_and_strings(source: &str) -> (String, Vec<(usize, String)>) {
    let token = Regex::new(
        r##"(?s)//[^\n]*|/\*.*?\*/|r#"(?P<raw>.*?)"#|"(?P<plain>(?:[^"\\]|\\.)*)"|'(?:[^'\\]|\\[^u]|\\u\{\w+\})'"##,
    ).unwrap();
    let mut code = source.as_bytes().to_vec();
    let mut strings = Vec::new();
    for found in token.captures_iter(source) {
        let whole = found.get(0).unwrap();
        if let Some(text) = found.name("raw").or(found.name("plain")) {
            strings.push((whole.start(), text.as_str().replace("\\\n", " ").replace("\\n", " ").replace("\\\"", "\"")));
        }
        code[whole.range()].iter_mut().filter(|byte| **byte != b'\n').for_each(|byte| *byte = b' ');
    }
    (String::from_utf8(code).unwrap(), strings)
}

type Places = BTreeMap<(String, String), usize>;

/// Where a file writes a synced table, and where it uses what stores as given.
fn places(name: &str, source: &str, statements: &mut Places, calls: &mut Places) {
    let source = source.split("\n#[cfg(test)]\nmod tests").next().unwrap();
    let (code, strings) = code_and_strings(source);
    let function = Regex::new(r"\bfn\s+(\w+)").unwrap();
    let within = |place: usize| {
        let last = function.captures_iter(&code[..place]).last().map_or("", |found| found.get(1).unwrap().as_str());
        (name.to_string(), last.to_string())
    };

    // To a synced table, or to one that's only named when it runs. SQL is in capitals here,
    // which tells the latter from a message about updating something.
    let verb = r"(?:UPDATE(?:\s+OR\s+\w+)?|(?:INSERT|REPLACE)(?:\s+OR\s+\w+)?\s+INTO|DELETE\s+FROM)";
    let write = Regex::new(&format!(
        r#"(?i:\b{verb}\s+(?:main\s*\.\s*)?["'`\[]?(?:notes|note_versions|note_deletions|saved_searches)\b)|\b{verb}\s*(?:["'`\[]?\{{|$)"#,
    )).unwrap();
    for (place, text) in &strings {
        let count = write.find_iter(text).count();
        if count > 0 {
            *statements.entry(within(*place)).or_default() += count;
        }
    }
    let call = Regex::new(&format!(r"(fn\s+)?\b{STORING_AS_GIVEN}\b")).unwrap();
    for found in call.captures_iter(&code).filter(|found| found.get(1).is_none()) {
        *calls.entry(within(found.get(0).unwrap().start())).or_default() += 1;
    }
}

fn listed(list: &[(&str, &str, usize)]) -> Places {
    list.iter().map(|(file, function, count)| ((file.to_string(), function.to_string()), *count)).collect()
}

fn read_sources(folder: &Path, root: &Path, read: &mut impl FnMut(&str, &str)) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read_sources(&path, root, read);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let name = path.strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
            read(&name, &std::fs::read_to_string(&path).unwrap());
        }
    }
}

#[test]
fn nothing_else_writes_a_synced_item() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (mut statements, mut calls) = (Places::new(), Places::new());
    read_sources(&root, &root, &mut |name, source| {
        // These are tests as a whole
        if !name.starts_with("change_tests/") && !name.starts_with("sealed_sync_tests/") && !["sealed_fixtures.rs", "test_support.rs"].contains(&name) {
            places(name, source, &mut statements, &mut calls);
        }
    });

    assert_eq!(statements, listed(STATEMENTS), "SQL that writes a synced table");
    assert_eq!(calls, listed(CALLS), "Calls that store a synced item as it's given");
}

#[test]
fn the_guard_sees_every_spelling() {
    let found = |source: &str| {
        let (mut statements, mut calls) = (Places::new(), Places::new());
        places("a.rs", source, &mut statements, &mut calls);
        (statements.values().sum::<usize>(), calls.values().sum::<usize>())
    };
    for sql in [
        "UPDATE notes SET pinned = 1", "update  notes set pinned = 1", "UPDATE OR IGNORE notes SET x = 1",
        "INSERT INTO note_versions (a) VALUES (1)", "INSERT OR REPLACE INTO note_deletions (id) VALUES (1)",
        "REPLACE INTO saved_searches VALUES (1)", "DELETE FROM notes", "delete from\n   notes",
        "UPDATE main.notes SET x = 1", "UPDATE \\\"notes\\\" SET x = 1", "UPDATE [notes] SET x = 1", "UPDATE `notes` SET x = 1",
        "UPDATE {table} SET x = 1", "UPDATE \\\n   notes SET x = 1", "UPDATE ", "DELETE FROM", "INSERT INTO \\\"{table}\\\" VALUES (1)",
        "DELETE FROM held_deletions; DELETE FROM notes",
    ] {
        assert_eq!(found(&format!("fn a() {{ run(\"{sql}\") }}")).0, 1, "{sql}");
    }
    assert_eq!(found("fn a() { run(r#\"UPDATE \"notes\" SET x = 1\"#) }").0, 1);
    for call in ["repo.store_as_given(&note, key)", "repo\n  .store_as_given\n(&note)", "NoteRepository::store_as_given(repo, &note)", "run(NoteRepository::apply_stored)"] {
        assert_eq!(found(&format!("fn a() {{ {call} }}")).1, 1, "{call}");
    }
    for nothing in [
        "// UPDATE notes SET x = 1, store_as_given", "/* \"UPDATE notes SET x\" */", "fn store_as_given() {}",
        "fn a() { run(\"UPDATE held_deletions SET x = 1\") }", "fn a() { run(\"SELECT * FROM notes\") }",
        "fn a() { let quote = '\"'; } // UPDATE notes", "fn a() { say(\"Failed to update note {}\") }",
    ] {
        assert_eq!(found(nothing), (0, 0), "{nothing}");
    }
}
