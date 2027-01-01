// Which push of a note the server takes ("How a note is accepted" in
// docs/sync-protocol.md). A note's first text has a contentHash and no parentHash. Such a
// push used to be judged by its time, so binning a note on one device overwrote the edit
// that another had just synced.

mod common;

use common::*;
use serde_json::{json, Value};

const EARLIER: &str = "2026-02-01T00:00:00.000Z";
const TIME: &str = "2026-02-02T00:00:00.000Z";
/// The same instant as TIME, as another client writes it
const TIME_ELSEWHERE: &str = "2026-02-02T01:00:00+01:00";
const LATER: &str = "2026-02-03T00:00:00.000Z";

async fn setup() -> (TestDb, axum::Router, String, String) {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let user = create_user(&db.pool, &format!("{}@example.com", new_id()), &random_password()).await;
    let (_, here) = create_device(&db.pool, &user).await;
    let (_, there) = create_device(&db.pool, &user).await;
    (db, app, here, there)
}

/// A note as a client with hashes pushes it: `texts` are its states, the newest first
fn with_history(id: &str, texts: &[&str], time: &str) -> Value {
    let chain: Vec<String> = texts.iter().map(|text| format!("hash-{text}")).collect();
    let mut value = note(id, texts[0], time);
    value["contentHash"] = json!(chain[0]);
    value["parentHash"] = json!(chain.get(1));
    value["hashChain"] = json!(chain);
    value
}

fn with(mut note: Value, fields: Value) -> Value {
    for (name, value) in fields.as_object().unwrap() {
        note[name] = value.clone();
    }
    note
}

/// Changes that leave the hash alone, in one client or another
fn flags() -> Vec<Value> {
    vec![
        json!({ "deleted": true, "deletedAt": LATER }),
        json!({ "pinned": true }),
        json!({ "archived": true, "archivedAt": LATER }),
        json!({ "locked": true, "lockedAt": LATER }),
        json!({ "color": "red" }),
    ]
}

async fn stored(app: &axum::Router, key: &str, id: &str) -> Value {
    let pulled = pull_all(app, key).await;
    let notes = pulled["notes"].as_array().unwrap();
    notes.iter().find(|note| note["id"] == id).expect("the server has the note").clone()
}

#[tokio::test]
async fn a_flag_on_the_first_text_never_overwrites_an_edit_it_has_not_seen() {
    for flag in flags() {
        let (_db, app, here, there) = setup().await;
        let id = new_id();
        push(&app, &there, json!({ "notes": [with_history(&id, &["first"], EARLIER)], "versions": [version(&id, 1, "first")] })).await;
        push(&app, &there, json!({ "notes": [with_history(&id, &["edit", "first"], TIME)] })).await;

        let unaware = with(with_history(&id, &["first"], LATER), flag.clone());
        let response = push(&app, &here, json!({ "notes": [unaware] })).await;

        assert_eq!(response["accepted"], json!([]), "{flag}");
        let rejected = &response["rejected"][0];
        assert_eq!(rejected["id"], json!(id), "{flag}");
        assert_eq!(rejected["reason"], "Conflict: diverged from common ancestor");
        assert_eq!(rejected["serverContent"], "edit");
        assert_eq!(rejected["serverDeleted"], false);
        assert_eq!(rejected["serverContentHash"], "hash-edit");
        assert_eq!(rejected["serverHashChain"], json!(["hash-edit", "hash-first"]));
        // What was pushed is itself the text that both started from
        assert_eq!(rejected["ancestorHash"], "hash-first");
        assert_eq!(rejected["ancestorContent"], "first");

        let kept = stored(&app, &here, &id).await;
        assert_eq!(kept["content"], "edit", "{flag}");
        assert_eq!(kept["deleted"], false, "{flag}");
    }
}

#[tokio::test]
async fn the_first_text_is_the_ancestor_however_many_edits_ago_and_without_a_chain() {
    let (_db, app, here, there) = setup().await;
    let id = new_id();
    push(&app, &there, json!({ "notes": [with_history(&id, &["first"], EARLIER)], "versions": [version(&id, 1, "first")] })).await;
    push(&app, &there, json!({ "notes": [with_history(&id, &["third", "second", "first"], TIME)] })).await;

    let unaware = with(with_history(&id, &["first"], LATER), json!({ "deleted": true, "deletedAt": LATER, "hashChain": null }));
    let response = push(&app, &here, json!({ "notes": [unaware] })).await;

    assert_eq!(response["rejected"][0]["ancestorHash"], "hash-first");
    assert_eq!(response["rejected"][0]["ancestorContent"], "first");
    assert_eq!(stored(&app, &here, &id).await["content"], "third");
}

