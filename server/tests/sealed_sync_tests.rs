// Pushing and pulling sealed items: which revisions the server accepts, what it
// answers when it doesn't, and that a pull misses nothing.

mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use common::*;
use http_body_util::BodyExt;
use jottery_server::{config::Config, db::{counted_size, ItemRepository}, models::SealedItem};
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

const MB: usize = 1024 * 1024;

struct Fixture {
    db: TestDb,
    app: Router,
    user: String,
    key: String,
    vault: (i64, String),
}

async fn setup() -> Fixture {
    setup_with(test_config()).await
}

async fn setup_with(config: Config) -> Fixture {
    let db = migrated_db().await;
    let app = app_with(&db.pool, config);
    let (user, key) = account(&db).await;
    let vault = ready_vault(&app, &key).await;
    Fixture { db, app, user, key, vault }
}

/// An account with one device: (user id, API key).
async fn account(db: &TestDb) -> (String, String) {
    let email = format!("{}@example.com", new_id());
    let user = create_user(&db.pool, &email, &random_password()).await;
    let (_, key) = create_device(&db.pool, &user).await;
    (user, key)
}

impl Fixture {
    async fn push(&self, items: impl Into<Vec<Value>>) -> Value {
        push_sealed(&self.app, &self.key, &self.vault, items).await
    }

    async fn try_push(&self, items: impl Into<Vec<Value>>) -> (StatusCode, Value) {
        try_push_sealed(&self.app, &self.key, &self.vault, items).await
    }

    async fn pull(&self, cursor: &str, limit: Option<i64>) -> Value {
        pull_sealed(&self.app, &self.key, &self.vault, cursor, limit).await
    }

    /// Everything stored, in commit order.
    async fn stored(&self) -> Vec<Value> {
        self.pull("", Some(500)).await["items"].as_array().unwrap().clone()
    }

    /// One item by the path it is asked for, escaped by the test.
    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let (generation, key_id) = &self.vault;
        let uri = format!("/api/v2/items/{path}?generation={generation}&keyId={key_id}");
        call(&self.app, "GET", &uri, Some(&self.key), None).await
    }

    async fn seq(&self, id: &str) -> i64 {
        sqlx::query_scalar("SELECT seq FROM items WHERE user_id = ? AND id = ?")
            .bind(&self.user)
            .bind(id)
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }

    async fn links(&self, id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT blob_id FROM item_blobs WHERE user_id = ? AND item_id = ? ORDER BY blob_id",
        )
        .bind(&self.user)
        .bind(id)
        .fetch_all(&self.db.pool)
        .await
        .unwrap()
    }

    async fn update_account(&self, sql: &'static str) {
        sqlx::query(sql).bind(&self.user).execute(&self.db.pool).await.unwrap();
    }
}

fn with(mut item: Value, field: &str, value: Value) -> Value {
    item[field] = value;
    item
}

fn gone(id: &str, rev: &str, ancestors: &[&str]) -> Value {
    with(sealed("note", id, rev, ancestors), "gone", json!(true))
}

fn version_of(note_id: &str, id: &str, rev: &str) -> Value {
    with(sealed("version", id, rev, &[]), "noteId", json!(note_id))
}

/// A note that counts for `size` bytes: its data, and `[]` for its ancestors.
fn of_size(id: &str, rev: &str, size: usize) -> Value {
    sealed_with_data("note", id, rev, &[], &vec![2; size - 2])
}

/// With as many earlier revisions as one item may have: a million bytes as stored,
/// of which `data` shows nothing.
fn long_history(item: Value) -> Value {
    with(item, "ancestors", json!(vec![rev("old"); 40_000]))
}

/// Naming 10,000 files, which counts for over 2 MB.
fn many_files(item: Value) -> Value {
    let files: Vec<String> = (0..10_000).map(|n| format!("{n:036}")).collect();
    with(item, "blobs", json!(files))
}

fn accepted(items: &[&Value]) -> Value {
    items
        .iter()
        .map(|item| json!({ "kind": item["kind"], "id": item["id"], "rev": item["rev"] }))
        .collect()
}

fn reply(accepted: Value) -> Value {
    json!({ "accepted": accepted, "rejected": [], "skipped": [], "missingBlobs": [] })
}

// How the server decides

#[tokio::test]
async fn an_item_the_server_lacks_is_accepted() {
    let f = setup().await;
    // Its history doesn't matter: there is nothing to compare it with
    let note = sealed("note", &new_id(), "r2", &["r1"]);

    assert_eq!(f.push([note.clone()]).await, reply(accepted(&[&note])));
    assert_eq!(f.stored().await, [note]);
}

#[tokio::test]
async fn an_equal_revision_changes_nothing() {
    let f = setup().await;
    let id = new_id();
    let first = with(sealed("note", &id, "r1", &["r0"]), "blobs", json!(["a"]));
    f.push([first.clone()]).await;
    let seq = f.seq(&id).await;

    let mut again = sealed_with_data("note", &id, "r1", &[], &[9; 40]);
    again["blobs"] = json!(["b"]);
    let response = f.push([again.clone()]).await;

    assert_eq!(response["accepted"], accepted(&[&again]));
    assert_eq!(f.stored().await, [first]);
    assert_eq!(f.seq(&id).await, seq);
}

#[tokio::test]
async fn a_revision_built_on_the_head_replaces_it() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "r1", &[])]).await;
    let seq = f.seq(&id).await;

    // However far back the head is
    let next = sealed("note", &id, "r4", &["r3", "r2", "r1"]);
    assert_eq!(f.push([next.clone()]).await, reply(accepted(&[&next])));

    assert_eq!(f.stored().await, [next]);
    assert!(f.seq(&id).await > seq, "the other devices would never hear of it");
}

