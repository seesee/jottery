// Sealed files: stored and returned byte for byte, never changed once held, and
// kept track of so that the ones no item names can be removed.

mod common;

use axum::{
    body::{Body, Bytes},
    http::{header, header::HeaderMap, Request, StatusCode},
    Router,
};
use common::*;
use futures::StreamExt;
use http_body_util::BodyExt;
use jottery_server::{api, app::build_app, config::Config, db::BlobRepository, AppState};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::broadcast;
use tower::ServiceExt;

const MB: usize = 1024 * 1024;

struct Fixture {
    db: TestDb,
    app: Router,
    state: Arc<AppState>,
    user: String,
    device: String,
    key: String,
    vault: (i64, String),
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
    let (user, device, key) = account(&db).await;
    let vault = ready_vault(&app, &key).await;
    Fixture { db, app, state, user, device, key, vault }
}

/// An account with one device: (user id, device id, API key).
async fn account(db: &TestDb) -> (String, String, String) {
    let email = format!("{}@example.com", new_id());
    let user = create_user(&db.pool, &email, &random_password()).await;
    let (device, key) = create_device(&db.pool, &user).await;
    (user, device, key)
}

fn uri(path: &str, (generation, key_id): &(i64, String)) -> String {
    format!("/api/v2/blobs/{path}?generation={generation}&keyId={key_id}")
}

/// A request whose reply isn't read as JSON.
async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    key: &str,
    body: Body,
) -> (StatusCode, HeaderMap, Bytes) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/octet-stream")
        .body(body)
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes)
}

fn as_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

/// A file of `len` bytes that no other `fill` gives.
fn sealed_file(fill: u8, len: usize) -> Vec<u8> {
    vec![fill; len]
}

impl Fixture {
    async fn put(&self, path: &str, data: impl Into<Body>) -> (StatusCode, Value) {
        let (status, _, body) =
            send(&self.app, "PUT", &uri(path, &self.vault), &self.key, data.into()).await;
        (status, as_json(&body))
    }

    async fn get(&self, path: &str) -> (StatusCode, HeaderMap, Bytes) {
        send(&self.app, "GET", &uri(path, &self.vault), &self.key, Body::empty()).await
    }

    async fn push(&self, items: impl Into<Vec<Value>>) -> Value {
        push_sealed(&self.app, &self.key, &self.vault, items).await
    }

    async fn pull(&self, cursor: &str) -> Value {
        pull_sealed(&self.app, &self.key, &self.vault, cursor, Some(500)).await
    }

    /// The files marked as named by nothing: (generation, id, since).
    async fn unused(&self) -> Vec<(i64, String, String)> {
        sqlx::query_as(
            "SELECT generation, blob_id, since FROM unused_blobs WHERE user_id = ?
             ORDER BY generation, blob_id",
        )
        .bind(&self.user)
        .fetch_all(&self.db.pool)
        .await
        .unwrap()
    }

    async fn unused_ids(&self) -> Vec<String> {
        self.unused().await.into_iter().map(|(_, id, _)| id).collect()
    }