#[tokio::test]
async fn an_edit_of_the_first_text_conflicts_with_an_edit_it_has_not_seen() {
    let (_db, app, here, there) = setup().await;
    let id = new_id();
    push(&app, &there, json!({ "notes": [with_history(&id, &["first"], EARLIER)] })).await;
    push(&app, &there, json!({ "notes": [with_history(&id, &["theirs", "first"], TIME)] })).await;

    let response = push(&app, &here, json!({ "notes": [with_history(&id, &["mine", "first"], LATER)] })).await;

    assert_eq!(ids(&response["rejected"]), vec![id.clone()]);
    assert_eq!(response["rejected"][0]["ancestorHash"], "hash-first");
    assert_eq!(stored(&app, &here, &id).await["content"], "theirs");
}

#[tokio::test]
async fn a_flag_on_an_edit_that_the_server_has_is_taken_whatever_the_times() {
    for flag in flags() {
        for time in [EARLIER, TIME, LATER] {
            let (_db, app, here, there) = setup().await;
            let id = new_id();
            push(&app, &there, json!({ "notes": [with_history(&id, &["edit", "first"], TIME)] })).await;

            let flagged = with(with_history(&id, &["edit", "first"], time), flag.clone());
            let response = push(&app, &here, json!({ "notes": [flagged] })).await;

            assert_eq!(ids(&response["accepted"]), vec![id.clone()], "{flag} {time}");
            let kept = stored(&app, &there, &id).await;
            for (name, value) in flag.as_object().unwrap() {
                assert_eq!(&kept[name], value, "{flag} {time}");
            }
        }
    }
}

#[tokio::test]
async fn the_newer_flags_of_a_first_text_win_whichever_arrives_first() {
    for flag in flags() {
        for (time, is_taken) in [(EARLIER, false), (TIME_ELSEWHERE, true), (LATER, true)] {
            let (_db, app, here, there) = setup().await;
            let id = new_id();
            push(&app, &there, json!({ "notes": [with_history(&id, &["first"], TIME)] })).await;
            let before = stored(&app, &there, &id).await;

            let flagged = with(with_history(&id, &["first"], time), flag.clone());
            let response = push(&app, &here, json!({ "notes": [flagged] })).await;

            assert_eq!(!ids(&response["accepted"]).is_empty(), is_taken, "{flag} {time}");
            let kept = stored(&app, &there, &id).await;
            for (name, value) in flag.as_object().unwrap() {
                assert_eq!(&kept[name], if is_taken { value } else { &before[name] }, "{flag} {time}");
            }
            if !is_taken {
                assert_eq!(response["rejected"][0]["reason"], "Server has newer version");
            }
        }
    }
}

#[tokio::test]
async fn an_older_flag_on_a_first_text_drops_no_file_added_since() {
    // iOS before 1.6.0 added a file without giving the note a new hash
    let (_db, app, here, there) = setup().await;
    let (id, file) = (new_id(), new_id());
    push(&app, &there, json!({ "notes": [with_history(&id, &["first"], EARLIER)] })).await;
    let with_file = with(with_history(&id, &["first"], LATER), json!({ "attachments": [attachment_ref(&file)] }));
    push(&app, &there, json!({ "notes": [with_file], "attachmentsAuthoritative": true })).await;

    let pinned = with(with_history(&id, &["first"], TIME), json!({ "pinned": true }));
    let response = push(&app, &here, json!({ "notes": [pinned], "attachmentsAuthoritative": true })).await;

    assert_eq!(ids(&response["rejected"]), vec![id.clone()]);
    assert_eq!(ids(&stored(&app, &here, &id).await["attachments"]), vec![file]);
}

#[tokio::test]
async fn a_push_that_builds_on_the_servers_text_is_taken_whatever_the_times() {
    let (_db, app, here, there) = setup().await;
    // Its parent, further back in its chain, and in its chain with no parent named
    let builds = |id: &str| {
        vec![
            with_history(id, &["edit", "first"], EARLIER),
            with_history(id, &["edit", "between", "first"], EARLIER),
            with(with_history(id, &["edit", "first"], EARLIER), json!({ "parentHash": null })),
        ]
    };
    for which in 0..3 {
        let id = new_id();
        push(&app, &there, json!({ "notes": [with_history(&id, &["first"], TIME)] })).await;

        let response = push(&app, &here, json!({ "notes": [builds(&id)[which]] })).await;

        assert_eq!(ids(&response["accepted"]), vec![id.clone()], "{which}");
        assert_eq!(stored(&app, &there, &id).await["content"], "edit");
    }
}

#[tokio::test]
async fn two_first_texts_of_one_note_conflict_whichever_is_later() {
    for time in [EARLIER, LATER] {
        let (_db, app, here, there) = setup().await;
        let id = new_id();
        push(&app, &there, json!({ "notes": [with_history(&id, &["theirs"], TIME)] })).await;

        let response = push(&app, &here, json!({ "notes": [with_history(&id, &["mine"], time)] })).await;

        assert_eq!(ids(&response["rejected"]), vec![id.clone()], "{time}");
        assert_eq!(response["rejected"][0]["ancestorHash"], Value::Null);
        assert_eq!(stored(&app, &here, &id).await["content"], "theirs");
    }
}