#[tokio::test]
async fn any_other_revision_is_rejected_with_the_head() {
    let f = setup().await;
    let id = new_id();
    let head = sealed("note", &id, "r2", &["r1"]);
    f.push([head.clone()]).await;

    // One that split off, one that is older, and one that shares nothing
    for (rev, ancestors) in [("other", &["r1"][..]), ("r1", &[]), ("odd", &["x"])] {
        let response = f.push([sealed("note", &id, rev, ancestors)]).await;

        assert_eq!(
            response,
            json!({
                "accepted": [],
                "rejected": [{ "kind": "note", "id": id, "head": head }],
                "skipped": [],
                "missingBlobs": [],
            }),
            "{rev}"
        );
    }
    assert_eq!(f.stored().await, [head]);
}

#[tokio::test]
async fn a_rejection_carries_the_head_and_the_common_version() {
    let f = setup().await;
    let (id, other) = (new_id(), new_id());
    let head = sealed("note", &id, "r5", &["r4", "r3", "r2", "r1"]);
    f.push([
        head.clone(),
        sealed("note", &other, "o1", &[]),
        // The newest the two share was never stored as a version
        version_of(&id, "v2", "r2"),
        version_of(&id, "v1", "r1"),
        // Only on the server's side, and another note's
        version_of(&id, "v4", "r4"),
        version_of(&other, "elsewhere", "r3"),
    ])
    .await;

    let response = f.push([sealed("note", &id, "mine", &["r3", "r2", "r1"])]).await;

    assert_eq!(
        response["rejected"],
        json!([{
            "kind": "note",
            "id": id,
            "head": head,
            "ancestor": version_of(&id, "v2", "r2"),
        }])
    );
}

#[tokio::test]
async fn a_revision_the_head_has_passed_is_itself_the_common_one() {
    let f = setup().await;
    let id = new_id();
    f.push([
        sealed("note", &id, "r3", &["r2", "r1"]),
        version_of(&id, "v1", "r1"),
        version_of(&id, "v2", "r2"),
    ])
    .await;

    let response = f.push([sealed("note", &id, "r2", &["r1"])]).await;

    assert_eq!(response["rejected"][0]["ancestor"]["id"], json!("v2"));
}

#[tokio::test]
async fn the_common_version_may_come_in_the_same_push() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "theirs", &["r1"])]).await;

    let response = f
        .push([sealed("note", &id, "mine", &["r1"]), version_of(&id, "v1", "r1")])
        .await;

    assert_eq!(response["rejected"][0]["ancestor"]["id"], json!("v1"));
}

#[tokio::test]
async fn a_reply_carries_heads_only_up_to_a_pages_worth() {
    // For each note: the size of its head, of the version both sides share, if it
    // is stored, and whether the rejection carries them
    let small = 100;
    for (name, notes) in [
        ("exactly full", vec![(8 * MB, 0, true), (8 * MB, 0, true), (small, 0, false)]),
        // Nor does a later one that would fit
        ("a byte over", vec![(8 * MB, 0, true), (8 * MB + 1, 0, false), (small, 0, false)]),
        ("versions count", vec![(small, 0, true), (8 * MB, 8 * MB, false)]),
        ("the first always goes", vec![(17 * MB, small, true), (small, 0, false)]),
    ] {
        let f = setup_with(Config { max_note_content_size: 17 * MB, ..test_config() }).await;
        f.update_account("UPDATE users SET max_upload_size_mb = 50 WHERE id = ?").await;
        let mut stale = Vec::new();
        for (head, version, _) in &notes {
            let id = new_id();
            // One revision as stored takes 24 bytes more than none
            let head = of_size(&id, "theirs", head - 24);
            f.push([with(head, "ancestors", json!([rev("shared")]))]).await;
            if *version > 0 {
                let shared = with(of_size(&new_id(), "shared", *version), "noteId", json!(id));
                f.push([with(shared, "kind", json!("version"))]).await;
            }
            stale.push(sealed("note", &id, "mine", &["shared"]));
        }

        let response = f.push(stale.clone()).await;

        let rejected = response["rejected"].as_array().unwrap();
        assert_eq!(rejected.len(), notes.len(), "{name}");
        for ((item, sent), (_, version, carried)) in rejected.iter().zip(&stale).zip(&notes) {
            assert_eq!(item["id"], sent["id"], "{name}");
            // Absent rather than null
            assert_eq!(item.get("head").is_some(), *carried, "{name}");
            assert_eq!(item.get("ancestor").is_some(), *carried && *version > 0, "{name}");
        }
    }
}

#[tokio::test]
async fn a_saved_search_follows_the_same_rules() {
    let f = setup().await;
    let id = new_id();
    let head = sealed("search", &id, "s2", &["s1"]);
    f.push([sealed("search", &id, "s1", &[])]).await;
    f.push([head.clone()]).await;

    let response = f.push([sealed("search", &id, "s3", &["s1"])]).await;

    assert_eq!(
        response["rejected"],
        json!([{ "kind": "search", "id": id, "head": head }])
    );
}

#[tokio::test]
async fn items_of_different_kinds_may_share_an_id() {
    let f = setup().await;
    let id = new_id();
    let items = [sealed("note", &id, "n", &[]), sealed("search", &id, "s", &[])];

    assert_eq!(f.push(&items).await["rejected"], json!([]));
    assert_eq!(f.stored().await, items);
}

#[tokio::test]
async fn an_unknown_kind_round_trips() {
    let f = setup().await;
    let item = sealed("settings", "all", "r1", &[]);

    assert_eq!(f.push([item.clone()]).await, reply(accepted(&[&item])));
    assert_eq!(json!(f.stored().await), json!([item]));
    assert_eq!(f.get("settings/all").await, (StatusCode::OK, item));
}

// Versions

#[tokio::test]
async fn a_version_that_exists_is_accepted_and_never_overwritten() {
    let f = setup().await;
    let (id, other) = (new_id(), new_id());
    let first = version_of(&id, "v", "r1");
    f.push([sealed("note", &id, "r1", &[]), sealed("note", &other, "o1", &[]), first.clone()])
        .await;
    let seq = f.seq("v").await;

    // Another state, and even another note: a version is only ever written once. The
    // reply says which one is held, so that a device can tell that its own isn't
    for again in [version_of(&id, "v", "r2"), version_of(&other, "v", "r1")] {
        assert_eq!(f.push([again]).await, reply(accepted(&[&first])));
    }

    assert_eq!(f.get("version/v").await.1, first);
    assert_eq!(f.seq("v").await, seq);
}

