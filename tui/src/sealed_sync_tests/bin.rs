//! A bin that is cleared by itself as a vault is unlocked. That is before the first sync, so this
//! device can have missed that another one took a note out of it.

use chrono::{Duration, Utc};
use rusqlite::params;
use serde_json::json;

use super::device::{id, Account, Device, LONG_AGO};
use super::moving::OldWorld;
use super::server::FakeServer;
use crate::backup::{create_backup, restore_backup, RestoreKeys};
use crate::crypto::CryptoService;
use crate::db::Database;
use crate::test_support::database_password;
use crate::ui::operations::sync::sync_vault;

/// Sync with an account that isn't sealed
fn sync_old(device: &Device) {
    sync_vault(device.conn(), &CryptoService::new(), &device.key, false, &|_| {}, &device.link, std::time::Instant::now()).unwrap();
}

fn sync_sealed(device: &Device) {
    device.sync();
}

fn clear_the_bin(device: &Device) -> usize {
    device.notes().purge_expired_bin(Utc::now() - Duration::days(30), &device.key).unwrap()
}

/// What goes by itself gets the date on which it went into the bin, and the server keeps a note that was
/// changed after its deletion. Dated as it's cleared, it would be gone everywhere, with its history.
#[test]
fn a_note_that_another_device_took_out_of_the_bin_outlives_the_clearing_of_it_here() {
    for is_taken_out in [true, false] {
        for is_joined in [false, true] {
            let about = format!("joined: {is_joined}, taken out: {is_taken_out}");
            let (here, other, sync): (_, _, fn(&Device)) = if is_joined {
                let account = Account::in_generation(&FakeServer::new(), 2);
                (account.device(), account.device(), sync_sealed)
            } else {
                let world = OldWorld::new();
                world.there("note", &id(9), "so that there is an account", json!({}));
                let other = world.another();
                (world.device, other, sync_old)
            };
            let [written, long_ago] = [32, 31].map(|days| (Utc::now() - Duration::days(days)).to_rfc3339());
            here.write(&id(1), "groceries");
            here.conn().execute("UPDATE notes SET created_at = ?1, modified_at = ?1", [&written]).unwrap();
            sync(&here);
            here.bin(&id(1));
            here.conn().execute("UPDATE notes SET deleted_at = ?1, modified_at = ?1 WHERE deleted = 1", [&long_ago]).unwrap();
            sync(&here);
            sync(&other);
            if is_taken_out {
                other.restore(&id(1));
                sync(&other);
            }

            assert_eq!(clear_the_bin(&here), 1, "{about}");
            let dated: String = here.conn().query_row("SELECT deleted_at FROM note_deletions WHERE id = ?1", [id(1)], |row| row.get(0)).unwrap();
            for device in [&here, &other, &here] {
                sync(device);
            }
            assert_eq!(here.find(&id(1)).is_some_and(|note| !note.deleted), is_taken_out, "{about}: here");
            assert_eq!(other.find(&id(1)).is_some_and(|note| !note.deleted), is_taken_out, "{about}: on the other");
            assert_eq!(chrono::DateTime::parse_from_rfc3339(&dated).unwrap(), chrono::DateTime::parse_from_rfc3339(&long_ago).unwrap(), "{about}");
            if is_taken_out {
                assert_eq!((here.text(&id(1)), other.text(&id(1))), ("groceries".to_string(), "groceries".to_string()), "{about}");
            }
        }
    }
}

/// The server refuses a deletion that is older than the note's last change, and the note would be back in the
/// bin for another 30 days. Clients write times of their own kinds, and a note can change in the bin.
#[test]
fn a_bin_that_is_cleared_dates_a_deletion_at_or_after_the_last_change_of_its_note() {
    let day = (Utc::now() - Duration::days(31)).date_naive();
    let at = |time: &str| format!("{day}T{time}");
    let cases = [
        ("binned by the web app, which cuts to milliseconds", at("10:00:00.123Z"), at("10:00:00.123456Z"), true),
        ("binned to the nanosecond", at("10:00:00.123456789Z"), at("10:00:00.123456789Z"), true),
        ("changed in the bin", at("10:00:00Z"), at("11:30:00.5+00:00"), true),
        ("in another zone", at("10:00:00+00:00"), at("12:00:00.000001+02:00"), true),
        ("by a clock that is ahead", at("10:00:00Z"), (Utc::now() + Duration::days(3)).to_rfc3339(), false),
    ];
    for is_joined in [false, true] {
        for (name, binned_at, changed_at, is_after) in &cases {
            let device = if is_joined { Account::in_generation(&FakeServer::new(), 2).device() } else { OldWorld::new().device };
            device.write(&id(1), "groceries");
            device.bin(&id(1));
            device.conn().execute("UPDATE notes SET deleted_at = ?1, modified_at = ?2", [binned_at, changed_at]).unwrap();
            assert_eq!(clear_the_bin(&device), 1, "{name}");
            let now = Utc::now();
            let dated: String = device.conn().query_row("SELECT deleted_at FROM note_deletions WHERE id = ?1", [id(1)], |row| row.get(0)).unwrap();
            let [dated, changed_at] = [&dated, changed_at].map(|time| chrono::DateTime::parse_from_rfc3339(time).unwrap().to_utc());
            assert!(dated <= now, "{name}, joined: {is_joined}");
            assert_eq!(dated >= changed_at, *is_after, "{name}, joined: {is_joined}");
        }
    }
}

