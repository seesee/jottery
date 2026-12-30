//! Shared harness: a file-backed database opened the way `main` opens it, and
//! the real router from `build_app`.
#![allow(dead_code)]

use axum::{
    body::Body,
    http::{header::HeaderMap, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use jottery_server::{
    api,
    app::build_app,
    config::Config,
    db::{init_pool, BlobRepository, ItemRepository, SessionRepository},
    models::{CreateSessionParams, SealedItem, Session},
    utils::{crypto::hash_sha256, password::hash_password_with_params},
    AppState,
};
use serde_json::Value;
use sqlx::SqlitePool;
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};
use tokio::sync::broadcast;
use tower::ServiceExt;
use uuid::Uuid;

/// A temporary database file, removed when dropped.
pub struct TestDb {
    pub pool: SqlitePool,
    path: PathBuf,
}

impl TestDb {
    /// What the database file holds, byte for byte.
    pub fn file(&self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap()
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", self.path.display(), suffix));
        }
    }
}

/// An empty database with no migrations applied.
pub async fn empty_db() -> TestDb {
    let path = std::env::temp_dir().join(format!("jottery-test-{}.db", Uuid::new_v4()));
    let pool = init_pool(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("open test database");
    TestDb { pool, path }
}

pub async fn migrated_db() -> TestDb {
    let db = empty_db().await;
    sqlx::migrate!("./migrations")
        .run(&db.pool)
        .await
        .expect("run migrations");
    db
}

/// How SQLite would carry out a statement, a line for each step.
pub async fn query_plan(pool: &SqlitePool, sql: &str) -> Vec<String> {
    sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {sql}"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.3)
    .collect()
}

pub fn test_config() -> Config {
    Config {
        database_url: String::new(),
        port: 0,
        max_payload_size: 104_857_600,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        // Cheap hashing: these tests aren't about Argon2 cost.
        argon2_m_cost: 1024,
        argon2_t_cost: 1,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 50,
        default_inbox_max_items: 100,
        default_inbox_max_size_mb: 10,
        password_complexity: "none".to_string(),
        enable_hsts: false,
        rate_limit: Default::default(),
        max_device_name_length: 255,
        max_inbox_content_size: 1_048_576,
        max_note_content_size: 10_485_760,
        max_tag_length: 100,
        max_tags_per_note: 50,
        enforce_storage_quota: false,
        sse_recheck_secs: 60,
        admin_dist_dir: jottery_server::config::default_admin_dist_dir(),
        refuse_old_format: false,
        sealed_sync: true,
    }
}

/// What the handlers share, for a test that calls one itself or listens for events.
pub fn state_with(pool: &SqlitePool, config: Config) -> Arc<AppState> {
    let (sync_broadcast, _) = broadcast::channel(100);
    Arc::new(AppState {
        pool: pool.clone(),
        config,
        sync_broadcast,
        sse_tokens: api::sse::create_token_store(),
        login_throttle: Default::default(),
        shutdown: Default::default(),
    })
}

pub fn app_with(pool: &SqlitePool, config: Config) -> Router {
    build_app(state_with(pool, config))
}

pub fn app(pool: &SqlitePool) -> Router {
    app_with(pool, test_config())
}

/// Passwords are generated so that no credential is hard-coded in test code.
pub fn random_password() -> String {
    format!("Pw-{}", Uuid::new_v4())
}

pub async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, value) = call_full(app, method, uri, bearer, body, &[]).await;
    (status, value)
}

/// As `call`, also taking extra request headers and returning response headers.
pub async fn call_full(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = body
        .map(|v| Body::from(v.to_string()))
        .unwrap_or_else(Body::empty);

    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, response_headers, value)
}

/// Insert an approved, active user directly. Returns its id.
pub async fn create_user(pool: &SqlitePool, email: &str, password: &str) -> String {
    let id = Uuid::new_v4().to_string();
    let hash = hash_password_with_params(password, 1024, 1, 1).unwrap();
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, approved, is_active, created_at)
         VALUES (?, ?, ?, 1, 1, ?)",
    )
    .bind(&id)
    .bind(email)
    .bind(hash)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Insert an active device directly. Returns (device id, API key).
