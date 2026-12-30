// Preparing a move: a second copy of a vault, one generation up, that nothing else
// sees, and that only the device holding the move can write to.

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
    db::{BlobRepository, ItemRepository, MoveRepository},
    AppState,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::broadcast;
use tower::ServiceExt;

const MB: usize = 1024 * 1024;
const NEXT: &str = "/api/v2/vault/next";
const TABLES: [&str; 4] = ["items", "item_blobs", "blobs", "unused_blobs"];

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
        let mut counts = [0; 4];
        for (count, table) in counts.iter_mut().zip(TABLES) {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ? AND generation = ?");
            *count = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(&self.user)
                .bind(generation)
                .fetch_one(&self.db.pool)
                .await
                .unwrap();
        }
        counts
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

    /// The running total must be what is there, measured from scratch.
    async fn assert_total_is_right(&self, generation: i64) {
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
        let total: i64 =
            sqlx::query_scalar("SELECT prepared_bytes FROM vault_moves WHERE user_id = ?")
                .bind(&self.user)
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(total, measured);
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
    let mut taken = 0;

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
            taken += 1;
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
    assert!(taken > 0, "the takeover never came first");
}

// What is in the copy

#[tokio::test]
async fn the_device_can_ask_what_has_arrived() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let empty = json!({ "moveId": move_id, "generation": generation, "items": [], "blobs": [] });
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
    });
    assert_eq!(f.inspect(&f.key).await, (StatusCode::OK, expected));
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
async fn the_upload_limit_is_for_each_request() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.sql("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let (move_id, generation) = f.started(&f.key, false).await;
    let half = |id: &str| sealed_with_data("note", id, "r1", &[], &vec![2; MB / 2]);

    // Two halves, and what is stored beside them
    let (status, _) = f.stage(&f.key, &move_id, [half("a"), half("b")]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    f.staged(&move_id, [half("a")]).await;
    f.staged(&move_id, [half("b")]).await;

    let (status, _) = f.stage_file(&f.key, &move_id, "f", vec![1; MB + 1]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _) = f.stage_file(&f.key, &move_id, "f", vec![1; MB]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(f.rows(generation).await, [2, 0, 1, 1]);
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
    // By itself the copy may not pass it, in an item or a file
    let (status, reply) = f.stage(&f.key, &move_id, [more]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{reply}");
    assert_eq!(reply["code"], "storage_quota_exceeded");
    let (status, _) = f.stage_file(&f.key, &move_id, "f", vec![1; 1000]).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    // The refused ones left nothing
    assert_eq!(f.rows(generation).await, [1, 0, 0, 0]);
    f.assert_total_is_right(generation).await;

    // Neither the same item again nor the same file adds anything
    f.staged(&move_id, [live]).await;
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; 900]).await.0, StatusCode::CREATED);
    assert_eq!(f.stage_file(&f.key, &move_id, "f", vec![1; 900]).await.0, StatusCode::OK);
    f.assert_total_is_right(generation).await;
    assert_eq!(f.storage_used().await, used);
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

#[tokio::test]
async fn an_abandoned_copy_goes_and_nothing_else_does() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [naming(sealed("note", "n", "r1", &[]), &["f"])]).await;
    let (move_id, generation) = f.started(&f.key, false).await;
    // More than two batches of each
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
    assert_eq!(f.rows(generation).await, [1201, 1201, 45, 1201]);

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

// An account emptied meanwhile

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
