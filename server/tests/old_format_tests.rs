// The old sync format and an account that has moved to a sealed vault. An old client
// must be told to update, and nothing it sends may be stored where nobody looks.

mod common;

use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    Extension, Json, Router,
};
use common::*;
use futures::StreamExt;
use http_body_util::BodyExt;
use jottery_server::{
    api::{self, extractors::AuthClient, middleware::ClientInfo},
    app::build_app,
    config::Config,
    error::{AppError, AppResult},
    models::Session,
    AppState,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
};
use tower::ServiceExt;

const MESSAGE: &str = "Your notes need a newer version of Jottery. Update it to keep syncing.";
const FORMAT_2: &[(&str, &str)] = &[("Jottery-Format", "2")];

/// The old routes that are closed to an account that has moved, with a request that
/// each accepts from one that hasn't.
fn closed() -> Vec<(&'static str, &'static str, Option<Value>)> {
    let key = json!({ "blob": "from an old client", "kdfVersion": 1, "kdfIterations": 600_000 });
    vec![
        ("POST", "/api/v1/sync/push", Some(push_body())),
        ("POST", "/api/v1/sync/pull", Some(json!({ "knownNoteIds": [], "knownAttachmentIds": [] }))),
        ("GET", "/api/v1/sync/attachments/{id}", None),
        ("DELETE", "/api/v1/sync/notes/{id}", None),
        ("GET", "/api/v1/auth/wrapped-key", None),
        ("PUT", "/api/v1/auth/wrapped-key", Some(key.clone())),
        ("GET", "/api/v1/user/wrapped-key", None),
        ("PUT", "/api/v1/user/wrapped-key", Some(key)),
    ]
}

/// The closed routes that a new client may still read an old copy with.
const READS: [(&str, &str); 3] = [
    ("POST", "/api/v1/sync/pull"),
    ("GET", "/api/v1/sync/attachments/{id}"),
    ("GET", "/api/v1/auth/wrapped-key"),
];

/// Every other route of the first version of the API. They stay as they are for an
/// account that has moved, as they hold nothing in the old format.
const OPEN: &[(&str, &str)] = &[
    // Signing in and joining
    ("POST", "/api/v1/auth/login"),
    ("POST", "/api/v1/auth/register-user"),
    ("POST", "/api/v1/auth/register-device"),
    ("POST", "/api/v1/auth/clone-device"),
    ("POST", "/api/v1/user/login"),
    ("POST", "/api/v1/user/logout"),
    ("GET", "/api/v1/user/status"),
    ("POST", "/api/v1/user/status"),
    // The connection test: a device's name and two figures, which are the vault's
    ("GET", "/api/v1/sync/status"),
    // Live events say only that something has changed
    ("GET", "/api/v1/sync/events/token"),
    ("GET", "/api/v1/sync/events"),
    // The account and its devices
    ("GET", "/api/v1/user/account"),
    ("DELETE", "/api/v1/user/account"),
    ("GET", "/api/v1/user/devices"),
    ("DELETE", "/api/v1/user/devices/{id}"),
    ("DELETE", "/api/v1/sync/device"),
    // Deletes in either format
    ("DELETE", "/api/v1/user/notes"),
    // Refuses a wrapped key by itself, and has its own tests below
    ("POST", "/api/v1/user/change-password"),
    // The inbox isn't part of the vault
    ("POST", "/api/v1/user/inbox-token"),
    ("DELETE", "/api/v1/user/inbox-token"),
    ("GET", "/api/v1/user/inbox-token/status"),
    ("POST", "/api/v1/inbox"),
    ("GET", "/api/v1/inbox"),
    ("DELETE", "/api/v1/inbox"),
    ("DELETE", "/api/v1/inbox/{id}"),
    ("GET", "/api/v1/inbox/status"),
    // The dashboard, which reads counts and no notes
    ("GET", "/api/v1/admin/me"),
    ("POST", "/api/v1/admin/logout"),
    ("GET", "/api/v1/admin/users"),
    ("GET", "/api/v1/admin/users/{id}"),
    ("DELETE", "/api/v1/admin/users/{id}"),
    ("POST", "/api/v1/admin/users/{id}/approve"),
    ("POST", "/api/v1/admin/users/{id}/deactivate"),
    ("POST", "/api/v1/admin/users/{id}/activate"),
    ("POST", "/api/v1/admin/users/{id}/toggle-admin"),
    ("GET", "/api/v1/admin/users/{id}/devices"),
    ("PATCH", "/api/v1/admin/users/{id}/settings"),
    ("POST", "/api/v1/admin/users/{id}/reset-password"),
    ("DELETE", "/api/v1/admin/devices/{id}"),
    ("PATCH", "/api/v1/admin/devices/{id}"),
    ("GET", "/api/v1/admin/stats"),
    ("GET", "/api/v1/admin/audit"),
    ("POST", "/api/v1/admin/change-password"),
];