#[tokio::test]
async fn a_copy_of_the_same_save_under_a_hash_of_its_own_is_no_conflict() {
    // An export imported over its own note, or a note from before hashes that two devices
    // each gave one: no chain links them, but they are the same save
    for theirs in [vec!["theirs"], vec!["theirs", "first"]] {
        let (_db, app, here, there) = setup().await;
        let id = new_id();
        push(&app, &there, json!({ "notes": [with_history(&id, &theirs, TIME)] })).await;

        let response = push(&app, &here, json!({ "notes": [with_history(&id, &["copy"], TIME_ELSEWHERE)] })).await;

        assert_eq!(ids(&response["accepted"]), vec![id.clone()]);
        assert_eq!(stored(&app, &there, &id).await["content"], "copy");
    }
}

#[tokio::test]
async fn equal_times_do_not_let_an_older_text_or_an_edit_in() {
    // A pin in the TUI makes a new hash and leaves the time alone
    for known in [json!({}), json!({ "hashChain": null })] {
        let (_db, app, here, there) = setup().await;
        let id = new_id();
        push(&app, &there, json!({ "notes": [with_history(&id, &["first"], TIME)] })).await;
        push(&app, &there, json!({ "notes": [with(with_history(&id, &["edit", "first"], TIME), known.clone())] })).await;

        for stale in [with_history(&id, &["first"], TIME), with_history(&id, &["mine", "first"], TIME)] {
            let response = push(&app, &here, json!({ "notes": [stale] })).await;
            assert_eq!(ids(&response["rejected"]), vec![id.clone()], "{known}");
            assert_eq!(stored(&app, &here, &id).await["content"], "edit");
        }
    }
}

#[tokio::test]
async fn times_decide_while_either_side_has_no_hash() {
    let plain = |id: &str, text: &str, time: &str| note(id, text, time);
    let hashed = |id: &str, text: &str, time: &str| with_history(id, &[text], time);
    let edited = |id: &str, text: &str, time: &str| with_history(id, &[text, "first"], time);
    type Make = dyn Fn(&str, &str, &str) -> Value;
    let pairs: [(&Make, &Make); 4] = [(&plain, &plain), (&plain, &hashed), (&hashed, &plain), (&edited, &plain)];

    for (number, (held, pushed)) in pairs.into_iter().enumerate() {
        for (time, is_taken) in [(EARLIER, false), (TIME_ELSEWHERE, true), (LATER, true)] {
            let (_db, app, here, there) = setup().await;
            let id = new_id();
            push(&app, &there, json!({ "notes": [held(&id, "theirs", TIME)] })).await;

            let response = push(&app, &here, json!({ "notes": [pushed(&id, "mine", time)] })).await;

            assert_eq!(!ids(&response["accepted"]).is_empty(), is_taken, "pair {number}, {time}");
            assert_eq!(stored(&app, &here, &id).await["content"], if is_taken { "mine" } else { "theirs" });
            if !is_taken {
                assert_eq!(response["rejected"][0]["reason"], "Server has newer version");
            }
        }
    }
}

#[tokio::test]
async fn a_refused_bin_can_be_settled_either_way() {
    let (_db, app, here, there) = setup().await;
    let id = new_id();
    push(&app, &there, json!({ "notes": [with_history(&id, &["first"], EARLIER)] })).await;
    push(&app, &there, json!({ "notes": [with_history(&id, &["edit", "first"], TIME)] })).await;
    let binned = json!({ "deleted": true, "deletedAt": LATER });
    push(&app, &here, json!({ "notes": [with(with_history(&id, &["first"], LATER), binned.clone())] })).await;

    // Keep mine: the clients name the server's hash as the parent, and keep the text's own hash
    let mine = with(
        with_history(&id, &["first"], LATER),
        json!({ "deleted": true, "deletedAt": LATER, "parentHash": "hash-edit", "hashChain": ["hash-first", "hash-edit"] }),
    );
    let response = push(&app, &here, json!({ "notes": [mine] })).await;
    assert_eq!(ids(&response["accepted"]), vec![id.clone()]);

    // Keep the server's, and bin that
    let (_db, app, here, there) = setup().await;
    push(&app, &there, json!({ "notes": [with_history(&id, &["edit", "first"], TIME)] })).await;
    let response = push(&app, &here, json!({ "notes": [with(with_history(&id, &["edit", "first"], LATER), binned)] })).await;
    assert_eq!(ids(&response["accepted"]), vec![id]);
}
