//! What a backup or a file replaces goes into the note's history, on a device that hasn't joined
//! a sealed account as on one that has. An edit that no server has seen is nowhere else.

use std::collections::BTreeSet;


use super::joined::{sealed_conflict, set_conflict};
use super::vault::{Choice, Vault, BINNED, CONFLICT, EDITED, GENERATION, PLAIN};
use serde_json::json;

use crate::backup::{create_backup, restore_backup, BackupData, RestoreKeys};
use crate::crypto::CryptoService;
use crate::export::ImportStrategy;
use crate::models::Note;
use crate::repository::note_version::VersionReason;

fn back_up(vault: &Vault) -> BackupData {
    crate::vault::store_local_envelope(vault.conn(), &CryptoService::new(), &crate::test_support::made_up(), &vault.key).unwrap();
    create_backup(vault.app.db.as_ref().unwrap(), &vault.key, None).unwrap()
}

/// From another vault, or an earlier state of this one
fn restore(vault: &mut Vault, backup: &BackupData, backups_key: [u8; 32]) {
    let mut keys = RestoreKeys::within(backups_key);
    keys.vault_key = vault.key;
    restore_backup(vault.app.db.as_ref().unwrap(), backup, &keys, None).unwrap();
    crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
}

/// The texts in a note's history, the latest first, each with whether only this device has it
fn history(vault: &Vault, id: &str) -> Vec<(String, bool)> {
    vault.versions().get_versions_for_note(id, &vault.key).unwrap().into_iter()
        .map(|version| (version.content.clone(), version.is_device_only()))
        .collect()
}

fn texts(vault: &Vault, id: &str) -> BTreeSet<String> {
    history(vault, id).into_iter().map(|(text, _)| text).collect()
}

fn give(vault: &Vault, id: &str, change: impl FnOnce(&mut Note)) {
    let mut note = vault.note(id);
    change(&mut note);
    vault.notes().store_as_given(&note, &vault.key).unwrap();
}

fn forget_history(vault: &Vault) {
    vault.conn().execute("DELETE FROM note_versions", []).unwrap();
}

const EARLIER: &str = "An earlier text";