struct Fixture {
    db: TestDb,
    app: Router,
    state: Arc<AppState>,
}

/// One account's credentials.
struct Account {
    id: String,
    device: String,
    key: String,
    session: Session,
    token: String,
}

async fn setup(refuse_old_format: bool) -> Fixture {
    let db = migrated_db().await;
    let state = state_with(&db.pool, Config { refuse_old_format, ..test_config() });
    Fixture { app: build_app(state.clone()), db, state }
}

fn push_body() -> Value {
    json!({
        "notes": [note("late", "from an old client", "2024-01-01T00:00:00Z")],
        "attachments": [],
        "versions": [],
    })
}

fn assert_refused((status, reply): (StatusCode, Value), what: &str) {
    assert_eq!(status, StatusCode::UPGRADE_REQUIRED, "{what}: {reply}");
    assert_eq!(reply, json!({ "error": MESSAGE, "code": "update_required" }), "{what}");
}

fn assert_handler_refused<T>(result: AppResult<T>, what: &str) {
    match result {
        Err(AppError::Coded { status, code, message, extra: None }) => {
            let found = (status, code, message.as_str());
            assert_eq!(found, (StatusCode::UPGRADE_REQUIRED, "update_required", MESSAGE), "{what}");
        }
        Err(other) => panic!("{what}: {other}"),
        Ok(_) => panic!("{what}: accepted"),
    }
}

impl Fixture {
    async fn account(&self) -> Account {
        let (id, device, key) = account(&self.db.pool).await;
        let (session, token) = sign_in(&self.db.pool, &id).await;
        Account { id, device, key, session, token }
    }

    /// An account with one of everything in the old format. The server is asked with
    /// the old format allowed, as it was when this was stored.
    async fn legacy(&self) -> Account {
        let account = self.account().await;
        fill_old_format(&app(&self.db.pool), &account.key).await;
        account
    }

    /// One that has moved from there, and still has its old copy.
    async fn moved(&self) -> Account {
        let account = self.legacy().await;
        moved(&app(&self.db.pool), &account.key).await;
        account
    }

    async fn ask(
        &self,
        account: &Account,
        (method, path, body): (&str, &str, Option<Value>),
        headers: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let bearer =
            if path.starts_with("/api/v1/user/") { &account.token } else { &account.key };
        let uri = path.replace("{id}", if path.contains("attachments") { "f" } else { "n" });
        let (status, _, reply) =
            call_full(&self.app, method, &uri, Some(bearer), body, headers).await;
        (status, reply)
    }

    /// All that an old client could have changed.
    async fn old_state(&self, user: &str) -> (Vec<String>, [i64; 8], Option<String>, i64) {
        let pool = &self.db.pool;
        let notes = sqlx::query_scalar("SELECT id FROM notes WHERE user_id = ? ORDER BY id")
            .bind(user)
            .fetch_all(pool)
            .await
            .unwrap();
        let key = sqlx::query_scalar("SELECT wrapped_blob FROM wrapped_keys WHERE user_id = ?")
            .bind(user)
            .fetch_optional(pool)
            .await
            .unwrap();
        let used = sqlx::query_scalar("SELECT storage_used_bytes FROM users WHERE id = ?")
            .bind(user)
            .fetch_one(pool)
            .await
            .unwrap();
        (notes, old_rows(pool, user).await, key, used)
    }