pub async fn create_device(pool: &SqlitePool, user_id: &str) -> (String, String) {
    let id = Uuid::new_v4().to_string();
    let api_key = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO clients (id, user_id, api_key, device_name, device_type, created_at, last_seen_at, is_active)
         VALUES (?, ?, ?, 'test device', 'web', ?, ?, 1)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(hash_sha256(&api_key))
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .unwrap();
    (id, api_key)
}

/// A note as a client pushes it.
pub fn note(id: &str, content: &str, modified_at: &str) -> Value {
    serde_json::json!({
        "id": id,
        "createdAt": "2024-01-01T00:00:00Z",
        "modifiedAt": modified_at,
        "content": content,
        "tags": [],
        "attachments": [],
        "pinned": false,
        "archived": false,
        "archivedAt": null,
        "locked": false,
        "lockedAt": null,
        "deleted": false,
        "deletedAt": null,
        "version": 1,
        "wordWrap": null,
        "syntaxLanguage": null,
        "showPreview": null,
        "color": null,
        "contentHash": null,
        "parentHash": null,
        "hashChain": null,
    })
}

pub fn note_with_attachments(id: &str, content: &str, modified_at: &str, attachments: &[&str]) -> Value {
    let mut value = note(id, content, modified_at);
    value["attachments"] = attachments.iter().map(|a| attachment_ref(a)).collect();
    value
}

pub fn attachment_ref(id: &str) -> Value {
    serde_json::json!({
        "id": id,
        "filename": "encrypted-name",
        "mimeType": "application/octet-stream",
        "size": 4,
        "data": id,
    })
}

/// A base64 blob for a push's `attachments` array.
pub fn blob(id: &str, bytes: &[u8]) -> Value {
    use base64::Engine;
    serde_json::json!({
        "id": id,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

pub fn version(note_id: &str, version: i64, content: &str) -> Value {
    serde_json::json!({
        "versionKey": format!("{note_id}:{version}"),
        "noteId": note_id,
        "version": version,
        "createdAt": "2024-01-01T00:00:00Z",
        "syncedAt": "2024-01-01T00:00:00Z",
        "content": content,
        "tags": [],
        "attachments": [],
        "syntaxLanguage": null,
        "wordWrap": null,
        "showPreview": null,
        "color": null,
        "reason": "sync",
        "contentHash": format!("hash-{content}"),
        "parentHash": null,
    })
}

pub fn saved_search(id: &str, name: &str, modified_at: &str) -> Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "query": "#tag",
        "order": 0,
        "createdAt": "2024-01-01T00:00:00Z",
        "modifiedAt": modified_at,
        "deleted": false,
        "deletedAt": null,
        "version": 1,
    })
}

/// Push, asserting the request succeeded. Fields default to empty.
pub async fn push(app: &Router, api_key: &str, fields: Value) -> Value {
    let mut body = serde_json::json!({ "notes": [], "attachments": [], "versions": [] });
    for (key, value) in fields.as_object().expect("push fields must be an object") {
        body[key] = value.clone();
    }
    let (status, response) = call(app, "POST", "/api/v1/sync/push", Some(api_key), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "push failed: {response}");
    response
}

/// Pull, asserting the request succeeded.
pub async fn pull(app: &Router, api_key: &str, fields: Value) -> Value {
    let mut body = serde_json::json!({ "knownNoteIds": [], "knownAttachmentIds": [] });
    for (key, value) in fields.as_object().expect("pull fields must be an object") {
        body[key] = value.clone();
    }
    let (status, response) = call(app, "POST", "/api/v1/sync/pull", Some(api_key), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "pull failed: {response}");
    response
}

/// A full pull with no cursor or timestamp.
pub async fn pull_all(app: &Router, api_key: &str) -> Value {
    pull(app, api_key, serde_json::json!({ "limit": 1000 })).await
}

/// The ids in a response array, sorted.
pub fn ids(items: &Value) -> Vec<String> {
    let mut ids: Vec<String> = items
        .as_array()
        .expect("expected an array")
        .iter()
        .map(|item| item["id"].as_str().expect("item has an id").to_string())
        .collect();
    ids.sort();
    ids
}

/// A fresh id, so tests can't collide.
pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

/// As `call`, arriving from a TCP peer as the real listener would report it.
pub async fn call_from(
    app: &Router,
    peer: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let address: std::net::SocketAddr = format!("{peer}:40000").parse().unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request
        .body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty))
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(address));

    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, response_headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A key id of the form a client derives: 16 bytes, base64url without padding.
pub fn new_key_id() -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes())
}

