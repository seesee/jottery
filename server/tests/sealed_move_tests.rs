// Moving a vault: a second copy of it, one generation up, that nothing else sees and
// that only the device holding the move can write to, and the switch to that copy.

mod common;

use axum::{
    body::{Body, Bytes},
    http::{Request, StatusCode},
    Router,
};
use common::*;
use futures::StreamExt;
use http_body_util::BodyExt;
use jottery_server::{
    api,
    app::build_app,
    config::Config,
    db::{BlobRepository, ItemRepository, MoveRepository, VaultRepository},
    models::SealedItem,
    AppState,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::broadcast;
use tower::ServiceExt;

const MB: usize = 1024 * 1024;
const NEXT: &str = "/api/v2/vault/next";
const TABLES: [&str; 4] = ["items", "item_blobs", "blobs", "unused_blobs"];
/// Where the old format keeps an account's data. `attachments_data` has no owner of
/// its own: each of its rows is that of one row of `attachments_meta`.
const OLD_TABLES: [&str; 8] = [
    "notes",
    "note_versions",
    "note_attachments",
    "attachments_meta",
    "(SELECT m.user_id FROM attachments_data d JOIN attachments_meta m ON m.id = d.id)",
    "saved_searches",
    "note_deletions",
    "wrapped_keys",
];

struct Fixture {
    db: TestDb,
    app: Router,
    state: Arc<AppState>,
    user: String,
    /// The device that does the move, and another.
    device: String,
    key: String,
    second: String,
}

async fn setup() -> Fixture {
    setup_with(test_config()).await
}

async fn setup_with(config: Config) -> Fixture {
    let db = migrated_db().await;
    // Built here rather than by `app_with`, to be able to listen for live events
    let (sync_broadcast, _) = broadcast::channel(100);
    let state = Arc::new(AppState {
        pool: db.pool.clone(),
        config,
        sync_broadcast,
        sse_tokens: api::sse::create_token_store(),
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });
    let app = build_app(state.clone());
    let user = account(&db).await;
    let (device, key) = named_device(&db, &user, "Laptop").await;
    let (_, second) = named_device(&db, &user, "Phone").await;
    Fixture { db, app, state, user, device, key, second }
}

async fn account(db: &TestDb) -> String {
    create_user(&db.pool, &format!("{}@example.com", new_id()), &random_password()).await
}

async fn named_device(db: &TestDb, user: &str, name: &str) -> (String, String) {
    let (id, key) = create_device(&db.pool, user).await;
    sqlx::query("UPDATE clients SET device_name = ? WHERE id = ?")
        .bind(name)
        .bind(&id)
        .execute(&db.pool)
        .await
        .unwrap();
    (id, key)
}

fn naming(mut item: Value, files: &[&str]) -> Value {
    item["blobs"] = json!(files);
    item
}

fn gone(id: &str, revision: &str) -> Value {
    let mut item = sealed("note", id, revision, &[]);
    item["gone"] = json!(true);
    item
}

fn version_of(note_id: &str, id: &str) -> Value {
    let mut item = sealed("version", id, "v", &[]);
    item["noteId"] = json!(note_id);
    item
}

fn assert_code((status, reply): (StatusCode, Value), code: &str) {
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], code, "{reply}");
}

impl Fixture {
    async fn start(&self, key: &str, take_over: bool) -> (StatusCode, Value) {
        call(&self.app, "POST", NEXT, Some(key), Some(json!({ "takeOver": take_over }))).await
    }

    /// Start a move that nothing stands in the way of: (move id, generation).
    async fn started(&self, key: &str, take_over: bool) -> (String, i64) {
        let (status, reply) = self.start(key, take_over).await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        (reply["moveId"].as_str().unwrap().to_string(), reply["generation"].as_i64().unwrap())
    }

    async fn inspect(&self, key: &str) -> (StatusCode, Value) {
        call(&self.app, "GET", NEXT, Some(key), None).await
    }

    async fn abandon(&self, key: &str, move_id: &str) -> (StatusCode, Value) {
        call(&self.app, "DELETE", &format!("{NEXT}?moveId={move_id}"), Some(key), None).await
    }

    async fn stage(
        &self,
        key: &str,
        move_id: &str,
        items: impl Into<Vec<Value>>,
    ) -> (StatusCode, Value) {
        let body = json!({ "moveId": move_id, "items": items.into() });
        call(&self.app, "PUT", &format!("{NEXT}/items"), Some(key), Some(body)).await
    }

    async fn staged(&self, move_id: &str, items: impl Into<Vec<Value>>) {
        let (status, reply) = self.stage(&self.key, move_id, items).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    }

    async fn put_file(&self, uri: &str, key: &str, data: impl Into<Body>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("PUT")
            .uri(uri)
            .header("authorization", format!("Bearer {key}"))
            .body(data.into())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn stage_file(
        &self,
        key: &str,
        move_id: &str,
        id: &str,
        data: impl Into<Body>,
    ) -> (StatusCode, Value) {
        self.put_file(&format!("{NEXT}/blobs/{id}?moveId={move_id}"), key, data).await
    }

    /// One statement about this account.
    async fn sql(&self, sql: &'static str) {
        sqlx::query(sql).bind(&self.user).execute(&self.db.pool).await.unwrap();
    }

    /// Make the move as old as this many minutes without activity.
    async fn idle(&self, minutes: i64) {
        let then = chrono::Utc::now() - chrono::Duration::minutes(minutes);
        sqlx::query("UPDATE vault_moves SET active_at = ? WHERE user_id = ?")
            .bind(then.to_rfc3339())
            .bind(&self.user)
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    /// How many rows the account has in each of `TABLES` at this generation.
    async fn rows(&self, generation: i64) -> [i64; 4] {
        self.rows_of(&self.user, generation).await
    }

    async fn rows_of(&self, user: &str, generation: i64) -> [i64; 4] {
        let mut counts = [0; 4];
        for (count, table) in counts.iter_mut().zip(TABLES) {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ? AND generation = ?");
            *count = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(user)
                .bind(generation)
                .fetch_one(&self.db.pool)
                .await
                .unwrap();
        }
        counts
    }

    /// Every page of what has arrived, from the start: (items, files) of each.
    async fn pages(&self) -> Vec<(Vec<Value>, Vec<Value>)> {
        let mut pages = Vec::new();
        let mut uri = NEXT.to_string();
        loop {
            let (status, page) = call(&self.app, "GET", &uri, Some(&self.key), None).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let list = |name: &str| page[name].as_array().unwrap().clone();
            pages.push((list("items"), list("blobs")));
            // Sent back exactly as it came
            let Some(after) = page["after"].as_str() else {
                assert_eq!(page["after"], Value::Null);
                return pages;
            };
            uri = format!("{NEXT}?after={after}");
        }
    }

    async fn unused(&self, generation: i64) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT blob_id FROM unused_blobs WHERE user_id = ? AND generation = ? ORDER BY blob_id",
        )
        .bind(&self.user)
        .bind(generation)
        .fetch_all(&self.db.pool)
        .await
        .unwrap()
    }

    async fn storage_used(&self) -> i64 {
        sqlx::query_scalar("SELECT storage_used_bytes FROM users WHERE id = ?")
            .bind(&self.user)
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }

    /// The counted size of a copy, measured from scratch.
    async fn measured(&self, generation: i64) -> i64 {
        let mut conn = self.db.pool.acquire().await.unwrap();
        let mut measured: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(length(data)), 0) FROM blobs WHERE user_id = ? AND generation = ?",
        )
        .bind(&self.user)
        .bind(generation)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        let items: Vec<(String, String)> =
            sqlx::query_as("SELECT kind, id FROM items WHERE user_id = ? AND generation = ?")
                .bind(&self.user)
                .bind(generation)
                .fetch_all(&mut *conn)
                .await
                .unwrap();
        for (kind, id) in items {
            measured += ItemRepository::size(&mut conn, &self.user, generation, &kind, &id)
                .await
                .unwrap();
        }
        measured
    }

    /// The running total must be what is there.
    async fn assert_total_is_right(&self, generation: i64) {
        let total: i64 =
            sqlx::query_scalar("SELECT prepared_bytes FROM vault_moves WHERE user_id = ?")
                .bind(&self.user)
                .fetch_one(&self.db.pool)
                .await
                .unwrap();
        assert_eq!(total, self.measured(generation).await);
    }

    /// Give the account something in the old format.
    async fn make_legacy(&self) {
        push(&self.app, &self.key, json!({ "notes": [note(&new_id(), "old", "2024-01-01T00:00:00Z")] }))
            .await;
    }
}

// Starting

#[tokio::test]
async fn a_legacy_account_moves_to_generation_one() {
    let f = setup().await;
    f.make_legacy().await;

    let (move_id, generation) = f.started(&f.key, false).await;

    assert_eq!(generation, 1);
    assert_eq!(uuid::Uuid::parse_str(&move_id).unwrap().get_version_num(), 4);
    let (_, vault) = call(&f.app, "GET", "/api/v2/vault", Some(&f.key), None).await;
    assert_eq!(vault["state"], "legacy");
    assert_eq!(vault["move"]["mine"], true);
    assert_eq!(vault["move"]["device"], "Laptop");
}

#[tokio::test]
async fn a_ready_account_moves_to_the_next_generation() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;

    // `takeOver` may be left out
    let (status, reply) = call(&f.app, "POST", NEXT, Some(&f.key), Some(json!({}))).await;

    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["generation"], 2);
    assert_eq!(reply.as_object().unwrap().len(), 2, "{reply}");
}

#[tokio::test]
async fn an_empty_account_has_nothing_to_move() {
    let f = setup().await;

    assert_code(f.start(&f.key, false).await, "vault_changed");
    assert_code(f.start(&f.key, true).await, "vault_changed");
    assert_eq!(f.inspect(&f.key).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_move_starts_above_anything_still_stored() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let stranger = account(&f.db).await;
    let leftovers = [
        "INSERT INTO items (user_id, generation, kind, id, rev, ancestors, data, seq, received_at)
         VALUES (?, 4, 'note', 'n', 'r', '[]', x'02', 1, '2026-01-01T00:00:00Z')",
        "INSERT INTO item_blobs (user_id, generation, kind, item_id, blob_id)
         VALUES (?, 5, 'note', 'n', 'f')",
        "INSERT INTO blobs (user_id, generation, id, data, received_at)
         VALUES (?, 6, 'f', x'02', '2026-01-01T00:00:00Z')",
        "INSERT INTO unused_blobs (user_id, generation, blob_id, since)
         VALUES (?, 7, 'f', '2026-01-01T00:00:00Z')",
    ];
    // Another account's don't count
    sqlx::query(
        "INSERT INTO blobs (user_id, generation, id, data, received_at)
         VALUES (?, 90, 'f', x'02', '2026-01-01T00:00:00Z')",
    )
    .bind(stranger)
    .execute(&f.db.pool)
    .await
    .unwrap();

    for (sql, expected) in leftovers.into_iter().zip(5..) {
        f.sql(sql).await;
        let (move_id, generation) = f.started(&f.key, false).await;
        assert_eq!(generation, expected);
        assert_eq!(f.abandon(&f.key, &move_id).await.0, StatusCode::NO_CONTENT);
    }
}

#[tokio::test]
async fn a_second_device_is_told_who_is_at_work() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.started(&f.key, false).await;
    f.sql("UPDATE vault_moves SET active_at = '2026-01-01T00:00:00+00:00' WHERE user_id = ?").await;

    // However long ago that was, it has to ask to take over
    let refusal = f.start(&f.second, false).await;

    assert_eq!(refusal.1["device"], "Laptop");
    assert_eq!(refusal.1["lastActivity"], "2026-01-01T00:00:00+00:00");
    assert_code(refusal, "move_in_progress");
    assert_eq!(f.inspect(&f.second).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_move_with_recent_activity_cannot_be_taken_over() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.started(&f.key, false).await;
    f.idle(13).await;

    assert_code(f.start(&f.second, true).await, "move_in_progress");

    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;
}

#[tokio::test]
async fn an_idle_move_can_be_taken_over_and_starts_afresh() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [naming(sealed("note", "n", "r1", &[]), &["f"])]).await;
    let (first, old) = f.started(&f.key, false).await;
    f.staged(&first, [naming(sealed("note", "n", "r1", &[]), &["f"])]).await;
    f.stage_file(&f.key, &first, "f", vec![1; 40]).await;
    f.stage_file(&f.key, &first, "unnamed", vec![1; 40]).await;
    assert_eq!(f.rows(old).await, [1, 1, 2, 1]);
    f.idle(15).await;

    let (second, new) = f.started(&f.second, true).await;

    assert_ne!(first, second);
    assert_eq!(new, old + 1);
    assert_eq!(f.rows(old).await, [0; 4]);
    assert_eq!(f.rows(new).await, [0; 4]);
    assert_eq!(f.rows(1).await, [1, 1, 0, 0]);
    // Whatever the first device still does
    assert_code(f.stage(&f.key, &first, [sealed("note", "n", "r1", &[])]).await, "move_lost");
    assert_code(f.stage_file(&f.key, &first, "f", vec![1; 40]).await, "move_lost");
    assert_code(f.abandon(&f.key, &first).await, "move_lost");
    assert_eq!(f.inspect(&f.key).await.0, StatusCode::NOT_FOUND);
    // and the move of another device isn't its to use either
    assert_code(f.stage(&f.key, &second, [sealed("note", "n", "r1", &[])]).await, "move_lost");
    assert_code(f.stage_file(&f.key, &second, "f", vec![1; 40]).await, "move_lost");
    assert_code(f.abandon(&f.key, &second).await, "move_lost");
    assert_eq!(f.rows(new).await, [0; 4]);
    f.assert_total_is_right(new).await;
}

