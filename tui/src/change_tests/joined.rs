//! What a change stores on a device that has joined a sealed account: the same as on any
//! other device, but with a new random token on top of the item's chain.

use std::collections::BTreeSet;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use rusqlite::params;
use serde_json::json;

use super::vault::*;
use crate::crypto::sealed::SyncKeys;
use crate::export::ImportStrategy;
use crate::models::sync::ConflictData;
use crate::models::{Note, SyntaxLanguage, UnknownFields};
use crate::repository::sealed::{ItemKind, SealedSyncRepository, StoredDeletion};
use crate::repository::sync::SyncRepository;
use crate::repository::{History, NoteVersion, SavedSearch, SavedSearchRepository, VersionReason};
use crate::sealed_body::AttachmentBody;
use crate::sealed_items::SealedItems;
use crate::ui::app::App;
use crate::ui::operations::sync;
use crate::ui::state::ViewMode;

/// The hash or token a note has before a change
fn own_token(note: &Note, keys: &SyncKeys) -> String {
    note.content_hash.clone().unwrap_or_else(|| legacy(keys, "note", &note.id, "2020-01-02T00:00:00.500Z"))
}

fn legacy(keys: &SyncKeys, kind: &str, id: &str, date: &str) -> String {
    keys.legacy_token(kind, id, date).unwrap()
}

fn assert_is_new_token(token: Option<&str>, about: &str) {
    let bytes = URL_SAFE_NO_PAD.decode(token.unwrap_or_else(|| panic!("{about}: no token"))).unwrap_or_default();
    assert_eq!(bytes.len(), 16, "{about}: {token:?} is no token");
}

/// That `after` is a new revision of `before`, which was accepted as `accepted`.
fn assert_is_revision(before: &Note, after: &Note, accepted: Option<&str>, keys: &SyncKeys, about: &str) {
    let own = own_token(before, keys);
    assert_is_new_token(after.content_hash.as_deref(), about);
    assert_ne!(after.content_hash.as_ref(), Some(&own), "{about}");
    assert_eq!(after.parent_hash.as_ref(), Some(&own), "{about}");
    assert_eq!(after.accepted_token.as_deref(), accepted, "{about}");
    assert!(after.needs_sync, "{about}");

    let chain = after.hash_chain.clone().unwrap();
    let older: Vec<String> = before.hash_chain.iter().flatten().skip(1).cloned().collect();
    let mut expected = vec![after.content_hash.clone().unwrap(), own];
    // What a chain should have had is put right
    expected.extend(before.parent_hash.clone().filter(|parent| !older.contains(parent)));
    expected.extend(older);
    if expected.len() > 50 {
        expected.truncate(49);
        expected.extend(accepted.map(String::from));
    }
    assert_eq!(chain, expected, "{about}");
}

fn accepted_before(note: &Note, keys: &SyncKeys) -> Option<String> {
    note.accepted_token.clone().or_else(|| (note.id == UNHASHED).then(|| own_token(note, keys)))
}

#[test]
fn every_edit_makes_a_new_token_on_the_notes_chain() {
    for (change, make) in EDITS {
        for id in [PLAIN, EDITED, UNHASHED, LONG, CONFLICT] {
            let about = format!("{change} ({})", name_of(id));
            let (mut vault, keys) = Vault::joined();
            let before = vault.note(id);
            let versions = vault.versions().get_versions_for_note(id, &vault.key).unwrap().len();

            make(&mut vault, id);

            let after = vault.note(id);
            assert_is_revision(&before, &after, accepted_before(&before, &keys).as_deref(), &keys, &about);
            assert!(!after.only_binned, "{about}");
            for version in vault.versions().get_versions_for_note(id, &vault.key).unwrap().iter().skip(1).take(versions) {
                assert_eq!(version.version_key, format!("{id}:1"), "{about}");
            }
        }
    }
}

#[test]
fn putting_a_note_in_the_bin_is_a_revision_that_knows_it_is_only_that() {
    for (change, make) in BINNINGS {
        for id in [PLAIN, EDITED, UNHASHED, LONG, CONFLICT] {
            let about = format!("{change} ({})", name_of(id));
            let (mut vault, keys) = Vault::joined();
            let before = vault.note(id);

            make(&mut vault, id);

            let after = vault.note(id);
            assert_is_revision(&before, &after, accepted_before(&before, &keys).as_deref(), &keys, &about);
            assert_eq!(after.only_binned, [PLAIN, UNHASHED].contains(&id), "{about}");
            assert!(after.deleted, "{about}");
        }
    }
}

/// A restored note isn't marked as unsent, but no server may have it.
#[test]
fn binning_a_note_that_no_server_accepted_is_more_than_that() {
    let (mut vault, _) = Vault::joined();
    vault.conn().execute("UPDATE notes SET needs_sync = 0 WHERE id = ?1", params![NEVER_SENT]).unwrap();

    BINNINGS[0].1(&mut vault, NEVER_SENT);

    let note = vault.note(NEVER_SENT);
    assert!(note.deleted && !note.only_binned);
    assert_eq!(note.accepted_token, None);
}

/// Text, flags, dates and everything else are what a device that hasn't joined stores.
#[test]
fn a_change_stores_the_same_as_before_joining_but_for_the_tokens() {
    // Other tests are about these, and about whether the note is deleted elsewhere
    const OF_TOKENS: [&str; 10] = [
        "content_hash", "parent_hash", "hash_chain", "accepted_token", "only_binned", "sync_hash", "version_key",
        "token", "pushed", "deleted_elsewhere",
    ];
    for (change, id, make) in all_changes() {
        // Choosing the server's side has rules of its own, and so has a deletion's row
        if ["keep the server's", "purge what was deleted elsewhere", "import one deleted for good", "bin one that is in the bin"].contains(&change) {
            continue;
        }
        let stored = |mut vault: Vault| -> BTreeSet<String> {
            make(&mut vault, id);
            vault.rows().into_iter()
                .filter(|((_, _, column), _)| !OF_TOKENS.contains(&column.as_str()))
                // It goes with a conflict, whose other side only a sealed sync fetches files for
                .filter(|((table, row, _), _)| (table.as_str(), row.as_str()) != ("attachments", SERVERS_PICTURE))
                // A version's id is a random one once joined
                .map(|((table, row, column), value)| match table.as_str() {
                    "note_versions" => format!("{table}.{column}: {value}"),
                    _ => format!("{table}[{row}].{column}: {value}"),
                })
                .collect()
        };
        let (joined, always) = (stored(Vault::joined().0), stored(Vault::new()));
        let differs: Vec<_> = joined.symmetric_difference(&always).collect();
        assert!(differs.is_empty(), "{change} ({}): {differs:#?}", name_of(id));
    }
}

#[test]
fn what_leaves_a_note_as_it_was_stores_nothing() {
    for (change, make) in NO_CHANGES {
        for id in [PLAIN, EDITED, UNHASHED, LONG, CONFLICT] {
            let (mut vault, _) = Vault::joined();
            let before = vault.rows();
            make(&mut vault, id);
            assert_eq!(vault.rows(), before, "{change} ({})", name_of(id));
        }
    }
    // Restoring the version the note is at, and binning what is in the bin
    let (mut vault, _) = Vault::joined();
    vault.restore_version(PLAIN, &format!("{PLAIN}:1"));
    vault.restore_version(PLAIN, &format!("{PLAIN}:1"));
    let restored = vault.rows();
    vault.restore_version(PLAIN, &format!("{PLAIN}:1"));
    assert_eq!(vault.rows(), restored);

    let before = vault.rows();
    OTHERS.iter().find(|(name, ..)| *name == "bin one that is in the bin").unwrap().2(&mut vault, BINNED);
    assert_eq!(vault.rows(), before);
}

#[test]
fn text_that_only_looks_the_same_is_a_change() {
    let (mut vault, _) = Vault::joined();
    vault.save(PLAIN, "caf\u{e9}", &["Work"]);
    let composed = vault.note(PLAIN);

    vault.save(PLAIN, "cafe\u{301}", &["Work"]);

    let combining = vault.note(PLAIN);
    assert_eq!(combining.content, "cafe\u{301}");
    assert_eq!(combining.parent_hash, composed.content_hash);
}

/// Two devices can make the same state, and then it isn't the same revision.
#[test]
fn going_back_to_an_earlier_state_is_a_revision_of_its_own() {
    let (mut vault, _) = Vault::joined();
    let before = vault.note(PLAIN);

    OTHERS.iter().find(|(name, ..)| *name == "pin and unpin").unwrap().2(&mut vault, PLAIN);

    let after = vault.note(PLAIN);
    let chain = after.hash_chain.unwrap();
    assert_eq!(after.pinned, before.pinned);
    assert_eq!(chain.len(), 4);
    assert_eq!(chain[2..], before.hash_chain.unwrap()[..]);
}

/// Each device has its own preview, so there's nothing to send.
#[test]
fn whether_the_preview_shows_is_stored_and_nothing_else() {
    let (mut vault, _) = Vault::joined();
    let mut expected = vault.rows();

    vault.change(PLAIN, |note| {
        note.show_preview = Some(false);
        note.touch();
    });

    expected.insert(("notes".to_string(), "plain".to_string(), "show_preview".to_string()), "0".to_string());
    assert_eq!(vault.rows(), expected);
}