/// Give an empty account its first key. Returns the generation and key id.
pub async fn ready_vault(app: &Router, api_key: &str) -> (i64, String) {
    let key_id = new_key_id();
    let body = serde_json::json!({
        "generation": 1,
        "keyId": key_id,
        "wrappedKey": "wrapped",
        "replace": false,
    });
    let (status, response) = call(app, "PUT", "/api/v2/vault/key", Some(api_key), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "no first key: {response}");
    (1, key_id)
}

/// A revision of the form a client derives, 22 characters of base64url, from a
/// short name that a test can be read by.
pub fn rev(name: &str) -> String {
    assert!(name.len() <= 22, "too long for a revision: {name}");
    format!("{name:-<22}")
}

/// A sealed item as a client pushes it, its revisions given by their short names
/// (see `rev`). The server can't read `data`, so it is
/// made of the kind, id and revision, which lets a test see whose came back.
pub fn sealed(kind: &str, id: &str, rev: &str, ancestors: &[&str]) -> Value {
    let body = format!("{kind} {id} {rev}");
    sealed_with_data(kind, id, rev, ancestors, format!("\u{2}{body:<28}").as_bytes())
}

/// As `sealed`, with these bytes as its `data`.
pub fn sealed_with_data(kind: &str, id: &str, rev: &str, ancestors: &[&str], data: &[u8]) -> Value {
    use base64::Engine;
    let ancestors: Vec<String> = ancestors.iter().map(|name| self::rev(name)).collect();
    serde_json::json!({
        "kind": kind,
        "id": id,
        "noteId": null,
        "rev": self::rev(rev),
        "ancestors": ancestors,
        "blobs": [],
        "gone": false,
        "data": base64::engine::general_purpose::STANDARD.encode(data),
    })
}

/// Push sealed items to the vault that `ready_vault` returned, whatever the reply.
pub async fn try_push_sealed(
    app: &Router,
    api_key: &str,
    (generation, key_id): &(i64, String),
    items: impl Into<Vec<Value>>,
) -> (StatusCode, Value) {
    let items: Vec<Value> = items.into();
    let body = serde_json::json!({ "generation": generation, "keyId": key_id, "items": items });
    call(app, "POST", "/api/v2/sync/push", Some(api_key), Some(body)).await
}

/// Push sealed items, asserting the request succeeded.
pub async fn push_sealed(
    app: &Router,
    api_key: &str,
    vault: &(i64, String),
    items: impl Into<Vec<Value>>,
) -> Value {
    let (status, response) = try_push_sealed(app, api_key, vault, items).await;
    assert_eq!(status, StatusCode::OK, "sealed push failed: {response}");
    response
}

/// Pull sealed items after `cursor`, asserting the request succeeded. An empty
/// cursor starts from the beginning.
pub async fn pull_sealed(
    app: &Router,
    api_key: &str,
    (generation, key_id): &(i64, String),
    cursor: &str,
    limit: Option<i64>,
) -> Value {
    let mut body =
        serde_json::json!({ "generation": generation, "keyId": key_id, "cursor": cursor });
    if let Some(limit) = limit {
        body["limit"] = limit.into();
    }
    let (status, response) =
        call(app, "POST", "/api/v2/sync/pull", Some(api_key), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "sealed pull failed: {response}");
    response
}

/// Run two requests at once, so that each can get between the other's steps.
///
/// A pool opens a connection only when it first needs one, so without two ready
/// beforehand the second request is still opening its own while the first
/// finishes, and a test of a race passes whether or not there is a lock.
pub async fn race<A, B>(pool: &SqlitePool, first: A, second: B) -> (A::Output, B::Output)
where
    A: std::future::Future,
    B: std::future::Future,
{
    let held = (pool.acquire().await.unwrap(), pool.acquire().await.unwrap());
    drop(held);
    // A dropped connection goes back to the pool in a task of its own
    while pool.num_idle() < 2 {
        tokio::task::yield_now().await;
    }
    tokio::join!(first, second)
}