#[tokio::test]
async fn a_removed_devices_move_can_be_taken_over_at_once() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.started(&f.key, false).await;
    sqlx::query("DELETE FROM clients WHERE id = ?")
        .bind(&f.device)
        .execute(&f.db.pool)
        .await
        .unwrap();

    let refusal = f.start(&f.second, false).await;
    assert_eq!(refusal.1["device"], Value::Null);
    assert!(refusal.1["lastActivity"].is_string());
    assert_code(refusal, "move_in_progress");

    f.started(&f.second, true).await;
}

#[tokio::test]
async fn the_same_device_gets_its_move_back() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let begun = f.started(&f.key, false).await;
    f.staged(&begun.0, [sealed("note", "n", "r1", &[])]).await;

    assert_eq!(f.started(&f.key, false).await, begun);
    // It has nothing to take over
    f.idle(60).await;
    assert_eq!(f.started(&f.key, true).await, begun);

    assert_eq!(f.rows(begun.1).await, [1, 0, 0, 0]);
}

#[tokio::test]
async fn whatever_the_device_does_counts_as_activity() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.started(&f.key, false).await;

    f.idle(60).await;
    f.started(&f.key, false).await;
    assert_code(f.start(&f.second, true).await, "move_in_progress");

    f.idle(60).await;
    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;
    assert_code(f.start(&f.second, true).await, "move_in_progress");

    f.idle(60).await;
    f.stage_file(&f.key, &move_id, "f", vec![1; 40]).await;
    assert_code(f.start(&f.second, true).await, "move_in_progress");

    // A large file counts from when it starts to arrive
    f.idle(60).await;
    let broken = Body::from_stream(futures::stream::iter([Err::<Bytes, _>("cut off")]));
    let (status, _) = f.stage_file(&f.key, &move_id, "g", broken).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_code(f.start(&f.second, true).await, "move_in_progress");
}

#[tokio::test]
async fn of_two_devices_starting_at_once_one_gets_the_move() {
    let f = setup().await;

    // Many times over, as one race can come out right by luck
    for _ in 0..20 {
        let user = account(&f.db).await;
        let (_, laptop) = named_device(&f.db, &user, "Laptop").await;
        let (_, phone) = named_device(&f.db, &user, "Phone").await;
        ready_vault(&f.app, &laptop).await;

        let (first, second) =
            race(&f.db.pool, f.start(&laptop, false), f.start(&phone, false)).await;

        let (winner, loser, name) = if first.0 == StatusCode::CREATED {
            (first, second, "Laptop")
        } else {
            (second, first, "Phone")
        };
        assert_eq!(winner.0, StatusCode::CREATED, "neither won: {} {}", winner.1, loser.1);
        assert_eq!(loser.1["device"], name, "{}", loser.1);
        assert_code(loser, "move_in_progress");
    }
}

#[tokio::test]
async fn a_takeover_never_leaves_the_old_devices_writes_behind() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;

    for round in 0..20 {
        let (move_id, old) = f.started(&f.key, false).await;
        f.idle(60).await;

        // By turns, as the first of the two has a head start
        let write = f.stage(&f.key, &move_id, [sealed("note", "n", "r1", &[])]);
        let takeover = f.start(&f.second, true);
        let (write, takeover) = if round % 2 == 0 {
            race(&f.db.pool, write, takeover).await
        } else {
            let (takeover, write) = race(&f.db.pool, takeover, write).await;
            (write, takeover)
        };

        // The write is activity, so exactly one of them succeeds
        let holder = if takeover.0 == StatusCode::CREATED {
            assert_code(write, "move_lost");
            assert_eq!(f.rows(old).await, [0; 4]);
            &f.second
        } else {
            assert_code(takeover, "move_in_progress");
            assert_eq!(write.0, StatusCode::NO_CONTENT, "{}", write.1);
            assert_eq!(f.rows(old).await, [1, 0, 0, 0]);
            &f.key
        };
        let (_, contents) = f.inspect(holder).await;
        f.abandon(holder, contents["moveId"].as_str().unwrap()).await;
    }
}

// What is in the copy

#[tokio::test]
async fn the_device_can_ask_what_has_arrived() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let empty = json!({ "moveId": move_id, "generation": generation, "items": [], "blobs": [], "after": null });
    assert_eq!(f.inspect(&f.key).await, (StatusCode::OK, empty));

    f.staged(&move_id, [sealed("search", "s", "s1", &[]), sealed("note", "n", "r1", &[])]).await;
    f.stage_file(&f.key, &move_id, "f", vec![1; 40]).await;

    let expected = json!({
        "moveId": move_id,
        "generation": generation,
        "items": [
            { "kind": "note", "id": "n", "rev": rev("r1") },
            { "kind": "search", "id": "s", "rev": rev("s1") },
        ],
        "blobs": ["f"],
        "after": null,
    });
    assert_eq!(f.inspect(&f.key).await, (StatusCode::OK, expected));
}

/// Rows in the copy at generation 2, their ids padded so that they sort by number.
const MANY_ITEMS: &str =
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
     INSERT INTO items (user_id, generation, kind, id, rev, ancestors, data, seq, received_at)
     SELECT ?, 2, 'note', printf('n%04d', i), 'r', '[]', x'02', i, '2026-01-01T00:00:00Z' FROM n";
const MANY_FILES: &str =
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2001)
     INSERT INTO blobs (user_id, generation, id, data, received_at)
     SELECT ?, 2, printf('f%04d', i), x'02', '2026-01-01T00:00:00Z' FROM n";

#[tokio::test]
async fn what_has_arrived_comes_in_pages() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.started(&f.key, false).await;
    let sizes = |pages: &[(Vec<Value>, Vec<Value>)]| -> Vec<(usize, usize)> {
        pages.iter().map(|(items, blobs)| (items.len(), blobs.len())).collect()
    };

    f.sql(MANY_ITEMS).await;
    assert_eq!(sizes(&f.pages().await), [(1999, 0)]);
    // Exactly a page, of items or of both, is the last one
    f.staged(&move_id, [sealed("search", "s", "s1", &[])]).await;
    assert_eq!(sizes(&f.pages().await), [(2000, 0)]);
    f.sql("DELETE FROM items WHERE user_id = ? AND id = 'n0001'").await;
    f.stage_file(&f.key, &move_id, "f0000", vec![1; 40]).await;
    assert_eq!(sizes(&f.pages().await), [(1999, 1)]);
    // The items fill it, and the files are still to come
    f.staged(&move_id, [sealed("search", "t", "t1", &[])]).await;
    assert_eq!(sizes(&f.pages().await), [(2000, 0), (0, 1)]);
    // One more item than fits
    f.staged(&move_id, [sealed("search", "u", "u1", &[])]).await;
    assert_eq!(sizes(&f.pages().await), [(2000, 0), (1, 1)]);

    f.sql(MANY_FILES).await;
    let pages = f.pages().await;
    assert_eq!(sizes(&pages), [(2000, 0), (1, 1999), (0, 3)]);
    let (items, blobs): (Vec<_>, Vec<_>) = pages.into_iter().unzip();
    let ids: Vec<Value> = items.concat().iter().map(|item| item["id"].clone()).collect();
    let mut expected: Vec<Value> = (2..2000).map(|n| json!(format!("n{n:04}"))).collect();
    expected.extend([json!("s"), json!("t"), json!("u")]);
    assert_eq!(ids, expected);
    let expected: Vec<Value> = (0..=2001).map(|n| json!(format!("f{n:04}"))).collect();
    assert_eq!(blobs.concat(), expected);
}

#[tokio::test]
async fn what_arrives_between_pages_hides_nothing() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.started(&f.key, false).await;
    f.sql(MANY_ITEMS).await;
    f.staged(&move_id, [sealed("note", "o1", "r", &[]), sealed("note", "o2", "r", &[])]).await;
    let (_, first) = f.inspect(&f.key).await;
    assert_eq!(first["items"][1999]["id"], "o1");

    // Before the cursor, and the very item it names is replaced
    f.staged(&move_id, [sealed("note", "a", "r", &[]), sealed("note", "o1", "x", &[])]).await;

    let uri = format!("{NEXT}?after={}", first["after"].as_str().unwrap());
    let (_, second) = call(&f.app, "GET", &uri, Some(&f.key), None).await;
    assert_eq!(second["items"], json!([{ "kind": "note", "id": "o2", "rev": rev("r") }]));
}

#[tokio::test]
async fn a_page_may_end_at_any_id() {
    let awkward = "é/%2F?&=+# \"'\\";
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.started(&f.key, false).await;
    f.sql(MANY_ITEMS).await;
    // It sorts after the others, so it is the 2,000th entry, and one follows
    f.staged(&move_id, [sealed("note", awkward, "r", &[]), sealed("search", "s", "r", &[])]).await;
    let pages = f.pages().await;
    assert_eq!(pages[0].0[1999]["id"], awkward);
    assert_eq!(pages[1].0.len(), 1);

    // The same for a file
    f.sql("DELETE FROM items WHERE user_id = ?").await;
    f.sql(MANY_FILES).await;
    f.sql("UPDATE blobs SET id = 'é/%2F?&=+# \"''\\' WHERE user_id = ? AND id = 'f0001'").await;
    f.sql("UPDATE blobs SET id = 'éa' WHERE user_id = ? AND id = 'f0002'").await;
    f.sql("DELETE FROM blobs WHERE user_id = ? AND id = 'f0003'").await;
    f.stage_file(&f.key, &move_id, "a", vec![1; 40]).await;
    let pages = f.pages().await;
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].1[1999], awkward);
    assert_eq!(pages[1].1, [json!("éa")]);
}

#[tokio::test]
async fn an_unreadable_place_in_the_list_is_refused() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.started(&f.key, false).await;

    // Not base64url, not JSON, and JSON of another shape
    for after in ["", "%25", "bm90ZQ", "WzFd", "WyJhIiwiYiIsImMiXQ"] {
        let uri = format!("{NEXT}?after={after}");
        let (status, reply) = call(&f.app, "GET", &uri, Some(&f.key), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{after}: {reply}");
    }
}