#[tokio::test]
async fn a_version_may_come_before_its_note_in_the_same_push() {
    let f = setup().await;
    let id = new_id();
    let (version, note) = (version_of(&id, "v", "r1"), sealed("note", &id, "r1", &[]));

    let response = f.push([version.clone(), note.clone()]).await;

    assert_eq!(response, reply(accepted(&[&note, &version])));
}

#[tokio::test]
async fn a_version_of_a_missing_note_is_skipped() {
    let f = setup().await;
    let id = new_id();
    // A search with the same id is no note
    let search = sealed("search", &id, "s1", &[]);

    let response = f.push([search.clone(), version_of(&id, "v", "r1")]).await;

    assert_eq!(response["accepted"], accepted(&[&search]));
    assert_eq!(response["skipped"], json!([{ "kind": "version", "id": "v" }]));
    assert_eq!(f.stored().await, [search]);
}

#[tokio::test]
async fn a_version_of_a_rejected_note_is_kept() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "theirs", &[])]).await;
    let version = version_of(&id, "v", "mine");

    let response = f.push([sealed("note", &id, "mine", &[]), version.clone()]).await;

    assert_eq!(response["accepted"], accepted(&[&version]));
}

#[tokio::test]
async fn a_version_of_a_deleted_note_is_skipped() {
    let f = setup().await;
    let id = new_id();
    f.push([gone(&id, "d1", &[])]).await;

    let response = f.push([version_of(&id, "v", "r1")]).await;
    assert_eq!(response["skipped"], json!([{ "kind": "version", "id": "v" }]));

    // Deleted by the very push it came with
    let id = new_id();
    let response = f.push([version_of(&id, "w", "r1"), gone(&id, "d1", &["r1"])]).await;
    assert_eq!(response["skipped"], json!([{ "kind": "version", "id": "w" }]));
}

// Deletions

#[tokio::test]
async fn a_deletion_takes_the_notes_versions_and_links_with_it() {
    let f = setup().await;
    let (id, other) = (new_id(), new_id());
    let kept = version_of(&other, "kept", "o1");
    f.push([
        with(sealed("note", &id, "r1", &[]), "blobs", json!(["a"])),
        with(version_of(&id, "v", "r1"), "blobs", json!(["b"])),
        sealed("note", &other, "o1", &[]),
        kept.clone(),
    ])
    .await;

    let deletion = with(gone(&id, "d1", &["r1"]), "blobs", json!(["a"]));
    let response = f.push([deletion.clone()]).await;

    assert_eq!(response, reply(accepted(&[&deletion])));
    assert_eq!(f.get("version/v").await.0, StatusCode::NOT_FOUND);
    assert_eq!(f.get("version/kept").await, (StatusCode::OK, kept));
    assert!(f.links(&id).await.is_empty());
    assert!(f.links("v").await.is_empty());
}

#[tokio::test]
async fn a_deletion_built_on_an_old_revision_is_rejected() {
    let f = setup().await;
    let id = new_id();
    let head = sealed("note", &id, "r2", &["r1"]);
    let version = version_of(&id, "v", "r1");
    f.push([head.clone(), version.clone()]).await;

    let response = f.push([gone(&id, "d1", &["r1"])]).await;

    assert_eq!(response["accepted"], json!([]));
    assert_eq!(response["rejected"][0]["head"], head);
    assert_eq!(f.stored().await, [head, version]);
}

#[tokio::test]
async fn an_edit_built_on_the_deletion_brings_the_note_back() {
    let f = setup().await;
    let id = new_id();
    let deletion = gone(&id, "d1", &["r1"]);
    f.push([deletion.clone()]).await;

    // The edit doesn't know of the deletion yet, and is told
    let response = f.push([sealed("note", &id, "r2", &["r1"])]).await;
    assert_eq!(
        response["rejected"],
        json!([{ "kind": "note", "id": id, "head": deletion }])
    );

    let edit = sealed("note", &id, "r3", &["d1", "r1"]);
    let version = version_of(&id, "v", "r3");
    let response = f.push([edit.clone(), version.clone()]).await;
    assert_eq!(response, reply(accepted(&[&edit, &version])));
    assert_eq!(f.stored().await, [edit, version]);
}

// Files

#[tokio::test]
async fn files_named_but_not_held_are_reported() {
    let f = setup().await;
    let id = new_id();
    for generation in [1, 2] {
        // "next" is held only in a copy being prepared
        let blob = if generation == 1 { "held" } else { "next" };
        sqlx::query(
            "INSERT INTO blobs (user_id, generation, id, data, received_at)
             VALUES (?, ?, ?, x'02', '2026-01-01T00:00:00Z')",
        )
        .bind(&f.user)
        .bind(generation)
        .bind(blob)
        .execute(&f.db.pool)
        .await
        .unwrap();
    }

    let note = with(
        sealed("note", &id, "r1", &[]),
        "blobs",
        json!(["next", "held", "b", "a", "a"]),
    );
    let version = with(version_of(&id, "v", "r1"), "blobs", json!(["b", "c"]));
    let deletion = with(gone(&new_id(), "d1", &[]), "blobs", json!(["d"]));
    let response = f.push([note, version, deletion]).await;
    assert_eq!(response["missingBlobs"], json!(["a", "b", "c", "next"]));

    // The limit is in the query, so that what is over it is never read
    let mut conn = f.db.pool.acquire().await.unwrap();
    let first = ItemRepository::missing_blobs(&mut conn, &f.user, 1, "note", &id, 2);
    assert_eq!(first.await.unwrap(), ["a", "b"]);
    drop(conn);

    // A rejected item's files aren't asked for
    let rejected = with(sealed("note", &id, "x", &[]), "blobs", json!(["e"]));
    assert_eq!(f.push([rejected]).await["missingBlobs"], json!([]));
}