// ------------------------------------------------------------ History

#[test]
fn the_state_before_an_edit_goes_into_history_under_an_id_of_its_own() {
    for id in [PLAIN, UNHASHED] {
        let (mut vault, keys) = Vault::joined();
        let before = vault.note(id);
        vault.conn().execute("UPDATE note_versions SET pushed = 1", []).unwrap();

        vault.save(id, "Typed", &["Work"]);

        let versions = vault.versions().get_versions_for_note(id, &vault.key).unwrap();
        assert_eq!(versions.len(), 2);
        let made = &versions[0];
        assert!(uuid::Uuid::parse_str(&made.version_key).is_ok(), "{}", made.version_key);
        assert_eq!((made.content.as_str(), made.version), (before.content.as_str(), before.version));
        assert_eq!(made.content_hash, Some(own_token(&before, &keys)));
        assert_eq!(made.parent_hash, before.parent_hash);
        assert_eq!(vault.versions().get_unpushed_versions(id, &vault.key).unwrap().len(), 1);
    }
}

/// All that a version keeps, one at a time. A note's flags aren't in it.
#[test]
fn a_state_that_differs_in_anything_goes_into_history() {
    let mut vault = with_unknown_fields();
    let mut keep = |change: fn(&mut Note)| {
        vault.change(PLAIN, change);
        vault.versions().create_version(&vault.note(PLAIN), Utc::now(), VersionReason::ManualSync, &vault.key).unwrap()
    };
    keep(|_| {});
    assert_eq!(keep(|note| note.pinned = !note.pinned), None);

    type Difference = (&'static str, fn(&mut Note));
    let differences: [Difference; 7] = [
        ("text", |note| note.content.push('.')),
        ("tags", |note| note.tags.push("another".to_string())),
        ("colour", |note| note.color = Some("purple".to_string())),
        ("wrap", |note| note.word_wrap = !note.word_wrap),
        ("language", |note| note.set_syntax(SyntaxLanguage::Python)),
        ("unknown fields", |note| note.extra.attachments.clear()),
        ("files", |note| note.attachments.clear()),
    ];
    for (what, change) in differences {
        assert!(keep(change).is_some(), "{what}");
    }
}

#[test]
fn a_state_that_is_in_the_history_goes_in_once() {
    let (mut vault, _) = Vault::joined();
    vault.save(PLAIN, "Typed", &["Work"]);
    let typed = vault.note(PLAIN);
    // Every setting that changed since the last version makes it another state
    vault.change(PLAIN, |note| note.color = None);
    vault.save(PLAIN, "Typed on", &["Work"]);
    let texts = |vault: &Vault| -> Vec<(String, Option<String>)> {
        vault.versions().get_versions_for_note(PLAIN, &vault.key).unwrap().into_iter()
            .map(|version| (version.content, version.color))
            .collect()
    };
    assert_eq!(texts(&vault)[0], ("Typed".to_string(), None));
    assert_eq!(texts(&vault).len(), 3);

    // Back to a state that the history has already
    vault.change(PLAIN, |note| {
        note.content = typed.content.clone();
        note.color = None;
    });
    vault.save(PLAIN, "Something else", &["Work"]);

    assert_eq!(texts(&vault).len(), 3, "{:?}", texts(&vault));
}

/// It's in no other device's history, nor in a backup.
#[test]
fn a_snapshot_that_stays_on_this_device_does_not_stand_in_for_a_version() {
    for (id, choice) in [(PLAIN, None), (CONFLICT, Some(Choice::Servers))] {
        let (mut vault, keys) = Vault::joined();
        let before = vault.note(id);
        vault.conn().execute("DELETE FROM note_versions WHERE note_id = ?1", params![id]).unwrap();
        vault.versions().insert_version_from_sync(&NoteVersion {
            version_key: format!("{id}:local:00000000-0000-4000-8000-000000000001"),
            note_id: id.to_string(),
            version: before.version,
            created_at: before.created_at,
            synced_at: before.created_at,
            content: before.content.clone(),
            tags: before.tags.clone(),
            attachments: before.attachments.clone(),
            syntax_language: Some(before.syntax_language),
            word_wrap: Some(before.word_wrap),
            show_preview: before.show_preview,
            color: before.color.clone(),
            reason: VersionReason::Sync,
            content_hash: before.content_hash.clone(),
            parent_hash: None,
            extra: Default::default(),
        }, &vault.key).unwrap();

        match choice {
            Some(choice) => {
                set_conflict(&vault, &sealed_conflict(&vault, id, &keys));
                vault.settle(id, choice);
            }
            None => vault.save(id, "Typed", &["Work"]),
        }

        let versions = vault.versions().get_versions_for_note(id, &vault.key).unwrap();
        let sent: Vec<_> = versions.iter().filter(|version| !version.version_key.contains(":local:")).collect();
        assert_eq!((versions.len(), sent.len()), (2, 1), "{}", name_of(id));
        assert_eq!((&sent[0].content, &sent[0].content_hash), (&before.content, &before.content_hash));
    }
}

/// "js" is a name of another client's for a type that this one has too, and "made-up" is no
/// type here.
#[test]
fn a_state_with_a_type_named_elsewhere_goes_into_the_history_once() {
    for name in ["js", "made-up", "javascript"] {
        let (vault, _) = Vault::joined();
        vault.conn().execute("UPDATE notes SET syntax_language = ?1 WHERE id = ?2", params![name, PLAIN]).unwrap();
        let keep = || {
            vault.versions().create_version(&vault.note(PLAIN), Utc::now(), VersionReason::Sync, &vault.key).unwrap()
        };
        let set_colour = |colour: Option<&str>| {
            vault.notes().change(&vault.note(PLAIN), &vault.key, History::Unchanged, |note| {
                note.color = colour.map(String::from);
                Ok(())
            }).unwrap();
        };
        let colour = vault.note(PLAIN).color;
        assert!(keep().is_some(), "{name}");
        // The same state again, under another token
        set_colour(Some("made of brass"));
        set_colour(colour.as_deref());
        assert_eq!(keep(), None, "{name}");

        // Another name is another state, also of what is the same type here
        vault.conn().execute("UPDATE notes SET syntax_language = 'jsx-ish', content_hash = ?1 WHERE id = ?2", params![token("another"), PLAIN]).unwrap();
        assert!(keep().is_some(), "{name}");
    }
}

// ------------------------------------------------------------ Files that a list may lack

fn servers_file(id: &str, name: &str) -> AttachmentBody {
    let extra = json!({ "alt": "a cat" }).as_object().unwrap().clone();
    AttachmentBody { id: id.to_string(), filename: name.to_string(), mime_type: "image/png".to_string(), size: 7, extra }
}

fn with_an_unproven_list(id: &str) -> (Vault, SyncKeys, Note) {
    let (vault, keys) = Vault::joined();
    vault.conn().execute("UPDATE notes SET attachments_complete = 0 WHERE id = ?1", params![id]).unwrap();
    let note = vault.note(id);
    (vault, keys, note)
}

#[test]
fn files_that_a_list_lacked_are_added_as_a_change() {
    for id in [PLAIN, EDITED, UNHASHED, BINNED] {
        let about = name_of(id);
        let (vault, keys, before) = with_an_unproven_list(id);
        let servers = [servers_file(SERVERS_PICTURE, "cat.png")];

        let returned = vault.notes().complete_files(&before, &servers, &vault.key).unwrap().unwrap();

        let after = vault.note(id);
        assert_is_revision(&before, &after, accepted_before(&before, &keys).as_deref(), &keys, about);
        assert!(after.attachments_complete, "{about}");
        assert_eq!(after.attachments.len(), before.attachments.len() + 1, "{about}");
        assert_eq!(after.attachments.last().unwrap().id, SERVERS_PICTURE);
        assert_eq!(after.extra.attachments[SERVERS_PICTURE], servers[0].extra);
        assert_eq!((&after.content, &after.tags, after.deleted, &after.extra.fields), (&before.content, &before.tags, before.deleted, &before.extra.fields));
        assert!(after.modified_at > before.modified_at && after.version == before.version + 1, "{about}");
        assert_eq!((returned.content_hash, returned.attachments_complete), (after.content_hash, true), "{about}");
        // And now it can be sent
        let items = SealedItems::new(&vault.key, &keys);
        assert_eq!(items.seal_note(&vault.notes().stored(id).unwrap().unwrap()).unwrap().item.blobs.last().unwrap(), SERVERS_PICTURE);
    }
}

#[test]
fn a_list_that_lacked_nothing_is_vouched_for_and_nothing_else_is_stored() {
    let (_, _, note) = with_an_unproven_list(PLAIN);
    let own: Vec<_> = note.attachments.iter().map(|file| servers_file(&file.id, "renamed.png")).collect();
    assert!(!own.is_empty());
    for servers in [&own[..], &[]] {
        let (vault, _, note) = with_an_unproven_list(PLAIN);
        let before = vault.rows();
        let returned = vault.notes().complete_files(&note, servers, &vault.key).unwrap().unwrap();
        assert!(returned.attachments_complete);
        assert_eq!(returned.content_hash, note.content_hash);

        let changed: Vec<_> = vault.rows().into_iter().filter(|(place, value)| before.get(place) != Some(value)).collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
        assert_eq!(changed[0].0.2, "attachments_complete");
    }
    let (vault, _, note) = with_an_unproven_list(PLAIN);
    assert!(vault.notes().vouch_for_files(&note, &vault.key).unwrap().unwrap().attachments_complete);
    assert!(vault.note(PLAIN).attachments_complete);

    // One that is complete stays as it is
    let before = vault.rows();
    assert!(vault.notes().vouch_for_files(&vault.note(PLAIN), &vault.key).unwrap().unwrap().attachments_complete);
    assert_eq!(vault.rows(), before);
}

/// The answer was about the note as it was.
#[test]
fn a_note_that_changed_while_the_server_was_asked_is_not_vouched_for() {
    for servers in [vec![servers_file(SERVERS_PICTURE, "cat.png")], vec![]] {
        for id in [PLAIN, UNHASHED] {
            let (vault, _, read) = with_an_unproven_list(id);
            vault.notes().change(&read, &vault.key, History::Unchanged, |note| {
                note.content = "Typed meanwhile".to_string();
                note.touch();
                Ok(())
            }).unwrap();
            let before = vault.rows();
            assert!(vault.notes().complete_files(&read, &servers, &vault.key).unwrap().is_none());
            assert_eq!(vault.rows(), before);

            vault.conn().execute("DELETE FROM notes WHERE id = ?1", params![id]).unwrap();
            assert!(vault.notes().complete_files(&read, &servers, &vault.key).unwrap().is_none());
        }
        // Ones that can't be read would be lost to every device with the change
        let (vault, _, read) = with_an_unproven_list(PLAIN);
        vault.conn().execute("UPDATE notes SET extra = 'damaged' WHERE id = ?1", params![PLAIN]).unwrap();
        let before = vault.rows();
        assert_eq!(vault.notes().complete_files(&read, &servers, &vault.key).is_err(), !servers.is_empty());
        if !servers.is_empty() {
            assert_eq!(vault.rows(), before);
        }

        // Today's sync tells the server that the list may lack files, and needs none of this
        let vault = Vault::new();
        let before = vault.rows();
        assert!(vault.notes().complete_files(&vault.note(PLAIN), &servers, &vault.key).is_err());
        assert_eq!(vault.rows(), before);
    }
}

// ------------------------------------------------------------ Coming and going

fn run(vault: &mut Vault, change: &str, id: &str) {
    let (.., make) = OTHERS.iter().find(|(name, about, _)| *name == change && *about == id).unwrap();
    make(vault, id);
}

#[test]
fn a_new_note_starts_a_chain_and_no_server_has_it() {
    for (change, id) in [
        ("write a new one", ""), ("accept from the inbox", ""), ("import a new one", ""), ("duplicate", PLAIN),
        ("combine", PLAIN), ("import another copy", PLAIN), ("keep both", CONFLICT), ("keep both", BARE_CONFLICT),
    ] {
        let (mut vault, _) = Vault::joined();
        let known: Vec<String> = all_ids(&vault);

        run(&mut vault, change, id);

        let made: Vec<String> = all_ids(&vault).into_iter().filter(|id| !known.contains(id)).collect();
        assert_eq!(made.len(), 1, "{change}");
        let note = vault.note(&made[0]);
        assert_is_new_token(note.content_hash.as_deref(), change);
        assert_eq!(note.hash_chain, Some(vec![note.content_hash.clone().unwrap()]), "{change}");
        assert_eq!((note.parent_hash, note.accepted_token), (None, None), "{change}");
        assert!(note.needs_sync && !note.only_binned && !note.deleted_elsewhere, "{change}");
    }
}

/// With the original's token it would never sync, or be taken for the original's.
#[test]
fn a_new_note_made_from_another_has_a_token_of_its_own() {
    let (vault, _) = Vault::joined();
    let original = vault.note(PLAIN);
    assert!(!original.needs_sync);
    let copy = Note { id: uuid::Uuid::new_v4().to_string(), ..original.clone() };

    vault.notes().create(&copy, &vault.key).unwrap();

    let made = vault.note(&copy.id);
    assert_is_new_token(made.content_hash.as_deref(), "a copy");
    assert_ne!(made.content_hash, original.content_hash);
    assert_eq!(made.hash_chain, Some(vec![made.content_hash.unwrap()]));
    assert_eq!((made.parent_hash, made.accepted_token, made.synced_at), (None, None, None));
    assert!(made.needs_sync && vault.notes().is_unsent(&copy.id).unwrap());
}

fn all_ids(vault: &Vault) -> Vec<String> {
    let mut ids: Vec<String> = vault.notes().list(true, &vault.key).unwrap().into_iter().map(|note| note.id).collect();
    ids.sort();
    ids
}

#[test]
fn flags_and_the_bin_are_undone_by_revisions_too() {
    for (change, id) in [("unlock", LOCKED), ("unarchive", ARCHIVED), ("restore from the bin", BINNED),
        ("restore from the bin", GONE), ("import one that is in the bin", BINNED), ("delete a file", PLAIN), ("remove a file", PLAIN)] {
        let (mut vault, keys) = Vault::joined();
        let before = vault.note(id);

        run(&mut vault, change, id);

        let after = vault.note(id);
        assert_is_revision(&before, &after, before.accepted_token.as_deref(), &keys, change);
        assert!(!after.only_binned, "{change}");
        assert_eq!(after.deleted_elsewhere, id == GONE, "{change}");
    }
}

/// The server dropped its versions when the note was deleted.
#[test]
fn a_note_that_comes_back_brings_its_history() {
    let (mut vault, _) = Vault::joined();
    vault.conn().execute("UPDATE note_versions SET note_id = ?1", params![GONE]).unwrap();
    vault.conn().execute("UPDATE note_versions SET pushed = 1", []).unwrap();

    run(&mut vault, "restore from the bin", GONE);

    let unsent: i64 = vault.conn()
        .query_row("SELECT COUNT(*) FROM note_versions WHERE pushed = 0", [], |row| row.get(0))
        .unwrap();
    assert_eq!(unsent, 5);
}

#[test]
fn binning_a_note_that_was_brought_back_is_not_all_that_is_unsent() {
    let (mut vault, _) = Vault::joined();
    run(&mut vault, "bin, restore and bin again", PLAIN);
    let note = vault.note(PLAIN);
    assert!(note.deleted && !note.only_binned);
    assert_eq!(note.hash_chain.unwrap().len(), 5);
}

/// The whole note counts as being in the bin alone until something else changes.
#[test]
fn a_note_that_is_only_binned_can_still_be_taken_away_from_elsewhere() {
    let (mut vault, _) = Vault::joined();
    BINNINGS[0].1(&mut vault, PLAIN);
    assert!(!vault.notes().has_unsent_change(PLAIN).unwrap());

    vault.import(Vault::in_file(PLAIN, json!({})), ImportStrategy::Replace);
    assert!(vault.note(PLAIN).deleted);
    assert!(vault.notes().has_unsent_change(PLAIN).unwrap());
}

#[test]
fn refusing_a_deletion_is_a_revision_that_brings_the_note_back() {
    let (mut vault, keys) = Vault::joined();
    let before = vault.note(PLAIN);
    vault.conn().execute("UPDATE note_versions SET pushed = 1", []).unwrap();

    run(&mut vault, "refuse a deletion", PLAIN);

    let after = vault.note(PLAIN);
    assert_is_revision(&before, &after, before.accepted_token.as_deref(), &keys, "refuse");
    assert!(after.deleted_elsewhere);
    assert_eq!(vault.versions().get_unpushed_versions(PLAIN, &vault.key).unwrap().len(), 1);
}

// ------------------------------------------------------------ Deleting for good

fn deletions(vault: &Vault) -> Vec<StoredDeletion> {
    SealedSyncRepository::new(vault.conn()).deletions().unwrap()
}

#[test]
fn deleting_for_good_is_a_revision_and_every_way_of_it_leaves_one() {
    for (change, ids) in [
        ("empty the bin", vec![BINNED, GONE, BINNED_CONFLICT]),
        ("purge what was binned here", vec![BINNED, BINNED_CONFLICT]),
        ("purge what was deleted elsewhere", vec![GONE]),
    ] {
        let (mut vault, _) = Vault::joined();
        let before: Vec<Note> = ids.iter().map(|id| vault.note(id)).collect();

        run(&mut vault, change, if ids[0] == GONE { GONE } else { BINNED });

        let made = deletions(&vault);
        assert_eq!(made.len(), ids.len(), "{change}");
        for (deletion, note) in made.iter().zip(before) {
            assert_eq!((&deletion.id, deletion.kind, deletion.sent), (&note.id, ItemKind::Note, false), "{change}");
            assert_is_new_token(deletion.token.as_deref(), change);
            let mut chain = vec![deletion.token.clone().unwrap()];
            chain.extend(note.hash_chain.unwrap());
            assert_eq!(deletion.hash_chain, Some(chain), "{change}");
            assert_eq!(deletion.accepted_token, note.accepted_token, "{change}");
            assert!(!vault.notes().exists(&note.id).unwrap(), "{change}");
        }
    }
}

#[test]
fn an_old_note_is_deleted_with_its_legacy_token() {
    let (mut vault, keys) = Vault::joined();
    BINNINGS[0].1(&mut vault, UNHASHED);
    vault.conn().execute("UPDATE notes SET content_hash = NULL, hash_chain = NULL, needs_sync = 0 WHERE id = ?1", params![UNHASHED]).unwrap();
    vault.conn().execute("UPDATE notes SET accepted_token = NULL, modified_at = '2020-01-02T00:00:00.5Z' WHERE id = ?1", params![UNHASHED]).unwrap();

    run(&mut vault, "empty the bin", BINNED);

    let made = deletions(&vault).into_iter().find(|deletion| deletion.id == UNHASHED).unwrap();
    let own = legacy(&keys, "note", UNHASHED, "2020-01-02T00:00:00.500Z");
    assert_eq!(made.hash_chain, Some(vec![made.token.unwrap(), own.clone()]));
    assert_eq!(made.accepted_token, Some(own));
}

/// A damaged note can only leave the vault through the bin.
#[test]
fn the_bin_empties_whatever_is_in_it() {
    let (mut vault, _) = Vault::joined();
    vault.conn().execute("UPDATE notes SET content = 'damaged', modified_at = 'never', hash_chain = 'no' WHERE id = ?1", params![BINNED]).unwrap();
    vault.conn().execute("UPDATE notes SET modified_at = 'never', content_hash = NULL WHERE id = ?1", params![GONE]).unwrap();

    run(&mut vault, "empty the bin", BINNED);

    assert_eq!(deletions(&vault).len(), 3);
    assert!(!vault.notes().exists(BINNED).unwrap());
}

#[test]
fn importing_what_was_deleted_for_good_goes_on_from_the_deletion() {
    for sent in [false, true] {
        let (mut vault, _) = Vault::joined();
        let accepted = vault.note(BINNED).accepted_token;
        run(&mut vault, "empty the bin", BINNED);
        vault.conn().execute("UPDATE note_deletions SET synced = ?1", params![sent as i32]).unwrap();
        let deletion = deletions(&vault).into_iter().find(|deletion| deletion.id == BINNED).unwrap();

        vault.import(Vault::in_file(BINNED, json!({})), ImportStrategy::Newer);

        let note = vault.note(BINNED);
        assert_eq!(note.parent_hash, deletion.token);
        assert_eq!(note.hash_chain.unwrap()[1..], deletion.hash_chain.unwrap()[..]);
        assert_eq!(note.accepted_token, if sent { deletion.token } else { accepted });
        assert!(deletions(&vault).iter().all(|deletion| deletion.id != BINNED));
    }
}

// ------------------------------------------------------------ Fields from a later version

fn unknown() -> UnknownFields {
    let extra = |name: &str| json!({ name: "kept" }).as_object().unwrap().clone().into_iter().collect();
    UnknownFields { fields: extra("later"), attachments: [(PICTURE.to_string(), extra("alt"))].into() }
}

/// Give PLAIN fields this version doesn't know, and a version of its own that has others.
fn with_unknown_fields() -> Vault {
    let (vault, _) = Vault::joined();
    let note = Note { extra: unknown(), ..vault.note(PLAIN) };
    vault.notes().store_as_given(&note, &vault.key).unwrap();
    vault
}

#[test]
fn unknown_fields_go_where_the_note_goes() {
    let mut vault = with_unknown_fields();
    let known = all_ids(&vault);
    for (change, make) in EDITS.iter().filter(|(change, _)| *change != "restore a version") {
        make(&mut vault, PLAIN);
        assert_eq!(vault.note(PLAIN).extra, unknown(), "{change}");
        assert_eq!(all_ids(&vault), known.clone(), "{change}");
        vault.change(PLAIN, |note| (note.archived, note.locked) = (false, false));
    }

    let kept = vault.versions().get_versions_for_note(PLAIN, &vault.key).unwrap();
    let made: Vec<&NoteVersion> = kept.iter().filter(|version| !version.is_named_by_number()).collect();
    assert!(!made.is_empty());
    assert!(made.iter().all(|version| version.extra == unknown()));

    vault.conn().execute("UPDATE notes SET pinned = 0 WHERE id = ?1", params![PLAIN]).unwrap();
    run(&mut vault, "duplicate", PLAIN);
    let copy = all_ids(&vault).into_iter().find(|id| !known.contains(id)).unwrap();
    assert_eq!(vault.note(&copy).extra, unknown());
}

#[test]
fn a_change_of_an_unknown_field_is_a_change() {
    let mut vault = with_unknown_fields();
    let before = vault.note(PLAIN);

    vault.change(PLAIN, |note| {
        note.extra.attachments.clear();
    });

    let after = vault.note(PLAIN);
    assert_eq!(after.parent_hash, before.content_hash);
    assert_eq!(after.extra, UnknownFields { fields: unknown().fields, ..Default::default() });
}

#[test]
fn a_combined_note_has_the_files_unknown_fields_alone() {
    let mut vault = with_unknown_fields();
    let known = all_ids(&vault);

    run(&mut vault, "combine", PLAIN);

    let made = all_ids(&vault).into_iter().find(|id| !known.contains(id)).unwrap();
    assert_eq!(vault.note(&made).extra, UnknownFields { fields: Default::default(), ..unknown() });
}

#[test]
fn a_restored_version_keeps_the_notes_unknown_fields_and_the_files_own() {
    let mut vault = with_unknown_fields();
    let extra = |name: &str| json!({ name: "kept" }).as_object().unwrap().clone().into_iter().collect();
    let mut version = vault.versions().get_version_with_key(&format!("{PLAIN}:1"), &vault.key).unwrap().unwrap();
    version.version_key = uuid::Uuid::new_v4().to_string();
    version.extra = UnknownFields { fields: extra("versions"), attachments: [(EARLIER_PICTURE.to_string(), extra("alt"))].into() };
    vault.versions().insert_version_from_sync(&version, &vault.key).unwrap();

    vault.restore_version(PLAIN, &version.version_key);

    let note = vault.note(PLAIN);
    assert_eq!(note.attachments[0].id, EARLIER_PICTURE);
    assert_eq!(note.extra.fields, unknown().fields);
    assert_eq!(note.extra.attachments, version.extra.attachments);
}

// ------------------------------------------------------------ Conflicts

/// A conflict as a sealed account's sync stores it: whole, and with its account.
pub(super) fn sealed_conflict(vault: &Vault, id: &str, keys: &SyncKeys) -> ConflictData {
    let extra = crate::repository::sealed::encrypt_extra(
        &crate::crypto::CryptoService::new(),
        &UnknownFields { fields: unknown().fields, ..Default::default() }, &[], &vault.key,
    ).unwrap();
    ConflictData {
        server_deleted_at: None,
        server_created_at: Some(date("2020-01-01T10:00:00Z")),
        server_in_bin: Some(false),
        server_extra: extra,
        server_key_id: Some(keys.key_id().to_string()),
        server_generation: Some(GENERATION),
        ..vault.conflict(id)
    }
}

pub(super) fn set_conflict(vault: &Vault, conflict: &ConflictData) {
    SyncRepository::new(vault.conn()).set_conflict(&conflict.note_id, conflict).unwrap();
}

fn assert_settled(vault: &Vault, id: &str) {
    assert!(!SyncRepository::new(vault.conn()).get_conflict_note_ids().unwrap().contains(&id.to_string()));
    assert_eq!(vault.app.conflict_note_id, None);
}

#[test]
fn keeping_mine_goes_on_top_of_the_servers_chain() {
    for (choice, id) in [Choice::Mine, Choice::Both].into_iter().flat_map(|choice| {
        [CONFLICT, BARE_CONFLICT, CONFLICT_GONE, BINNED_CONFLICT].map(|id| (choice, id))
    }) {
        let about = format!("{choice:?} ({})", name_of(id));
        let (mut vault, _) = Vault::joined();
        let before = vault.note(id);

        vault.settle(id, choice);

        let after = vault.note(id);
        assert_is_new_token(after.content_hash.as_deref(), &about);
        let own = after.content_hash.clone().unwrap();
        let mine = before.accepted_token.clone().unwrap();
        let (parent, chain, accepted) = if id == BARE_CONFLICT {
            (None, vec![own, mine.clone()], mine)
        } else {
            (Some(token("server")), vec![own, token("server"), token("server-old"), mine], token("server"))
        };
        assert_eq!((after.parent_hash, after.hash_chain, after.accepted_token), (parent, Some(chain), Some(accepted)), "{about}");
        assert_eq!(after.content, before.content, "{about}");
        assert!(after.needs_sync && !after.only_binned, "{about}");
        assert_eq!(after.deleted_elsewhere, [CONFLICT_GONE, BINNED_CONFLICT].contains(&id), "{about}");
        assert_settled(&vault, id);
    }
}

#[test]
fn keeping_the_servers_side_of_this_account_makes_no_token() {
    let (mut vault, keys) = Vault::joined();
    let mine = vault.note(CONFLICT);
    set_conflict(&vault, &sealed_conflict(&vault, CONFLICT, &keys));

    vault.settle(CONFLICT, Choice::Servers);

    let after = vault.note(CONFLICT);
    assert_eq!(after.content_hash, Some(token("server")));
    assert_eq!(after.parent_hash, Some(token("server-old")));
    assert_eq!(after.hash_chain, Some(vec![token("server"), token("server-old")]));
    assert_eq!(after.accepted_token, Some(token("server")));
    assert!(!after.needs_sync && !vault.notes().is_unsent(CONFLICT).unwrap());
    assert_eq!((after.content.as_str(), after.version), ("The server's", 7));
    assert_eq!((after.created_at, after.modified_at), (date("2020-01-01T10:00:00Z"), date("2020-02-02T00:00:00Z")));
    assert_eq!(after.extra.fields, unknown().fields);
    // Every device has its own
    assert_eq!(after.show_preview, mine.show_preview);
    let history = vault.versions().get_versions_for_note(CONFLICT, &vault.key).unwrap();
    assert!(history.iter().any(|version| version.content == "Mine" && version.content_hash == mine.content_hash));
    assert_settled(&vault, CONFLICT);
}

#[test]
fn what_the_servers_copy_lacks_is_not_filled_in_from_here() {
    for whole in [true, false] {
        let (mut vault, keys) = Vault::joined();
        vault.change(CONFLICT, |note| {
            note.word_wrap = false;
            note.set_syntax_name("python");
        });
        let mut conflict = ConflictData {
            server_syntax_language: None, server_word_wrap: None, server_color: None, server_extra: None,
            ..sealed_conflict(&vault, CONFLICT, &keys)
        };
        if !whole {
            conflict.server_generation = Some(GENERATION - 1);
        }
        set_conflict(&vault, &conflict);

        vault.settle(CONFLICT, Choice::Servers);

        let after = vault.note(CONFLICT);
        assert_eq!((after.syntax_name().as_str(), after.word_wrap, after.color.as_deref()), ("markdown", true, None));
        assert!(after.extra.is_empty());
        assert_eq!(after.needs_sync, !whole);
    }
}

#[test]
fn keeping_the_servers_side_puts_a_note_in_the_bin_if_it_is_there() {
    let (mut vault, keys) = Vault::joined();
    set_conflict(&vault, &ConflictData {
        server_in_bin: Some(true), server_binned_at: Some(date("2020-02-01T12:00:00Z")),
        ..sealed_conflict(&vault, CONFLICT, &keys)
    });

    vault.settle(CONFLICT, Choice::Servers);

    let after = vault.note(CONFLICT);
    assert!(after.deleted && !after.needs_sync && !after.deleted_elsewhere);
    assert_eq!(after.deleted_at, Some(date("2020-02-01T12:00:00Z")));
    // Its 30 days start now, whatever the server says
    vault.purge_expired_bin(date("2025-01-01T00:00:00Z"));
    vault.purge_remote_deletions(date("2025-01-01T00:00:00Z"));
    assert!(vault.notes().exists(CONFLICT).unwrap());

    // And out of it if it isn't
    let (mut vault, keys) = Vault::joined();
    set_conflict(&vault, &sealed_conflict(&vault, BINNED_CONFLICT, &keys));
    vault.notes().hold_deletion(BINNED_CONFLICT).unwrap();
    vault.settle(BINNED_CONFLICT, Choice::Servers);
    let after = vault.note(BINNED_CONFLICT);
    assert!(!after.deleted && after.deleted_at.is_none() && !after.needs_sync);
    assert!(!vault.notes().is_deleted_elsewhere(BINNED_CONFLICT).unwrap());
}

#[test]
fn keeping_the_servers_deletion_leaves_the_note_in_the_bin() {
    let (mut vault, keys) = Vault::joined();
    set_conflict(&vault, &ConflictData {
        server_deleted_at: Some(date("2020-03-01T00:00:00Z")), server_created_at: None, server_in_bin: None, server_extra: None,
        ..sealed_conflict(&vault, CONFLICT, &keys)
    });

    vault.settle(CONFLICT, Choice::Servers);

    let after = vault.note(CONFLICT);
    assert!(after.deleted && after.deleted_elsewhere && !after.only_binned);
    assert_eq!(after.content, "Mine");
    assert_eq!((after.content_hash.clone(), after.accepted_token), (Some(token("server")), Some(token("server"))));
    assert_eq!(after.hash_chain, Some(vec![token("server"), token("server-old")]));
    assert!(!vault.notes().is_unsent(CONFLICT).unwrap());
    vault.purge_remote_deletions(date("2025-01-01T00:00:00Z"));
    assert!(vault.notes().exists(CONFLICT).unwrap());
    assert_settled(&vault, CONFLICT);
}

/// Another account, another generation, a conflict from before joining, or half a copy.
#[test]
fn any_other_servers_side_is_a_revision_that_still_has_to_go() {
    let other_account = Vault::joined().1;
    type Alter<'a> = &'a dyn Fn(&mut ConflictData);
    let alterations: [(&str, Alter<'_>); 7] = [
        ("another key", &|conflict| conflict.server_key_id = Some(other_account.key_id().to_string())),
        ("another generation", &|conflict| conflict.server_generation = Some(GENERATION - 1)),
        ("today's sync", &|conflict| (conflict.server_key_id, conflict.server_generation) = (None, None)),
        ("no token", &|conflict| conflict.server_content_hash = None),
        ("no chain", &|conflict| conflict.server_hash_chain = None),
        ("no date", &|conflict| conflict.server_created_at = None),
        ("both a note and a deletion", &|conflict| conflict.server_deleted_at = Some(date("2020-03-01T00:00:00Z"))),
    ];
    for (name, alter) in alterations {
        let (mut vault, keys) = Vault::joined();
        let mut conflict = sealed_conflict(&vault, CONFLICT, &keys);
        alter(&mut conflict);
        set_conflict(&vault, &conflict);

        vault.settle(CONFLICT, Choice::Servers);

        let after = vault.note(CONFLICT);
        assert_is_new_token(after.content_hash.as_deref(), name);
        assert_eq!(after.content, "The server's", "{name}");
        assert!(after.needs_sync && vault.notes().is_unsent(CONFLICT).unwrap(), "{name}");
        assert_eq!(after.parent_hash, Some(token("server")), "{name}");
        assert!(after.version > 7, "{name}");
        assert_settled(&vault, CONFLICT);
    }
}

#[test]
fn a_conflict_from_before_joining_another_account_is_settled_with_a_new_token() {
    for leaves_first in [true, false] {
        let (mut vault, keys) = Vault::joined();
        set_conflict(&vault, &sealed_conflict(&vault, CONFLICT, &keys));
        if leaves_first {
            SealedSyncRepository::new(vault.conn()).leave().unwrap();
        }
        vault.join(GENERATION + 1);

        vault.settle(CONFLICT, Choice::Servers);

        let after = vault.note(CONFLICT);
        assert_is_new_token(after.content_hash.as_deref(), "joined again");
        assert_eq!(after.hash_chain.unwrap()[1..3], [token("server"), token("server-old")]);
        assert!(after.needs_sync);
    }
}

#[test]
fn the_copy_of_the_servers_side_has_its_unknown_fields() {
    let (mut vault, keys) = Vault::joined();
    set_conflict(&vault, &sealed_conflict(&vault, CONFLICT, &keys));
    let known = all_ids(&vault);

    vault.settle(CONFLICT, Choice::Both);

    let made = all_ids(&vault).into_iter().find(|id| !known.contains(id)).unwrap();
    assert_eq!(vault.note(&made).extra.fields, unknown().fields);
}

/// Only a sealed sync removes the files that nothing names, after a look at the whole vault.
#[test]
fn settling_a_conflict_before_joining_notes_no_file_to_be_removed() {
    for (choice, resolve) in CHOICES {
        for is_joined in [false, true] {
            let mut vault = Vault::new();
            if is_joined {
                let keys = vault.join(GENERATION);
                set_conflict(&vault, &sealed_conflict(&vault, CONFLICT, &keys));
            }
            vault.conn().execute("UPDATE attachments SET pushed = 1", []).unwrap();
            sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
            resolve(&mut vault.app).unwrap();
            let freed: i64 = vault.conn().query_row("SELECT COUNT(*) FROM freed_files", [], |row| row.get(0)).unwrap();
            assert_eq!(freed > 0, is_joined, "{choice}");
        }
    }
}

type Resolve = fn(&mut App) -> anyhow::Result<()>;

const CHOICES: [(&str, Resolve); 3] = [
    ("keep mine", |app| sync::resolve_keep_local(app).map(|_| ())),
    ("keep the server's", |app| sync::resolve_keep_server(app).map(|_| ())),
    ("keep both", |app| sync::resolve_keep_both(app).map(|_| ())),
];

fn stored_conflict(vault: &Vault, id: &str) -> Option<ConflictData> {
    SyncRepository::new(vault.conn()).get_note_sync(id).unwrap().and_then(|sync| sync.conflict_data)
}

/// A sync can bring a later side while the user looks at this one.
#[test]
fn a_conflict_that_changed_on_screen_is_shown_again_and_nothing_is_stored() {
    type Later = fn(&Vault, ConflictData) -> ConflictData;
    let changes: [(&str, bool, Later); 4] = [
        ("another token", true, |vault, conflict| ConflictData {
            server_content: vault.encrypted("Later"),
            server_content_hash: Some(token("later")),
            server_hash_chain: Some(vec![token("later"), token("server")]),
            ..conflict
        }),
        ("no token to go by", false, |vault, conflict| ConflictData {
            server_content: vault.encrypted("Later"), server_content_hash: None, ..conflict
        }),
        ("a flag, which today's hash leaves out", false, |vault, conflict| ConflictData {
            server_content: vault.encrypted("Later"), server_pinned: !conflict.server_pinned, ..conflict
        }),
        ("the deletion of the note", true, |_, conflict| ConflictData {
            server_deleted_at: Some(date("2020-03-01T00:00:00Z")), ..conflict
        }),
    ];
    for (change, is_sealed, later) in changes {
        for (choice, resolve) in CHOICES {
            let about = format!("{choice}, {change}");
            let (mut vault, keys) = Vault::joined();
            let shown = if is_sealed { sealed_conflict(&vault, CONFLICT, &keys) } else { vault.conflict(CONFLICT) };
            set_conflict(&vault, &shown);
            sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
            set_conflict(&vault, &later(&vault, shown));
            let before = vault.rows();

            resolve(&mut vault.app).unwrap();

            assert_eq!(vault.rows(), before, "{about}");
            assert_eq!(vault.app.conflict_note_id.as_deref(), Some(CONFLICT), "{about}");
            assert!(matches!(vault.app.view_mode, ViewMode::ConflictResolution), "{about}");
            let stored = stored_conflict(&vault, CONFLICT).unwrap();
            let on_screen = vault.app.conflict_data.as_ref().unwrap();
            assert_eq!(on_screen.server_content_hash, stored.server_content_hash, "{about}");
            assert_eq!(on_screen.server_deleted_at, stored.server_deleted_at, "{about}");
            if change != "the deletion of the note" {
                assert_eq!(vault.app.conflict_server_content, "Later", "{about}");
            }

            // Now the user has seen it
            resolve(&mut vault.app).unwrap();
            assert_settled(&vault, CONFLICT);
        }
    }
}

/// The same side can be stored again, encrypted anew.
#[test]
fn a_conflict_that_only_came_again_is_settled() {
    for (choice, resolve) in CHOICES {
        let (mut vault, keys) = Vault::joined();
        set_conflict(&vault, &sealed_conflict(&vault, CONFLICT, &keys));
        sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
        set_conflict(&vault, &ConflictData {
            detected_at: date("2021-01-01T00:00:00Z"), ..sealed_conflict(&vault, CONFLICT, &keys)
        });

        resolve(&mut vault.app).unwrap();

        assert_settled(&vault, CONFLICT);
        assert_eq!(vault.note(CONFLICT).needs_sync, choice != "keep the server's", "{choice}");
    }
}

/// A server can send a side that doesn't open. The user can still say that theirs is to be kept, and
/// nothing is stored of the other, as if it were an empty text.
#[test]
fn a_conflict_whose_other_side_cannot_be_read_opens_and_is_settled_by_keeping_mine() {
    let under_another_key = |vault: &Vault| {
        serde_json::to_string(&vault.app.crypto.encrypt_text("Theirs", &[9; 32]).unwrap()).unwrap()
    };
    for (is_joined, garbled) in [(false, false), (false, true), (true, false), (true, true)] {
        for (choice, resolve) in CHOICES {
            let about = format!("{choice}, joined: {is_joined}, garbled: {garbled}");
            let mut vault = Vault::new();
            let conflict = if is_joined {
                let keys = vault.join(GENERATION);
                sealed_conflict(&vault, CONFLICT, &keys)
            } else {
                vault.conflict(CONFLICT)
            };
            let server_content = if garbled { "{".to_string() } else { under_another_key(&vault) };
            set_conflict(&vault, &ConflictData { server_content, ..conflict });
            let (before, text) = (vault.rows(), vault.note(CONFLICT).content);

            sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
            assert!(matches!(vault.app.view_mode, ViewMode::ConflictResolution), "{about}");
            assert_eq!(vault.app.conflict_local_content, text, "{about}");
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 40)).unwrap();
            terminal.draw(|frame| crate::ui::rendering::conflict::render_conflict_modal(&vault.app, frame, frame.area())).unwrap();
            let screen: String = terminal.backend().buffer().content().iter().map(|cell| cell.symbol()).collect();
            assert!(screen.contains("can't be read on this device"), "{about}: it isn't an empty text");
            let settled = resolve(&mut vault.app);
            if let Err(e) = &settled {
                assert_eq!(e.to_string(), rust_i18n::t!("conflict.server_unreadable"), "{about}");
            }

            assert_eq!(settled.is_ok(), choice == "keep mine", "{about}");
            if settled.is_err() {
                assert_eq!(vault.rows(), before, "{about}");
                continue;
            }
            assert_settled(&vault, CONFLICT);
            let after = vault.note(CONFLICT);
            assert_eq!((&after.content, after.needs_sync), (&text, true), "{about}");
            assert_eq!(after.parent_hash, Some(token("server")), "{about}: the server takes it");
            let history = vault.versions().get_versions_for_note(CONFLICT, &vault.key).unwrap();
            assert!(history.iter().all(|version| !version.content.is_empty()), "{about}");
        }
    }
}