#[tokio::test]
async fn a_prepared_item_replaces_the_one_there_whatever_its_revision() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(&move_id, [naming(sealed("note", "n", "r2", &["r1"]), &["a", "b"])]).await;
    f.staged(&move_id, [version_of("n", "v")]).await;

    // Neither built on what is there, nor newer
    let unrelated = naming(sealed("note", "n", "x", &["y"]), &["b", "c"]);
    let mut version = version_of("n", "v");
    version["rev"] = json!(rev("w"));
    f.staged(&move_id, [unrelated.clone(), version.clone()]).await;

    let mut conn = f.db.pool.acquire().await.unwrap();
    for item in [unrelated, version] {
        let (kind, id) = (item["kind"].as_str().unwrap(), item["id"].as_str().unwrap());
        let stored = ItemRepository::get(&mut conn, &f.user, generation, kind, id).await.unwrap();
        assert_eq!(json!(stored), item);
    }
    drop(conn);
    f.assert_total_is_right(generation).await;
}

#[tokio::test]
async fn deletions_and_versions_without_their_note_are_prepared_too() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;

    f.staged(&move_id, [version_of("not here yet", "v"), gone("d", "d1")]).await;

    assert_eq!(f.rows(generation).await[0], 2);
    f.assert_total_is_right(generation).await;
}

#[tokio::test]
async fn unused_files_are_known_in_the_copy_whichever_comes_first() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;

    // The file first
    assert_eq!(f.stage_file(&f.key, &move_id, "a", vec![1; 40]).await.0, StatusCode::CREATED);
    assert_eq!(f.unused(generation).await, ["a"]);
    f.staged(&move_id, [naming(sealed("note", "n", "r1", &[]), &["a", "b"])]).await;
    assert!(f.unused(generation).await.is_empty());

    // The item first
    assert_eq!(f.stage_file(&f.key, &move_id, "b", vec![1; 40]).await.0, StatusCode::CREATED);
    assert!(f.unused(generation).await.is_empty());

    f.staged(&move_id, [naming(sealed("note", "n", "r2", &[]), &["b"])]).await;
    assert_eq!(f.unused(generation).await, ["a"]);
    f.staged(&move_id, [gone("n", "d1")]).await;
    assert_eq!(f.unused(generation).await, ["a", "b"]);
}

#[tokio::test]
async fn a_file_sent_again_changes_nothing_but_its_time() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; 40]).await.0, StatusCode::CREATED);
    f.sql("UPDATE unused_blobs SET since = '2026-01-01T00:00:00+00:00' WHERE user_id = ?").await;

    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![2; 90]).await.0, StatusCode::OK);

    let mut conn = f.db.pool.acquire().await.unwrap();
    let data = BlobRepository::get(&mut conn, &f.user, generation, "f").await.unwrap();
    assert_eq!(data, Some(vec![1; 40]));
    let since: String = sqlx::query_scalar("SELECT since FROM unused_blobs WHERE user_id = ?")
        .bind(&f.user)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_ne!(since, "2026-01-01T00:00:00+00:00");
    drop(conn);
    f.assert_total_is_right(generation).await;
}

// The same limits as a push or an upload

#[tokio::test]
async fn one_bad_item_prepares_nothing() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let good = sealed("note", "good", "r1", &[]);
    let mut bad = sealed("note", "bad", "r1", &[]);
    bad["data"] = json!("AAAA");

    let (status, _) = f.stage(&f.key, &move_id, [good.clone(), bad]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = f.stage(&f.key, &move_id, [good.clone(), good]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, reply) = call(&f.app, "PUT", &format!("{NEXT}/items"), Some(&f.key), Some(json!({
        "moveId": move_id, "items": "a secret",
    })))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!reply.to_string().contains("secret"), "{reply}");

    assert_eq!(f.rows(generation).await, [0; 4]);
}

#[tokio::test]
async fn a_request_holds_at_most_a_thousand_items() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.started(&f.key, false).await;
    let items: Vec<Value> =
        (0..=1000).map(|n| sealed("note", &format!("n{n}"), "r1", &[])).collect();

    let (status, _) = f.stage(&f.key, &move_id, items.clone()).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    f.staged(&move_id, &items[..1000]).await;
}

#[tokio::test]
async fn an_account_whose_upload_limit_was_lowered_can_still_move_everything() {
    // What it holds was stored under a higher one, and would otherwise be left behind
    let config = Config { max_payload_size: 2 * MB, ..test_config() };
    let f = setup_with(config).await;
    ready_vault(&f.app, &f.key).await;
    f.sql("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let of = |id: &str, size| sealed_with_data("note", id, "r1", &[], &vec![2; size]);

    // Together no more than a page of a pull
    f.staged(&move_id, [of("a", 8 * MB - 1000), of("b", 8 * MB - 1000)]).await;
    let (status, _) = f.stage(&f.key, &move_id, [of("c", 8 * MB), of("d", 8 * MB)]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    // Files, up to the server's own limit
    let (status, _) = f.stage_file(&f.key, &move_id, "f", vec![1; 2 * MB]).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = f.stage_file(&f.key, &move_id, "g", vec![1; 2 * MB + 1]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(f.rows(generation).await, [2, 0, 1, 1]);
}

#[tokio::test]
async fn an_accounts_higher_limit_holds_for_what_is_staged() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.sql("UPDATE users SET max_upload_size_mb = 18 WHERE id = ?").await;
    let (move_id, _) = f.started(&f.key, false).await;
    let of = |id: &str, size| sealed_with_data("note", id, "r1", &[], &vec![2; size]);

    f.staged(&move_id, [of("a", 8 * MB), of("b", 9 * MB)]).await;
    let (status, _) = f.stage(&f.key, &move_id, [of("a", 9 * MB), of("b", 9 * MB)]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn an_item_by_itself_is_staged_whatever_its_size() {
    let config = Config { max_note_content_size: 17 * MB, ..test_config() };
    let f = setup_with(config).await;
    ready_vault(&f.app, &f.key).await;
    f.sql("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let (move_id, generation) = f.started(&f.key, false).await;

    f.staged(&move_id, [sealed_with_data("note", "a", "r1", &[], &vec![2; 18 * MB])]).await;

    assert_eq!(f.rows(generation).await, [1, 0, 0, 0]);
}

#[tokio::test]
async fn a_bad_file_is_refused() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;

    let (status, _) = f.stage_file(&f.key, &move_id, "f", vec![1; 28]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = f.stage_file(&f.key, &move_id, "a%0Ab", vec![1; 40]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    assert_eq!(f.rows(generation).await, [0; 4]);
}

// The quota

#[tokio::test]
async fn an_account_at_its_quota_can_still_move() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    let vault = ready_vault(&f.app, &f.key).await;
    let live = sealed_with_data("note", "n", "r1", &[], &vec![2; MB - 1000]);
    f.sql("UPDATE users SET storage_quota_mb = 1 WHERE id = ?").await;
    push_sealed(&f.app, &f.key, &vault, [live.clone()]).await;
    let used = f.storage_used().await;
    assert!(used > 0);
    let more = sealed_with_data("note", "m", "r1", &[], &[2; 1000]);
    let (status, _) = try_push_sealed(&f.app, &f.key, &vault, [more.clone()]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);

    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(&move_id, [live.clone()]).await;
    // By itself the copy may take twice what the live one does, in items and files
    let padding = sealed_with_data("note", "p", "r1", &[], &vec![2; MB - 1000]);
    f.staged(&move_id, [padding.clone()]).await;
    let (status, reply) = f.stage(&f.key, &move_id, [more]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{reply}");
    assert_eq!(reply["code"], "storage_quota_exceeded");
    let (status, _) = f.stage_file(&f.key, &move_id, "f", vec![1; 1000]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    // The refused ones left nothing
    assert_eq!(f.rows(generation).await, [2, 0, 0, 0]);
    f.assert_total_is_right(generation).await;

    // Neither the same item again nor the same file adds anything
    f.staged(&move_id, [live]).await;
    f.staged(&move_id, [sealed("note", "p", "r2", &[])]).await;
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; MB - 2000]).await.0, StatusCode::CREATED);
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; MB - 2000]).await.0, StatusCode::OK);
    f.assert_total_is_right(generation).await;
    assert_eq!(f.storage_used().await, used);
}

#[tokio::test]
async fn a_full_legacy_account_can_move_though_sealing_adds_to_it() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    f.make_legacy().await;
    f.sql(
        "UPDATE users SET storage_quota_mb = 1, storage_used_bytes = 1024 * 1024 WHERE id = ?",
    )
    .await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let note = |id: &str, size: usize| sealed_with_data("note", id, "r1", &[], &vec![2; size]);

    f.staged(&move_id, [note("a", MB), note("b", MB - 1000)]).await;

    let (status, _) = f.stage(&f.key, &move_id, [note("c", 1000)]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(f.rows(generation).await, [2, 0, 0, 0]);
}

#[tokio::test]
async fn an_account_over_its_quota_can_still_move() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    let vault = ready_vault(&f.app, &f.key).await;
    f.sql(
        "UPDATE users SET storage_quota_mb = 1, storage_used_bytes = 3 * 1024 * 1024 WHERE id = ?",
    )
    .await;
    let (move_id, _) = f.started(&f.key, false).await;

    assert_eq!(f.stage_file(&f.key, &move_id, "a", vec![1; 3 * MB]).await.0, StatusCode::CREATED);
    assert_eq!(f.stage_file(&f.key, &move_id, "b", vec![1; 3 * MB]).await.0, StatusCode::CREATED);
    let (status, _) = f.stage_file(&f.key, &move_id, "c", vec![1; 29]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);

    // An ordinary push has only the quota
    let (status, _) =
        try_push_sealed(&f.app, &f.key, &vault, [sealed("note", "n", "r1", &[])]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
}

#[tokio::test]
async fn a_smaller_item_makes_room_for_a_larger_one_in_the_same_request() {
    let f = setup_with(Config { enforce_storage_quota: true, ..test_config() }).await;
    ready_vault(&f.app, &f.key).await;
    f.sql("UPDATE users SET storage_quota_mb = 1 WHERE id = ?").await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let of = |id: &str, size: usize| {
        naming(sealed_with_data("note", id, "r1", &["r0"], &vec![2; size]), &["f"])
    };
    f.staged(&move_id, [of("a", 100), of("b", MB - 2000)]).await;

    f.staged(&move_id, [of("a", MB - 2000), of("b", 100)]).await;

    f.assert_total_is_right(generation).await;
}

// Who sees it

#[tokio::test]
async fn what_is_prepared_is_invisible() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    let live = naming(sealed("note", "n", "r1", &[]), &["f"]);
    push_sealed(&f.app, &f.key, &vault, [live.clone()]).await;
    let used = f.storage_used().await;
    let cursor = pull_sealed(&f.app, &f.key, &vault, "", None).await["nextCursor"].clone();
    let mut events = f.state.sync_broadcast.subscribe();

    let (move_id, generation) = f.started(&f.key, false).await;
    let other = naming(sealed("note", "n", "x", &[]), &["f"]);
    f.staged(&move_id, [other, sealed("note", "only there", "r1", &[])]).await;
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; 40]).await.0, StatusCode::CREATED);

    let pulled = pull_sealed(&f.app, &f.key, &vault, "", None).await;
    assert_eq!(pulled["items"], json!([live]));
    assert_eq!(pulled["remaining"], 0);
    // The live item that names the same file hasn't moved
    let since = pull_sealed(&f.app, &f.key, &vault, cursor.as_str().unwrap(), None).await;
    assert_eq!(since["items"], json!([]));

    let get = |path: &str, generation: i64| {
        let uri = format!("/api/v2/{path}?generation={generation}&keyId={}", vault.1);
        let (app, key) = (f.app.clone(), f.key.clone());
        async move { call(&app, "GET", &uri, Some(&key), None).await }
    };
    assert_eq!(get("items/note/n", 1).await, (StatusCode::OK, live));
    assert_eq!(get("items/note/only%20there", 1).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get("blobs/f", 1).await.0, StatusCode::NOT_FOUND);
    assert_code(get("items/note/n", generation).await, "vault_changed");
    assert_code(get("blobs/f", generation).await, "vault_changed");
    let ahead = (generation, vault.1.clone());
    assert_code(
        try_push_sealed(&f.app, &f.key, &ahead, [sealed("note", "p", "r1", &[])]).await,
        "vault_changed",
    );

    assert_eq!(f.storage_used().await, used);
    assert!(events.try_recv().is_err(), "a live event was sent");
}