/// Ids of files, numbered so that they sort in this order.
fn files(numbers: std::ops::Range<usize>) -> Vec<String> {
    numbers.map(|n| format!("file-{n:05}")).collect()
}

#[tokio::test]
async fn missing_files_are_reported_a_thousand_at_a_time() {
    let f = setup().await;
    let (first, second) = (new_id(), new_id());
    // 1,500 between them, the second naming some of the first's before its own: a
    // reply with room left has to mean that there are no more
    let named = |id: &str, names: Vec<String>| {
        with(sealed("note", id, "r1", &[]), "blobs", json!(names))
    };
    let shared_and_own = [files(0..100), files(600..1500)].concat();
    let mut response =
        f.push([named(&first, files(0..600)), named(&second, shared_and_own)]).await;

    // Held by now, and named by their revisions alone
    let again = [sealed("note", &first, "r1", &[]), sealed("note", &second, "r1", &[])];
    for expected in [files(0..1000), files(1000..1500), vec![]] {
        assert_eq!(response["missingBlobs"], json!(expected));
        assert_eq!(f.push(again.clone()).await["missingBlobs"], json!(expected));

        for id in expected {
            sqlx::query(
                "INSERT INTO blobs (user_id, generation, id, data, received_at)
                 VALUES (?, 1, ?, x'02', '2026-01-01T00:00:00Z')",
            )
            .bind(&f.user)
            .bind(id)
            .execute(&f.db.pool)
            .await
            .unwrap();
        }
        response = f.push(again.clone()).await;
    }
}

#[tokio::test]
async fn a_new_revision_replaces_the_links() {
    let f = setup().await;
    let id = new_id();
    f.push([with(sealed("note", &id, "r1", &[]), "blobs", json!(["a", "b"]))]).await;
    let next = with(sealed("note", &id, "r2", &["r1"]), "blobs", json!(["b", "c"]));
    f.push([next.clone()]).await;

    assert_eq!(f.links(&id).await, ["b", "c"]);
    assert_eq!(f.stored().await, [next]);
}

// What is refused whole