    /// The account's password hash, and how many sessions it has.
    async fn sign_in_state(&self, user: &str) -> (String, i64) {
        sqlx::query_as(
            "SELECT password_hash, (SELECT COUNT(*) FROM sessions WHERE user_id = users.id)
             FROM users WHERE id = ?",
        )
        .bind(user)
        .fetch_one(&self.db.pool)
        .await
        .unwrap()
    }
}

// Which routes

#[test]
fn every_old_route_is_open_or_closed_on_purpose() {
    let in_router: BTreeSet<(String, String)> = routes_in_router(include_str!("../src/app.rs"))
        .into_iter()
        .filter(|(_, path)| path.starts_with("/api/v1/"))
        .collect();
    let owned = |method: &str, path: &str| (method.to_string(), path.to_string());
    let closed: BTreeSet<_> =
        closed().iter().map(|(method, path, _)| owned(method, path)).collect();
    let open: BTreeSet<_> = OPEN.iter().map(|(method, path)| owned(method, path)).collect();

    assert!(closed.is_disjoint(&open));
    let decided = &closed | &open;
    let undecided: Vec<_> = in_router.difference(&decided).collect();
    assert!(
        undecided.is_empty(),
        "do these read or write anything in the old format? If so, close them in app.rs, and \
         list them here: {undecided:?}"
    );
    let stale: Vec<_> = decided.difference(&in_router).collect();
    assert!(stale.is_empty(), "the router no longer has these: {stale:?}");
}

#[tokio::test]
async fn an_account_that_has_moved_is_told_to_update() {
    for refuse in [false, true] {
        let f = setup(refuse).await;
        let account = f.moved().await;
        let before = f.old_state(&account.id).await;
        assert_eq!(before.1, OLD_COPY);

        for route in closed() {
            let what = format!("{} {}, switch {refuse}", route.0, route.1);
            // The header is for reading an old copy that is still the account's
            for headers in [&[][..], FORMAT_2] {
                assert_refused(f.ask(&account, route.clone(), headers).await, &what);
            }
        }
        assert_eq!(f.old_state(&account.id).await, before);

        // One that has been emptied has moved too
        sqlx::query("UPDATE vaults SET state = 'empty', key_id = NULL WHERE user_id = ?")
            .bind(&account.id)
            .execute(&f.db.pool)
            .await
            .unwrap();
        for route in closed() {
            let what = format!("{} {}, emptied, switch {refuse}", route.0, route.1);
            assert_refused(f.ask(&account, route, FORMAT_2).await, &what);
        }
    }
}

#[tokio::test]
async fn nothing_changes_for_other_accounts_while_the_switch_is_off() {
    let f = setup(false).await;
    f.moved().await;

    for headers in [&[][..], FORMAT_2] {
        for route in closed() {
            let what = format!("{} {}", route.0, route.1);
            let (status, reply) = f.ask(&f.legacy().await, route.clone(), headers).await;
            assert!(status.is_success(), "legacy, {what}: {status} {reply}");

            let (status, reply) = f.ask(&f.account().await, route.clone(), headers).await;
            let has_nothing = route.0 == "GET";
            let expected = if has_nothing { status == 404 } else { status.is_success() };
            assert!(expected, "empty, {what}: {status} {reply}");
        }
    }
}

#[tokio::test]
async fn with_the_switch_on_only_a_new_client_reads_an_old_copy() {
    let f = setup(true).await;
    let legacy = f.legacy().await;
    let empty = f.account().await;
    let before = f.old_state(&legacy.id).await;

    for route in closed() {
        let what = format!("{} {}", route.0, route.1);
        assert_refused(f.ask(&legacy, route.clone(), &[]).await, &format!("legacy, {what}"));
        assert_refused(f.ask(&empty, route.clone(), &[]).await, &format!("empty, {what}"));
        assert_refused(f.ask(&empty, route.clone(), FORMAT_2).await, &format!("empty, 2, {what}"));

        let reply = f.ask(&legacy, route.clone(), FORMAT_2).await;
        if !READS.contains(&(route.0, route.1)) {
            assert_refused(reply, &format!("legacy, 2, {what}"));
            continue;
        }
        assert_eq!(reply.0, StatusCode::OK, "{what}: {}", reply.1);
        match route.1 {
            "/api/v1/sync/pull" => assert_eq!(ids(&reply.1["notes"]), ["n"]),
            "/api/v1/auth/wrapped-key" => assert_eq!(reply.1["blob"], "old wrapped"),
            _ => assert_eq!(reply.1["data"], blob("f", b"file")["data"]),
        }
    }
    assert_eq!(f.old_state(&legacy.id).await, before);
}