#[test]
fn a_note_that_the_web_app_binned_is_gone_from_the_server_once_the_bin_is_cleared() {
    let world = OldWorld::new();
    let day = (Utc::now() - Duration::days(31)).date_naive();
    world.there("note", &id(1), "groceries", json!({
        "deleted": true, "deletedAt": format!("{day}T10:00:00.123Z"), "modifiedAt": format!("{day}T10:00:00.123456Z"),
    }));
    sync_old(&world.device);
    // What came in the bin counts its days from then, here as 31 days ago
    world.device.conn().execute("UPDATE notes SET remote_deleted_at = NULL, deleted_at = ?1", [format!("{day}T10:00:00.123Z")]).unwrap();
    assert_eq!(clear_the_bin(&world.device), 1);
    sync_old(&world.device);
    sync_old(&world.device);
    assert!(world.device.find(&id(1)).is_none());
}

/// Whoever empties the bin means what is in it now.
#[test]
fn a_bin_that_is_emptied_by_hand_dates_it_now() {
    let world = OldWorld::new();
    world.device.write(&id(1), "groceries");
    world.device.bin(&id(1));
    let before = Utc::now();
    world.device.notes().empty_trash(&world.device.key).unwrap();
    let (_, dated) = world.device.notes().get_pending_deletions().unwrap().remove(0);
    assert!(chrono::DateTime::parse_from_rfc3339(&dated).unwrap() >= before);
}

/// Another copy of the program starts to join just as this one clears the bin.
#[test]
fn a_joining_that_begins_as_the_bin_is_cleared_keeps_everything_in_it() {
    for is_remote in [false, true] {
        let account = Account::in_generation(&FakeServer::new(), 2);
        let device = account.device();
        device.write(&id(1), "groceries");
        device.bin(&id(1));
        let went_elsewhere = is_remote.then_some(LONG_AGO);
        device.conn().execute("UPDATE notes SET deleted_at = ?1, remote_deleted_at = ?2", params![LONG_AGO, went_elsewhere]).unwrap();
        let vault = device.vault.clone();
        Device::at_points(move |_| {
            vault.borrow().app.db.as_ref().unwrap().connection().execute("UPDATE sealed_sync SET joining = ''", []).unwrap();
        });
        let purged = if is_remote {
            device.notes().purge_remote_deletions(Utc::now(), &device.key)
        } else {
            device.notes().purge_expired_bin(Utc::now(), &device.key)
        };
        assert_eq!(purged.unwrap(), 0);
        Device::at_no_points();
        assert!(device.find(&id(1)).is_some());
    }
}

/// A device that is in the account gets its notes back from before the account was sealed, and bins one that
/// another had deleted for good by then. That deletion doesn't say of which state, so the server lost nothing.
#[test]
fn a_note_from_an_old_backup_that_was_deleted_since_is_nothing_that_the_server_lost() {
    let world = OldWorld::new();
    world.device.write(&id(1), "groceries");
    world.device.write(&id(2), "so that there is an account");
    sync_old(&world.device);
    let of_db = |device: &Device| Database::open_another(&device.vault.borrow().path(), database_password()).unwrap();
    let saved = create_backup(&of_db(&world.device), &world.device.key, None).unwrap();
    world.device.purge(&id(1));
    sync_old(&world.device);
    world.ask().by(&world.device);

    let device = world.account().device();
    let mut keys = RestoreKeys::within(world.device.key);
    keys.vault_key = device.key;
    restore_backup(&of_db(&device), &saved, &keys, None).unwrap();
    device.bin(&id(1));
    let outcome = device.sync();
    assert!(outcome.lost_by_server.is_empty(), "{outcome:?}");
    assert!(device.find(&id(1)).is_none_or(|note| note.deleted));
}

/// Nobody had decided about the other side, and the deletion is built on this one only.
#[test]
fn a_note_deleted_for_good_in_the_middle_of_a_conflict_is_back_with_the_other_side_and_can_be_deleted_again() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "base");
    device.sync();
    account.change_there(&id(1), |body| body.content = "theirs".to_string());
    device.edit(&id(1), "mine");
    device.sync();
    assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("theirs"));

    device.purge(&id(1));
    device.sync();
    device.sync();
    assert!(!account.is_gone("note", &id(1)));
    assert_eq!((device.text(&id(1)), device.note(&id(1)).deleted), ("theirs".to_string(), false));
    assert!(device.conflict(&id(1)).is_none());

    device.purge(&id(1));
    device.sync();
    device.sync();
    assert!(account.is_gone("note", &id(1)) && device.is_deleted_for_good(&id(1)));
}