#[tokio::test]
async fn ordinary_pushes_still_work_during_a_move() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;

    for key in [&f.key, &f.second] {
        let item = sealed("note", key, "r1", &[]);
        let reply = push_sealed(&f.app, key, &vault, [item]).await;
        assert_eq!(reply["accepted"].as_array().unwrap().len(), 1, "{reply}");
    }
    let uri = format!("/api/v2/blobs/f?generation=1&keyId={}", vault.1);
    assert_eq!(f.put_file(&uri, &f.second, vec![1; 40]).await.0, StatusCode::CREATED);

    assert_eq!(f.rows(1).await, [2, 0, 1, 1]);
    assert_eq!(f.rows(generation).await, [1, 0, 0, 0]);
}

#[tokio::test]
async fn another_accounts_move_is_out_of_reach() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let stranger = account(&f.db).await;
    let (_, theirs) = create_device(&f.db.pool, &stranger).await;
    ready_vault(&f.app, &theirs).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let (their_move, _) = f.started(&theirs, false).await;
    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;
    f.stage_file(&f.key, &move_id, "f", vec![1; 40]).await;

    assert_code(f.stage(&theirs, &move_id, [sealed("note", "n", "x", &[])]).await, "move_lost");
    assert_code(f.stage_file(&theirs, &move_id, "f", vec![2; 40]).await, "move_lost");
    assert_code(f.abandon(&theirs, &move_id).await, "move_lost");

    // The same ids in their own copy don't meet mine
    let (status, _) = f.stage(&theirs, &their_move, [sealed("note", "n", "x", &[])]).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = f.stage_file(&theirs, &their_move, "f", vec![2; 90]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(f.inspect(&f.key).await.1["items"][0]["rev"], json!(rev("r1")));
    f.assert_total_is_right(generation).await;

    assert_eq!(f.abandon(&theirs, &their_move).await.0, StatusCode::NO_CONTENT);
    assert_eq!(f.rows(generation).await, [1, 0, 1, 1]);
}

// Losing it during an upload

#[tokio::test]
async fn a_file_for_a_lost_move_is_refused_before_it_is_read() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.started(&f.key, false).await;
    let unreadable = Body::from_stream(futures::stream::iter([Err::<Bytes, _>("was read")]));

    assert_code(f.stage_file(&f.key, &new_id(), "f", unreadable).await, "move_lost");
}

#[tokio::test]
async fn a_move_lost_during_an_upload_takes_nothing() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    // Another device takes over between the two halves of the body
    let (pool, user) = (f.db.pool.clone(), f.user.clone());
    let first = futures::stream::iter([Ok::<_, sqlx::Error>(Bytes::from_static(&[1; 20]))]);
    let last = futures::stream::once(async move {
        sqlx::query("UPDATE vault_moves SET move_id = 'theirs' WHERE user_id = ?")
            .bind(user)
            .execute(&pool)
            .await?;
        Ok(Bytes::from_static(&[1; 20]))
    });

    let reply = f.stage_file(&f.key, &move_id, "f", Body::from_stream(first.chain(last))).await;

    assert_code(reply, "move_lost");
    assert_eq!(f.rows(generation).await, [0; 4]);
}

// Abandoning

/// More than two batches of each kind of row at generation 2.
async fn fill_a_copy(f: &Fixture) {
    for sql in [
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1201)
         INSERT INTO items (user_id, generation, kind, id, rev, ancestors, data, seq, received_at)
         SELECT ?, 2, 'note', i, 'r', '[]', x'02', i, '2026-01-01T00:00:00Z' FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1201)
         INSERT INTO item_blobs (user_id, generation, kind, item_id, blob_id)
         SELECT ?, 2, 'note', i, 'f' || i FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 45)
         INSERT INTO blobs (user_id, generation, id, data, received_at)
         SELECT ?, 2, 'u' || i, x'02', '2026-01-01T00:00:00Z' FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1201)
         INSERT INTO unused_blobs (user_id, generation, blob_id, since)
         SELECT ?, 2, 'u' || i, '2026-01-01T00:00:00Z' FROM n",
    ] {
        f.sql(sql).await;
    }
    assert_eq!(f.rows(2).await, [1201, 1201, 45, 1201]);
}

#[tokio::test]
async fn an_abandoned_copy_goes_and_nothing_else_does() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [naming(sealed("note", "n", "r1", &[]), &["f"])]).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    assert_eq!(generation, 2);
    fill_a_copy(&f).await;

    assert_eq!(f.abandon(&f.key, &move_id).await, (StatusCode::NO_CONTENT, Value::Null));

    assert_eq!(f.rows(generation).await, [0; 4]);
    assert_eq!(f.rows(1).await, [1, 1, 0, 0]);
    assert_eq!(f.inspect(&f.key).await.0, StatusCode::NOT_FOUND);
    assert_code(f.abandon(&f.key, &move_id).await, "move_lost");
    f.started(&f.second, false).await;
}

#[tokio::test]
async fn a_copy_in_use_is_never_deleted() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [sealed("note", "n", "r1", &[])]).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;

    MoveRepository::delete_copy(&f.db.pool, &f.user, 1).await.unwrap();
    MoveRepository::delete_copy(&f.db.pool, &f.user, generation).await.unwrap();

    assert_eq!(f.rows(1).await[0], 1);
    assert_eq!(f.rows(generation).await[0], 1);
}

#[tokio::test]
async fn a_copy_that_comes_into_use_between_two_batches_keeps_the_rest() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    fill_a_copy(&f).await;
    // As part of the first batch, so before the second
    sqlx::query(
        "CREATE TRIGGER into_use AFTER DELETE ON items BEGIN
             UPDATE vaults SET generation = OLD.generation WHERE user_id = OLD.user_id;
         END",
    )
    .execute(&f.db.pool)
    .await
    .unwrap();

    MoveRepository::delete_copy(&f.db.pool, &f.user, 2).await.unwrap();

    assert_eq!(f.rows(2).await, [701, 1201, 45, 1201]);
}

#[tokio::test]
async fn what_is_left_at_an_empty_accounts_generation_can_go() {
    let f = setup().await;
    f.sql("INSERT INTO vaults (user_id, state, generation) VALUES (?, 'empty', 2)").await;
    fill_a_copy(&f).await;

    MoveRepository::delete_copy(&f.db.pool, &f.user, 2).await.unwrap();

    assert_eq!(f.rows(2).await, [0; 4]);
}