#[tokio::test]
async fn only_the_accounts_own_vault_is_opened() {
    let f = setup().await;
    let (generation, key_id) = f.vault.clone();
    let id = new_id();
    f.push([sealed("note", &id, "r1", &[])]).await;
    let (_, legacy) = account(&f.db).await;
    push(&f.app, &legacy, json!({ "notes": [note(&new_id(), "old", "2026-01-01T00:00:00Z")] })).await;

    for (key, generation, key_id) in [
        (&f.key, generation + 1, key_id.clone()),
        (&f.key, generation, new_key_id()),
        (&legacy, 0, key_id.clone()),
        (&legacy, 1, key_id.clone()),
    ] {
        let query = format!("generation={generation}&keyId={key_id}");
        let item = sealed("note", &new_id(), "r1", &[]);
        for (method, uri, body) in [
            (
                "POST",
                "/api/v2/sync/push".to_string(),
                Some(json!({ "generation": generation, "keyId": key_id, "items": [item] })),
            ),
            (
                "POST",
                "/api/v2/sync/pull".to_string(),
                Some(json!({ "generation": generation, "keyId": key_id, "cursor": "" })),
            ),
            ("GET", format!("/api/v2/items/note/{id}?{query}"), None),
        ] {
            let (status, reply) = call(&f.app, method, &uri, Some(key), body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{method} {uri}: {reply}");
            assert_eq!(reply["code"], json!("vault_changed"));
            assert!(reply.get("items").is_none() && reply.get("data").is_none());
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items")
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn one_bad_item_fails_the_whole_push() {
    let config = Config { max_note_content_size: 1024, ..test_config() };
    let largest = 1024 + MB;
    let f = setup_with(config).await;
    let id = new_id();
    let item = || sealed("note", &id, "r1", &[]);
    let data = |size: usize| sealed_with_data("note", &id, "r1", &[], &vec![2; size]);
    let long = |length: usize| "a".repeat(length);

    let too_large = StatusCode::PAYLOAD_TOO_LARGE;
    let bad = StatusCode::BAD_REQUEST;
    let cases = [
        ("no kind", with(item(), "kind", json!("")), bad),
        ("a long kind", with(item(), "kind", json!(long(21))), bad),
        ("a kind in capitals", with(item(), "kind", json!("Note")), bad),
        ("no id", with(item(), "id", json!("")), bad),
        ("a long id", with(item(), "id", json!(long(201))), bad),
        ("a line feed in an id", with(item(), "id", json!("a\nb")), bad),
        ("no revision", with(item(), "rev", json!("")), bad),
        ("a short revision", with(item(), "rev", json!(long(21))), bad),
        ("a long revision", with(item(), "rev", json!(long(23))), bad),
        ("a revision in base64", with(item(), "rev", json!("a+b/".to_string() + &long(18))), bad),
        ("a bad ancestor", with(item(), "ancestors", json!([long(22), "a b".to_string() + &long(19)])), bad),
        ("a bad file id", with(item(), "blobs", json!([""])), bad),
        ("a bad note id", with(item(), "noteId", json!("a\u{0}")), bad),
        ("a version of nothing", sealed("version", "v", "r1", &[]), bad),
        ("a deleted version", with(version_of(&id, "v", "r1"), "gone", json!(true)), bad),
        ("data that isn't base64", with(item(), "data", json!("not base64!")), bad),
        ("data too short to be sealed", data(28), bad),
        ("no data", json!({ "kind": "note", "id": id, "rev": long(22) }), bad),
        ("no object", json!("secret"), bad),
        ("too much data", data(largest + 1), too_large),
        (
            "too many ancestors",
            with(item(), "ancestors", json!(vec![long(22); MB / 22 + 1])),
            too_large,
        ),
        (
            "too many files",
            with(item(), "blobs", json!(vec![long(200); MB / 200 + 1])),
            too_large,
        ),
    ];
    for (name, bad_item, expected) in cases {
        // Last, so that anything written on the way would show
        let good = sealed("note", &new_id(), "r1", &[]);
        let (status, body) = f.try_push([good, bad_item]).await;
        assert_eq!(status, expected, "{name}: {body}");
        assert!(!body.to_string().contains("secret"), "{name}: {body}");
    }
    assert!(f.stored().await.is_empty());

    // At each limit, none of them is refused
    let mut most = data(largest);
    most["kind"] = json!(long(20));
    most["id"] = json!(long(200));
    most["rev"] = json!("Az09-_".to_string() + &long(16));
    most["ancestors"] = json!(vec![long(22); MB / 22]);
    let least = sealed_with_data("note", &id, "r1", &[], &[2; 29]);
    f.push([most.clone(), least.clone()]).await;
    assert_eq!(f.stored().await, [most, least]);
}

#[tokio::test]
async fn a_push_holds_at_most_a_thousand_items() {
    let f = setup().await;
    let mut items: Vec<Value> =
        (0..1000).map(|_| sealed("note", &new_id(), "r1", &[])).collect();
    assert_eq!(f.try_push(items.clone()).await.0, StatusCode::OK);

    // Refused for their number, before any of them is looked at
    items.push(with(sealed("note", "", "r1", &[]), "data", json!("not base64!")));
    assert_eq!(f.try_push(items).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn the_same_item_twice_in_one_push_is_refused() {
    // The reply names an item by kind and id, so it couldn't say which it means
    let f = setup().await;
    let id = new_id();

    let (status, _) = f
        .try_push([sealed("note", &id, "r1", &[]), sealed("note", &id, "r2", &["r1"])])
        .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(f.stored().await.is_empty());
}

#[tokio::test]
async fn a_push_over_the_accounts_upload_limit_is_refused() {
    let f = setup().await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let half = |size| of_size(&new_id(), "r1", size);

    let (status, _) = f.try_push([half(MB / 2), half(MB / 2)]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = f.try_push([half(MB / 2), half(MB / 2 + 1)]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(f.stored().await.len(), 2);
}

#[tokio::test]
async fn the_size_counted_before_storing_is_the_one_counted_after() {
    let f = setup().await;
    let id = new_id();
    // Two files, one of them twice, and ids whose bytes aren't their characters
    let files = json!(["a", "naïve-✓", "a"]);
    let note = with(sealed("note", &id, "r1", &["r0", "x"]), "blobs", files.clone());
    let version = with(version_of(&id, "é:1", "r1"), "blobs", files.clone());
    let deletion = with(gone(&new_id(), "d1", &["r1"]), "blobs", files);
    f.push([note.clone(), version.clone(), deletion.clone()]).await;

    let link = |kind: &str, id: &str, file: &str| 36 + kind.len() + id.len() + file.len();
    for (item, links) in [
        (note, link("note", &id, "a") + link("note", &id, "naïve-✓")),
        (version, link("version", "é:1", "a") + link("version", "é:1", "naïve-✓")),
        (deletion, 0),
    ] {
        let item: SealedItem = serde_json::from_value(item).unwrap();
        let data = STANDARD.decode(&item.data).unwrap().len();
        let revisions = if item.ancestors.is_empty() { 2 } else { 1 + 25 * item.ancestors.len() };
        let mut conn = f.db.pool.acquire().await.unwrap();
        let stored = ItemRepository::size(&mut conn, &f.user, 1, &item.kind, &item.id)
            .await
            .unwrap();

        assert_eq!(counted_size(&f.user, &item, data), stored, "{}", item.kind);
        assert_eq!(stored, (data + revisions + 2 * links) as i64, "{}", item.kind);
    }
}

#[tokio::test]
async fn an_item_by_itself_is_taken_whatever_the_accounts_limit() {
    // It could otherwise never sync, and nothing the device does would change that
    let f = setup().await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;

    f.push([of_size(&new_id(), "r1", 3 * MB)]).await;

    assert_eq!(f.stored().await.len(), 1);
}

#[tokio::test]
async fn the_largest_item_fits_in_a_request_whatever_its_limit() {
    let config = Config { max_payload_size: MB, max_note_content_size: 2 * MB, ..test_config() };
    let f = setup_with(config).await;
    let mut largest = sealed_with_data("note", &new_id(), "r1", &[], &vec![2; 3 * MB]);
    largest["ancestors"] = json!(vec![rev("old"); MB / 22]);
    // Short names, whose quotes and escapes add more than what they say
    largest["blobs"] = (0..MB / 4).map(|i| json!(format!("\"\\{:02}", i % 100))).collect();

    f.push([largest.clone()]).await;

    let (move_id, _) = {
        let (status, reply) =
            call(&f.app, "POST", "/api/v2/vault/next", Some(&f.key), Some(json!({}))).await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        (reply["moveId"].clone(), ())
    };
    let body = json!({ "moveId": move_id, "items": [largest] });
    let (status, reply) =
        call(&f.app, "PUT", "/api/v2/vault/next/items", Some(&f.key), Some(body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
}

#[tokio::test]
async fn long_lists_count_towards_the_upload_limit() {
    for (name, grow, limit) in [
        ("ancestors", long_history as fn(Value) -> Value, 1),
        ("files", many_files, 3),
    ] {
        let f = setup().await;
        sqlx::query("UPDATE users SET max_upload_size_mb = ? WHERE id = ?")
            .bind(limit)
            .bind(&f.user)
            .execute(&f.db.pool)
            .await
            .unwrap();
        let item = || grow(sealed("note", &new_id(), "r1", &[]));

        assert_eq!(f.try_push([item(), item()]).await.0, StatusCode::PAYLOAD_TOO_LARGE, "{name}");
        assert_eq!(f.try_push([item()]).await.0, StatusCode::OK, "{name}");
    }
}

#[tokio::test]
async fn an_account_at_its_quota_can_only_delete() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    let id = new_id();
    f.push([sealed("note", &id, "r1", &[])]).await;
    f.update_account("UPDATE users SET storage_quota_mb = 0 WHERE id = ?").await;

    let deletion = gone(&id, "d1", &["r1"]);
    for refused in [
        vec![sealed("note", &id, "r2", &["r1"])],
        vec![version_of(&id, "v", "r1")],
        vec![deletion.clone(), sealed("search", &new_id(), "s1", &[])],
    ] {
        let (status, body) = f.try_push(refused).await;
        assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
        assert_eq!(body["code"], json!("storage_quota_exceeded"));
    }

    assert_eq!(f.push([deletion.clone()]).await, reply(accepted(&[&deletion])));
    assert_eq!(f.stored().await, [deletion]);
}

#[tokio::test]
async fn pushes_count_towards_the_quota() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    f.update_account("UPDATE users SET storage_quota_mb = 1 WHERE id = ?").await;
    let big = || sealed_with_data("note", &new_id(), "r1", &[], &vec![2; 600 * 1024]);

    assert_eq!(f.try_push([big()]).await.0, StatusCode::OK);
    assert_eq!(f.try_push([big()]).await.0, StatusCode::INSUFFICIENT_STORAGE);
}

#[tokio::test]
async fn only_what_is_newly_stored_is_charged() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    f.update_account("UPDATE users SET storage_quota_mb = 1 WHERE id = ?").await;
    let used = || async {
        sqlx::query_scalar::<_, i64>("SELECT storage_used_bytes FROM users WHERE id = ?")
            .bind(&f.user)
            .fetch_one(&f.db.pool)
            .await
            .unwrap()
    };
    let id = new_id();
    let note = of_size(&id, "r1", 600 * 1024);

    f.push([note.clone()]).await;
    assert_eq!(used().await, 600 * 1024);

    // Sent again because the reply was lost, then two that aren't stored either
    f.push([note]).await;
    f.push([of_size(&id, "other", 600 * 1024)]).await;
    let mut version = of_size("v", "r1", 600 * 1024);
    version["kind"] = json!("version");
    version["noteId"] = json!(new_id());
    f.push([version]).await;
    assert_eq!(used().await, 600 * 1024);

    // The first would fit, but a push is refused whole
    let (status, _) = f
        .try_push([of_size(&new_id(), "r1", 1024), of_size(&new_id(), "r1", 500 * 1024)])
        .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(used().await, 600 * 1024);
    assert_eq!(f.stored().await.len(), 1);
}

#[tokio::test]
async fn of_two_edits_of_one_revision_sent_at_once_one_wins() {
    let db = migrated_db().await;
    let app = app(&db.pool);

    for _ in 0..20 {
        let (user, first) = account(&db).await;
        let (_, second) = create_device(&db.pool, &user).await;
        let vault = ready_vault(&app, &first).await;
        let id = new_id();
        push_sealed(&app, &first, &vault, [sealed("note", &id, "r1", &[])]).await;

        let edits =
            [sealed("note", &id, "a", &["r1"]), sealed("note", &id, "b", &["r1"])];
        let (a, b) = race(
            &db.pool,
            try_push_sealed(&app, &first, &vault, &edits[..1]),
            try_push_sealed(&app, &second, &vault, &edits[1..]),
        )
        .await;

        assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK), "{} {}", a.1, b.1);
        let (won, winner, lost) = if a.1["rejected"] == json!([]) {
            (a.1, &edits[0], b.1)
        } else {
            (b.1, &edits[1], a.1)
        };
        assert_eq!(won, reply(accepted(&[winner])));
        assert_eq!(lost["accepted"], json!([]));
        assert_eq!(
            lost["rejected"],
            json!([{ "kind": "note", "id": id, "head": winner }])
        );
        let stored = pull_sealed(&app, &first, &vault, "", None).await;
        assert_eq!(stored["items"], json!([winner]));
    }
}

// Reading

#[tokio::test]
async fn pages_come_in_commit_order_until_nothing_is_left() {
    let f = setup().await;
    let ids: Vec<String> = (0..5).map(|_| new_id()).collect();
    for id in &ids {
        f.push([sealed("note", id, "r1", &[])]).await;
    }
    // Changing the first moves it to the end
    f.push([sealed("note", &ids[0], "r2", &["r1"])]).await;

    let mut cursor = String::new();
    let mut seen = Vec::new();
    for (count, has_more, remaining) in [(2, true, 3), (2, true, 1), (1, false, 0)] {
        let page = f.pull(&cursor, Some(2)).await;
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), count);
        assert_eq!(page["hasMore"], json!(has_more));
        assert_eq!(page["remaining"], json!(remaining));
        seen.extend(items.iter().map(|item| item["id"].as_str().unwrap().to_string()));
        cursor = page["nextCursor"].as_str().unwrap().to_string();
    }
    assert_eq!(seen, [&ids[1], &ids[2], &ids[3], &ids[4], &ids[0]].map(String::clone));

    // The last cursor stays good, and finds only what comes after it
    let page = f.pull(&cursor, None).await;
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["nextCursor"], json!(cursor));
    let late = sealed("note", &new_id(), "r1", &[]);
    f.push([late.clone()]).await;
    assert_eq!(f.pull(&cursor, None).await["items"], json!([late]));
}

#[tokio::test]
async fn a_page_holds_a_hundred_items_unless_asked_and_at_most_five_hundred() {
    let f = setup().await;
    let items: Vec<Value> = (0..501).map(|_| sealed("note", &new_id(), "r1", &[])).collect();
    f.push(items).await;

    for (limit, expected) in [(None, 100), (Some(0), 1), (Some(-5), 1), (Some(9999), 500)] {
        let page = f.pull("", limit).await;
        assert_eq!(page["items"].as_array().unwrap().len(), expected, "{limit:?}");
        assert_eq!(page["hasMore"], json!(true));
        assert_eq!(page["remaining"], json!(501 - expected));
    }
}

#[tokio::test]
async fn a_page_ends_at_16_mib() {
    let f = setup_with(Config { max_note_content_size: 17 * MB, ..test_config() }).await;
    f.update_account("UPDATE users SET max_upload_size_mb = 50 WHERE id = ?").await;
    let sizes = [8 * MB, 8 * MB, 31, 17 * MB, 31];
    for size in sizes {
        f.push([of_size(&new_id(), "r1", size)]).await;
    }

    // Two that fill it exactly; then the small one alone, as the next is too large;
    // then that one, which goes by itself or it would never go; then the rest
    let mut cursor = String::new();
    for (count, has_more) in [(2, true), (1, true), (1, true), (1, false)] {
        let page = f.pull(&cursor, None).await;
        assert_eq!(page["items"].as_array().unwrap().len(), count);
        assert_eq!(page["hasMore"], json!(has_more));
        cursor = page["nextCursor"].as_str().unwrap().to_string();
    }
}

#[tokio::test]
async fn long_lists_end_a_page_early() {
    // Hardly any data, but a page of a hundred would carry far too much
    for (name, grow, pushes, expected) in [
        ("ancestors", long_history as fn(Value) -> Value, 20, 16),
        ("files", many_files, 9, 7),
    ] {
        let f = setup().await;
        f.update_account("UPDATE users SET max_upload_size_mb = 50 WHERE id = ?").await;
        let items: Vec<Value> =
            (0..pushes).map(|_| grow(sealed("note", &new_id(), "r1", &[]))).collect();
        f.push(items).await;

        let page = f.pull("", None).await;

        assert_eq!(page["items"].as_array().unwrap().len(), expected, "{name}");
        assert_eq!(page["remaining"], json!(pushes - expected), "{name}");
    }
}

#[tokio::test]
async fn a_cursor_of_another_generation_starts_again() {
    let f = setup().await;
    f.push([sealed("note", "n", "old", &[])]).await;
    let prepared = prepare_move(&f.app, &f.key).await;
    // So the cursor is past all that the copy holds
    f.push([sealed("note", "late", "r1", &[])]).await;
    let page = f.pull("", None).await;
    let cursor = page["nextCursor"].as_str().unwrap();
    assert!(cursor.starts_with("v2.1."), "{cursor}");
    let mut body = prepared;
    body["readUpTo"] = json!(cursor);
    body["leftBehind"] = all_in(&page);
    let (status, reply) = commit_move(&f.app, &f.key, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let new = (2, body["keyId"].as_str().unwrap().to_string());
    let page = pull_sealed(&f.app, &f.key, &new, cursor, None).await;

    assert_eq!(page["items"][0]["rev"], json!(rev("new")));
    let cursor = page["nextCursor"].as_str().unwrap();
    assert!(cursor.starts_with("v2.2."), "{cursor}");
    assert_eq!(pull_sealed(&f.app, &f.key, &new, cursor, None).await["items"], json!([]));
}

#[tokio::test]
async fn an_unusable_cursor_starts_again() {
    let f = setup().await;
    let note = sealed("note", &new_id(), "r1", &[]);
    f.push([note.clone()]).await;

    // Not ours, or ahead of this server because it was restored from a backup
    for cursor in ["", "nonsense", "v1.1", "v2.1", "v2.1.-1", "v2.1.999999", "v9.1.1"] {
        assert_eq!(f.pull(cursor, None).await["items"], json!([note]), "{cursor:?}");
    }
}

#[tokio::test]
async fn deletions_are_sent() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "r1", &[])]).await;
    let cursor = f.pull("", None).await["nextCursor"].as_str().unwrap().to_string();
    let deletion = gone(&id, "d1", &["r1"]);
    f.push([deletion.clone()]).await;

    assert_eq!(f.pull(&cursor, None).await["items"], json!([deletion]));
    assert_eq!(f.get(&format!("note/{id}")).await, (StatusCode::OK, deletion));
}

