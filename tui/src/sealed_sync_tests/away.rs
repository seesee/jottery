//! A device that was away, and meets a server that went on without it. Chains are cut at 50
//! entries and every save makes a token, so it often can't tell from a chain whether that was
//! built on what it has. A server that lost nothing is never to be said to have.

use super::device::{id, note_body, Account, Device};
use crate::change_tests::vault::{token, Choice};
use crate::crypto::MAX_HASH_CHAIN_LENGTH;
use crate::repository::NoteVersion;

/// A note that both devices have, and that one of them then saves so many times, with a sync
/// after each sitting of 20
fn apart(saves: usize) -> (Account, Device, Device, String) {
    let account = Account::new();
    let (away, busy) = (account.device(), account.device());
    away.write(&id(1), "As it was");
    away.sync();
    busy.sync();
    go_on(&busy, saves);
    (account, away, busy, id(1))
}

fn go_on(busy: &Device, saves: usize) {
    for save in 1..=saves {
        busy.retype(&id(1), &format!("Save {save}"));
        if save % 20 == 0 {
            busy.sync();
        }
    }
    busy.sync();
}

fn own_versions(device: &Device, id: &str) -> Vec<NoteVersion> {
    device.history(id).into_iter().filter(NoteVersion::is_device_only).collect()
}

#[test]
fn many_saves_elsewhere_are_taken_and_what_was_here_stays_in_this_device_s_history_alone() {
    for saves in [20, 60, 100] {
        let (account, away, _busy, note) = apart(saves);
        account.pushes();
        let outcome = away.sync();
        assert!(outcome.lost_by_server.is_empty(), "after {saves} saves");
        assert_eq!((away.text(&note), away.conflict(&note).is_none()), (format!("Save {saves}"), true));
        assert!(!away.is_unsent(&note));
        let kept: Vec<String> = own_versions(&away, &note).into_iter().map(|version| version.content).collect();
        // With a whole chain it's known that the other device had it
        assert_eq!(kept, if saves < MAX_HASH_CHAIN_LENGTH { vec![] } else { vec!["As it was"] });
        away.sync();
        assert!(account.pushes().is_empty(), "there is nothing to send");
    }
}

#[test]
fn what_was_here_is_kept_once_however_often_the_chain_doesn_t_reach_back() {
    let (_account, away, busy, note) = apart(60);
    away.sync();
    busy.act(|vault| vault.change(&id(1), |note| note.pinned = true));
    for _ in 0..60 {
        busy.act(|vault| vault.press(&id(1), 'p'));
    }
    busy.sync();
    // Another chain that doesn't reach back, with the same text
    assert!(away.sync().lost_by_server.is_empty());
    assert_eq!(own_versions(&away, &note).len(), 1);
}

#[test]
fn a_deletion_after_many_saves_reaches_a_device_that_was_away() {
    for saves in [20, 60] {
        let (account, away, busy, note) = apart(saves);
        busy.purge(&note);
        busy.sync();
        let outcome = away.sync();
        assert!(outcome.lost_by_server.is_empty(), "after {saves} saves");
        assert!(away.note(&note).deleted_elsewhere && !away.is_unsent(&note));
        assert!(own_versions(&away, &note).is_empty(), "it's in the bin");
        away.sync();
        assert!(account.is_gone("note", &note));
    }
}

#[test]
fn a_note_only_binned_here_still_goes_with_a_deletion_after_many_saves() {
    let (account, away, busy, note) = apart(60);
    away.bin(&note);
    busy.purge(&note);
    busy.sync();
    assert!(away.sync().lost_by_server.is_empty());
    assert!(away.note(&note).deleted_elsewhere);
    assert!(account.is_gone("note", &note));
}