#[tokio::test]
async fn no_move_goes_above_the_highest_generation() {
    const HIGHEST: i64 = (1 << 53) - 1;
    let f = setup().await;
    let first_key = json!({
        "generation": HIGHEST - 1, "keyId": new_key_id(), "wrappedKey": "w", "replace": false,
    });
    let uri = "/api/v2/vault/key";
    let (status, reply) = call(&f.app, "PUT", uri, Some(&f.key), Some(first_key)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (move_id, generation) = f.prepared(&f.key).await;
    assert_eq!(generation, HIGHEST);
    f.committed(&f.key, &f.commit_of(&f.key, &move_id, 1, 1).await).await;

    let before = f.standing().await;
    let (status, reply) = f.start(&f.key, false).await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(f.standing().await, before);
    assert_eq!(f.inspect(&f.key).await.0, StatusCode::NOT_FOUND);
}

// An account emptied meanwhile

/// What an unfinished deletion of a copy can leave: a note, its link and file, and
/// a file that nothing names.
async fn leave_rows(f: &Fixture, user: &str, generation: i64) {
    let item: SealedItem = serde_json::from_value(naming(sealed("note", "n", "r1", &[]), &["f"]))
        .unwrap();
    let now = "2026-01-01T00:00:00Z";
    let mut tx = f.db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    ItemRepository::put(&mut tx, user, generation, &item, now).await.unwrap();
    for file in ["f", "unnamed"] {
        BlobRepository::put(&mut tx, user, generation, file, &[1; 40], now).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(f.rows_of(user, generation).await, [1, 1, 2, 1]);
}

#[tokio::test]
async fn a_first_key_brings_nothing_left_behind_alive() {
    // The account has no row of its own yet, or was emptied at that generation
    for emptied in [false, true] {
        let f = setup().await;
        if emptied {
            f.sql("INSERT INTO vaults (user_id, state, generation) VALUES (?, 'empty', 1)").await;
        }
        let stranger = account(&f.db).await;
        leave_rows(&f, &f.user, 1).await;
        leave_rows(&f, &f.user, 5).await;
        leave_rows(&f, &stranger, 1).await;

        let vault = ready_vault(&f.app, &f.key).await;

        assert_eq!(pull_sealed(&f.app, &f.key, &vault, "", None).await["items"], json!([]));
        for path in ["items/note/n", "blobs/f", "blobs/unnamed"] {
            let uri = format!("/api/v2/{path}?generation=1&keyId={}", vault.1);
            let (status, _) = call(&f.app, "GET", &uri, Some(&f.key), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(f.rows(1).await, [0; 4]);
        // Neither another copy's nor another account's
        assert_eq!(f.rows(5).await, [1, 1, 2, 1]);
        assert_eq!(f.rows_of(&stranger, 1).await, [1, 1, 2, 1]);
    }
}

#[tokio::test]
async fn an_emptied_accounts_device_does_not_get_its_move_back() {
    let f = setup().await;
    f.make_legacy().await;
    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;
    f.sql("DELETE FROM notes WHERE user_id = ?").await;

    assert_code(f.start(&f.key, false).await, "vault_changed");

    assert_eq!(f.rows(generation).await, [0; 4]);
    assert_eq!(f.inspect(&f.key).await.0, StatusCode::NOT_FOUND);
    ready_vault(&f.app, &f.second).await;
}

#[tokio::test]
async fn no_first_key_is_stored_while_a_move_exists() {
    let f = setup().await;
    f.make_legacy().await;
    let (move_id, generation) = f.started(&f.key, false).await;
    // As the old route for deleting the server's notes does
    f.sql("DELETE FROM notes WHERE user_id = ?").await;
    let first_key = |key: String| {
        let body = json!({
            "generation": 1, "keyId": new_key_id(), "wrappedKey": "wrapped", "replace": false,
        });
        let app = f.app.clone();
        async move { call(&app, "PUT", "/api/v2/vault/key", Some(&key), Some(body)).await }
    };

    // What is prepared, under another key, would otherwise be in the new vault
    for key in [&f.key, &f.second] {
        let refusal = first_key(key.clone()).await;
        assert_eq!(refusal.1["device"], "Laptop");
        assert!(refusal.1["lastActivity"].is_string());
        assert_code(refusal, "move_in_progress");
    }
    // The move itself goes on
    f.staged(&move_id, [sealed("note", "n", "r1", &[])]).await;

    // Taking over ends it, as there is nothing to move, and frees the account
    assert_code(f.start(&f.second, true).await, "move_in_progress");
    f.idle(15).await;
    assert_code(f.start(&f.second, true).await, "vault_changed");
    assert_eq!(f.rows(generation).await, [0; 4]);
    let (status, reply) = first_key(f.second.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

// The switch

/// The old rows that `fill_old_copy` makes, by `OLD_TABLES`.
const OLD_COPY: [i64; 8] = [1, 1, 1, 1, 1, 1, 1, 1];

/// Something of everything the old format has: a note with a version and a file, a
/// saved search, a deletion and a wrapped key.
async fn fill_old_copy(f: &Fixture, key: &str) {
    let mut with_file = note_with_attachments("n", "old", "2024-01-01T00:00:00Z", &["f"]);
    with_file["contentHash"] = json!("hash-old");
    let fields = json!({
        "notes": [with_file, note("deleted", "old", "2024-01-01T00:00:00Z")],
        "versions": [version("n", 1, "old")],
        "attachments": [blob("f", b"file")],
        "savedSearches": [saved_search("s", "old", "2024-01-01T00:00:00Z")],
    });
    push(&f.app, key, fields).await;
    let deletion = json!({ "id": "deleted", "deletedAt": "2024-02-01T00:00:00Z" });
    push(&f.app, key, json!({ "deletions": [deletion] })).await;
    put_old_key(f, key, "old wrapped").await;
}

async fn put_old_key(f: &Fixture, key: &str, wrapped: &str) {
    let body = json!({ "blob": wrapped, "kdfVersion": 1, "kdfIterations": 600_000 });
    let (status, reply) =
        call(&f.app, "PUT", "/api/v1/auth/wrapped-key", Some(key), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

/// Everything about an account that a refused commit must leave alone.
#[derive(Debug, PartialEq)]
struct Standing {
    vault: Value,
    old_copy_expires_at: Option<String>,
    sealed: Vec<[i64; 4]>,
    old: [i64; 8],
    storage_used: i64,
}

impl Fixture {
    async fn vault(&self, key: &str) -> Value {
        let (status, vault) = call(&self.app, "GET", "/api/v2/vault", Some(key), None).await;
        assert_eq!(status, StatusCode::OK, "{vault}");
        vault
    }

    async fn old_rows_of(&self, user: &str) -> [i64; 8] {
        let mut counts = [0; 8];
        for (count, table) in counts.iter_mut().zip(OLD_TABLES) {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ?");
            *count = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(user)
                .fetch_one(&self.db.pool)
                .await
                .unwrap();
        }
        counts
    }

    /// Every file in the old tables, whoever's: one whose metadata went without it
    /// would have no owner, and `old_rows_of` wouldn't see it.
    async fn old_files(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM attachments_data")
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }

    async fn old_rows(&self) -> [i64; 8] {
        self.old_rows_of(&self.user).await
    }

    async fn old_copy_expires_at(&self) -> Option<String> {
        sqlx::query_scalar("SELECT old_copy_expires_at FROM vaults WHERE user_id = ?")
            .bind(&self.user)
            .fetch_optional(&self.db.pool)
            .await
            .unwrap()
            .flatten()
    }

    async fn standing(&self) -> Standing {
        let mut vault = self.vault(&self.key).await;
        // Being told of a problem may count as activity
        if let Some(found) = vault["move"].as_object_mut() {
            found.remove("lastActivity");
        }
        let mut sealed = Vec::new();
        for generation in 0..4 {
            sealed.push(self.rows(generation).await);
        }
        Standing {
            vault,
            old_copy_expires_at: self.old_copy_expires_at().await,
            sealed,
            old: self.old_rows().await,
            storage_used: self.storage_used().await,
        }
    }

    /// Read the live copy to its end, as a device that converts it does: the time of
    /// its wrapped key, and the last page.
    async fn read(&self, key: &str) -> (Value, Value) {
        let vault = self.vault(key).await;
        if vault["state"] == "ready" {
            let named =
                (vault["generation"].as_i64().unwrap(), vault["keyId"].as_str().unwrap().into());
            let page = pull_sealed(&self.app, key, &named, "", Some(500)).await;
            assert_eq!(page["hasMore"], false);
            return (vault["keyUpdatedAt"].clone(), page);
        }
        let page = pull(&self.app, key, json!({ "cursor": "", "limit": 500 })).await;
        assert_eq!(page["hasMore"], false);
        let (_, wrapped) = call(&self.app, "GET", "/api/v1/auth/wrapped-key", Some(key), None).await;
        (wrapped["updatedAt"].clone(), page)
    }

    /// A commit of the live copy as it is now, with these counts. It leaves behind
    /// whatever wasn't prepared.
    async fn commit_of(&self, key: &str, move_id: &str, items: i64, blobs: i64) -> Value {
        let (key_updated_at, page) = self.read(key).await;
        json!({
            "moveId": move_id,
            "keyId": new_key_id(),
            "wrappedKey": "wrapped anew",
            "keyUpdatedAt": key_updated_at,
            "items": items,
            "blobs": blobs,
            "readUpTo": page["nextCursor"],
            "leftBehind": all_in(&page),
        })
    }

    async fn commit(&self, key: &str, body: &Value) -> (StatusCode, Value) {
        call(&self.app, "POST", &format!("{NEXT}/commit"), Some(key), Some(body.clone())).await
    }

    async fn committed(&self, key: &str, body: &Value) -> Value {
        let (status, reply) = self.commit(key, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }

    /// The code of a refusal, which must have changed nothing.
    async fn refused(&self, body: &Value, code: &str) {
        let before = self.standing().await;
        assert_code(self.commit(&self.key, body).await, code);
        assert_eq!(self.standing().await, before, "{code}");
    }

    /// Start a move and prepare one note with one file: (move id, generation).
    async fn prepared(&self, key: &str) -> (String, i64) {
        let (move_id, generation) = self.started(key, false).await;
        let item = naming(sealed("note", "n", "new", &[]), &["f"]);
        assert_eq!(self.stage(key, &move_id, [item]).await.0, StatusCode::NO_CONTENT);
        let file = self.stage_file(key, &move_id, "f", vec![1; 40]).await;
        assert_eq!(file.0, StatusCode::CREATED);
        (move_id, generation)
    }
}

/// A body with one field changed.
fn with(body: &Value, field: &str, value: impl Into<Value>) -> Value {
    let mut body = body.clone();
    body[field] = value.into();
    body
}

#[tokio::test]
async fn the_switch_is_all_or_nothing() {
    let f = setup().await;
    let old = ready_vault(&f.app, &f.key).await;
    let live = sealed("note", "n", "old", &[]);
    push_sealed(&f.app, &f.key, &old, [live.clone()]).await;
    let (move_id, generation) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    assert_eq!(pull_sealed(&f.app, &f.key, &old, "", None).await["items"], json!([live]));

    let reply = f.committed(&f.key, &body).await;

    let vault = f.vault(&f.second).await;
    assert_eq!(vault["state"], "ready");
    assert_eq!(vault["generation"], generation);
    assert_eq!(vault["keyId"], body["keyId"]);
    assert_eq!(vault["wrappedKey"], "wrapped anew");
    assert_eq!(vault["move"], Value::Null);
    assert_ne!(vault["keyUpdatedAt"], body["keyUpdatedAt"]);
    assert_eq!(reply, json!({ "generation": generation, "keyUpdatedAt": vault["keyUpdatedAt"] }));

    let new = (generation, body["keyId"].as_str().unwrap().to_string());
    let pulled = pull_sealed(&f.app, &f.second, &new, "", None).await;
    assert_eq!(pulled["items"], json!([naming(sealed("note", "n", "new", &[]), &["f"])]));
    let uri = format!("/api/v2/blobs/f?generation={generation}&keyId={}", new.1);
    let request = Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {}", f.second))
        .body(Body::empty())
        .unwrap();
    assert_eq!(f.app.clone().oneshot(request).await.unwrap().status(), StatusCode::OK);

    // Neither half of the old name works, alone or together
    for named in [&old, &(old.0, new.1.clone()), &(new.0, old.1.clone())] {
        let item = sealed("note", "late", "r1", &[]);
        assert_code(try_push_sealed(&f.app, &f.second, named, [item]).await, "vault_changed");
        let body = json!({ "generation": named.0, "keyId": named.1, "cursor": "" });
        assert_code(
            call(&f.app, "POST", "/api/v2/sync/pull", Some(&f.second), Some(body)).await,
            "vault_changed",
        );
    }
    // The move is over, for its own device too
    assert_eq!(f.inspect(&f.key).await.0, StatusCode::NOT_FOUND);
    assert_code(f.stage(&f.key, &move_id, [sealed("note", "p", "r", &[])]).await, "move_lost");
    push_sealed(&f.app, &f.second, &new, [sealed("note", "n", "newer", &["new"])]).await;
}

#[tokio::test]
async fn a_commit_that_cannot_be_kept_is_refused() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    let before = f.standing().await;

    for (field, value) in [
        ("keyId", json!("")),
        ("keyId", json!("short")),
        ("keyId", json!(format!("{}=", new_key_id()))),
        ("wrappedKey", json!("")),
        ("wrappedKey", Value::Null),
        ("readUpTo", Value::Null),
        ("items", json!("1")),
        ("blobs", Value::Null),
    ] {
        let (status, reply) = f.commit(&f.key, &with(&body, field, value.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field} {value}: {reply}");
    }
    let too_long = with(&body, "wrappedKey", "x".repeat(8 * 1024 + 1));
    assert_eq!(f.commit(&f.key, &too_long).await.0, StatusCode::PAYLOAD_TOO_LARGE);

    assert_eq!(f.standing().await, before);
    f.committed(&f.key, &body).await;
}

#[tokio::test]
async fn a_commit_is_told_of_the_first_thing_to_put_right() {
    for legacy in [false, true] {
        let f = setup().await;
        if legacy {
            fill_old_copy(&f, &f.key).await;
        } else {
            let vault = ready_vault(&f.app, &f.key).await;
            push_sealed(&f.app, &f.key, &vault, [sealed("note", "n", "old", &[])]).await;
        }
        let (move_id, _) = f.prepared(&f.key).await;
        let right = f.commit_of(&f.key, &move_id, 1, 1).await;

        // Everything is wrong, and then one thing less each time
        let mut body = with(&right, "moveId", new_id());
        body["keyUpdatedAt"] = json!("2026-01-01T00:00:00Z");
        body["readUpTo"] = json!("");
        body["items"] = json!(2);
        body["blobs"] = json!(0);
        for (code, field) in [
            ("move_lost", "moveId"),
            ("key_changed", "keyUpdatedAt"),
            ("copy_changed", "readUpTo"),
            ("copy_incomplete", "items"),
            ("copy_incomplete", "blobs"),
        ] {
            f.refused(&body, code).await;
            body[field] = right[field].clone();
        }

        f.committed(&f.key, &body).await;
    }
}

#[tokio::test]
async fn only_the_device_with_the_move_can_commit_it() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let stranger = account(&f.db).await;
    let (_, theirs) = create_device(&f.db.pool, &stranger).await;
    ready_vault(&f.app, &theirs).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    let before = f.standing().await;

    for other in [&f.second, &theirs] {
        assert_code(f.commit(other, &body).await, "move_lost");
    }

    // Nor can the device itself, once another has taken over
    assert_eq!(f.standing().await, before);
    f.idle(60).await;
    f.started(&f.second, true).await;
    f.refused(&body, "move_lost").await;
}

#[tokio::test]
async fn after_copy_changed_the_rest_can_be_sent_and_committed() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [sealed("note", "n", "old", &[])]).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let mut body = f.commit_of(&f.key, &move_id, 1, 1).await;
    push_sealed(&f.app, &f.second, &vault, [sealed("note", "late", "r1", &[])]).await;

    f.refused(&body, "copy_changed").await;
    let cursor = body["readUpTo"].as_str().unwrap();
    let rest = pull_sealed(&f.app, &f.key, &vault, cursor, None).await;
    assert_eq!(ids(&rest["items"]), ["late"]);
    f.staged(&move_id, [sealed("note", "late", "s1", &[])]).await;
    body["readUpTo"] = rest["nextCursor"].clone();
    body["items"] = json!(2);

    let generation = f.committed(&f.key, &body).await["generation"].as_i64().unwrap();
    let new = (generation, body["keyId"].as_str().unwrap().to_string());
    let pulled = pull_sealed(&f.app, &f.second, &new, "", None).await;
    assert_eq!(ids(&pulled["items"]), ["late", "n"]);
}

#[tokio::test]
async fn a_file_that_arrives_late_is_noticed() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [naming(sealed("note", "n", "old", &[]), &["f"])]).await;
    let (move_id, _) = f.started(&f.key, false).await;
    f.staged(&move_id, [naming(sealed("note", "n", "new", &[]), &["f"])]).await;
    let body = f.commit_of(&f.key, &move_id, 1, 0).await;

    let uri = format!("/api/v2/blobs/f?generation=1&keyId={}", vault.1);
    assert_eq!(f.put_file(&uri, &f.second, vec![1; 40]).await.0, StatusCode::CREATED);

    f.refused(&body, "copy_changed").await;
}

#[tokio::test]
async fn whatever_a_pull_of_the_old_format_returns_is_noticed() {
    const LATER: &str = "2024-03-01T00:00:00Z";
    for (what, change) in [
        ("a note", json!({ "notes": [note("another", "x", LATER)] })),
        ("a saved search", json!({ "savedSearches": [saved_search("s", "x", LATER)] })),
        ("a deletion", json!({ "deletions": [{ "id": "n", "deletedAt": LATER }] })),
        ("a file", json!({ "attachments": [blob("late", b"file")] })),
    ] {
        let f = setup().await;
        fill_old_copy(&f, &f.key).await;
        let waiting = note_with_attachments("w", "x", "2024-01-01T00:00:00Z", &["late"]);
        push(&f.app, &f.key, json!({ "notes": [waiting] })).await;
        let (move_id, _) = f.prepared(&f.key).await;
        let body = f.commit_of(&f.key, &move_id, 1, 1).await;

        push(&f.app, &f.second, change).await;

        let (_, reply) = f.commit(&f.key, &body).await;
        assert_eq!(reply["code"], "copy_changed", "{what}: {reply}");
        let page = f.read(&f.key).await.1;
        let body = with(&body, "readUpTo", page["nextCursor"].clone());
        f.committed(&f.key, &with(&body, "leftBehind", all_in(&page))).await;
    }

    // A version is only ever sent with its note, and comes after it: here, on the
    // next page
    let f = setup().await;
    let mut with_version = note("n", "x", LATER);
    with_version["contentHash"] = json!("hash");
    push(&f.app, &f.key, json!({ "notes": [with_version], "versions": [version("n", 1, "x")] }))
        .await;
    let (move_id, _) = f.prepared(&f.key).await;
    let page = pull(&f.app, &f.key, json!({ "cursor": "", "limit": 1 })).await;
    assert_eq!((ids(&page["notes"]), &page["versions"]), (vec!["n".to_string()], &json!([])));
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    f.refused(&with(&body, "readUpTo", page["nextCursor"].clone()), "copy_changed").await;
    f.committed(&f.key, &body).await;
}

#[tokio::test]
async fn a_cursor_the_server_did_not_give_counts_as_none() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [sealed("note", "n", "old", &[])]).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;

    // The last is ahead of all there is, as after a restore from a backup
    for cursor in ["", "1", "v2.1", "v2.1.-1", "v2.1.99"] {
        f.refused(&with(&body, "readUpTo", cursor), "copy_changed").await;
    }
}

#[tokio::test]
async fn a_cursor_of_the_other_format_or_another_generation_counts_as_none() {
    let f = setup().await;
    fill_old_copy(&f, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let upgrade = f.commit_of(&f.key, &move_id, 1, 1).await;
    // An account in the old format is read with cursors of version 1
    let given = upgrade["readUpTo"].as_str().unwrap();
    let position = given.strip_prefix("v1.").expect("no cursor of version 1");
    for generation in [0, 1] {
        let cursor = format!("v2.{generation}.{position}");
        f.refused(&with(&upgrade, "readUpTo", cursor), "copy_changed").await;
    }
    f.committed(&f.key, &upgrade).await;

    // And one that has moved with those of version 2, which say what they are of
    let (move_id, _) = f.prepared(&f.key).await;
    let replacement = f.commit_of(&f.key, &move_id, 1, 1).await;
    let given = replacement["readUpTo"].as_str().unwrap();
    let position = given.strip_prefix("v2.1.").expect("no cursor of generation 1");
    for cursor in [format!("v1.{position}"), format!("v2.0.{position}"), format!("v2.2.{position}")]
    {
        f.refused(&with(&replacement, "readUpTo", cursor), "copy_changed").await;
    }
    f.committed(&f.key, &replacement).await;
}

// What the copy lacks

/// The refusal of a commit for what its copy lacks, which must have changed nothing.
async fn absent(f: &Fixture, body: &Value) -> Value {
    let before = f.standing().await;
    let (status, reply) = f.commit(&f.key, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "copy_incomplete", "{reply}");
    assert_eq!(f.standing().await, before);
    reply["absent"].clone()
}

fn named(kind: &str, id: &str) -> Value {
    json!({ "kind": kind, "id": id })
}

#[tokio::test]
async fn a_copy_that_lacks_something_is_refused_unless_it_was_left_behind() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    let live = [
        sealed("note", "a", "r", &[]),
        naming(sealed("note", "b", "r", &[]), &["f"]),
        gone("deleted", "r"),
        sealed("search", "s", "r", &[]),
        version_of("b", "b:1"),
        // The server knows nothing of this kind, but it is part of the vault
        sealed("template", "t", "r", &[]),
        // The same id under another kind is another item
        sealed("search", "both", "r", &[]),
    ];
    push_sealed(&f.app, &f.key, &vault, live).await;
    for file in ["f", "unnamed"] {
        let uri = format!("/api/v2/blobs/{file}?generation=1&keyId={}", vault.1);
        assert_eq!(f.put_file(&uri, &f.key, vec![1; 40]).await.0, StatusCode::CREATED);
    }
    let (move_id, _) = f.started(&f.key, false).await;
    f.staged(&move_id, [sealed("note", "a", "n", &[]), sealed("note", "both", "n", &[])]).await;
    let mut body = f.commit_of(&f.key, &move_id, 2, 0).await;

    for nothing in [Value::Null, json!({}), json!({ "items": [], "blobs": [] })] {
        let expected = json!({
            "items": [
                named("note", "b"),
                named("note", "deleted"),
                named("search", "both"),
                named("search", "s"),
                named("template", "t"),
                named("version", "b:1"),
            ],
            "blobs": ["f", "unnamed"],
        });
        assert_eq!(absent(&f, &with(&body, "leftBehind", nothing)).await, expected);
    }
    body.as_object_mut().unwrap().remove("leftBehind");
    assert_eq!(absent(&f, &body).await["items"].as_array().unwrap().len(), 6);

    // Only what is named, under its own kind, may be left. What isn't absent, or isn't
    // there at all, doesn't matter
    let some = json!({
        "items": [
            named("note", "b"), named("note", "a"), named("note", "never was"),
            named("note", "s"), named("version", "b:1"), named("template", "t"),
        ],
        "blobs": ["f", "both"],
    });
    let expected = json!({
        "items": [named("note", "deleted"), named("search", "both"), named("search", "s")],
        "blobs": ["unnamed"],
    });
    assert_eq!(absent(&f, &with(&body, "leftBehind", some.clone())).await, expected);

    // The rest can still be sent, or named
    f.staged(&move_id, [gone("deleted", "n"), sealed("search", "s", "n", &[])]).await;
    let mut all = some;
    all["items"].as_array_mut().unwrap().push(named("search", "both"));
    all["blobs"].as_array_mut().unwrap().push(json!("unnamed"));
    let mut body = with(&body, "leftBehind", all);
    body["items"] = json!(4);
    f.committed(&f.key, &body).await;
}

#[tokio::test]
async fn an_upgrade_that_lacks_something_is_refused_too() {
    let f = setup().await;
    fill_old_copy(&f, &f.key).await;
    // A note in the bin is still a note, and a file that never arrived isn't held
    let mut binned = note_with_attachments("binned", "x", "2024-01-01T00:00:00Z", &["never sent"]);
    binned["deleted"] = json!(true);
    binned["deletedAt"] = json!("2024-01-02T00:00:00Z");
    push(&f.app, &f.key, json!({ "notes": [binned] })).await;
    let (move_id, _) = f.started(&f.key, false).await;
    f.staged(&move_id, [sealed("note", "other", "n", &[])]).await;
    let body = with(&f.commit_of(&f.key, &move_id, 1, 0).await, "leftBehind", Value::Null);

    let expected = json!({
        "items": [
            named("note", "binned"),
            named("note", "n"),
            named("note", "deleted"),
            named("search", "s"),
            named("version", "n:1"),
        ],
        "blobs": ["f"],
    });
    assert_eq!(absent(&f, &body).await, expected);

    // The ids stay what they were, so that all of it can be found
    f.staged(
        &move_id,
        [
            sealed("note", "binned", "n", &[]),
            naming(sealed("note", "n", "n", &[]), &["f"]),
            gone("deleted", "n"),
            sealed("search", "s", "n", &[]),
            version_of("n", "n:1"),
        ],
    )
    .await;
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; 40]).await.0, StatusCode::CREATED);
    let mut body = with(&body, "items", 6);
    body["blobs"] = json!(1);
    f.committed(&f.key, &body).await;
}