#[tokio::test]
async fn a_pull_counts_the_inbox() {
    let f = setup().await;
    assert_eq!(f.pull("", None).await["inboxCount"], json!(0));

    sqlx::query(
        "INSERT INTO inbox_items (id, user_id, content, tags, created_at, size_bytes)
         VALUES (?, ?, 'hello', '[]', '2026-01-01T00:00:00Z', 5)",
    )
    .bind(new_id())
    .bind(&f.user)
    .execute(&f.db.pool)
    .await
    .unwrap();

    assert_eq!(f.pull("", None).await["inboxCount"], json!(1));
}

#[tokio::test]
async fn accounts_with_the_same_ids_never_meet() {
    let f = setup().await;
    let (other, other_key) = account(&f.db).await;
    // The same key id and generation too, so that only the account tells them apart
    let (generation, key_id) = f.vault.clone();
    let body = json!({
        "generation": generation, "keyId": key_id, "wrappedKey": "wrapped", "replace": false,
    });
    let (status, _) = call(&f.app, "PUT", "/api/v2/vault/key", Some(&other_key), Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(other, f.user);

    let id = new_id();
    let mine = [
        with(sealed("note", &id, "r1", &[]), "blobs", json!(["a"])),
        version_of(&id, "v", "r1"),
    ];
    f.push(&mine).await;

    assert_eq!(
        pull_sealed(&f.app, &other_key, &f.vault, "", None).await["items"],
        json!([])
    );
    let uri = format!("/api/v2/items/note/{id}?generation={generation}&keyId={key_id}");
    let (status, _) = call(&f.app, "GET", &uri, Some(&other_key), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let response =
        push_sealed(&f.app, &other_key, &f.vault, [version_of(&id, "w", "r1")]).await;
    assert_eq!(response["skipped"], json!([{ "kind": "version", "id": "w" }]));

    // Neither a note of the same id nor its deletion touches the first account's
    let deletion = gone(&id, "d1", &[]);
    push_sealed(&f.app, &other_key, &f.vault, [deletion.clone()]).await;
    assert_eq!(f.stored().await, mine);
    assert_eq!(
        pull_sealed(&f.app, &other_key, &f.vault, "", None).await["items"],
        json!([deletion])
    );
}

#[tokio::test]
async fn a_copy_being_prepared_is_not_read_or_judged_against() {
    let f = setup().await;
    let id = new_id();
    sqlx::query(
        "INSERT INTO items (user_id, generation, kind, id, rev, ancestors, data, seq, received_at)
         VALUES (?, 2, 'note', ?, 'next', '[]', x'02', 1, '2026-01-01T00:00:00Z')",
    )
    .bind(&f.user)
    .bind(&id)
    .execute(&f.db.pool)
    .await
    .unwrap();

    assert!(f.stored().await.is_empty());
    assert_eq!(f.get(&format!("note/{id}")).await.0, StatusCode::NOT_FOUND);
    let note = sealed("note", &id, "r1", &[]);
    assert_eq!(f.push([note.clone()]).await, reply(accepted(&[&note])));
}

/// Store an item in the copy being prepared, as a move will.
async fn prepare(f: &Fixture, item: Value) {
    let item: SealedItem = serde_json::from_value(item).unwrap();
    let mut tx = f.db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    ItemRepository::put(&mut tx, &f.user, 2, &item, "2026-01-01T00:00:00Z").await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_deletion_leaves_the_copy_being_prepared_alone() {
    let f = setup().await;
    let (id, other) = (new_id(), new_id());
    let version = |file: &str| with(version_of(&id, "v", "r1"), "blobs", json!([file]));
    // One whose id belongs to the deleted note only in the other copy
    let kept = with(version_of(&other, "w", "o1"), "blobs", json!(["c"]));
    f.push([
        sealed("note", &id, "r1", &[]),
        version("a"),
        sealed("note", &other, "o1", &[]),
        kept,
    ])
    .await;
    prepare(&f, version("b")).await;
    prepare(&f, version_of(&id, "w", "r1")).await;

    f.push([gone(&id, "d1", &["r1"])]).await;

    let left: Vec<i64> = sqlx::query_scalar("SELECT generation FROM items WHERE id = 'v'")
        .fetch_all(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(left, [2]);
    assert_eq!(f.links("v").await, ["b"]);
    assert_eq!(f.links("w").await, ["c"]);
}

#[tokio::test]
async fn the_common_version_is_never_one_being_prepared() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "theirs", &["r2", "r1"]), version_of(&id, "v1", "r1")]).await;
    // Newer, but not in the vault that the push is for
    prepare(&f, version_of(&id, "v2", "r2")).await;

    let response = f.push([sealed("note", &id, "mine", &["r2", "r1"])]).await;

    assert_eq!(response["rejected"][0]["ancestor"], version_of(&id, "v1", "r1"));
}