#[test]
fn only_a_settled_conflict_is_reported_as_one() {
    let (mut vault, keys) = Vault::joined();
    let shown = sealed_conflict(&vault, CONFLICT, &keys);
    set_conflict(&vault, &shown);
    sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
    set_conflict(&vault, &ConflictData { server_content_hash: Some(token("later")), ..shown });
    let mut press = |key| {
        let key = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(key));
        crate::ui::input::conflict::handle_conflict_key(&mut vault.app, key).unwrap();
        vault.app.sync_status.take()
    };

    assert_eq!(press('1'), None);
    assert!(press('1').is_some());
}

#[test]
fn a_conflict_that_is_settled_already_stores_nothing() {
    for (choice, resolve) in CHOICES {
        let (mut vault, _) = Vault::joined();
        sync::open_conflict_resolution(&mut vault.app, BARE_CONFLICT).unwrap();
        SyncRepository::new(vault.conn()).clear_conflict(BARE_CONFLICT).unwrap();
        let before = vault.rows();
        resolve(&mut vault.app).unwrap();
        assert_eq!(vault.rows(), before, "{choice}");
        assert_eq!(vault.app.conflict_note_id, None, "{choice}");
    }
}

/// A note deleted for good on the server, as a sealed account's sync stores it. There's no
/// text, no tags and no files.
fn sealed_deletion(vault: &Vault, id: &str, keys: &SyncKeys) -> ConflictData {
    ConflictData {
        server_content: vault.encrypted(""),
        server_tags: vec![],
        server_attachments: vec![],
        server_deleted_at: Some(date("2020-03-01T00:00:00Z")),
        server_created_at: None,
        server_in_bin: None,
        server_extra: None,
        ..sealed_conflict(vault, id, keys)
    }
}