#[tokio::test]
async fn the_versions_of_a_note_that_is_deleted_in_the_copy_are_not_absent() {
    for legacy in [false, true] {
        let f = setup().await;
        if legacy {
            fill_old_copy(&f, &f.key).await;
        } else {
            let vault = ready_vault(&f.app, &f.key).await;
            let live = [sealed("note", "n", "r", &[]), version_of("n", "n:1")];
            push_sealed(&f.app, &f.key, &vault, live).await;
        }
        let (move_id, _) = f.started(&f.key, false).await;
        f.staged(&move_id, [sealed("note", "n", "n", &[])]).await;
        let body = f.commit_of(&f.key, &move_id, 1, 0).await;
        let rest = json!({ "items": [named("note", "deleted"), named("search", "s")], "blobs": ["f"] });
        let body = with(&body, "leftBehind", rest);
        assert_eq!(absent(&f, &body).await["items"], json!([named("version", "n:1")]), "{legacy}");

        f.staged(&move_id, [gone("n", "n")]).await;
        f.committed(&f.key, &body).await;
    }
}

#[tokio::test]
async fn at_most_a_thousand_absent_ones_are_named() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    let id = |i: usize| format!("{i:04}");
    let live: Vec<_> = (0..490).map(|i| sealed("note", &id(i), "r", &[])).collect();
    push_sealed(&f.app, &f.key, &vault, live).await;
    let files: Vec<String> = (0..600).map(|i| format!("f{i:03}")).collect();
    put_sealed(&f.db.pool, &f.user, 1, [], &files.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    let (move_id, _) = f.started(&f.key, false).await;
    let body = with(&f.commit_of(&f.key, &move_id, 0, 0).await, "leftBehind", Value::Null);

    let reply = absent(&f, &body).await;
    assert_eq!(reply["items"].as_array().unwrap().len(), 490);
    assert_eq!(reply["blobs"], json!(files[..510]));

    // Those that are left behind take none of the places
    let some: Vec<Value> = (0..485).map(|i| named("note", &id(i))).collect();
    let reply = absent(&f, &with(&body, "leftBehind", json!({ "items": some }))).await;
    assert_eq!(reply["items"].as_array().unwrap().len(), 5);
    assert_eq!(reply["blobs"], json!(files));
}

#[tokio::test]
async fn what_is_left_behind_may_be_long_but_not_endless() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    // As long as an item's own lists may be. An id of the old format can be anything
    let id = |i: usize, length: usize| format!("{i:06}{}", "\u{1}".repeat(length - 6));
    let lists = |items: usize, blobs: usize| {
        json!({
            "items": (0..items).map(|i| named("note", &id(i, 96))).collect::<Vec<_>>(),
            "blobs": (0..blobs).map(|i| id(i, 100)).collect::<Vec<_>>(),
        })
    };
    let most = MB / 100;

    for (items, blobs) in [(most + 1, 0), (0, most + 1)] {
        let (status, reply) =
            f.commit(&f.key, &with(&body, "leftBehind", lists(items, blobs))).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{reply}");
        assert_eq!(reply["error"], "Too much is left behind");
    }
    for bad in [json!("n"), json!({ "items": ["n"] }), json!({ "blobs": [1] })] {
        let (status, reply) = f.commit(&f.key, &with(&body, "leftBehind", bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    }
    f.committed(&f.key, &with(&body, "leftBehind", lists(most, most))).await;
}

#[tokio::test]
async fn counts_that_differ_name_nothing() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [sealed("note", "live", "r", &[])]).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let mut body = f.commit_of(&f.key, &move_id, 2, 1).await;
    body["leftBehind"] = Value::Null;

    assert_eq!(absent(&f, &body).await, Value::Null);
}