#[tokio::test]
async fn the_common_version_is_not_judged_by_the_copy_left_behind() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "old", &[])]).await;
    // Switched, with the last copy not cleared away yet
    f.update_account("UPDATE vaults SET generation = 2 WHERE user_id = ?").await;
    let vault = (2, f.vault.1.clone());
    let version = version_of(&id, "v", "r1");
    push_sealed(&f.app, &f.key, &vault, [sealed("note", &id, "theirs", &["r1"]), version.clone()])
        .await;

    let response =
        push_sealed(&f.app, &f.key, &vault, [sealed("note", &id, "mine", &["r1"])]).await;

    assert_eq!(response["rejected"][0]["ancestor"], version);
}

#[tokio::test]
async fn an_old_version_id_can_be_fetched() {
    let f = setup().await;
    let id = new_id();
    let converted = version_of(&id, &format!("{id}:5"), "r1");
    let slashed = version_of(&id, "a/b", "r1");
    let percent = version_of(&id, "50%2F", "r1");
    f.push([
        sealed("note", &id, "r1", &[]),
        converted.clone(),
        slashed.clone(),
        percent.clone(),
    ])
    .await;

    for (path, expected) in [
        (format!("version/{id}:5"), &converted),
        (format!("version/{id}%3A5"), &converted),
        ("version/a%2Fb".to_string(), &slashed),
        ("version/50%252F".to_string(), &percent),
    ] {
        assert_eq!(f.get(&path).await, (StatusCode::OK, expected.clone()), "{path}");
    }
    assert_eq!(f.get(&format!("version/{id}:6")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(f.get(&format!("note/{id}:5")).await.0, StatusCode::NOT_FOUND);
}

// Live events

/// An open stream of this device's live events.
async fn listen(app: &Router, key: &str) -> Body {
    let (_, body) = call(app, "GET", "/api/v1/sync/events/token", Some(key), None).await;
    let uri = format!("/api/v1/sync/events?token={}", body["token"].as_str().unwrap());
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body()
}

/// The event already waiting, if any: a push sends it before it answers, so one
/// look is enough and there is nothing to wait for.
async fn waiting_event(stream: &mut Body) -> Option<String> {
    let frame = tokio::time::timeout(Duration::ZERO, stream.frame()).await.ok()?;
    let data = frame.unwrap().unwrap().into_data().unwrap();
    Some(String::from_utf8(data.to_vec()).unwrap())
}

#[tokio::test]
async fn a_push_tells_the_other_devices_and_not_the_sender() {
    let f = setup().await;
    let (_, second) = create_device(&f.db.pool, &f.user).await;
    let (_, stranger) = account(&f.db).await;
    let mut sender = listen(&f.app, &f.key).await;
    let mut other = listen(&f.app, &second).await;
    let mut elsewhere = listen(&f.app, &stranger).await;
    let id = new_id();
    let note = sealed("note", &id, "r1", &[]);

    f.push([note.clone()]).await;
    let event = waiting_event(&mut other).await.expect("the other device wasn't told");
    assert!(event.contains("data: pull"), "{event}");
    assert_eq!(waiting_event(&mut sender).await, None);
    assert_eq!(waiting_event(&mut elsewhere).await, None);

    // Nothing changed, so there is nothing to hear of
    f.push([note]).await;
    f.push([sealed("note", &id, "x", &[])]).await;
    assert_eq!(waiting_event(&mut other).await, None);
}