#[test]
fn a_deletion_is_never_taken_for_an_empty_note() {
    type Alter = fn(&mut ConflictData);
    let sides: [(&str, Alter); 4] = [
        ("whole", |_| {}),
        ("another generation", |conflict| conflict.server_generation = Some(GENERATION - 1)),
        ("no chain", |conflict| conflict.server_hash_chain = None),
        ("nothing where the text goes", |conflict| conflict.server_content = String::new()),
    ];
    for (side, alter) in sides {
        for (choice, resolve) in CHOICES {
            let about = format!("{choice}, {side}");
            let (mut vault, keys) = Vault::joined();
            let mut deletion = sealed_deletion(&vault, CONFLICT, &keys);
            alter(&mut deletion);
            set_conflict(&vault, &deletion);
            let (before, known) = (vault.note(CONFLICT), all_ids(&vault));

            sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
            resolve(&mut vault.app).unwrap();

            let after = vault.note(CONFLICT);
            assert_eq!((&after.content, &after.tags), (&before.content, &before.tags), "{about}");
            assert_eq!(after.attachments.len(), before.attachments.len(), "{about}");
            assert_eq!((after.pinned, &after.color), (before.pinned, &before.color), "{about}");
            assert_eq!(all_ids(&vault), known, "{about}");
            assert_settled(&vault, CONFLICT);

            let takes_it = choice == "keep the server's";
            let is_whole = !["another generation", "no chain"].contains(&side);
            assert_eq!(after.deleted, takes_it, "{about}");
            assert!(after.deleted_elsewhere && !after.only_binned, "{about}");
            if takes_it && is_whole {
                assert_eq!(after.content_hash, Some(token("server")), "{about}");
                assert!(!vault.notes().is_unsent(CONFLICT).unwrap(), "{about}");
            } else {
                assert_is_new_token(after.content_hash.as_deref(), &about);
                assert_eq!(after.parent_hash, Some(token("server")), "{about}");
                assert!(vault.notes().is_unsent(CONFLICT).unwrap(), "{about}");
            }
            if takes_it {
                vault.purge_expired_bin(date("2025-01-01T00:00:00Z"));
                vault.purge_remote_deletions(date("2025-01-01T00:00:00Z"));
                assert!(vault.notes().exists(CONFLICT).unwrap(), "{about}");
            }
        }
    }
}

