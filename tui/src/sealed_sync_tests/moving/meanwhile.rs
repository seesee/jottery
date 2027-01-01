//! Changes that come while an account is moved

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::repository::sealed::ItemKind;
use crate::sealed_sync_tests::device::{attach, id, note_body, version_body};
use crate::sealed_sync_tests::server::Answer;

fn many(world: &OldWorld) {
    for number in 1..=20 {
        world.there("note", &id(number), &format!("text {number}"), json!({}));
    }
}

/// Each at the last moment that there is, and at the first.
#[test]
fn what_other_devices_do_meanwhile_is_in_the_account() {
    for line in [ITEMS, COMMIT] {
        let world = OldWorld::new();
        many(&world);
        world.there("version", &format!("{}:1", id(3)), "before 3", json!({}));
        let file = world.file(&id(51), "a receipt");
        world.old(|old| old.blobs.clear());
        let file_data = STANDARD.encode(serde_json::to_vec(&CryptoService::new().encrypt_binary(b"a receipt", &world.key).unwrap()).unwrap());
        let does = [
            ("note", world.item("note", &id(1), "changed", json!({ "attachments": [file] }))),
            ("version", world.item("version", &format!("{}:1", id(1)), "text 1", json!({}))),
            ("note", world.item("note", &id(30), "added", json!({}))),
            ("deletion", world.item("deletion", &id(3), "", json!({}))),
            ("search", world.item("search", &id(40), "work", json!({}))),
        ];
        once(&world.server, line, move |server| {
            let mut store = server.store();
            let old = store.old.as_mut().unwrap();
            old.blobs.insert(id(51), file_data);
            does.into_iter().for_each(|(kind, item)| old.plant(kind, item));
        });
        assert_done(&world.device, &world.ask().by(&world.device));
        let mut expected: BTreeSet<String> = (1..=20).filter(|number| ![1, 3].contains(number)).map(|number| format!("note text {number}")).collect();
        let gone = format!("gone {}", id(3));
        expected.extend(set(["note changed", "version text 1", "note added", "search work", "file a receipt", &gone]));
        assert_eq!(texts_of(&world.account()), expected, "{line}");
    }
}

#[test]
fn what_other_devices_do_while_a_key_is_replaced_is_in_the_account() {
    for line in [ITEMS, COMMIT] {
        let world = NewWorld::new();
        let chain = [token("one")];
        let chain = [chain[0].as_str()];
        for number in 1..=5 {
            world.account.put_note(note_body(&id(number), &format!("text {number}"), &chain));
        }
        let (on_server, sync_key) = (world.account.on_server.clone(), world.account.sync_key());
        once(&world.server, line, move |server| {
            let account = Account::existing(server, on_server, sync_key);
            let (one, two) = (token("one"), token("two"));
            let mut note = note_body(&id(1), "changed", &[&two, &one]);
            note.attachments = vec![account.put_file("a receipt")];
            account.put_note(note);
            account.put_version(version_body(&format!("{}:1", id(1)), &id(1), "text 1", &one));
            account.put_deletion(ItemKind::Note, &id(2), &[&two, &one]);
        });
        assert_done(&world.device, &world.ask().by(&world.device));
        let gone = format!("gone {}", id(2));
        assert_eq!(texts_of(&world.moved()), set([
            "note changed", "version text 1", "file a receipt", &gone, "note text 3", "note text 4", "note text 5",
        ]), "{line}");
    }
}

/// A move that gets further goes on, and one that doesn't ends: a hundred commits at the most.
#[test]
fn a_move_ends_if_the_account_never_rests() {
    for (gets_further, commits) in [(false, 10), (true, 100)] {
        let world = OldWorld::new();
        many(&world);
        let (sent, item) = (Arc::new(AtomicUsize::new(0)), world.item("note", &id(1), "again", json!({})));
        let (count, server) = (sent.clone(), world.server.clone());
        world.server.before(move |seen| {
            if !seen.is(COMMIT) {
                return None;
            }
            count.fetch_add(1, Ordering::SeqCst);
            if gets_further {
                server.store().old.as_mut().unwrap().plant("note", item.clone());
                return None;
            }
            Some(Answer::coded(409, "copy_changed"))
        });
        assert_eq!(stop_of(&world.ask().by(&world.device)), (MoveStop::KeepsChanging, false));
        assert_eq!(sent.load(Ordering::SeqCst), commits);

        // What was sent is still there, and the next try has only the rest to do
        world.server.behave();
        world.server.seen();
        assert_done(&world.device, &world.ask().by(&world.device));
        assert!(lines(&world.server).iter().filter(|line| *line == ITEMS).count() <= 1);
    }
}

/// The user goes on writing, and attaches a file and deletes a note. It goes up once this device has joined.
#[test]
fn what_is_written_here_during_a_move_is_neither_lost_nor_brought_back() {
    for line in [ITEMS, COMMIT, "GET vault"] {
        let world = OldWorld::new();
        many(&world);
        world.sync(&world.device);
        world.device.once_answered(&world.server, line, |vault| {
            crate::sealed_sync_tests::device::save(vault, &id(1), "changed here");
            attach(vault, &id(2), "a receipt");
            crate::sealed_sync_tests::device::bin(vault, &id(3));
            vault.notes().empty_trash(&vault.key).unwrap();
            vault.write_new("added here");
        });
        assert_done(&world.device, &world.ask().by(&world.device));
        world.device.sync();
        let texts = texts_of(&world.account());
        for text in ["note changed here", "file a receipt", "note added here", &format!("gone {}", id(3))] {
            assert!(texts.contains(text), "{line}: {text} isn't in {texts:?}");
        }
        assert!(!texts.contains("note text 3"), "{line}");
        assert_eq!(world.device.text(&id(1)), "changed here", "{line}");
    }
}

/// Another copy of the program, or the sync of this one
#[test]
fn nothing_else_syncs_this_vault_while_it_moves_its_account() {
    let world = OldWorld::new();
    many(&world);
    let others = Arc::new(AtomicUsize::new(0));
    let count = others.clone();
    world.device.once_answered(&world.server, ITEMS, move |vault| {
        let conn = vault.app.db.as_ref().unwrap().connection();
        let is_kept_out = crate::sealed_sync::lock::alone(conn).is_none() && crate::sealed_sync::lock::beside_others(conn).is_none();
        count.fetch_add(usize::from(is_kept_out), Ordering::SeqCst);
    });
    assert_done(&world.device, &world.ask().by(&world.device));
    assert_eq!(others.load(Ordering::SeqCst), 1);
    assert!(crate::sealed_sync::lock::alone(world.device.conn()).is_some());
}

/// An edit that the server of version 1 never took goes on from what the account has of the note.
#[test]
fn an_edit_from_before_that_never_went_up_is_no_conflict_afterwards() {
    let world = OldWorld::new();
    many(&world);
    world.sync(&world.device);
    world.device.edit(&id(1), "changed here");
    world.server.before(|seen| seen.is("POST v1/sync/push").then(|| Answer::refused(400)));
    let outcome = world.ask().by(&world.device);
    let MoveResult::Done { join: JoinResult::Joined { sync, .. }, .. } = &outcome.result else { panic!("{outcome:?}") };
    assert!(sync.conflicts.is_empty());
    assert!(texts_of(&world.account()).contains("note changed here"));
}