#[tokio::test]
async fn a_password_changed_during_a_move_is_noticed() {
    for legacy in [false, true] {
        let f = setup().await;
        let vault = if legacy {
            fill_old_copy(&f, &f.key).await;
            None
        } else {
            Some(ready_vault(&f.app, &f.key).await)
        };
        let (move_id, _) = f.prepared(&f.key).await;
        let body = f.commit_of(&f.key, &move_id, 1, 1).await;

        match vault {
            None => put_old_key(&f, &f.second, "another password").await,
            Some((generation, key_id)) => {
                let rewrap = json!({
                    "generation": generation, "keyId": key_id,
                    "wrappedKey": "another password", "replace": true,
                });
                let (status, reply) =
                    call(&f.app, "PUT", "/api/v2/vault/key", Some(&f.second), Some(rewrap)).await;
                assert_eq!(status, StatusCode::OK, "{reply}");
            }
        }

        f.refused(&body, "key_changed").await;
        // The time is compared as text, exactly as it was given
        let now = f.read(&f.key).await.0;
        let another_spelling = now.as_str().unwrap().replace("+00:00", "Z");
        f.refused(&with(&body, "keyUpdatedAt", another_spelling), "key_changed").await;
        f.refused(&with(&body, "keyUpdatedAt", Value::Null), "key_changed").await;
        f.committed(&f.key, &with(&body, "keyUpdatedAt", now)).await;
    }
}

#[tokio::test]
async fn an_account_without_a_wrapped_key_says_so() {
    let f = setup().await;
    f.make_legacy().await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    assert_eq!(body["keyUpdatedAt"], Value::Null);
    f.refused(&with(&body, "keyUpdatedAt", "2026-01-01T00:00:00Z"), "key_changed").await;

    // One that arrives during the move is a change too
    put_old_key(&f, &f.second, "first").await;
    f.refused(&body, "key_changed").await;
    f.sql("DELETE FROM wrapped_keys WHERE user_id = ?").await;

    f.committed(&f.key, &body).await;
}

#[tokio::test]
async fn the_same_commit_twice_gives_the_same_answer() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    let first = f.committed(&f.key, &body).await;
    let after = f.standing().await;
    let mut events = f.state.sync_broadcast.subscribe();

    assert_eq!(f.committed(&f.key, &body).await, first);
    assert_eq!(f.standing().await, after);
    assert!(events.try_recv().is_err(), "a live event for nothing");

    // Even once another device has started a move, which goes on
    let (theirs, generation) = f.prepared(&f.second).await;
    assert_eq!(f.committed(&f.key, &body).await, first);
    assert_eq!(f.rows(generation).await, [1, 1, 1, 0]);
    let next = f.commit_of(&f.second, &theirs, 1, 1).await;
    f.committed(&f.second, &next).await;

    // Once that is done, the key is no longer this one
    assert_code(f.commit(&f.key, &body).await, "move_lost");
}

#[tokio::test]
async fn a_key_cannot_be_replaced_by_itself() {
    let f = setup().await;
    let (_, key_id) = ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    let before = f.standing().await;

    let (status, reply) = f.commit(&f.key, &with(&body, "keyId", key_id)).await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(f.standing().await, before);
    f.committed(&f.key, &body).await;
}

#[tokio::test]
async fn of_two_commits_of_one_move_both_get_the_answer() {
    let f = setup().await;
    for _ in 0..20 {
        let user = account(&f.db).await;
        let (device, key) = named_device(&f.db, &user, "Laptop").await;
        ready_vault(&f.app, &key).await;
        let (move_id, generation) = f.prepared(&key).await;
        let body = f.commit_of(&key, &move_id, 1, 1).await;
        let mut events = f.state.sync_broadcast.subscribe();

        let (first, second) =
            race(&f.db.pool, f.commit(&key, &body), f.commit(&key, &body)).await;

        assert_eq!(first.0, StatusCode::OK, "{}", first.1);
        assert_eq!(first, second);
        assert_eq!(first.1["generation"], generation);
        assert_eq!(events.try_recv().unwrap().source_client_id, device);
        assert!(events.try_recv().is_err(), "it switched twice");
        assert_eq!(f.rows_of(&user, generation).await, [1, 1, 1, 0]);
    }
}

#[tokio::test]
async fn a_push_racing_the_commit_is_never_lost() {
    let f = setup().await;

    for round in 0..20 {
        let user = account(&f.db).await;
        let (_, laptop) = named_device(&f.db, &user, "Laptop").await;
        let (_, phone) = named_device(&f.db, &user, "Phone").await;
        let old = ready_vault(&f.app, &laptop).await;
        let (move_id, generation) = f.prepared(&laptop).await;
        let body = f.commit_of(&laptop, &move_id, 1, 1).await;

        // By turns, as the first of the two has a head start
        let push = try_push_sealed(&f.app, &phone, &old, [sealed("note", "late", "r1", &[])]);
        let commit = f.commit(&laptop, &body);
        let (push, commit) = if round % 2 == 0 {
            race(&f.db.pool, push, commit).await
        } else {
            let (commit, push) = race(&f.db.pool, commit, push).await;
            (push, commit)
        };

        if push.0 == StatusCode::OK {
            // It is where the account still looks
            assert_code(commit, "copy_changed");
            let pulled = pull_sealed(&f.app, &laptop, &old, "", None).await;
            assert_eq!(ids(&pulled["items"]), ["late"]);
        } else {
            assert_code(push, "vault_changed");
            assert_eq!(commit.0, StatusCode::OK, "{}", commit.1);
            assert_eq!(f.rows_of(&user, generation).await, [1, 1, 1, 0]);
            assert_eq!(f.rows_of(&user, old.0).await, [0; 4]);
        }
    }
}

#[tokio::test]
async fn an_upgrade_keeps_the_old_copy_for_thirty_days() {
    let f = setup().await;
    fill_old_copy(&f, &f.key).await;
    assert_eq!(f.old_rows().await, OLD_COPY);
    // What an earlier move left goes all the same
    leave_rows(&f, &f.user, 1).await;
    let (move_id, generation) = f.prepared(&f.key).await;
    assert_eq!(generation, 2);
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;

    let reply = f.committed(&f.key, &body).await;

    let time = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap();
    let switched = time(reply["keyUpdatedAt"].as_str().unwrap());
    let expires = time(&f.old_copy_expires_at().await.unwrap());
    assert_eq!(expires - switched, chrono::Duration::days(30));
    assert_eq!(f.old_rows().await, OLD_COPY);
    assert_eq!(f.rows(1).await, [0; 4]);
    assert_eq!(f.rows(2).await, [1, 1, 1, 0]);

    // The same commit again doesn't cut it short
    f.committed(&f.key, &body).await;
    assert_eq!(f.old_rows().await, OLD_COPY);
}

#[tokio::test]
async fn replacing_the_key_deletes_every_earlier_copy() {
    let f = setup().await;
    fill_old_copy(&f, &f.key).await;
    let stranger = account(&f.db).await;
    let (_, theirs) = create_device(&f.db.pool, &stranger).await;
    fill_old_copy(&f, &theirs).await;
    let (their_move, _) = f.prepared(&theirs).await;
    let theirs_body = f.commit_of(&theirs, &their_move, 1, 1).await;
    f.committed(&theirs, &theirs_body).await;

    let (move_id, _) = f.prepared(&f.key).await;
    f.committed(&f.key, &f.commit_of(&f.key, &move_id, 1, 1).await).await;
    // Well inside the thirty days
    assert_eq!(f.old_rows().await, OLD_COPY);
    let (move_id, generation) = f.prepared(&f.key).await;
    assert_eq!(generation, 2);

    f.committed(&f.key, &f.commit_of(&f.key, &move_id, 1, 1).await).await;

    assert_eq!(f.old_rows().await, [0; 8]);
    assert_eq!(f.rows(1).await, [0; 4]);
    assert_eq!(f.rows(2).await, [1, 1, 1, 0]);
    // None is kept any more, so there is nothing for housekeeping to look for
    assert_eq!(f.old_copy_expires_at().await, None);
    // The same ids in another account, whose file is the only one left
    assert_eq!(f.old_rows_of(&stranger).await, OLD_COPY);
    assert_eq!(f.old_files().await, 1);
    assert_eq!(f.rows_of(&stranger, 1).await, [1, 1, 1, 0]);
}

#[tokio::test]
async fn a_cleanup_cut_short_is_finished_when_the_commit_is_sent_again() {
    let f = setup().await;
    fill_old_copy(&f, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    f.committed(&f.key, &f.commit_of(&f.key, &move_id, 1, 1).await).await;
    let (move_id, generation) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    sqlx::query("CREATE TRIGGER stop BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'stop'); END")
        .execute(&f.db.pool)
        .await
        .unwrap();
    let mut events = f.state.sync_broadcast.subscribe();

    // It can't say that every earlier copy is gone
    assert_eq!(f.commit(&f.key, &body).await.0, StatusCode::INTERNAL_SERVER_ERROR);

    // But the switch is made, the others know, and the old key went with it
    assert_eq!(f.vault(&f.key).await["generation"], generation);
    assert!(events.try_recv().is_ok());
    assert_eq!(f.old_rows().await, [1, 1, 1, 1, 1, 1, 1, 0]);

    sqlx::query("DROP TRIGGER stop").execute(&f.db.pool).await.unwrap();
    assert_eq!(f.committed(&f.key, &body).await["generation"], generation);
    assert_eq!(f.old_rows().await, [0; 8]);
    assert_eq!(f.old_files().await, 0);
    assert_eq!(f.rows(1).await, [0; 4]);
}

#[tokio::test]
async fn a_clock_put_back_during_the_commit_keeps_no_old_copy() {
    let f = setup().await;
    fill_old_copy(&f, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    f.committed(&f.key, &f.commit_of(&f.key, &move_id, 1, 1).await).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    // As if the clock had been an hour ahead at the switch, and right again after it
    sqlx::query(
        "CREATE TRIGGER ahead AFTER UPDATE OF old_copy_expires_at ON vaults
         WHEN NEW.old_copy_expires_at IS NOT NULL BEGIN
             UPDATE vaults SET old_copy_expires_at =
                 strftime('%Y-%m-%dT%H:%M:%S+00:00', NEW.old_copy_expires_at, '+1 hour')
             WHERE user_id = NEW.user_id;
         END",
    )
    .execute(&f.db.pool)
    .await
    .unwrap();

    f.committed(&f.key, &body).await;

    assert_eq!(f.old_rows().await, [0; 8]);
    assert_eq!(f.old_files().await, 0);
    assert_eq!(f.old_copy_expires_at().await, None);
}

#[tokio::test]
async fn every_other_device_hears_of_the_switch() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, _) = f.prepared(&f.key).await;
    let body = f.commit_of(&f.key, &move_id, 1, 1).await;
    let mut events = f.state.sync_broadcast.subscribe();
    f.refused(&with(&body, "items", 7), "copy_incomplete").await;
    assert!(events.try_recv().is_err(), "a live event for a refusal");

    f.committed(&f.key, &body).await;

    let event = events.try_recv().expect("no live event");
    assert_eq!((event.user_id, event.source_client_id), (f.user.clone(), f.device.clone()));
    assert!(events.try_recv().is_err(), "more than one");
}