#[tokio::test]
async fn the_format_has_to_be_exactly_two() {
    let f = setup(true).await;
    let legacy = f.legacy().await;
    let route = || ("GET", "/api/v1/auth/wrapped-key", None);

    for headers in [
        &[("Jottery-Format", "")][..],
        &[("Jottery-Format", "1")],
        &[("Jottery-Format", "02")],
        &[("Jottery-Format", "2.0")],
        &[("Jottery-Format", "2, 2")],
        &[("Jottery-Format", "3")],
        &[("Jottery-Format", "2"), ("Jottery-Format", "1")],
        &[("X-Jottery-Format", "2")],
    ] {
        assert_refused(f.ask(&legacy, route(), headers).await, &format!("{headers:?}"));
    }
    assert_eq!(f.ask(&legacy, route(), FORMAT_2).await.0, StatusCode::OK);
}

#[test]
fn no_setting_turns_the_switch_on() {
    assert!(!Config::from_lookup(|_| None).refuse_old_format);
    assert!(!Config::from_lookup(|_| Some("true".to_string())).refuse_old_format);
}

#[tokio::test]
async fn only_the_caller_hears_of_it() {
    for refuse in [false, true] {
        let f = setup(refuse).await;
        let account = f.moved().await;
        let nobody = Account { key: new_id(), token: new_id(), ..f.account().await };
        // Its credentials don't work, though its notes have moved
        sqlx::query("UPDATE clients SET is_active = 0 WHERE id = ?")
            .bind(&account.device)
            .execute(&f.db.pool)
            .await
            .unwrap();
        let removed = Account { token: new_id(), ..account };

        for route in closed() {
            for (who, caller) in [("nobody", &nobody), ("a removed device", &removed)] {
                let (status, reply) = f.ask(caller, route.clone(), FORMAT_2).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{who}, {}: {reply}", route.1);
                assert!(!reply.to_string().contains("newer version"), "{who}: {reply}");
            }
        }
    }
}

