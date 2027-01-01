//! What is in an account after a move

use serde_json::json;

use super::*;

/// One with a thing of each kind in it, which another device has sent
fn full() -> OldWorld {
    let world = OldWorld::new();
    let (note, plain, deleted) = (id(1), id(2), id(3));
    let (kept, of_version) = (id(51), id(52));
    world.there("note", &note, "groceries", json!({ "attachments": [world.file(&kept, "a receipt")], "pinned": true, "color": "red" }));
    world.there("version", &format!("{note}:1"), "groceries before", json!({ "attachments": [world.file(&of_version, "an older receipt")] }));
    world.there("note", &plain, "from before there were hashes", json!({ "contentHash": null, "tags": null }));
    world.there("version", &format!("{deleted}:1"), "of a note that was deleted", json!({}));
    world.there("deletion", &deleted, "", json!({}));
    world.there("search", &id(4), "work", json!({}));
    world
}

const ALL: [&str; 7] = [
    "note groceries", "version groceries before", "note from before there were hashes", "gone 20000000-0000-4000-8000-000000000003", "search work",
    "file a receipt", "file an older receipt",
];

#[test]
fn an_account_from_before_is_moved_whole_and_this_device_is_in_it() {
    let world = full();
    world.device.write(&id(5), "written here");
    let outcome = world.ask().by(&world.device);
    assert_eq!(assert_done(&world.device, &outcome), (0, false));

    let account = world.account();
    let mut expected = set(ALL);
    expected.extend(set(["note written here", "version written here"]));
    assert_eq!(texts_of(&account), expected);
    let note = account.note(&id(1)).unwrap();
    assert_eq!((note.pinned, note.color.as_deref(), note.tags), (true, Some("red"), vec!["home".to_string()]));
    assert_eq!(world.device.text(&id(1)), "groceries");
    assert_eq!(world.device.file_text(&id(51)).as_deref(), Some("a receipt"));
    assert!(super::super::keys::opens(&account, &world.password));
}
