// Where an account stands on sealed sync: what GET /api/v2/vault reports, and the
// check every other v2 request will make against it.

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