#[tokio::test]
async fn the_rest_stays_open_to_an_account_that_has_moved() {
    for refuse in [false, true] {
        let f = setup(refuse).await;
        let account = f.moved().await;
        for (method, path) in OPEN {
            // Each of these ends a credential that the next one needs
            if matches!(
                *path,
                "/api/v1/user/logout" | "/api/v1/user/account" | "/api/v1/sync/device"
            ) && *method != "GET"
            {
                continue;
            }
            let (status, reply) = f.ask(&account, (method, path, None), &[]).await;
            assert_ne!(status, StatusCode::UPGRADE_REQUIRED, "{method} {path}: {reply}");
        }

        let (status, reply) =
            f.ask(&f.moved().await, ("GET", "/api/v1/sync/status", None), &[]).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
}

#[tokio::test]
async fn a_refused_push_is_read_to_its_end_first() {
    // Answered sooner, a client that is still sending loses the connection, and never
    // sees the message
    let f = setup(false).await;
    let account = f.moved().await;
    let read = Arc::new(AtomicUsize::new(0));
    let counter = read.clone();
    let chunks = futures::stream::iter(0..64).map(move |_| {
        counter.fetch_add(1, SeqCst);
        Ok::<_, std::io::Error>(Bytes::from(vec![b' '; 1024]))
    });

    let reply = send(&f.app, "POST", "/api/v1/sync/push", &account.key, Body::from_stream(chunks));

    assert_refused(reply.await, "push");
    assert_eq!(read.load(SeqCst), 64);
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: &str,
    body: Body,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {bearer}"))
        .body(body)
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

// Changing the password

fn new_password(old: &str, wrapped: Option<&str>) -> Value {
    let mut body = json!({ "currentPassword": old, "newPassword": random_password() });
    if let Some(wrapped) = wrapped {
        body["wrappedBlob"] = json!(wrapped);
    }
    body
}

/// Give the account a password that the test knows.
async fn set_password(f: &Fixture, account: &Account) -> String {
    let password = random_password();
    let hash =
        jottery_server::utils::password::hash_password_with_params(&password, 1024, 1, 1).unwrap();
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(hash)
        .bind(&account.id)
        .execute(&f.db.pool)
        .await
        .unwrap();
    password
}

#[tokio::test]
async fn a_password_change_takes_no_key_for_a_vault_that_has_moved() {
    const PATH: &str = "/api/v1/user/change-password";
    for (refuse, who) in [
        (false, "moved"),
        (true, "moved"),
        (true, "legacy"),
        (true, "empty"),
        (false, "legacy"),
        (false, "empty"),
    ] {
        let f = setup(refuse).await;
        let account = match who {
            "moved" => f.moved().await,
            "legacy" => f.legacy().await,
            _ => f.account().await,
        };
        let what = format!("{who}, switch {refuse}");
        let password = set_password(&f, &account).await;
        sign_in(&f.db.pool, &account.id).await;
        let before = (f.old_state(&account.id).await, f.sign_in_state(&account.id).await);

        let with_key = new_password(&password, Some("wrapped anew"));
        let (status, reply) = f.ask(&account, ("POST", PATH, Some(with_key.clone())), &[]).await;

        if who != "moved" && !refuse {
            assert_eq!(status, StatusCode::NO_CONTENT, "{what}: {reply}");
            assert_eq!(f.old_state(&account.id).await.2.as_deref(), Some("wrapped anew"));
            continue;
        }
        assert_refused((status, reply), &what);
        let after = (f.old_state(&account.id).await, f.sign_in_state(&account.id).await);
        assert_eq!(after, before, "{what}");

        // Whoever doesn't know the password isn't told
        let guess = new_password("not it", Some("wrapped anew"));
        let (status, _) = f.ask(&account, ("POST", PATH, Some(guess)), &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{what}");

        // Without a key it has nothing to do with the vault
        let without = new_password(&password, None);
        let (status, reply) = f.ask(&account, ("POST", PATH, Some(without)), &[]).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{what}: {reply}");
        assert_eq!(f.old_state(&account.id).await, before.0, "{what}");
        assert_eq!(f.sign_in_state(&account.id).await.1, 1, "{what}: other sessions end");
    }
}

// Against the switch itself

/// A body that commits the account's move before its last byte. The router has let a
/// request through before its handler reads any of it, and the handler reads it whole
/// before it writes, so the switch always falls between the two.
fn committing(f: &Fixture, key: &str, commit: Value, body: &Value) -> (Body, Reply) {
    let reply: Reply = Default::default();
    let text = body.to_string();
    let (start, end) = text.split_at(text.len() - 1);
    let (start, end) = (start.to_string(), end.to_string());
    let (app, key, seen) = (f.app.clone(), key.to_string(), reply.clone());
    let body = futures::stream::iter([Ok::<_, std::io::Error>(start)]).chain(
        futures::stream::once(async move {
            let committed = commit_move(&app, &key, &commit).await;
            *seen.lock().unwrap() = Some(committed);
            Ok(end)
        }),
    );
    (Body::from_stream(body), reply)
}

type Reply = Arc<Mutex<Option<(StatusCode, Value)>>>;

#[tokio::test]
async fn no_old_write_lands_after_the_switch_though_the_router_let_it_in() {
    let f = setup(false).await;
    let writes = closed().into_iter().filter(|(method, path, body)| {
        *method != "GET" && body.is_some() && !path.ends_with("/pull")
    });
    let change = ("POST", "/api/v1/user/change-password", None);

    let mut tried = 0;
    for (method, path, body) in writes.chain([change]) {
        let account = f.legacy().await;
        let password = set_password(&f, &account).await;
        sign_in(&f.db.pool, &account.id).await;
        let body = body.unwrap_or_else(|| new_password(&password, Some("wrapped anew")));
        let commit = prepare_move(&f.app, &account.key).await;
        let old = f.old_state(&account.id).await;
        let sign_in = f.sign_in_state(&account.id).await;
        let bearer =
            if path.starts_with("/api/v1/user/") { &account.token } else { &account.key };

        let (body, committed) = committing(&f, &account.key, commit, &body);
        let reply = send(&f.app, method, path, bearer, body).await;

        let committed = committed.lock().unwrap().take().expect("never committed");
        assert_eq!(committed.0, StatusCode::OK, "{path}: {}", committed.1);
        assert_refused(reply, path);
        let now = f.old_state(&account.id).await;
        assert_eq!((now.0, now.1, now.2), (old.0, old.1, old.2), "{method} {path}");
        // The size of the new copy: a note, its link and a file
        assert_eq!(now.3, stored(&f, &account.id).await, "{path}");
        assert_eq!(f.sign_in_state(&account.id).await, sign_in, "{path}");
        tried += 1;
    }
    assert_eq!(tried, 4);
}

/// The counted size of what the account has at generation 1.
async fn stored(f: &Fixture, user: &str) -> i64 {
    let mut conn = f.db.pool.acquire().await.unwrap();
    jottery_server::db::ItemRepository::size(&mut conn, user, 1, "note", "n").await.unwrap() + 40
}

fn client(account: &Account) -> AuthClient {
    AuthClient(ClientInfo {
        client_id: account.device.clone(),
        user_id: account.id.clone(),
        last_seen_at: None,
    })
}

#[tokio::test]
async fn an_old_deletion_that_the_router_let_in_deletes_nothing_after_the_switch() {
    // It has no body to wait for, so its handler is called as the router would
    let f = setup(false).await;
    let account = f.legacy().await;
    moved(&f.app, &account.key).await;
    let before = f.old_state(&account.id).await;

    let state = State(f.state.clone());
    let result = api::sync::delete_note(state, client(&account), Path("n".to_string())).await;

    assert_handler_refused(result, "delete");
    assert_eq!(f.old_state(&account.id).await, before);
}

#[tokio::test]
async fn an_old_write_that_lands_before_the_switch_stops_it() {
    let f = setup(false).await;
    let writes = closed().into_iter().filter(|(method, path, _)| {
        *method != "GET" && !path.ends_with("/pull")
    });
    let change = ("POST", "/api/v1/user/change-password", None);

    let mut tried = 0;
    for (method, path, body) in writes.chain([change]) {
        let account = f.legacy().await;
        let password = set_password(&f, &account).await;
        let is_change = path.ends_with("/change-password");
        let body = if is_change { Some(new_password(&password, Some("new"))) } else { body };
        let commit = prepare_move(&f.app, &account.key).await;
        let before = f.old_state(&account.id).await;

        let (status, reply) = f.ask(&account, (method, path, body), &[]).await;
        assert!(status.is_success(), "{method} {path}: {reply}");
        let written = f.old_state(&account.id).await;
        assert_ne!(written, before, "{method} {path}");
        let (status, reply) = commit_move(&f.app, &account.key, &commit).await;

        let is_key = is_change || path.ends_with("/wrapped-key");
        let code = if is_key { "key_changed" } else { "copy_changed" };
        assert_eq!((status, &reply["code"]), (StatusCode::CONFLICT, &json!(code)), "{path}");
        assert_eq!(f.old_state(&account.id).await, written, "{method} {path}");
        tried += 1;
    }
    assert_eq!(tried, 5);
}

/// Commit a move, for a race with a handler that the router has already let in. The
/// commit is let in too, or goes through the router first, which costs it some steps:
/// by turns, so that each of the two can be first. Which one is depends on the machine,
/// so the two tests above force an order each. The code of a refusal.
async fn switch(
    f: &Fixture,
    account: &Account,
    body: &Value,
    is_let_in: bool,
) -> Result<(), String> {
    if !is_let_in {
        let (status, reply) = commit_move(&f.app, &account.key, body).await;
        return match status {
            StatusCode::OK => Ok(()),
            _ => Err(reply["code"].as_str().unwrap_or_else(|| panic!("{reply}")).to_string()),
        };
    }
    let body = serde_json::from_value(body.clone()).unwrap();
    let state = State(f.state.clone());
    match api::v2::moves::commit(state, client(account), Ok(Json(body))).await {
        Ok(_) => Ok(()),
        Err(AppError::Coded { code, .. }) => Err(code.to_string()),
        Err(other) => panic!("{other}"),
    }
}

#[tokio::test]
async fn an_old_push_racing_the_switch_is_refused_or_seen() {
    let f = setup(false).await;

    for round in 0..40 {
        let account = f.legacy().await;
        let commit = prepare_move(&f.app, &account.key).await;
        // The handler itself, as one that the router has already let in
        let body = serde_json::from_value(push_body()).unwrap();
        let push = api::sync::push(State(f.state.clone()), client(&account), Json(body));
        let commit = switch(&f, &account, &commit, round % 2 == 1);
        let (push, commit) = if round % 2 == 0 {
            race(&f.db.pool, push, commit).await
        } else {
            let (commit, push) = race(&f.db.pool, commit, push).await;
            (push, commit)
        };

        let notes = f.old_state(&account.id).await.0;
        if push.is_ok() {
            assert_eq!(commit, Err("copy_changed".to_string()));
            assert_eq!(notes, ["late", "n"]);
        } else {
            assert_handler_refused(push, "push");
            assert_eq!(commit, Ok(()));
            assert_eq!(notes, ["n"]);
        }
    }
}

#[tokio::test]
async fn an_old_password_change_racing_the_switch_is_refused_or_seen() {
    let f = setup(false).await;

    for round in 0..20 {
        let account = f.legacy().await;
        let password = set_password(&f, &account).await;
        let (before, _) = f.sign_in_state(&account.id).await;
        let commit = prepare_move(&f.app, &account.key).await;
        let body = serde_json::from_value(new_password(&password, Some("wrapped anew"))).unwrap();
        let session = Extension(account.session.clone());
        let change = api::user::change_password(State(f.state.clone()), session, Json(body));
        let commit = switch(&f, &account, &commit, round % 2 == 1);
        let (change, commit) = if round % 2 == 0 {
            race(&f.db.pool, change, commit).await
        } else {
            let (commit, change) = race(&f.db.pool, commit, change).await;
            (change, commit)
        };

        let (after, _) = f.sign_in_state(&account.id).await;
        let key = f.old_state(&account.id).await.2;
        if change.is_ok() {
            assert_eq!(commit, Err("key_changed".to_string()));
            assert_eq!(key.as_deref(), Some("wrapped anew"));
            assert_ne!(after, before);
        } else {
            assert_handler_refused(change, "password change");
            assert_eq!(commit, Ok(()));
            assert_eq!(key.as_deref(), Some("old wrapped"));
            assert_eq!(after, before);
        }
    }
}

#[tokio::test]
async fn an_old_wrapped_key_racing_the_switch_is_refused_or_seen() {
    let f = setup(false).await;

    for round in 0..20 {
        let account = f.legacy().await;
        let commit = prepare_move(&f.app, &account.key).await;
        let body = json!({ "blob": "wrapped anew", "kdfVersion": 1, "kdfIterations": 600_000 });
        let body = serde_json::from_value(body).unwrap();
        let session = Extension(account.session.clone());
        let state = State(f.state.clone());
        let put = api::auth::put_wrapped_key_session(state, session, HeaderMap::new(), Json(body));
        let commit = switch(&f, &account, &commit, round % 2 == 1);
        let (put, commit) = if round % 2 == 0 {
            race(&f.db.pool, put, commit).await
        } else {
            let (commit, put) = race(&f.db.pool, commit, put).await;
            (put, commit)
        };

        let key = f.old_state(&account.id).await.2;
        if put.is_ok() {
            assert_eq!(commit, Err("key_changed".to_string()));
            assert_eq!(key.as_deref(), Some("wrapped anew"));
        } else {
            assert_handler_refused(put, "wrapped key");
            assert_eq!(commit, Ok(()));
            assert_eq!(key.as_deref(), Some("old wrapped"));
        }
    }
}