#[tokio::test]
async fn an_emptied_account_is_not_brought_back() {
    // By the old route's deletion, and as an account that has moved will be. Even a
    // key id that was left there doesn't make the commit look like one sent again
    for sql in [
        "DELETE FROM notes WHERE user_id = ?",
        "INSERT INTO vaults (user_id, state, generation) VALUES (?, 'empty', 1)",
        "INSERT INTO vaults (user_id, state, generation, key_id)
         VALUES (?, 'empty', 1, 'AAAAAAAAAAAAAAAAAAAAAA')",
    ] {
        let f = setup().await;
        f.make_legacy().await;
        let (move_id, generation) = f.prepared(&f.key).await;
        // Out of date in every way, as this has to come before the rest
        let mut body = f.commit_of(&f.key, &move_id, 2, 2).await;
        body["keyUpdatedAt"] = json!("2026-01-01T00:00:00Z");
        body["keyId"] = json!("AAAAAAAAAAAAAAAAAAAAAA");
        f.sql(sql).await;

        f.refused(&body, "vault_changed").await;

        assert_eq!(f.vault(&f.key).await["state"], "empty");
        assert_code(f.start(&f.key, false).await, "vault_changed");
        assert_eq!(f.rows(generation).await, [0; 4]);
        let vault = ready_vault(&f.app, &f.second).await;
        assert_eq!(pull_sealed(&f.app, &f.second, &vault, "", None).await["items"], json!([]));
    }
}

#[tokio::test]
async fn versions_of_a_deleted_note_are_left_out() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(
        &move_id,
        [
            naming(version_of("deleted", "d1"), &["only d1", "both"]),
            naming(version_of("deleted", "d2"), &["only d2"]),
            gone("deleted", "r"),
            naming(version_of("kept", "k1"), &["both"]),
            sealed("note", "kept", "r", &[]),
            // Its note may have been left behind, but isn't deleted
            version_of("absent", "a1"),
        ],
    )
    .await;
    for file in ["only d1", "only d2", "both"] {
        let reply = f.stage_file(&f.key, &move_id, &file.replace(' ', "%20"), vec![1; 40]).await;
        assert_eq!(reply.0, StatusCode::CREATED);
    }
    assert_eq!(f.unused(generation).await, Vec::<String>::new());
    let body = f.commit_of(&f.key, &move_id, 6, 3).await;
    // Not what will be left, but what was sent
    f.refused(&with(&body, "items", 4), "copy_incomplete").await;

    f.committed(&f.key, &body).await;

    let new = (generation, body["keyId"].as_str().unwrap().to_string());
    let pulled = pull_sealed(&f.app, &f.key, &new, "", None).await;
    assert_eq!(ids(&pulled["items"]), ["a1", "deleted", "k1", "kept"]);
    assert_eq!(f.rows(generation).await, [4, 1, 3, 2]);
    assert_eq!(f.unused(generation).await, ["only d1", "only d2"]);
}

#[tokio::test]
async fn the_storage_used_becomes_that_of_the_new_copy() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [sealed_with_data("note", "n", "r", &[], &[2; 5000])]).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    f.staged(
        &move_id,
        [
            naming(version_of("deleted", "d1"), &["f"]),
            version_of("deleted", "d2"),
            gone("deleted", "r"),
            naming(sealed("note", "n", "r", &["a"]), &["f"]),
        ],
    )
    .await;
    f.stage_file(&f.key, &move_id, "f", vec![1; 700]).await;

    f.committed(&f.key, &f.commit_of(&f.key, &move_id, 4, 1).await).await;

    assert_eq!(f.storage_used().await, f.measured(generation).await);
}

// Deleting earlier copies

#[tokio::test]
async fn earlier_generations_go_and_no_other() {
    let f = setup().await;
    let stranger = account(&f.db).await;
    create_device(&f.db.pool, &stranger).await;
    f.sql(
        "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key)
         VALUES (?, 'ready', 5, 'key', 'wrapped')",
    )
    .await;
    f.sql(
        "INSERT INTO vault_moves (user_id, move_id, generation, started_at, active_at)
         VALUES (?, 'm', 8, '', '')",
    )
    .await;
    leave_rows(&f, &stranger, 1).await;
    for generation in [1, 3, 5, 7, 8, 9] {
        leave_rows(&f, &f.user, generation).await;
    }
    // Something in only one of the tables counts too
    f.sql(
        "INSERT INTO unused_blobs (user_id, generation, blob_id, since) VALUES (?, 4, 'f', '')",
    )
    .await;

    VaultRepository::delete_generations_below(&f.db.pool, &f.user, 5).await.unwrap();

    for generation in [1, 3, 4] {
        assert_eq!(f.rows(generation).await, [0; 4], "{generation}");
    }
    for generation in [5, 7, 8, 9] {
        assert_eq!(f.rows(generation).await, [1, 1, 2, 1], "{generation}");
    }

    // However it is called, not what is in use
    VaultRepository::delete_generations_below(&f.db.pool, &f.user, 9).await.unwrap();

    assert_eq!(f.rows(7).await, [0; 4]);
    for generation in [5, 8, 9] {
        assert_eq!(f.rows(generation).await, [1, 1, 2, 1], "{generation}");
    }
    assert_eq!(f.rows_of(&stranger, 1).await, [1, 1, 2, 1]);
}

#[tokio::test]
async fn an_old_copy_goes_only_when_it_has_expired() {
    let f = setup().await;
    let stranger = account(&f.db).await;
    let (_, theirs) = create_device(&f.db.pool, &stranger).await;
    for key in [&f.key, &theirs] {
        fill_old_copy(&f, key).await;
    }
    let submitted = "INSERT INTO inbox_items (id, user_id, content, tags, created_at, source, size_bytes)
         VALUES ('i', ?, 'x', '[]', '2026-01-01T00:00:00Z', 'api', 1)";
    f.sql(submitted).await;
    let sequence = "SELECT last_seq FROM sync_state WHERE user_id = ?";
    let last_seq: i64 =
        sqlx::query_scalar(sequence).bind(&f.user).fetch_one(&f.db.pool).await.unwrap();

    // An account that hasn't moved has no row, and this is all there is of its notes
    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();
    assert_eq!(f.old_rows().await, OLD_COPY, "not moved");

    f.sql(
        "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key)
         VALUES (?, 'ready', 1, 'key', 'wrapped')",
    )
    .await;
    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();
    assert_eq!(f.old_rows().await, OLD_COPY, "no time set");

    f.sql("UPDATE vaults SET old_copy_expires_at = '9999-01-01T00:00:00+00:00' WHERE user_id = ?")
        .await;
    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();
    assert_eq!(f.old_rows().await, OLD_COPY, "not yet");

    f.sql(
        "UPDATE vaults SET state = 'empty', old_copy_expires_at = '2026-01-01T00:00:00+00:00'
         WHERE user_id = ?",
    )
    .await;
    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();
    assert_eq!(f.old_rows().await, OLD_COPY, "not ready");

    f.sql("UPDATE vaults SET state = 'ready' WHERE user_id = ?").await;
    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();
    assert_eq!(f.old_rows().await, [0; 8]);
    assert_eq!(f.old_copy_expires_at().await, None);

    // Nothing that isn't part of it: the new vault goes on using the sequence
    assert_eq!(f.old_rows_of(&stranger).await, OLD_COPY);
    assert_eq!(f.old_files().await, 1);
    let still: i64 =
        sqlx::query_scalar(sequence).bind(&f.user).fetch_one(&f.db.pool).await.unwrap();
    assert_eq!(still, last_seq);
    let inbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM inbox_items WHERE user_id = ?")
        .bind(&f.user)
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(inbox, 1);
}

/// More than two batches of versions and files in an old copy that has expired.
async fn fill_expired_old_copy(f: &Fixture) {
    fill_old_copy(f, &f.key).await;
    for sql in [
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 1201)
         INSERT INTO note_versions (user_id, version_key, note_id, version, created_at, synced_at,
                                    server_synced_at, content, tags, attachments, reason)
         SELECT ?, 'n:' || i, 'n', i, '', '', '', 'x', '[]', '[]', 'sync' FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 45)
         INSERT INTO attachments_meta (id, attachment_id, user_id, filename, mime_type, size,
                                       created_at)
         SELECT 'blob ' || i, 'f' || i, ?, 'x', 'x', 1, '' FROM n",
        "INSERT INTO attachments_data (id, data, created_at)
         SELECT id, x'02', '' FROM attachments_meta WHERE user_id = ? AND id LIKE 'blob %'",
        "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key, old_copy_expires_at)
         VALUES (?, 'ready', 1, 'key', 'wrapped', '2026-01-01T00:00:00+00:00')",
    ] {
        f.sql(sql).await;
    }
    assert_eq!(f.old_rows().await, [1, 1201, 1, 45, 45, 1, 1, 1]);
}

#[tokio::test]
async fn a_large_old_copy_goes_whole() {
    let f = setup().await;
    fill_expired_old_copy(&f).await;

    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();

    assert_eq!(f.old_rows().await, [0; 8]);
    assert_eq!(f.old_files().await, 0);
}

/// Run this once, as part of the last batch, when every other table is finished.
async fn after_the_last_batch(f: &Fixture, sql: &str) {
    let trigger = format!(
        "CREATE TRIGGER late AFTER DELETE ON wrapped_keys WHEN OLD.wrapped_blob = 'old wrapped'
         BEGIN {sql}; END"
    );
    sqlx::query(sqlx::AssertSqlSafe(trigger)).execute(&f.db.pool).await.unwrap();
}

#[tokio::test]
async fn what_arrives_in_a_finished_table_goes_too() {
    // Versions and links have no case of their own: neither can be without its note
    for late in [
        "INSERT INTO notes (id, user_id, created_at, modified_at, server_modified_at, content, tags)
         VALUES ('late', OLD.user_id, '', '', '', 'x', '[]')",
        "INSERT INTO attachments_meta (id, attachment_id, user_id, filename, mime_type, size,
                                       created_at)
         VALUES ('late', 'late', OLD.user_id, 'x', 'x', 1, '')",
        "INSERT INTO saved_searches (id, user_id, name, query, \"order\", created_at, modified_at)
         VALUES ('late', OLD.user_id, 'x', 'x', 0, '', '')",
        "INSERT INTO note_deletions (id, user_id, deleted_at, expires_at)
         VALUES ('late', OLD.user_id, '', '')",
        "INSERT INTO wrapped_keys (user_id, wrapped_blob, kdf_iterations, created_at, updated_at)
         VALUES (OLD.user_id, 'late', 1, '', '')",
    ] {
        let f = setup().await;
        fill_expired_old_copy(&f).await;
        after_the_last_batch(&f, late).await;

        VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();

        assert_eq!(f.old_rows().await, [0; 8], "{late}");
        assert_eq!(f.old_copy_expires_at().await, None, "{late}");
    }
}

#[tokio::test]
async fn a_time_that_is_no_longer_due_is_not_cleared() {
    for change in ["old_copy_expires_at = '9999-01-01T00:00:00+00:00'", "state = 'empty'"] {
        let f = setup().await;
        fill_expired_old_copy(&f).await;
        let sql = format!("UPDATE vaults SET {change} WHERE user_id = OLD.user_id");
        after_the_last_batch(&f, &sql).await;

        VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();

        assert!(f.old_copy_expires_at().await.is_some(), "{change}");
    }
}

#[tokio::test]
async fn an_old_copy_that_is_to_stay_after_all_keeps_the_rest() {
    let f = setup().await;
    fill_expired_old_copy(&f).await;
    // As part of the first batch, so before the second
    sqlx::query(
        "CREATE TRIGGER keep AFTER DELETE ON note_versions BEGIN
             UPDATE vaults SET old_copy_expires_at = '9999-01-01T00:00:00+00:00'
             WHERE user_id = OLD.user_id;
         END",
    )
    .execute(&f.db.pool)
    .await
    .unwrap();

    VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();

    assert_eq!(f.old_rows().await, [1, 701, 1, 45, 45, 1, 1, 1]);
    assert!(f.old_copy_expires_at().await.is_some());
}