#[test]
fn a_deletion_that_still_waits_after_leaving_is_no_empty_note_either() {
    for (choice, resolve) in CHOICES {
        let (mut vault, keys) = Vault::joined();
        set_conflict(&vault, &sealed_deletion(&vault, CONFLICT, &keys));
        SealedSyncRepository::new(vault.conn()).leave().unwrap();
        let (before, known) = (vault.note(CONFLICT), all_ids(&vault));

        sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();
        resolve(&mut vault.app).unwrap();

        let after = vault.note(CONFLICT);
        assert_eq!((&after.content, &after.tags), (&before.content, &before.tags), "{choice}");
        assert_eq!(after.deleted, choice == "keep the server's", "{choice}");
        assert_eq!(all_ids(&vault), known, "{choice}");
        assert!(after.needs_sync, "{choice}");
        assert_settled(&vault, CONFLICT);
    }
}

/// The note goes because the user says so now, not when it first arrived in the bin, and
/// what was written here can be read again.
#[test]
fn a_deletion_kept_after_leaving_has_its_30_days_and_leaves_the_text_in_history() {
    for id in [CONFLICT, BINNED_CONFLICT] {
        let (mut vault, keys) = Vault::joined();
        set_conflict(&vault, &sealed_deletion(&vault, id, &keys));
        SealedSyncRepository::new(vault.conn()).leave().unwrap();
        vault.conn().execute(
            "UPDATE notes SET remote_deleted_at = '2020-02-01T00:00:00+00:00' WHERE id = ?1", params![id],
        ).unwrap();
        let before = vault.note(id);

        vault.settle(id, Choice::Servers);

        assert!(vault.note(id).deleted);
        let kept = vault.versions().get_versions_for_note(id, &vault.key).unwrap();
        assert!(kept.iter().any(|version| version.content == before.content && version.version == before.version), "{id}");
        vault.purge_expired_bin(date("2025-01-01T00:00:00Z"));
        vault.purge_remote_deletions(date("2025-01-01T00:00:00Z"));
        assert!(vault.notes().exists(id).unwrap(), "{id}");
    }
}