/// Whoever settles a conflict keeps the token that they went on from at the end of the chain,
/// though it's older than all that was cut away
#[test]
fn a_settled_conflict_of_a_device_that_was_away_longer_is_no_loss_either() {
    for deletes in [false, true] {
        let account = Account::new();
        let (longest, away, busy) = (account.device(), account.device(), account.device());
        busy.write(&id(1), "First");
        for device in [&busy, &longest, &away] {
            device.sync();
        }
        longest.retype(&id(1), "Written on the train");
        busy.retype(&id(1), "As it was");
        busy.sync();
        away.sync();
        go_on(&busy, 80);
        longest.sync();
        longest.settle(&id(1), Choice::Mine);
        longest.sync();

        let there = account.note(&id(1)).unwrap();
        assert_eq!((there.content.as_str(), there.hash_chain.len()), ("Written on the train", MAX_HASH_CHAIN_LENGTH));
        assert!(!there.hash_chain.contains(&away.token(&id(1))));
        assert!(away.history(&id(1)).is_empty());
        if deletes {
            longest.purge(&id(1));
            longest.sync();
        }
        let outcome = away.sync();
        assert!(outcome.lost_by_server.is_empty());
        assert_eq!(away.note(&id(1)).deleted_elsewhere, deletes);
        assert!(!away.is_unsent(&id(1)));
        if !deletes {
            assert_eq!(own_versions(&away, &id(1)).len(), 1);
        }
    }
}

#[test]
fn a_full_chain_that_goes_past_what_is_here_shows_a_loss() {
    let (account, away, note) = {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "One");
        device.sync();
        (account, device, id(1))
    };
    let first = away.token(&note);
    away.retype(&note, "Taken and lost");
    away.sync();
    // It went on for 48 saves from what was before that
    let mut chain: Vec<String> = (0..48).map(|number| token(&format!("s{number}"))).collect();
    chain.extend([first, token("older")]);
    let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
    account.put_note(note_body(&note, "Another branch", &chain));
    let outcome = away.sync();
    assert!(outcome.lost_by_server.contains(&note));
    let kept = away.history(&note);
    assert_eq!((kept.len(), kept[0].content.as_str(), kept[0].is_device_only()), (1, "Taken and lost", false));
}

/// Such a note has the deletion's token, but its text may be nobody else's.
#[test]
fn a_held_notes_own_text_goes_into_history_when_another_device_brings_the_note_back() {
    for saves in [1, 80] {
        let account = Account::new();
        let (keeper, other) = (account.device(), account.device());
        keeper.write(&id(1), "First");
        keeper.sync();
        other.sync();
        // Of an edit and a deletion the user keeps the deletion
        keeper.retype(&id(1), "Only here");
        account.change_there(&id(1), |note| note.content = "Another".to_string());
        keeper.sync();
        account.delete_there(&id(1));
        keeper.sync();
        keeper.settle(&id(1), Choice::Servers);
        assert!(keeper.note(&id(1)).deleted_elsewhere);
        keeper.conn().execute("DELETE FROM note_versions", []).unwrap();
        let deletion = keeper.token(&id(1));

        other.sync();
        other.restore(&id(1));
        go_on(&other, saves);
        let outcome = keeper.sync();
        assert!(outcome.lost_by_server.is_empty());
        assert_eq!(keeper.text(&id(1)), other.text(&id(1)));
        let kept: Vec<_> = keeper.history(&id(1)).into_iter().filter(|version| version.content == "Only here").collect();
        assert_eq!(kept.len(), 1, "{saves} saves");
        assert_ne!(kept[0].content_hash, Some(deletion));
        // What nobody can place in the chain stays on this device
        assert_eq!(kept[0].is_device_only(), saves > 50);
        other.sync();
        assert_eq!(other.history_texts(&id(1)).contains("Only here"), saves < 50);

        // And it isn't kept again
        other.purge(&id(1));
        other.sync();
        keeper.sync();
        assert_eq!(keeper.history(&id(1)).iter().filter(|version| version.content == "Only here").count(), 1);
    }
}

#[test]
fn a_chain_with_the_note_s_own_token_is_no_loss_though_the_accepted_one_is_cut_off() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "First");
    device.sync();
    // The server took this, and the answer was lost
    device.bin(&id(1));
    let own = device.token(&id(1));
    account.put_note(note_body(&id(1), "Settled", &[&token("settled"), &own]));
    let outcome = device.sync();
    assert_eq!((device.text(&id(1)).as_str(), outcome.lost_by_server.len()), ("Settled", 0));
    assert!(device.history(&id(1)).is_empty());
}
