// Where an account stands on sealed sync: what GET /api/v2/vault reports, how its
// key is stored, and the check every other v2 request will make against it.

mod common;

use axum::{http::StatusCode, response::IntoResponse};
use common::*;
use jottery_server::{db::VaultRepository, error::AppError};
use serde_json::{json, Value};

struct Fixture {
    db: TestDb,
    app: axum::Router,
    user: String,
    device: String,
    api_key: String,
}

async fn setup() -> Fixture {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let (user, device, api_key) = account(&db).await;
    Fixture { db, app, user, device, api_key }
}

/// An account with one device: (user id, device id, API key).
async fn account(db: &TestDb) -> (String, String, String) {
    let email = format!("{}@example.com", new_id());
    let user = create_user(&db.pool, &email, &random_password()).await;
    let (device, api_key) = create_device(&db.pool, &user).await;
    (user, device, api_key)
}

async fn vault(app: &axum::Router, api_key: &str) -> Value {
    let (status, body) = call(app, "GET", "/api/v2/vault", Some(api_key), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn untouched(state: &str) -> Value {
    json!({
        "state": state,
        "generation": 0,
        "keyId": null,
        "wrappedKey": null,
        "keyUpdatedAt": null,
        "move": null,
        "sealedSync": true,
    })
}

#[tokio::test]
async fn a_new_account_is_empty_at_generation_nought() {
    let f = setup().await;

    assert_eq!(vault(&f.app, &f.api_key).await, untouched("empty"));
}

#[tokio::test]
async fn an_account_with_only_a_wrapped_key_is_legacy() {
    let f = setup().await;
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/v1/auth/wrapped-key",
        Some(&f.api_key),
        Some(json!({ "blob": "wrapped", "kdfVersion": 1, "kdfIterations": 1_000_000 })),
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");

    // The old key stays where old clients left it: it isn't a sealed one
    assert_eq!(vault(&f.app, &f.api_key).await, untouched("legacy"));
}

#[tokio::test]
async fn an_account_with_one_old_note_is_legacy() {
    let f = setup().await;
    push(
        &f.app,
        &f.api_key,
        json!({ "notes": [note(&new_id(), "ciphertext", "2026-01-01T00:00:00Z")] }),
    )
    .await;

    assert_eq!(vault(&f.app, &f.api_key).await, untouched("legacy"));
}

#[tokio::test]
async fn an_account_with_only_an_old_saved_search_is_legacy() {
    let f = setup().await;
    push(
        &f.app,
        &f.api_key,
        json!({ "savedSearches": [saved_search(&new_id(), "name", "2026-01-01T00:00:00Z")] }),
    )
    .await;

    assert_eq!(vault(&f.app, &f.api_key).await, untouched("legacy"));
}

#[tokio::test]
async fn an_account_with_only_an_old_deletion_is_legacy() {
    let f = setup().await;
    sqlx::query(
        "INSERT INTO note_deletions (id, user_id, deleted_at, expires_at)
         VALUES (?, ?, '2026-01-01T00:00:00Z', '2099-01-01T00:00:00Z')",
    )
    .bind(new_id())
    .bind(&f.user)
    .execute(&f.db.pool)
    .await
    .unwrap();

    assert_eq!(vault(&f.app, &f.api_key).await, untouched("legacy"));
}

#[tokio::test]
async fn another_accounts_notes_do_not_make_it_legacy() {
    let f = setup().await;
    let (_, _, other_key) = account(&f.db).await;
    push(
        &f.app,
        &other_key,
        json!({ "notes": [note(&new_id(), "ciphertext", "2026-01-01T00:00:00Z")] }),
    )
    .await;

    assert_eq!(vault(&f.app, &f.api_key).await, untouched("empty"));
}

async fn make_ready(f: &Fixture, generation: i64, key_id: &str) {
    sqlx::query(
        "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key, key_updated_at)
         VALUES (?, 'ready', ?, ?, 'wrapped', '2026-01-01T00:00:00Z')",
    )
    .bind(&f.user)
    .bind(generation)
    .bind(key_id)
    .execute(&f.db.pool)
    .await
    .unwrap();
}

async fn start_move(f: &Fixture, client_id: &str) {
    sqlx::query(
        "INSERT INTO vault_moves (user_id, move_id, client_id, generation, started_at, active_at)
         VALUES (?, ?, ?, 3, '2026-01-02T00:00:00Z', '2026-01-02T00:05:00Z')",
    )
    .bind(&f.user)
    .bind(new_id())
    .bind(client_id)
    .execute(&f.db.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stored_vault_is_reported_with_its_key() {
    let f = setup().await;
    make_ready(&f, 2, "key-two").await;

    assert_eq!(
        vault(&f.app, &f.api_key).await,
        json!({
            "state": "ready",
            "generation": 2,
            "keyId": "key-two",
            "wrappedKey": "wrapped",
            "keyUpdatedAt": "2026-01-01T00:00:00Z",
            "move": null,
            "sealedSync": true,
        })
    );
}

#[tokio::test]
async fn a_move_names_its_device_and_says_whether_it_is_the_callers() {
    let f = setup().await;
    make_ready(&f, 2, "key-two").await;
    start_move(&f, &f.device).await;
    let (_, second_key) = create_device(&f.db.pool, &f.user).await;

    let expected = |mine: bool| {
        json!({
            "device": "test device",
            "startedAt": "2026-01-02T00:00:00Z",
            "lastActivity": "2026-01-02T00:05:00Z",
            "mine": mine,
        })
    };
    assert_eq!(vault(&f.app, &f.api_key).await["move"], expected(true));
    assert_eq!(vault(&f.app, &second_key).await["move"], expected(false));

    let (_, _, other_key) = account(&f.db).await;
    assert_eq!(vault(&f.app, &other_key).await, untouched("empty"));
}

#[tokio::test]
async fn a_move_outlives_its_device() {
    let f = setup().await;
    start_move(&f, &f.device).await;
    let (_, second_key) = create_device(&f.db.pool, &f.user).await;

    sqlx::query("DELETE FROM clients WHERE id = ?")
        .bind(&f.device)
        .execute(&f.db.pool)
        .await
        .unwrap();

    let moving = vault(&f.app, &second_key).await["move"].clone();
    assert_eq!(moving["device"], Value::Null);
    assert_eq!(moving["mine"], false);
}

#[tokio::test]
async fn the_database_refuses_a_ready_vault_without_its_key() {
    let f = setup().await;

    for (key_id, wrapped_key) in [(None, Some("wrapped")), (Some("key"), None), (None, None)] {
        let error = sqlx::query(
            "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key)
             VALUES (?, 'ready', 1, ?, ?)",
        )
        .bind(&f.user)
        .bind(key_id)
        .bind(wrapped_key)
        .execute(&f.db.pool)
        .await
        .expect_err("a ready vault must have its key");
        assert!(error.to_string().contains("CHECK constraint failed"), "{error}");
    }
}

/// The status and body a client would be sent.
async fn reply(error: AppError) -> (StatusCode, Value) {
    let response = error.into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// Whether `require` lets the request through; a refusal must be `vault_changed`.
async fn require(f: &Fixture, generation: i64, key_id: &str) -> bool {
    let mut conn = f.db.pool.acquire().await.unwrap();
    match VaultRepository::require(&mut conn, &f.user, generation, key_id).await {
        Ok(()) => true,
        Err(error) => {
            let (status, body) = reply(error).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["code"], "vault_changed");
            assert!(body["error"].is_string());
            false
        }
    }
}

#[tokio::test]
async fn a_ready_vault_accepts_only_its_own_generation_and_key() {
    let f = setup().await;
    make_ready(&f, 2, "key-two").await;

    assert!(require(&f, 2, "key-two").await);
    assert!(!require(&f, 1, "key-two").await);
    assert!(!require(&f, 3, "key-two").await);
    assert!(!require(&f, 2, "key-one").await);
}

#[tokio::test]
async fn a_vault_that_is_not_ready_accepts_nothing() {
    // With no row at all, then one that is empty but still names a key
    let f = setup().await;
    assert!(!require(&f, 0, "").await);

    sqlx::query("INSERT INTO vaults (user_id, state, generation, key_id) VALUES (?, 'empty', 3, 'key')")
        .bind(&f.user)
        .execute(&f.db.pool)
        .await
        .unwrap();
    assert!(!require(&f, 3, "key").await);
}

#[tokio::test]
async fn a_coded_error_sends_its_code_and_anything_extra() {
    let (status, body) = reply(AppError::Coded {
        status: StatusCode::CONFLICT,
        code: "move_in_progress",
        message: "Another device is at work".to_string(),
        extra: Some(json!({ "device": "laptop" })),
    })
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({ "error": "Another device is at work", "code": "move_in_progress", "device": "laptop" })
    );
}

// Only where debug assertions are on, as they are for tests by default
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "extra must be an object")]
fn a_coded_errors_extra_must_be_an_object() {
    let _ = AppError::Coded {
        status: StatusCode::CONFLICT,
        code: "move_in_progress",
        message: "Another device is at work".to_string(),
        extra: Some(json!("laptop")),
    }
    .into_response();
}

// PUT /api/v2/vault/key

fn key_body(generation: i64, key_id: &str, wrapped_key: &str) -> Value {
    json!({ "generation": generation, "keyId": key_id, "wrappedKey": wrapped_key })
}

/// A first key: written only if the account has none.
fn first_key(generation: i64, key_id: &str, wrapped_key: &str) -> Value {
    let mut body = key_body(generation, key_id, wrapped_key);
    body["replace"] = json!(false);
    body
}

/// A password change: written over whatever wraps the same key.
fn replacing_key(generation: i64, key_id: &str, wrapped_key: &str) -> Value {
    let mut body = key_body(generation, key_id, wrapped_key);
    body["replace"] = json!(true);
    body
}

async fn put_key(
    app: &axum::Router,
    api_key: &str,
    body: Value,
    if_match: Option<&str>,
) -> (StatusCode, Value) {
    let headers: Vec<(&str, &str)> = if_match.iter().map(|tag| ("If-Match", *tag)).collect();
    let (status, _, reply) =
        call_full(app, "PUT", "/api/v2/vault/key", Some(api_key), Some(body), &headers).await;
    (status, reply)
}

/// The write must be refused with this status and code, and must change nothing.
async fn refused(f: &Fixture, body: Value, if_match: Option<&str>, status: StatusCode, code: Option<&str>) {
    let before = vault(&f.app, &f.api_key).await;
    let (got, reply) = put_key(&f.app, &f.api_key, body.clone(), if_match).await;

    assert_eq!(got, status, "{body}: {reply}");
    assert_eq!(reply["code"].as_str(), code, "{body}: {reply}");
    assert!(reply["error"].is_string(), "{reply}");
    assert_eq!(vault(&f.app, &f.api_key).await, before, "{body} changed the vault");
}

async fn conflicts(f: &Fixture, body: Value, if_match: Option<&str>, code: &str) {
    refused(f, body, if_match, StatusCode::CONFLICT, Some(code)).await;
}

/// The write must succeed, and its reply must say what was stored.
async fn accepted(f: &Fixture, body: Value, if_match: Option<&str>) -> String {
    let (status, reply) = put_key(&f.app, &f.api_key, body.clone(), if_match).await;
    assert_eq!(status, StatusCode::OK, "{body}: {reply}");

    let updated_at = reply["keyUpdatedAt"].as_str().expect("a time").to_string();
    assert_eq!(reply, json!({ "generation": body["generation"], "keyUpdatedAt": updated_at }));
    assert_eq!(
        vault(&f.app, &f.api_key).await,
        json!({
            "state": "ready",
            "generation": body["generation"],
            "keyId": body["keyId"],
            "wrappedKey": body["wrappedKey"],
            "keyUpdatedAt": updated_at,
            "move": null,
            "sealedSync": true,
        })
    );
    updated_at
}

async fn make_empty(f: &Fixture, generation: i64) {
    sqlx::query("INSERT INTO vaults (user_id, state, generation) VALUES (?, 'empty', ?)")
        .bind(&f.user)
        .bind(generation)
        .execute(&f.db.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_first_key_makes_an_empty_account_ready() {
    let f = setup().await;

    let updated_at = accepted(&f, first_key(1, &new_key_id(), "wrapped"), None).await;

    assert!(chrono::DateTime::parse_from_rfc3339(&updated_at).is_ok(), "{updated_at}");
}

#[tokio::test]
async fn a_first_key_may_name_a_higher_generation() {
    let f = setup().await;

    accepted(&f, first_key(5, &new_key_id(), "wrapped"), None).await;
}

#[tokio::test]
async fn a_first_key_may_not_go_below_the_stored_generation() {
    let f = setup().await;
    make_empty(&f, 3).await;

    conflicts(&f, first_key(2, &new_key_id(), "wrapped"), None, "vault_changed").await;
    accepted(&f, first_key(3, &new_key_id(), "wrapped"), None).await;
}

#[tokio::test]
async fn an_empty_account_takes_only_a_first_key() {
    let f = setup().await;
    let body = key_body(1, &new_key_id(), "wrapped");

    conflicts(&f, replacing_key(1, &new_key_id(), "wrapped"), None, "vault_changed").await;
    conflicts(&f, body, Some("2026-01-01T00:00:00Z"), "vault_changed").await;
}

#[tokio::test]
async fn a_legacy_account_takes_no_key() {
    let f = setup().await;
    push(
        &f.app,
        &f.api_key,
        json!({ "notes": [note(&new_id(), "ciphertext", "2026-01-01T00:00:00Z")] }),
    )
    .await;
    let key_id = new_key_id();

    conflicts(&f, first_key(1, &key_id, "wrapped"), None, "vault_changed").await;
    conflicts(&f, replacing_key(1, &key_id, "wrapped"), None, "vault_changed").await;
    conflicts(&f, key_body(1, &key_id, "wrapped"), Some("any"), "vault_changed").await;
}

#[tokio::test]
async fn of_two_first_keys_one_wins() {
    let f = setup().await;

    accepted(&f, first_key(1, &new_key_id(), "mine"), None).await;
    conflicts(&f, first_key(1, &new_key_id(), "yours"), None, "vault_changed").await;
}

#[tokio::test]
async fn first_keys_sent_at_once_leave_one_winner() {
    let f = setup().await;

    // Many times over, as one race can come out right by luck
    for _ in 0..20 {
        let (_, _, api_key) = account(&f.db).await;
        let (mine, yours) = (new_key_id(), new_key_id());

        let (first, second) = race(
            &f.db.pool,
            put_key(&f.app, &api_key, first_key(1, &mine, "mine"), None),
            put_key(&f.app, &api_key, first_key(1, &yours, "yours"), None),
        )
        .await;

        let (winner, wrapped_key, loser) = if first.0 == StatusCode::OK {
            (&mine, "mine", second)
        } else {
            assert_eq!(second.0, StatusCode::OK, "neither won: {} {}", first.1, second.1);
            (&yours, "yours", first)
        };
        assert_eq!(loser.0, StatusCode::CONFLICT, "{}", loser.1);
        assert_eq!(loser.1["code"], "vault_changed");
        let stored = vault(&f.app, &api_key).await;
        assert_eq!(stored["keyId"], json!(winner));
        assert_eq!(stored["wrappedKey"], json!(wrapped_key));
    }
}

#[tokio::test]
async fn a_first_key_sent_again_gets_key_changed() {
    let f = setup().await;
    let key_id = new_key_id();
    accepted(&f, first_key(1, &key_id, "first"), None).await;

    conflicts(&f, first_key(1, &key_id, "second"), None, "key_changed").await;
}

#[tokio::test]
async fn a_rewrap_over_the_key_it_read_succeeds() {
    let f = setup().await;
    let key_id = new_key_id();
    let first = accepted(&f, first_key(1, &key_id, "first"), None).await;

    let second = accepted(&f, key_body(1, &key_id, "second"), Some(&first)).await;
    assert_ne!(second, first);

    // The time in a reply is good for the next write, quoted or not
    accepted(&f, key_body(1, &key_id, "third"), Some(&format!("\"{second}\""))).await;
}

#[tokio::test]
async fn a_replacing_write_needs_no_if_match() {
    let f = setup().await;
    let key_id = new_key_id();
    accepted(&f, first_key(1, &key_id, "first"), None).await;

    accepted(&f, replacing_key(1, &key_id, "second"), None).await;
}

#[tokio::test]
async fn a_rewrap_cannot_change_the_key_id() {
    let f = setup().await;
    let updated_at = accepted(&f, first_key(1, &new_key_id(), "first"), None).await;
    let other = new_key_id();

    conflicts(&f, replacing_key(1, &other, "second"), None, "vault_changed").await;
    conflicts(&f, key_body(1, &other, "second"), Some(&updated_at), "vault_changed").await;
}

#[tokio::test]
async fn a_rewrap_cannot_change_the_generation() {
    let f = setup().await;
    let key_id = new_key_id();
    let updated_at = accepted(&f, first_key(2, &key_id, "first"), None).await;

    for generation in [1, 3] {
        conflicts(&f, replacing_key(generation, &key_id, "second"), None, "vault_changed").await;
        conflicts(&f, key_body(generation, &key_id, "second"), Some(&updated_at), "vault_changed").await;
        conflicts(&f, first_key(generation, &key_id, "second"), None, "vault_changed").await;
    }
}

#[tokio::test]
async fn a_stale_if_match_gets_key_changed() {
    let f = setup().await;
    let key_id = new_key_id();
    let first = accepted(&f, first_key(1, &key_id, "first"), None).await;
    accepted(&f, replacing_key(1, &key_id, "second"), None).await;

    conflicts(&f, key_body(1, &key_id, "third"), Some(&first), "key_changed").await;
    // If-Match wins over `replace`, as on the old route
    conflicts(&f, replacing_key(1, &key_id, "third"), Some(&first), "key_changed").await;
}

#[tokio::test]
async fn of_two_rewraps_sent_at_once_one_wins() {
    let f = setup().await;

    // Many times over, as one race can come out right by luck
    for _ in 0..20 {
        let (_, _, api_key) = account(&f.db).await;
        let (_, key_id) = ready_vault(&f.app, &api_key).await;
        let read = vault(&f.app, &api_key).await["keyUpdatedAt"].clone();
        let read = read.as_str();

        let (first, second) = race(
            &f.db.pool,
            put_key(&f.app, &api_key, key_body(1, &key_id, "mine"), read),
            put_key(&f.app, &api_key, key_body(1, &key_id, "yours"), read),
        )
        .await;

        let (wrapped_key, loser) = if first.0 == StatusCode::OK {
            ("mine", second)
        } else {
            assert_eq!(second.0, StatusCode::OK, "neither won: {} {}", first.1, second.1);
            ("yours", first)
        };
        assert_eq!(loser.0, StatusCode::CONFLICT, "{}", loser.1);
        assert_eq!(loser.1["code"], "key_changed");
        assert_eq!(vault(&f.app, &api_key).await["wrappedKey"], json!(wrapped_key));
    }
}

#[tokio::test]
async fn a_put_without_a_condition_is_refused() {
    let f = setup().await;
    let key_id = new_key_id();

    refused(&f, key_body(1, &key_id, "first"), None, StatusCode::BAD_REQUEST, None).await;
    accepted(&f, first_key(1, &key_id, "first"), None).await;
    refused(&f, key_body(1, &key_id, "second"), None, StatusCode::BAD_REQUEST, None).await;
}

#[tokio::test]
async fn a_wrapped_key_over_8_kb_gets_413_and_an_empty_one_400() {
    let f = setup().await;
    let key_id = new_key_id();

    let too_big = "x".repeat(8 * 1024 + 1);
    refused(&f, first_key(1, &key_id, &too_big), None, StatusCode::PAYLOAD_TOO_LARGE, None).await;
    refused(&f, first_key(1, &key_id, ""), None, StatusCode::BAD_REQUEST, None).await;
    accepted(&f, first_key(1, &key_id, &"x".repeat(8 * 1024)), None).await;
}

#[tokio::test]
async fn a_key_id_of_any_other_form_is_refused() {
    let f = setup().await;

    for key_id in [
        "",
        "AAAAAAAAAAAAAAAAAAAAA",    // 21 characters
        "AAAAAAAAAAAAAAAAAAAAAAA",  // 23
        "AAAAAAAAAAAAAAAAAAAAAA==", // padded
        "AAAAAAAAAAA+AAAAAAAAAA",   // not the URL-safe alphabet
        "AAAAAAAAAAAAAAAAAAAAAB",   // bits beyond the sixteenth byte
    ] {
        refused(&f, first_key(1, key_id, "wrapped"), None, StatusCode::BAD_REQUEST, None).await;
    }
}

#[tokio::test]
async fn a_body_that_cannot_be_read_is_refused_without_quoting_it() {
    let f = setup().await;
    let body = first_key(1, &new_key_id(), "wrapped");
    for (field, value) in [
        ("generation", json!("secret")),
        ("keyId", json!(["secret"])),
        ("wrappedKey", json!({ "secret": 1 })),
        ("wrappedKey", Value::Null),
        ("replace", json!("secret")),
    ] {
        let mut body = body.clone();
        body[field] = value;
        let (status, reply) = put_key(&f.app, &f.api_key, body, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {reply}");
        assert!(!reply.to_string().contains("secret"), "{field}: {reply}");
    }
}

#[tokio::test]
async fn a_generation_no_client_can_hold_is_refused() {
    let f = setup().await;
    let key_id = new_key_id();
    const LARGEST: i64 = (1 << 53) - 1;

    for generation in [json!(0), json!(-1), json!(1.5), json!("1"), json!(LARGEST + 1), json!(u64::MAX)] {
        let mut body = first_key(1, &key_id, "wrapped");
        body["generation"] = generation;
        refused(&f, body, None, StatusCode::BAD_REQUEST, None).await;
    }
    accepted(&f, first_key(LARGEST, &key_id, "wrapped"), None).await;
}

#[tokio::test]
async fn one_accounts_key_is_not_anothers() {
    let f = setup().await;
    let (_, _, other_key) = account(&f.db).await;

    let (generation, key_id) = ready_vault(&f.app, &other_key).await;

    assert_eq!(vault(&f.app, &f.api_key).await, untouched("empty"));
    conflicts(&f, replacing_key(generation, &key_id, "mine"), None, "vault_changed").await;
    accepted(&f, first_key(1, &new_key_id(), "mine"), None).await;
    assert_eq!(vault(&f.app, &other_key).await["keyId"], json!(key_id));
}

// The statements themselves refuse the wrong vault, whatever their caller checked

/// The write must have been refused as `vault_changed`, changing nothing.
async fn refused_by_the_statement(f: &Fixture, written: Result<(), AppError>, before: &Value) {
    let (status, body) = reply(written.expect_err("nothing should have been written")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "vault_changed");
    assert_eq!(&vault(&f.app, &f.api_key).await, before);
}

#[tokio::test]
async fn a_first_key_is_never_written_over_a_ready_vault() {
    let f = setup().await;
    make_ready(&f, 2, "key-two").await;
    let before = vault(&f.app, &f.api_key).await;

    let mut conn = f.db.pool.acquire().await.unwrap();
    let written =
        VaultRepository::put_first_key(&mut conn, &f.user, 3, "other", "other", "now").await;
    drop(conn);

    refused_by_the_statement(&f, written, &before).await;
}

#[tokio::test]
async fn a_wrapped_key_is_replaced_only_in_the_vault_named() {
    let f = setup().await;

    // Each in turn: no vault at all, an empty one, then a ready one named wrongly
    let replace = |generation: i64, key_id: &'static str| {
        let (pool, user) = (f.db.pool.clone(), f.user.clone());
        async move {
            let mut conn = pool.acquire().await.unwrap();
            VaultRepository::replace_wrapped_key(&mut conn, &user, generation, key_id, "other", "now")
                .await
        }
    };
    refused_by_the_statement(&f, replace(2, "key-two").await, &untouched("empty")).await;

    sqlx::query("INSERT INTO vaults (user_id, state, generation, key_id) VALUES (?, 'empty', 2, 'key-two')")
        .bind(&f.user)
        .execute(&f.db.pool)
        .await
        .unwrap();
    let before = vault(&f.app, &f.api_key).await;
    refused_by_the_statement(&f, replace(2, "key-two").await, &before).await;

    sqlx::query("UPDATE vaults SET state = 'ready', wrapped_key = 'wrapped' WHERE user_id = ?")
        .bind(&f.user)
        .execute(&f.db.pool)
        .await
        .unwrap();
    let before = vault(&f.app, &f.api_key).await;
    refused_by_the_statement(&f, replace(1, "key-two").await, &before).await;
    refused_by_the_statement(&f, replace(2, "key-one").await, &before).await;
    replace(2, "key-two").await.expect("the vault named");
    assert_eq!(vault(&f.app, &f.api_key).await["wrappedKey"], "other");
}

// The setting

/// The same database behind a server that has sealed sync turned off.
fn turned_off(f: &Fixture) -> axum::Router {
    app_with(&f.db.pool, jottery_server::config::Config { sealed_sync: false, ..test_config() })
}

#[tokio::test]
async fn no_account_gets_a_sealed_vault_while_it_is_turned_off() {
    for legacy in [false, true] {
        let f = setup().await;
        let off = turned_off(&f);
        if legacy {
            fill_old_format(&off, &f.api_key).await;
        }
        // What an ended move left is still housekeeping's to delete
        put_sealed(&f.db.pool, &f.user, 1, [sealed("note", "left", "r", &[])], &[]).await;
        let mut before = untouched(if legacy { "legacy" } else { "empty" });
        before["sealedSync"] = json!(false);
        assert_eq!(vault(&off, &f.api_key).await, before);

        let start = json!({ "takeOver": true });
        let (status, reply) =
            call(&off, "POST", "/api/v2/vault/next", Some(&f.api_key), Some(start)).await;
        assert_eq!((status, &reply["code"]), (StatusCode::FORBIDDEN, &json!("sealed_sync_off")));
        if !legacy {
            let key = first_key(1, &new_key_id(), "wrapped");
            let (status, reply) = put_key(&off, &f.api_key, key, None).await;
            assert_eq!((status, &reply["code"]), (StatusCode::FORBIDDEN, &json!("sealed_sync_off")));
        }

        assert_eq!(vault(&off, &f.api_key).await, before);
        assert_eq!(sealed_rows(&f.db.pool, &f.user, 1).await, [1, 0, 0, 0]);
        // Nor does anything of the old format change
        let late = json!({ "notes": [note("late", "x", "2026-01-01T00:00:00Z")] });
        assert_eq!(push(&off, &f.api_key, late).await["accepted"][0]["id"], "late");
    }
}

#[tokio::test]
async fn turning_it_off_leaves_an_account_that_has_a_vault_alone() {
    let f = setup().await;
    let (generation, key_id) = ready_vault(&f.app, &f.api_key).await;
    let started = prepare_move(&f.app, &f.api_key).await;
    let off = turned_off(&f);

    push_sealed(&off, &f.api_key, &(generation, key_id.clone()), [sealed("note", "n", "r", &[])])
        .await;
    let page = pull_sealed(&off, &f.api_key, &(generation, key_id.clone()), "", None).await;
    assert_eq!(page["items"][0]["id"], "n");
    let rewrapped = json!({
        "generation": generation, "keyId": key_id, "wrappedKey": "again", "replace": true,
    });
    let (status, reply) = put_key(&off, &f.api_key, rewrapped, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    // The first key again is refused for what it is, not for the setting
    let (_, reply) = put_key(&off, &f.api_key, first_key(1, &key_id, "wrapped"), None).await;
    assert_eq!(reply["code"], "key_changed");

    // A move under way can be finished, but no other can begin
    let mut body = started;
    body["keyUpdatedAt"] = vault(&off, &f.api_key).await["keyUpdatedAt"].clone();
    body["readUpTo"] = page["nextCursor"].clone();
    let (status, reply) = commit_move(&off, &f.api_key, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) =
        call(&off, "POST", "/api/v2/vault/next", Some(&f.api_key), Some(json!({}))).await;
    assert_eq!((status, &reply["code"]), (StatusCode::FORBIDDEN, &json!("sealed_sync_off")));
}