/// Today's sync says nothing about fields this version doesn't know, so the note keeps its
/// own, and here those can't be read.
#[test]
fn a_servers_side_from_todays_sync_is_not_kept_over_damaged_unknown_fields() {
    let (mut vault, _) = Vault::joined();
    vault.conn().execute("UPDATE notes SET extra = 'nonsense' WHERE id = ?1", params![CONFLICT]).unwrap();
    let before = vault.rows();
    sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();

    assert!(sync::resolve_keep_server(&mut vault.app).is_err());

    assert_eq!(vault.rows(), before);
    assert!(stored_conflict(&vault, CONFLICT).is_some());
}

/// Whatever date the note or the server's copy has, the user chose this now.
#[test]
fn a_note_that_a_choice_leaves_in_the_bin_has_its_30_days_from_then() {
    for is_whole in [true, false] {
        for is_deletion in [true, false] {
            let about = format!("whole: {is_whole}, deletion: {is_deletion}");
            let (mut vault, keys) = Vault::joined();
            let mut conflict = if is_deletion {
                sealed_deletion(&vault, BINNED_CONFLICT, &keys)
            } else {
                ConflictData {
                    server_in_bin: Some(true), server_binned_at: Some(date("2020-02-01T12:00:00Z")),
                    ..sealed_conflict(&vault, BINNED_CONFLICT, &keys)
                }
            };
            if !is_whole {
                conflict.server_generation = Some(GENERATION - 1);
            }
            set_conflict(&vault, &conflict);
            for came_from_elsewhere in [true, false] {
                let since = came_from_elsewhere.then_some("2020-02-01T00:00:00+00:00");
                vault.conn().execute(
                    "UPDATE notes SET remote_deleted_at = ?1 WHERE id = ?2", params![since, BINNED_CONFLICT],
                ).unwrap();
                set_conflict(&vault, &conflict);

                vault.settle(BINNED_CONFLICT, Choice::Servers);

                assert!(vault.note(BINNED_CONFLICT).deleted, "{about}");
                vault.purge_expired_bin(date("2025-01-01T00:00:00Z"));
                vault.purge_remote_deletions(date("2025-01-01T00:00:00Z"));
                assert!(vault.notes().exists(BINNED_CONFLICT).unwrap(), "{about}, from elsewhere: {came_from_elsewhere}");
            }
        }
    }
}