/// What is different in a note from what replaces it, and whether a history keeps it
type Difference = (&'static str, fn(&mut Note), bool);

#[test]
fn a_restore_keeps_the_unsent_text_that_it_replaces() {
    let mut vault = Vault::new();
    let backup = back_up(&vault);
    vault.save(EDITED, "Unsent", &["Work"]);
    let (key, before) = (vault.key, history(&vault, EDITED));
    assert!(!texts(&vault, EDITED).contains("Unsent"));

    restore(&mut vault, &backup, key);
    assert_eq!(vault.note(EDITED).content, "Edited");
    let after = history(&vault, EDITED);
    assert_eq!(after.iter().filter(|version| !before.contains(version)).collect::<Vec<_>>(), [&("Unsent".to_string(), true)]);

    // The same backup again replaces nothing, nor does the text go in twice once it's back
    restore(&mut vault, &backup, key);
    assert_eq!(history(&vault, EDITED), after);
    give(&vault, EDITED, |note| note.content = "Unsent".to_string());
    restore(&mut vault, &backup, key);
    assert_eq!(history(&vault, EDITED), after);
}

/// A note that is as the backup has it, but for what no history keeps, has nothing to lose.
#[test]
fn a_restore_keeps_what_a_history_shows_and_that_once() {
    let mut vault = Vault::new();
    let (backup, key) = (back_up(&vault), vault.key);
    let changes: [Difference; 7] = [
        ("nothing", |_| {}, false),
        ("pinned", |note| note.pinned = !note.pinned, false),
        ("the text", |note| note.content = "Another".to_string(), true),
        ("the tags", |note| note.tags.push("Another".to_string()), true),
        ("the colour", |note| note.color = Some("green".to_string()), true),
        ("the files", |note| note.attachments.clear(), true),
        ("the word wrap", |note| note.word_wrap = !note.word_wrap, true),
    ];
    for (what, change, is_kept) in changes {
        // Whichever version has the state: none, one that is sent, or one of this device
        for already in ["none", "sent", "only here"] {
            forget_history(&vault);
            give(&vault, PLAIN, change);
            let here = vault.note(PLAIN);
            if already != "none" {
                vault.versions().create_version(&here, here.modified_at, VersionReason::Sync, &key).unwrap();
            }
            if already == "only here" {
                vault.conn().execute("UPDATE note_versions SET version_key = note_id || ':local:x'", []).unwrap();
            }
            restore(&mut vault, &backup, key);
            let kept: Vec<_> = vault.versions().get_versions_for_note(PLAIN, &key).unwrap().into_iter()
                .filter(|version| version.content != EARLIER).collect();
            assert_eq!(kept.len(), usize::from(is_kept || already != "none"), "{what}, {already}");
            if let Some(kept) = kept.first() {
                assert_eq!((&kept.content, &kept.tags, &kept.color, kept.word_wrap), (&here.content, &here.tags, &here.color, Some(here.word_wrap)));
                assert_eq!(kept.attachments.len(), here.attachments.len());
            }
        }
    }
}

/// The backup's own version of what was replaced can go to a server, and into the next backup.
#[test]
fn a_restore_has_what_it_replaced_once_if_the_backup_has_it_too() {
    let mut there = Vault::new();
    there.save(PLAIN, "Later there", &["Work"]);
    let backup = back_up(&there);
    let was_there = history(&there, PLAIN);
    assert!(texts(&there, PLAIN).iter().any(|text| text.starts_with("# Plain")));

    let mut vault = Vault::new();
    let key = there.key;
    restore(&mut vault, &backup, key);
    assert_eq!(vault.note(PLAIN).content, "Later there");
    assert_eq!(history(&vault, PLAIN), was_there);
}

/// Another device's version can have the number that the note has here.
#[test]
fn what_a_restore_replaces_keeps_out_no_version_of_the_backup() {
    let mut there = Vault::new();
    give(&there, PLAIN, |note| note.content = "In the backup's history".to_string());
    there.save(PLAIN, "Later there", &["Work"]);
    let backup = back_up(&there);

    let mut vault = Vault::new();
    let key = there.key;
    vault.conn().execute("DELETE FROM note_versions WHERE note_id = ?1", [PLAIN]).unwrap();
    restore(&mut vault, &backup, key);
    let mut kept = history(&vault, PLAIN);
    kept.sort();
    assert_eq!(kept, [
        ("# Plain\n![p](attachment:picture)".to_string().replace("picture", super::vault::PICTURE), true),
        (EARLIER.to_string(), false),
        ("In the backup's history".to_string(), false),
    ]);
}

/// It has nothing to keep, and a version that can't be read would be of no use to anybody.
#[test]
fn a_restore_over_a_damaged_note_makes_no_version() {
    let mut vault = Vault::new();
    let (backup, key) = (back_up(&vault), vault.key);
    let before = history(&vault, PLAIN);
    vault.conn().execute("UPDATE notes SET content = 'damaged' WHERE id = ?1", [PLAIN]).unwrap();
    restore(&mut vault, &backup, key);
    assert!(vault.note(PLAIN).content.starts_with("# Plain"));
    let rows: i64 = vault.conn().query_row("SELECT COUNT(*) FROM note_versions WHERE note_id = ?1", [PLAIN], |row| row.get(0)).unwrap();
    assert_eq!((history(&vault, PLAIN), rows as usize), (before.clone(), before.len()));
}

/// The question stays, about what is in the note now.
#[test]
fn a_restore_over_a_conflict_loses_neither_side() {
    let mut vault = Vault::new();
    let (backup, key) = (back_up(&vault), vault.key);
    give(&vault, CONFLICT, |note| note.content = "Mine since".to_string());
    restore(&mut vault, &backup, key);
    assert_eq!(vault.note(CONFLICT).content, "Mine");
    assert!(texts(&vault, CONFLICT).contains("Mine since"));

    vault.settle(CONFLICT, Choice::Mine);
    assert_eq!(vault.note(CONFLICT).content, "Mine");
    assert!(texts(&vault, CONFLICT).is_superset(&["Mine since".to_string(), "The server's".to_string()].into()));
}

// ------------------------------------------------------------ An import

const OVERWRITING: [ImportStrategy; 2] = [ImportStrategy::Newer, ImportStrategy::Replace];

fn vaults() -> [(&'static str, Vault); 2] {
    [("not joined", Vault::new()), ("joined", Vault::joined().0)]
}

#[test]
fn an_import_keeps_what_it_replaces() {
    for strategy in OVERWRITING {
        for (joined, mut vault) in vaults() {
            for id in [EDITED, PLAIN, BINNED] {
                let before = vault.note(id);
                vault.import(Vault::in_file(id, json!({})), strategy);
                assert_eq!(vault.note(id).content, "From a file");
                let kept = history(&vault, id).into_iter().filter(|(text, _)| *text == before.content).collect::<Vec<_>>();
                // Under the note's number, which is free, so that it's sent as an edit's is
                assert_eq!(kept, [(before.content.clone(), false)], "{joined}, {strategy:?}");

                // The same file again replaces nothing, whatever else is in history by now
                let history_now = history(&vault, id);
                vault.import(Vault::in_file(id, json!({})), ImportStrategy::Replace);
                assert_eq!(history(&vault, id), history_now, "{joined}, {strategy:?}");
            }
        }
    }
}

#[test]
fn an_import_keeps_what_a_history_shows_and_that_once() {
    // What the file has, which the note has too but for one thing
    let file = json!({ "content": "# Plain", "tags": ["Work"], "color": "red", "wordWrap": true, "syntaxLanguage": "markdown", "pinned": false });
    let changes: [Difference; 7] = [
        ("nothing", |_| {}, false),
        ("pinned", |note| note.pinned = !note.pinned, false),
        ("the text", |note| note.content = "Another".to_string(), true),
        ("the tags", |note| note.tags.push("Another".to_string()), true),
        ("the colour", |note| note.color = Some("green".to_string()), true),
        ("the type", |note| note.set_syntax_name("rust"), true),
        ("the word wrap", |note| note.word_wrap = !note.word_wrap, true),
    ];
    for (joined, mut vault) in vaults() {
        for (what, change, is_kept) in changes {
            for is_there_already in [false, true] {
                forget_history(&vault);
                vault.change(PLAIN, |note| {
                    vault_note_as_in_the_file(note);
                    change(note);
                });
                let here = vault.note(PLAIN);
                if is_there_already {
                    vault.versions().create_version(&here, here.modified_at, VersionReason::Sync, &vault.key).unwrap();
                }
                vault.import(Vault::in_file(PLAIN, file.clone()), ImportStrategy::Replace);
                let kept = vault.versions().get_versions_for_note(PLAIN, &vault.key).unwrap();
                assert_eq!(kept.len(), usize::from(is_kept || is_there_already), "{joined}, {what}, there already: {is_there_already}");
                if let Some(kept) = kept.first() {
                    assert_eq!((&kept.content, &kept.tags, &kept.color, kept.word_wrap), (&here.content, &here.tags, &here.color, Some(here.word_wrap)));
                }
            }
        }
    }
}

fn vault_note_as_in_the_file(note: &mut Note) {
    note.content = "# Plain".to_string();
    note.tags = vec!["Work".to_string()];
    note.color = Some("red".to_string());
    note.word_wrap = true;
    note.set_syntax_name("markdown");
    note.pinned = false;
}

/// Another device's version can have the note's number. It stays, and the one made here has a key
/// of its own.
#[test]
fn an_import_keeps_out_no_version_that_has_the_notes_number() {
    let mut vault = Vault::new();
    vault.conn().execute(
        "UPDATE note_versions SET version_key = note_id || ':3', version = 3 WHERE note_id = ?1 AND (SELECT version FROM notes WHERE id = ?1) = 3",
        [EDITED],
    ).unwrap();
    vault.import(Vault::in_file(EDITED, json!({})), ImportStrategy::Replace);
    let mut kept = history(&vault, EDITED);
    kept.sort();
    assert_eq!(kept, [(EARLIER.to_string(), false), ("Edited".to_string(), true)]);
}

#[test]
fn an_import_over_a_conflict_loses_neither_side() {
    for is_joined in [false, true] {
        let mut vault = Vault::new();
        if is_joined {
            let keys = vault.join(GENERATION);
            set_conflict(&vault, &sealed_conflict(&vault, CONFLICT, &keys));
        }
        vault.import(Vault::in_file(CONFLICT, json!({})), ImportStrategy::Replace);
        assert!(texts(&vault, CONFLICT).contains("Mine"));
        vault.settle(CONFLICT, Choice::Mine);
        assert_eq!(vault.note(CONFLICT).content, "From a file");
        assert!(texts(&vault, CONFLICT).is_superset(&["Mine".to_string(), "The server's".to_string()].into()), "joined: {is_joined}");
    }
}