/// Every `(method, path)` the router in `app.rs` serves under `/api/`, read from
/// its source: each `.route("path", get(..).delete(..))` call, however it wraps.
pub fn routes_in_router(source: &str) -> BTreeSet<(String, String)> {
    let mut routes = BTreeSet::new();
    for (start, _) in source.match_indices(".route(") {
        // The call's own text, up to its closing parenthesis
        let call = &source[start + ".route(".len()..];
        let mut depth = 1;
        let end = call
            .char_indices()
            .find(|&(_, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .map(|(index, _)| index)
            .expect("unbalanced .route(");
        let call = &call[..end];

        let Some(path) = call.split('"').nth(1).filter(|path| path.starts_with("/api/")) else {
            continue;
        };
        for method in ["get", "post", "put", "patch", "delete"] {
            let token = format!("{method}(");
            let found = call.match_indices(&token).any(|(index, _)| {
                // A routing function, not the end of a longer name
                index == 0 || !call[..index].ends_with(|c: char| c.is_alphanumeric() || c == '_')
            });
            if found {
                routes.insert((method.to_uppercase(), path.to_string()));
            }
        }
    }
    routes
}

/// An account with one device: (user id, device id, API key).
pub async fn account(pool: &SqlitePool) -> (String, String, String) {
    let user = create_user(pool, &format!("{}@example.com", new_id()), &random_password()).await;
    let (device, key) = create_device(pool, &user).await;
    (user, device, key)
}

/// A session of an account that has just signed in, and its token.
pub async fn sign_in(pool: &SqlitePool, user_id: &str) -> (Session, String) {
    let token = new_id();
    let params = CreateSessionParams {
        user_id: user_id.to_string(),
        token: token.clone(),
        expires_at: "2999-01-01T00:00:00+00:00".to_string(),
        user_agent: None,
        ip_address: None,
    };
    (SessionRepository::create(pool, params).await.unwrap(), token)
}

/// Where the old format keeps an account's data, each as a table with a `user_id`.
pub const OLD_TABLES: [&str; 8] = [
    "notes",
    "note_versions",
    "note_attachments",
    "attachments_meta",
    "(SELECT m.user_id FROM attachments_data d JOIN attachments_meta m ON m.id = d.id)",
    "saved_searches",
    "note_deletions",
    "wrapped_keys",
];

/// The old rows that `fill_old_format` makes, by `OLD_TABLES`.
pub const OLD_COPY: [i64; 8] = [1, 1, 1, 1, 1, 1, 1, 1];

/// Give an account one of everything the old format has: the note `n` with a version
/// and the file `f`, a saved search, a deletion and a wrapped key.
pub async fn fill_old_format(app: &Router, api_key: &str) {
    let time = "2024-01-01T00:00:00Z";
    let mut with_file = note_with_attachments("n", "old", time, &["f"]);
    with_file["contentHash"] = serde_json::json!("hash-old");
    let fields = serde_json::json!({
        "notes": [with_file, note("deleted", "old", time)],
        "versions": [version("n", 1, "old")],
        "attachments": [blob("f", b"file")],
        "savedSearches": [saved_search("s", "old", time)],
    });
    push(app, api_key, fields).await;
    let deletion = serde_json::json!({ "id": "deleted", "deletedAt": "2024-02-01T00:00:00Z" });
    push(app, api_key, serde_json::json!({ "deletions": [deletion] })).await;
    let key = serde_json::json!({ "blob": "old wrapped", "kdfVersion": 1, "kdfIterations": 600_000 });
    let (status, reply) =
        call(app, "PUT", "/api/v1/auth/wrapped-key", Some(api_key), Some(key)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

/// How many rows an account has in each of `OLD_TABLES`.
pub async fn old_rows(pool: &SqlitePool, user_id: &str) -> [i64; 8] {
    let mut counts = [0; 8];
    for (count, table) in counts.iter_mut().zip(OLD_TABLES) {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ?");
        *count = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .fetch_one(pool)
            .await
            .unwrap();
    }
    counts
}

/// How many items, links, files and marks of unused files an account has at a
/// generation.
pub async fn sealed_rows(pool: &SqlitePool, user_id: &str, generation: i64) -> [i64; 4] {
    let mut counts = [0; 4];
    for (count, table) in
        counts.iter_mut().zip(["items", "item_blobs", "blobs", "unused_blobs"])
    {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ? AND generation = ?");
        *count = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .bind(generation)
            .fetch_one(pool)
            .await
            .unwrap();
    }
    counts
}

/// Put sealed items and files at a generation, whatever the account's own is: as a
/// move or an unfinished deletion has them there.
pub async fn put_sealed(
    pool: &SqlitePool,
    user_id: &str,
    generation: i64,
    items: impl IntoIterator<Item = Value>,
    files: &[&str],
) {
    let now = chrono::Utc::now().to_rfc3339();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    for item in items {
        let item: SealedItem = serde_json::from_value(item).unwrap();
        ItemRepository::put(&mut tx, user_id, generation, &item, &now).await.unwrap();
    }
    for file in files {
        BlobRepository::put(&mut tx, user_id, generation, file, &[1; 40], &now).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// A sealed item that names these files.
pub fn naming(mut item: Value, files: &[&str]) -> Value {
    item["blobs"] = serde_json::json!(files);
    item
}

/// Everything that one pull returned, in either format, as a commit names what it
/// leaves behind.
pub fn all_in(page: &Value) -> Value {
    let list = |field: &str| page[field].as_array().cloned().unwrap_or_default();
    let named = |kind: &str, field: &str, id: &str| -> Vec<Value> {
        list(field).iter().map(|row| serde_json::json!({ "kind": kind, "id": row[id] })).collect()
    };
    let mut items: Vec<Value> = list("items")
        .iter()
        .map(|item| serde_json::json!({ "kind": item["kind"], "id": item["id"] }))
        .collect();
    items.extend(named("note", "notes", "id"));
    items.extend(named("note", "deletions", "id"));
    items.extend(named("version", "versions", "versionKey"));
    items.extend(named("search", "savedSearches", "id"));

    let mut blobs: Vec<Value> = Vec::new();
    for item in list("items") {
        blobs.extend(item["blobs"].as_array().unwrap().iter().cloned());
    }
    for note in list("notes") {
        blobs.extend(note["attachments"].as_array().unwrap().iter().map(|file| file["id"].clone()));
    }
    serde_json::json!({ "items": items, "blobs": blobs })
}

/// Move an account to a new key as far as it goes without the switch: a copy of one
/// note with one file, which leaves the rest behind. Returns the body of the commit.
pub async fn prepare_move(app: &Router, api_key: &str) -> Value {
    let next = "/api/v2/vault/next";
    let (status, started) =
        call(app, "POST", next, Some(api_key), Some(serde_json::json!({}))).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let move_id = started["moveId"].as_str().unwrap();

    let items = [naming(sealed("note", "n", "new", &[]), &["f"])];
    let body = serde_json::json!({ "moveId": move_id, "items": items });
    let (status, reply) =
        call(app, "PUT", &format!("{next}/items"), Some(api_key), Some(body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let file = Request::builder()
        .method("PUT")
        .uri(format!("{next}/blobs/f?moveId={move_id}"))
        .header("authorization", format!("Bearer {api_key}"))
        .body(Body::from(vec![1; 40]))
        .unwrap();
    assert_eq!(app.clone().oneshot(file).await.unwrap().status(), StatusCode::CREATED);

    let (_, vault) = call(app, "GET", "/api/v2/vault", Some(api_key), None).await;
    let (key_updated_at, page) = if vault["state"] == "ready" {
        let named =
            (vault["generation"].as_i64().unwrap(), vault["keyId"].as_str().unwrap().to_string());
        let page = pull_sealed(app, api_key, &named, "", Some(500)).await;
        (vault["keyUpdatedAt"].clone(), page)
    } else {
        let page = pull(app, api_key, serde_json::json!({ "cursor": "", "limit": 500 })).await;
        let (_, key) = call(app, "GET", "/api/v1/auth/wrapped-key", Some(api_key), None).await;
        (key["updatedAt"].clone(), page)
    };
    serde_json::json!({
        "moveId": move_id,
        "keyId": new_key_id(),
        "wrappedKey": "wrapped anew",
        "keyUpdatedAt": key_updated_at,
        "items": 1,
        "blobs": 1,
        "readUpTo": page["nextCursor"],
        "leftBehind": all_in(&page),
    })
}

pub async fn commit_move(app: &Router, api_key: &str, body: &Value) -> (StatusCode, Value) {
    call(app, "POST", "/api/v2/vault/next/commit", Some(api_key), Some(body.clone())).await
}

/// Move an account to a new key, or from the old format. Returns its new vault.
pub async fn moved(app: &Router, api_key: &str) -> (i64, String) {
    let body = prepare_move(app, api_key).await;
    let (status, reply) = commit_move(app, api_key, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    (reply["generation"].as_i64().unwrap(), body["keyId"].as_str().unwrap().to_string())
}