    /// Make every mark old, so that a new one can be told from one that stayed.
    async fn age_unused(&self) {
        sqlx::query("UPDATE unused_blobs SET since = '2026-01-01T00:00:00+00:00'")
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    /// The marks as they are kept up one change at a time, and as they are when
    /// worked out for the whole vault, both ways: from those, and from nothing.
    async fn assert_marks_match_a_refresh(&self) {
        let kept = self.unused().await;
        let mut conn = self.db.pool.acquire().await.unwrap();
        BlobRepository::refresh_references(&mut conn, &self.user, 1).await.unwrap();
        drop(conn);
        assert_eq!(self.unused().await, kept);

        sqlx::query("DELETE FROM unused_blobs").execute(&self.db.pool).await.unwrap();
        let mut conn = self.db.pool.acquire().await.unwrap();
        BlobRepository::refresh_references(&mut conn, &self.user, 1).await.unwrap();
        drop(conn);
        let ids: Vec<String> = kept.into_iter().map(|(_, id, _)| id).collect();
        assert_eq!(self.unused_ids().await, ids);
    }

    async fn stored_files(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM blobs WHERE user_id = ?")
            .bind(&self.user)
            .fetch_one(&self.db.pool)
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

    async fn update_account(&self, sql: &'static str) {
        sqlx::query(sql).bind(&self.user).execute(&self.db.pool).await.unwrap();
    }
}

fn naming(mut item: Value, files: &[&str]) -> Value {
    item["blobs"] = json!(files);
    item
}

fn note_naming(id: &str, revision: &str, ancestors: &[&str], files: &[&str]) -> Value {
    naming(sealed("note", id, revision, ancestors), files)
}

fn version_naming(note_id: &str, id: &str, files: &[&str]) -> Value {
    let mut item = naming(sealed("version", id, "r1", &[]), files);
    item["noteId"] = json!(note_id);
    item
}

fn gone(id: &str, revision: &str, ancestors: &[&str]) -> Value {
    let mut item = sealed("note", id, revision, ancestors);
    item["gone"] = json!(true);
    item
}

// Storing and returning

#[tokio::test]
async fn a_file_comes_back_byte_for_byte() {
    let f = setup().await;
    let data: Vec<u8> = (0..=255).collect();

    assert_eq!(f.put("f", data.clone()).await.0, StatusCode::CREATED);

    let (status, headers, body) = f.get("f").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), data);
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

#[tokio::test]
async fn a_large_file_is_not_compressed() {
    let f = setup().await;
    // Sealed bytes don't compress, so trying would be work for nothing
    f.put("f", sealed_file(1, MB)).await;

    // Asked for as a browser does
    let request = Request::builder()
        .uri(uri("f", &f.vault))
        .header("authorization", format!("Bearer {}", f.key))
        .header("accept-encoding", "gzip, br")
        .body(Body::empty())
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.unwrap().to_bytes();

    assert_eq!(headers.get(header::CONTENT_ENCODING), None);
    assert_eq!(headers[header::CONTENT_LENGTH], MB.to_string().as_str());
    assert_eq!(body.len(), MB);
}

#[tokio::test]
async fn a_file_already_held_is_left_as_it_is() {
    let f = setup().await;
    assert_eq!(f.put("f", sealed_file(1, 40)).await.0, StatusCode::CREATED);
    let used = f.storage_used().await;

    assert_eq!(f.put("f", sealed_file(2, 50)).await.0, StatusCode::OK);

    assert_eq!(f.get("f").await.2.as_ref(), sealed_file(1, 40));
    assert_eq!(f.storage_used().await, used);
}

#[tokio::test]
async fn a_file_too_short_to_be_sealed_is_refused() {
    let f = setup().await;

    let (status, body) = f.put("f", sealed_file(1, 28)).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string(), "{body}");
    assert_eq!(f.stored_files().await, 0);
    assert_eq!(f.put("f", sealed_file(1, 29)).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn a_file_over_the_accounts_upload_limit_is_refused() {
    let f = setup().await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;

    let (status, body) = f.put("f", sealed_file(1, MB + 1)).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body["error"].is_string(), "{body}");
    assert_eq!(f.stored_files().await, 0);
    // The whole limit is a file's own
    assert_eq!(f.put("f", sealed_file(1, MB)).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn a_raised_upload_limit_is_followed_up_to_the_servers_own() {
    let mut config = test_config();
    config.max_payload_size = 3 * MB;
    let f = setup_with(config).await;
    f.update_account("UPDATE users SET max_upload_size_mb = 500 WHERE id = ?").await;

    // Over the framework's default limit, and the app's small one
    assert_eq!(f.put("f", sealed_file(1, 3 * MB)).await.0, StatusCode::CREATED);
    let (status, _) = f.put("g", sealed_file(1, 3 * MB + 1)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_body_is_not_read_far_past_the_limit() {
    let f = setup().await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let chunk = Bytes::from(vec![1u8; 64 * 1024]);
    let read = Arc::new(AtomicUsize::new(0));
    let counted = read.clone();
    // 64 MB, none of it made until it is asked for
    let body = Body::from_stream(futures::stream::iter(0..1024).map(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok::<_, std::io::Error>(chunk.clone())
    }));

    let (status, _) = f.put("f", body).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(read.load(Ordering::SeqCst), MB / (64 * 1024) + 1);
}

#[tokio::test]
async fn a_file_over_the_quota_is_refused() {
    let mut config = test_config();
    config.enforce_storage_quota = true;
    let f = setup_with(config).await;
    f.update_account("UPDATE users SET storage_quota_mb = 1 WHERE id = ?").await;

    assert_eq!(f.put("f", sealed_file(1, MB - 100)).await.0, StatusCode::CREATED);
    let (status, body) = f.put("g", sealed_file(2, 101)).await;

    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(body["code"], "storage_quota_exceeded");
    assert_eq!(f.stored_files().await, 1);
    assert_eq!(f.unused_ids().await, ["f"]);
    assert_eq!(f.storage_used().await, (MB - 100) as i64);
    // One that fills it exactly, and then one that is held already
    assert_eq!(f.put("g", sealed_file(2, 100)).await.0, StatusCode::CREATED);
    assert_eq!(f.put("f", sealed_file(1, MB - 100)).await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_id_is_any_short_text() {
    let f = setup().await;
    let longest = "a".repeat(200);

    for (number, path) in ["a%2Fb", "50%25", "note:1", "%C3%A9", longest.as_str()]
        .into_iter()
        .enumerate()
    {
        let data = sealed_file(number as u8, 40);
        assert_eq!(f.put(path, data.clone()).await.0, StatusCode::CREATED, "{path}");
        assert_eq!(f.get(path).await.2.as_ref(), data, "{path}");
    }
    assert!(f.unused_ids().await.contains(&"a/b".to_string()));

    for path in ["a%0Ab", "%00", &"a".repeat(201)] {
        assert_eq!(f.put(path, sealed_file(1, 40)).await.0, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(f.get(path).await.0, StatusCode::BAD_REQUEST, "{path}");
    }
}

// Answered without reading the body

/// A body that fails as soon as it is read, so that only an answer given without
/// it can be the right one. What is left unread is discarded afterwards.
fn unreadable_body() -> Body {
    let failure = std::io::Error::other("read too soon");
    Body::from_stream(futures::stream::iter([Err::<Bytes, _>(failure)]))
}

/// As `Fixture::put`, saying beforehand how long the body is.
async fn put_declaring(f: &Fixture, path: &str, len: usize) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("PUT")
        .uri(uri(path, &f.vault))
        .header("authorization", format!("Bearer {}", f.key))
        .header("content-length", len)
        .body(unreadable_body())
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, as_json(&bytes))
}

#[tokio::test]
async fn a_length_over_the_limit_is_refused_unread() {
    let f = setup().await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;

    let (status, reply) = put_declaring(&f, "f", 2 * MB).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{reply}");
    assert!(reply["error"].is_string(), "{reply}");
}

#[tokio::test]
async fn a_length_over_what_the_quota_leaves_is_refused_unread() {
    let mut config = test_config();
    config.enforce_storage_quota = true;
    let f = setup_with(config).await;
    f.update_account("UPDATE users SET storage_quota_mb = 1 WHERE id = ?").await;
    f.put("f", sealed_file(1, MB - 100)).await;

    let (status, reply) = put_declaring(&f, "g", 101).await;

    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{reply}");
    assert_eq!(reply["code"], "storage_quota_exceeded");
}

#[tokio::test]
async fn a_held_file_is_answered_unread() {
    let mut config = test_config();
    config.enforce_storage_quota = true;
    let f = setup_with(config).await;
    f.put("f", sealed_file(1, 40)).await;
    // Neither limit stands in the way of what is stored already
    f.update_account(
        "UPDATE users SET storage_quota_mb = 0, max_upload_size_mb = 1 WHERE id = ?",
    )
    .await;

    let (status, reply) = put_declaring(&f, "f", 2 * MB).await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(f.get("f").await.2.as_ref(), sealed_file(1, 40));
}

/// Over a real connection, which a server that answers early might close on a
/// client that is still sending, losing it the answer.
#[tokio::test]
async fn an_early_answer_reaches_a_client_that_is_still_sending() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let f = setup().await;
    f.put("f", sealed_file(1, 40)).await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let serving = std::future::IntoFuture::into_future(axum::serve(listener, f.app.clone()));
    let server = tokio::spawn(serving);

    // Far more than the sockets' buffers hold
    let len = 32 * MB;
    for (file, expected) in [("f", "200"), ("g", "413")] {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut reader, mut writer) = stream.into_split();
        let head = format!(
            "PUT {} HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer {}\r\n\
             content-length: {len}\r\n\r\n",
            uri(file, &f.vault),
            f.key,
        );
        let send = async {
            writer.write_all(head.as_bytes()).await?;
            for _ in 0..len / (64 * 1024) {
                writer.write_all(&[1u8; 64 * 1024]).await?;
            }
            Ok::<_, std::io::Error>(())
        };
        let receive = async {
            let mut start = [0u8; 12];
            reader.read_exact(&mut start).await.map(|_| start)
        };

        let (sent, received) = tokio::join!(send, receive);

        let received = received.expect("the answer was lost");
        assert_eq!(String::from_utf8_lossy(&received), format!("HTTP/1.1 {expected}"));
        assert!(sent.is_ok(), "the client was cut off: {sent:?}");
    }
    server.abort();
}

// What the transaction checks again

/// A body of 40 bytes that runs `sql`, with the account's id, between the first
/// half and the last: after the checks made before reading, and before the
/// transaction.
fn body_that_runs(f: &Fixture, sql: &'static str) -> Body {
    let (pool, user) = (f.db.pool.clone(), f.user.clone());
    let first = futures::stream::iter([Ok::<_, sqlx::Error>(Bytes::from_static(&[1; 20]))]);
    let last = futures::stream::once(async move {
        sqlx::query(sql).bind(user).execute(&pool).await?;
        Ok(Bytes::from_static(&[1; 20]))
    });
    Body::from_stream(first.chain(last))
}

#[tokio::test]
async fn a_vault_that_changes_during_the_upload_takes_nothing() {
    let f = setup().await;
    let body = body_that_runs(&f, "UPDATE vaults SET generation = 2 WHERE user_id = ?");

    let (status, reply) = f.put("f", body).await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "vault_changed");
    assert_eq!(f.stored_files().await, 0);
    assert_eq!(f.unused().await, []);
    assert_eq!(f.storage_used().await, 0);
}

#[tokio::test]
async fn a_file_that_arrives_during_its_own_upload_is_held() {
    let mut config = test_config();
    config.enforce_storage_quota = true;
    let f = setup_with(config).await;
    let body = body_that_runs(
        &f,
        "INSERT INTO blobs (user_id, generation, id, data, received_at)
         VALUES (?1, 1, 'f', x'02', '2026-01-01T00:00:00+00:00');",
    );
    sqlx::query(
        "INSERT INTO unused_blobs (user_id, generation, blob_id, since)
         VALUES (?, 1, 'f', '2026-01-01T00:00:00+00:00')",
    )
    .bind(&f.user)
    .execute(&f.db.pool)
    .await
    .unwrap();

    let (status, reply) = f.put("f", body).await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(f.get("f").await.2.as_ref(), [2]);
    assert!(f.unused().await[0].2.as_str() > "2026-01-02", "it may be removed at any time");
    assert_eq!(f.storage_used().await, 0);
}

// Whose file, and of which vault

#[tokio::test]
async fn only_the_current_vault_is_opened() {
    let f = setup().await;
    f.put("f", sealed_file(1, 40)).await;
    f.update_account("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?").await;
    let (generation, key_id) = f.vault.clone();

    for vault in [(generation + 1, key_id), (generation, new_key_id())] {
        for (method, path, data) in [
            ("GET", "f", vec![]),
            ("PUT", "g", sealed_file(2, 40)),
            // The vault is looked at first, so the body isn't read at all
            ("PUT", "g", sealed_file(2, MB + 1)),
        ] {
            let (status, _, body) =
                send(&f.app, method, &uri(path, &vault), &f.key, data.into()).await;

            assert_eq!(status, StatusCode::CONFLICT, "{method} {vault:?}");
            assert_eq!(as_json(&body)["code"], "vault_changed");
        }
    }
    assert_eq!(f.stored_files().await, 1);
}

#[tokio::test]
async fn a_file_that_isnt_the_vaults_is_not_found() {
    let f = setup().await;
    let (_, _, other_key) = account(&f.db).await;
    let other_vault = ready_vault(&f.app, &other_key).await;
    f.put("mine", sealed_file(1, 40)).await;
    // One in a copy being prepared
    sqlx::query(
        "INSERT INTO blobs (user_id, generation, id, data, received_at)
         VALUES (?, 2, 'next', x'02', '2026-01-01T00:00:00Z')",
    )
    .bind(&f.user)
    .execute(&f.db.pool)
    .await
    .unwrap();

    let unknown = f.get("unknown").await;
    let next = f.get("next").await;
    let others =
        send(&f.app, "GET", &uri("mine", &other_vault), &other_key, Body::empty()).await;

    for (status, _, body) in [&unknown, &next, &others] {
        assert_eq!(*status, StatusCode::NOT_FOUND);
        assert_eq!(body, &unknown.2);
    }

    // The same id is the other account's to use, and neither sees the other's
    let (status, _, _) = send(
        &f.app,
        "PUT",
        &uri("mine", &other_vault),
        &other_key,
        sealed_file(2, 40).into(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(f.get("mine").await.2.as_ref(), sealed_file(1, 40));
}

#[tokio::test]
async fn of_two_files_sent_at_once_under_one_id_the_first_stays() {
    let f = setup().await;
    let (_, second_key) = create_device(&f.db.pool, &f.user).await;
    let address = uri("f", &f.vault);
    let (one, two) = (sealed_file(1, MB), sealed_file(2, MB));

    let (first, second) = race(
        &f.db.pool,
        send(&f.app, "PUT", &address, &f.key, one.clone().into()),
        send(&f.app, "PUT", &address, &second_key, two.clone().into()),
    )
    .await;

    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    let winner = if first.0 == StatusCode::CREATED { one } else { two };
    assert_eq!(f.get("f").await.2.as_ref(), winner);
    assert_eq!(f.storage_used().await, MB as i64);
}

// A file that arrives after its item

#[tokio::test]
async fn a_late_file_tells_the_other_devices() {
    let f = setup().await;
    let [one, two, other, deleted] = [new_id(), new_id(), new_id(), new_id()];
    let search_id = new_id();
    let search = naming(sealed("search", &search_id, "r1", &[]), &["f"]);
    f.push([
        note_naming(&one, "r1", &[], &["f", "g"]),
        note_naming(&other, "r1", &[], &["g"]),
        note_naming(&two, "r1", &[], &["f"]),
        version_naming(&one, "v", &["f"]),
        search,
        note_naming(&deleted, "r1", &[], &["f"]),
    ])
    .await;
    f.push([gone(&deleted, "d1", &["r1"])]).await;
    let cursor = f.pull("").await["nextCursor"].as_str().unwrap().to_string();
    let mut events = f.state.sync_broadcast.subscribe();

    assert_eq!(f.put("f", sealed_file(1, 40)).await.0, StatusCode::CREATED);

    // Every live item that names it, in the order they were in, and nothing else
    let pulled = f.pull(&cursor).await;
    let ids: Vec<&str> =
        pulled["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [one.as_str(), two.as_str(), search_id.as_str(), "v"]);
    let event = events.try_recv().expect("the other devices weren't told");
    assert_eq!((event.user_id, event.source_client_id), (f.user.clone(), f.device.clone()));

    // A number of its own for each, so that a page can end between them
    let cursor = pulled["nextCursor"].as_str().unwrap().to_string();
    let first = pull_sealed(&f.app, &f.key, &f.vault, "", Some(1)).await;
    assert!(first["hasMore"].as_bool().unwrap());
    let (seqs, distinct, last): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(seq), COUNT(DISTINCT seq),
                (SELECT last_seq FROM sync_state WHERE user_id = ?1) - MAX(seq)
         FROM items WHERE user_id = ?1",
    )
    .bind(&f.user)
    .fetch_one(&f.db.pool)
    .await
    .unwrap();
    assert_eq!(seqs, distinct);
    assert_eq!(last, 0, "the next write would repeat a number");

    // Held by now, so nothing is new
    assert_eq!(f.put("f", sealed_file(1, 40)).await.0, StatusCode::OK);
    assert_eq!(f.pull(&cursor).await["items"], json!([]));
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn a_late_file_named_only_by_a_version_is_noticed() {
    let f = setup().await;
    let id = new_id();
    f.push([sealed("note", &id, "r1", &[]), version_naming(&id, "v", &["f"])]).await;
    let cursor = f.pull("").await["nextCursor"].as_str().unwrap().to_string();
    let mut events = f.state.sync_broadcast.subscribe();

    assert_eq!(f.put("f", sealed_file(1, 40)).await.0, StatusCode::CREATED);

    let pulled = f.pull(&cursor).await;
    assert_eq!(pulled["items"].as_array().unwrap().len(), 1);
    assert_eq!(pulled["items"][0]["id"], "v");
    assert!(events.try_recv().is_ok());
}

#[tokio::test]
async fn a_file_no_item_names_tells_nobody() {
    let f = setup().await;
    f.push([sealed("note", &new_id(), "r1", &[])]).await;
    let cursor = f.pull("").await["nextCursor"].as_str().unwrap().to_string();
    let mut events = f.state.sync_broadcast.subscribe();

    f.put("f", sealed_file(1, 40)).await;

    assert_eq!(f.pull(&cursor).await["items"], json!([]));
    assert!(events.try_recv().is_err());
}

// Which files nothing names

#[tokio::test]
async fn a_file_is_marked_unused_only_while_nothing_names_it() {
    let f = setup().await;
    let id = new_id();

    // Arriving before its item, and after it
    f.put("before", sealed_file(1, 40)).await;
    f.put("never", sealed_file(1, 40)).await;
    assert_eq!(f.unused_ids().await, ["before", "never"]);
    f.age_unused().await;
    f.push([note_naming(&id, "r1", &[], &["before", "after"])]).await;
    f.put("after", sealed_file(1, 40)).await;

    assert_eq!(f.unused_ids().await, ["never"]);
    assert_eq!(f.unused().await[0].2, "2026-01-01T00:00:00+00:00", "its time started again");
    f.assert_marks_match_a_refresh().await;
}

#[tokio::test]
async fn replacing_and_deleting_items_marks_what_they_named() {
    let f = setup().await;
    let (id, other) = (new_id(), new_id());
    for file in ["dropped", "kept", "shared", "of-version", "never"] {
        f.put(file, sealed_file(1, 40)).await;
    }
    f.age_unused().await;
    let never = f.unused().await.into_iter().find(|(_, id, _)| id == "never").unwrap();
    f.push([
        note_naming(&id, "r1", &[], &["dropped", "kept", "shared", "never-arrived"]),
        note_naming(&other, "r1", &[], &["shared"]),
        version_naming(&id, "v", &["of-version", "kept"]),
    ])
    .await;
    assert_eq!(f.unused().await, std::slice::from_ref(&never));

    f.push([note_naming(&id, "r2", &["r1"], &["kept"])]).await;
    // `shared` has another note, and `never` keeps its time
    assert_eq!(f.unused_ids().await, ["dropped", "never"]);
    assert_eq!(f.unused().await[1], never);
    assert!(f.unused().await[0].2 > never.2, "it has only now gone unnamed");
    f.assert_marks_match_a_refresh().await;

    // Its versions go with it, whatever the deletion says it names
    let mut deletion = gone(&id, "d1", &["r2"]);
    deletion["blobs"] = json!(["kept"]);
    f.push([deletion]).await;
    assert_eq!(f.unused_ids().await, ["dropped", "kept", "never", "of-version"]);
    f.assert_marks_match_a_refresh().await;

    f.push([gone(&other, "d1", &["r1"])]).await;
    assert_eq!(f.unused_ids().await, ["dropped", "kept", "never", "of-version", "shared"]);
    f.assert_marks_match_a_refresh().await;
}

#[tokio::test]
async fn uploading_an_unused_file_again_starts_its_time_again() {
    let f = setup().await;
    f.put("f", sealed_file(1, 40)).await;
    f.put("g", sealed_file(1, 40)).await;
    f.age_unused().await;
    let used = f.storage_used().await;

    assert_eq!(f.put("f", sealed_file(2, 40)).await.0, StatusCode::OK);

    let marks = f.unused().await;
    assert!(marks[0].2.as_str() > "2026-01-02", "a retry could lose the file");
    assert_eq!(marks[1].2, "2026-01-01T00:00:00+00:00");
    assert_eq!(f.get("f").await.2.as_ref(), sealed_file(1, 40));
    assert_eq!(f.storage_used().await, used);

    // A named file gains no mark by it
    f.push([note_naming(&new_id(), "r1", &[], &["f"])]).await;
    assert_eq!(f.put("f", sealed_file(1, 40)).await.0, StatusCode::OK);
    assert_eq!(f.unused_ids().await, ["g"]);
}

/// The marks of every account and generation: (user id, generation, file id).
async fn all_marks(f: &Fixture) -> Vec<(String, i64, String)> {
    let mut marks: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT user_id, generation, blob_id FROM unused_blobs")
            .fetch_all(&f.db.pool)
            .await
            .unwrap();
    marks.sort();
    marks
}

/// Held by the account in its own vault, by it again in a copy being prepared, and
/// by another account: the other account's id and key.
async fn the_same_file_thrice(f: &Fixture) -> (String, String, (i64, String)) {
    let (other, _, other_key) = account(&f.db).await;
    let other_vault = ready_vault(&f.app, &other_key).await;
    let mut conn = f.db.pool.acquire().await.unwrap();
    for (user, generation) in [(&f.user, 1), (&f.user, 2), (&other, 1)] {
        let now = "2026-01-01T00:00:00+00:00";
        BlobRepository::put(&mut conn, user, generation, "f", &[2; 40], now).await.unwrap();
    }
    (other, other_key, other_vault)
}

#[tokio::test]
async fn naming_a_file_unmarks_only_that_vaults() {
    let f = setup().await;
    let (other, _, _) = the_same_file_thrice(&f).await;

    f.push([note_naming(&new_id(), "r1", &[], &["f"])]).await;

    let mut expected = vec![(f.user.clone(), 2, "f".to_string()), (other, 1, "f".to_string())];
    expected.sort();
    assert_eq!(all_marks(&f).await, expected);
}

#[tokio::test]
async fn a_refresh_removes_only_that_vaults_wrong_marks() {
    let f = setup().await;
    let (other, other_key, other_vault) = the_same_file_thrice(&f).await;
    // Named in all three, with every mark left behind: all of them wrong
    let marks = all_marks(&f).await;
    let naming = note_naming(&new_id(), "r1", &[], &["f"]);
    push_sealed(&f.app, &other_key, &other_vault, [naming.clone()]).await;
    f.push([naming]).await;
    sqlx::query(
        "INSERT INTO item_blobs (user_id, generation, kind, item_id, blob_id)
         VALUES (?, 2, 'note', 'n', 'f')",
    )
    .bind(&f.user)
    .execute(&f.db.pool)
    .await
    .unwrap();
    for (user, generation, id) in &marks {
        sqlx::query(
            "INSERT OR IGNORE INTO unused_blobs (user_id, generation, blob_id, since)
             VALUES (?, ?, ?, '2026-01-01T00:00:00+00:00')",
        )
        .bind(user)
        .bind(generation)
        .bind(id)
        .execute(&f.db.pool)
        .await
        .unwrap();
    }

    let mut conn = f.db.pool.acquire().await.unwrap();
    BlobRepository::refresh_references(&mut conn, &f.user, 1).await.unwrap();
    drop(conn);

    let mut expected = vec![(f.user.clone(), 2, "f".to_string()), (other, 1, "f".to_string())];
    expected.sort();
    assert_eq!(all_marks(&f).await, expected);
}

#[tokio::test]
async fn restoring_a_deleted_note_unmarks_its_files() {
    let f = setup().await;
    let id = new_id();
    f.put("f", sealed_file(1, 40)).await;
    f.push([note_naming(&id, "r1", &[], &["f"])]).await;
    f.push([gone(&id, "d1", &["r1"])]).await;
    assert_eq!(f.unused_ids().await, ["f"]);

    f.push([note_naming(&id, "r2", &["d1", "r1"], &["f"])]).await;

    assert_eq!(f.unused_ids().await, Vec::<String>::new());
    f.assert_marks_match_a_refresh().await;
}

#[tokio::test]
async fn marks_are_each_vaults_own() {
    let f = setup().await;
    // Named now, but held in a copy being prepared, which has no items yet
    f.push([note_naming(&new_id(), "r1", &[], &["f"])]).await;
    let mut conn = f.db.pool.acquire().await.unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    assert!(BlobRepository::put(&mut conn, &f.user, 2, "f", &[2; 40], &now).await.unwrap());
    assert!(!BlobRepository::put(&mut conn, &f.user, 2, "f", &[3; 40], &now).await.unwrap());
    drop(conn);
    f.put("f", sealed_file(1, 40)).await;

    assert_eq!(f.unused().await, [(2, "f".to_string(), now)]);
}