/// A new token on what's left would take the rest away from every device.
#[test]
fn a_side_that_cannot_all_be_read_is_not_kept() {
    type Damage = fn(&Vault, &mut ConflictData);
    fn nonsense() -> String {
        "{\"ciphertext\":\"AAAA\",\"iv\":\"AAAA\"}".to_string()
    }
    let damages: [(&str, bool, Damage); 5] = [
        ("a tag", false, |vault, conflict| conflict.server_tags = vec![vault.encrypted("\"Read\""), "nonsense".to_string()]),
        ("a tag that isn't one", false, |vault, conflict| conflict.server_tags = vec![vault.encrypted("7")]),
        ("unknown fields", false, |_, conflict| conflict.server_extra = Some("nonsense".to_string())),
        ("a file", false, |_, conflict| conflict.server_attachments[0].filename = nonsense()),
        ("unknown fields here", true, |_, _| {}),
    ];
    for (what, is_mine, damage) in damages {
        for (choice, resolve) in CHOICES {
            let about = format!("{choice}, {what}");
            let (mut vault, keys) = Vault::joined();
            let mut conflict = sealed_conflict(&vault, CONFLICT, &keys);
            damage(&vault, &mut conflict);
            set_conflict(&vault, &conflict);
            if is_mine {
                vault.conn().execute("UPDATE notes SET extra = ?1 WHERE id = ?2", params![nonsense(), CONFLICT]).unwrap();
            }
            let before = vault.rows();
            sync::open_conflict_resolution(&mut vault.app, CONFLICT).unwrap();

            let settled = resolve(&mut vault.app);

            let not_kept = if is_mine { "keep the server's" } else { "keep mine" };
            assert_eq!(settled.is_ok(), choice == not_kept, "{about}");
            if choice != not_kept {
                assert_eq!(vault.rows(), before, "{about}");
                assert!(stored_conflict(&vault, CONFLICT).is_some(), "{about}");
            }
        }
    }
}

/// Tags that say nothing are no damage: a pull leaves them out too.
#[test]
fn blank_tags_are_readable() {
    let (mut vault, keys) = Vault::joined();
    set_conflict(&vault, &ConflictData {
        server_tags: vec![vault.encrypted("[]"), vault.encrypted("\" \""), vault.encrypted("[\"One\", \"\"]")],
        ..sealed_conflict(&vault, CONFLICT, &keys)
    });
    vault.settle(CONFLICT, Choice::Servers);
    assert_eq!(vault.note(CONFLICT).tags, ["One"]);
}

// ------------------------------------------------------------ Searches

#[test]
fn a_new_search_starts_a_chain() {
    let (mut vault, _) = Vault::joined();
    vault.save_search("Saved");
    let saved = search(&vault, "Saved");
    let state = SavedSearchRepository::new(vault.conn()).sync_state(&saved.id, &vault.key).unwrap().unwrap();
    assert_is_new_token(state.content_hash.as_deref(), "a new search");
    assert_eq!(state.hash_chain, Some(vec![state.content_hash.unwrap()]));
    assert_eq!((state.parent_hash, state.sync_hash, state.needs_sync), (None, None, true));
}

fn search(vault: &Vault, name: &str) -> SavedSearch {
    SavedSearchRepository::new(vault.conn()).list(&vault.key).unwrap().into_iter().find(|search| search.name == name).unwrap()
}

#[test]
fn a_deleted_search_is_a_revision_on_its_chain() {
    for (name, id) in [("Search", SEARCH), ("Unsent search", UNSENT_SEARCH)] {
        let (mut vault, keys) = Vault::joined();
        vault.delete_search(name);

        let repo = SavedSearchRepository::new(vault.conn());
        let state = repo.sync_state(id, &vault.key).unwrap().unwrap();
        let own = legacy(&keys, "search", id, "2020-01-02T00:00:00.000Z");
        assert_is_new_token(state.content_hash.as_deref(), name);
        assert_eq!(state.hash_chain, Some(vec![state.content_hash.unwrap(), own.clone()]), "{name}");
        assert_eq!(state.parent_hash, Some(own.clone()), "{name}");
        // One nobody has sent hasn't been accepted either
        assert_eq!(state.sync_hash, (id == SEARCH).then_some(own), "{name}");
        assert!(state.needs_sync);

        let before = vault.rows();
        repo.delete(id, &vault.key).unwrap();
        assert_eq!(vault.rows(), before, "{name}");
    }
}

// ------------------------------------------------------------ At the same time, and going wrong

/// Another process, such as the command line, can change the vault too.
#[test]
fn a_change_made_elsewhere_meanwhile_stays() {
    let (mut vault, _) = Vault::joined();
    vault.select(PLAIN);
    let mut elsewhere = vault.note(PLAIN);
    elsewhere.content = "Written elsewhere".to_string();
    elsewhere.content_hash = Some(token("elsewhere"));
    vault.notes().store_as_given(&elsewhere, &vault.key).unwrap();

    crate::ui::operations::notes::toggle_word_wrap(&mut vault.app).unwrap();

    let after = vault.note(PLAIN);
    assert_eq!((after.content.as_str(), after.word_wrap), ("Written elsewhere", false));
    assert_eq!(after.parent_hash, Some(token("elsewhere")));
    assert_eq!(vault.app.notes.iter().find(|note| note.id == PLAIN).unwrap().content, "Written elsewhere");
}

#[test]
fn a_text_saved_over_one_from_elsewhere_leaves_that_in_the_history() {
    let (mut vault, _) = Vault::joined();
    vault.select(PLAIN);
    let elsewhere = Note { content: "Written elsewhere".to_string(), tags: vec!["Elsewhere".to_string()], ..vault.note(PLAIN) };
    vault.notes().store_as_given(&elsewhere, &vault.key).unwrap();

    vault.app.editing_note_id = Some(PLAIN.to_string());
    vault.app.note_input = "Typed".to_string();
    vault.app.current_tags = vec!["Work".to_string()];
    crate::ui::operations::notes::save_note(&mut vault.app).unwrap();

    let after = vault.note(PLAIN);
    // The tags weren't touched here
    assert_eq!((after.content.as_str(), after.tags), ("Typed", vec!["Elsewhere".to_string()]));
    let history = vault.versions().get_versions_for_note(PLAIN, &vault.key).unwrap();
    assert_eq!(history[0].content, "Written elsewhere");
}

#[test]
fn a_change_to_a_note_that_is_gone_is_an_error() {
    let (mut vault, _) = Vault::joined();
    vault.select(PLAIN);
    vault.conn().execute("DELETE FROM notes WHERE id = ?1", params![PLAIN]).unwrap();
    let before = vault.rows();

    assert!(crate::ui::operations::notes::toggle_word_wrap(&mut vault.app).is_err());
    assert_eq!(vault.rows(), before);
}

/// Between a look at the note and the save, another copy of the program could put it in the bin,
/// and the text would go there after it.
#[test]
fn a_save_looks_whether_the_note_is_still_there_in_the_transaction_that_stores_it() {
    let (mut vault, _) = Vault::joined();
    vault.select(PLAIN);
    vault.app.editing_note_id = Some(PLAIN.to_string());
    vault.app.note_input = "Typed".to_string();
    vault.app.current_tags = vault.note(PLAIN).tags;
    let key = vault.key;
    crate::repository::AFTER_COMMIT.with(|after| {
        *after.borrow_mut() = Some(Box::new(move |conn| crate::repository::NoteRepository::new(conn).delete(PLAIN, &key).unwrap()));
    });
    crate::ui::operations::notes::save_note(&mut vault.app).unwrap();
    let binned = vault.note(PLAIN);
    assert!(binned.deleted);
    assert_eq!(binned.content, "Typed");
    let chain = binned.hash_chain.unwrap();
    assert_eq!(vault.app.notes.iter().find(|note| note.id == PLAIN).unwrap().content_hash.as_ref(), Some(&chain[1]), "saved, then binned");
}

#[test]
fn a_text_typed_in_a_note_that_goes_meanwhile_is_saved_in_a_new_note() {
    type Goes = fn(&Vault);
    let goes: [(&str, Goes); 3] = [
        ("deleted elsewhere", |vault| {
            vault.conn().execute("UPDATE notes SET deleted = 1, deleted_elsewhere = 1, needs_sync = 0 WHERE id = ?1", params![PLAIN]).unwrap();
        }),
        ("binned by another copy of the program", |vault| vault.notes().delete(PLAIN, &vault.key).unwrap()),
        ("gone for good", |vault| {
            vault.conn().execute("DELETE FROM notes WHERE id = ?1", params![PLAIN]).unwrap();
        }),
    ];
    for (name, go) in goes {
        let (mut vault, _) = Vault::joined();
        vault.select(PLAIN);
        vault.app.editing_note_id = Some(PLAIN.to_string());
        go(&vault);
        let before = vault.notes().get(PLAIN, &vault.key).unwrap().map(|note| (note.content, note.content_hash, note.deleted));

        // Nothing typed is nothing to keep
        let shown = vault.app.notes.iter().find(|note| note.id == PLAIN).unwrap().clone();
        vault.app.note_input = shown.content.clone();
        vault.app.current_tags = shown.tags.clone();
        let count = vault.app.notes.len();
        crate::ui::operations::notes::save_note(&mut vault.app).unwrap();
        assert_eq!(vault.app.notes.len(), count, "{name}");

        vault.app.note_input = " ".to_string();
        crate::ui::operations::notes::save_note(&mut vault.app).unwrap();
        assert_eq!((vault.app.notes.len(), &vault.app.error), (count, &None), "{name}");

        vault.app.note_input = "Typed".to_string();
        crate::ui::operations::notes::save_note(&mut vault.app).unwrap();
        let id = vault.app.editing_note_id.clone().unwrap();
        assert_ne!(id, PLAIN, "{name}");
        let new = vault.note(&id);
        assert_eq!((new.content.as_str(), &new.tags, new.deleted), ("Typed", &shown.tags, false), "{name}");
        assert!(new.content_hash.is_some() && new.needs_sync, "{name}");
        assert_eq!(vault.app.error.as_deref(), Some(rust_i18n::t!("note.deleted_saved_as_new").as_ref()), "{name}");
        let after = vault.notes().get(PLAIN, &vault.key).unwrap().map(|note| (note.content, note.content_hash, note.deleted));
        assert_eq!(after, before, "{name}");

        let files = |note: &Note| note.attachments.iter().map(|file| file.id.clone()).collect::<Vec<_>>();
        assert_eq!(files(&new), files(&shown), "{name}");
        assert!(!new.attachments.is_empty());

        // Saving on goes into that one
        vault.app.note_input = "Typed on".to_string();
        crate::ui::operations::notes::save_note(&mut vault.app).unwrap();
        assert_eq!(vault.note(&id).content, "Typed on", "{name}");
    }
}

#[test]
fn a_change_that_fails_half_way_stores_nothing() {
    let statements = [
        ("notes", "UPDATE"), ("notes", "DELETE"), ("notes", "INSERT"), ("saved_searches", "UPDATE"),
        ("saved_searches", "INSERT"), ("note_sync_metadata", "UPDATE"),
    ];
    // Some are several changes, and one is none
    let one_change = |change: &str| {
        !change.contains(" and ")
            && !["import one deleted for good", "edit one that was brought back", "bin one that is in the bin"].contains(&change)
    };
    for (change, id, make) in all_changes().into_iter().filter(|(change, id, _)| {
        one_change(change) && ![EDITED, UNHASHED, LONG].contains(id) && !(*id == CONFLICT && !change.starts_with("keep"))
    }) {
        let mut failures = 0;
        for (table, event) in statements {
            let (mut vault, _) = Vault::joined();
            let before = vault.rows();
            vault.conn().execute_batch(&format!(
                "CREATE TRIGGER fails AFTER {event} ON {table} BEGIN SELECT RAISE(ABORT, 'No room'); END"
            )).unwrap();

            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(&mut vault, id)));

            vault.conn().execute_batch("DROP TRIGGER fails").unwrap();
            if ended.is_err() {
                failures += 1;
                let mut after = vault.rows();
                // The refusal is what's tried, not that there was something to refuse
                after.retain(|(table, ..), _| table != "held_deletions");
                assert!(after == before, "{change} ({}), {event} on {table}", name_of(id));
            }
        }
        assert!(failures > 0, "{change}");
    }
}

/// Once it has left, a device is like any that never joined.
#[test]
fn after_leaving_a_change_makes_todays_hash() {
    let (mut vault, _) = Vault::joined();
    vault.save(PLAIN, "Typed", &["Work"]);
    SealedSyncRepository::new(vault.conn()).leave().unwrap();
    let before = vault.note(PLAIN);

    vault.save(PLAIN, "Typed after", &["Work"]);

    let after = vault.note(PLAIN);
    assert_eq!(after.content_hash, Some(crate::crypto::CryptoService::new().compute_content_hash(&after, &vault.key)));
    assert_eq!(after.parent_hash, before.content_hash);
    let history = vault.versions().get_versions_for_note(PLAIN, &vault.key).unwrap();
    assert!(history.iter().any(|version| version.is_named_by_number() && version.content == "Typed"));
}

/// Without its date, a note that the server has counts as one that no server has had: once it's
/// deleted, or comes back from a backup.
#[test]
fn an_import_over_a_note_leaves_when_it_was_synced() {
    for strategy in [ImportStrategy::Replace, ImportStrategy::Newer] {
        let (mut vault, _) = Vault::joined();
        let before = vault.note(PLAIN).synced_at;
        assert!(before.is_some());
        vault.import(Vault::in_file(PLAIN, serde_json::json!({ "content": "From a file" })), strategy);
        let after = vault.note(PLAIN);
        assert_eq!((after.content.as_str(), after.synced_at), ("From a file", before));
        assert!(after.needs_sync && after.accepted_token.is_some());
    }
}
