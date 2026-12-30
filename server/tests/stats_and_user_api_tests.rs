// Admin stats and user account API integration tests
//
// Tests for:
// - GET /api/v1/admin/stats
// - POST /api/v1/user/login
// - GET /api/v1/user/account
// - DELETE /api/v1/user/notes

mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::broadcast;
use std::sync::Arc;
use tower::ServiceExt;

// Helper to create test database with migrations
async fn setup_test_db() -> SqlitePool {
    let pool = SqlitePool::connect("sqlite::memory:")
        .await
        .expect("Failed to create in-memory database");

    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("Failed to run migrations");

    pool
}

// Helper to parse JSON response
async fn parse_json_response(body: Body) -> Value {
    let bytes = body.collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

// Helper to create an admin user and session for stats endpoint
async fn create_admin_user_and_session(pool: &SqlitePool) -> String {
    use jottery_server::utils::password::hash_password_with_params;

    let user_id = uuid::Uuid::new_v4().to_string();
    let email = format!("admin{}@example.com", uuid::Uuid::new_v4());
    let password_hash = hash_password_with_params("adminpassword123", 19456, 2, 1).unwrap();
    let now = chrono::Utc::now().to_rfc3339();

    sqlx::query!(
        r#"INSERT INTO users (id, email, password_hash, approved, is_admin, is_active, created_at)
           VALUES (?, ?, ?, 1, 1, 1, ?)"#,
        user_id,
        email,
        password_hash,
        now
    )
    .execute(pool)
    .await
    .expect("Failed to create admin user");

    // Create session
    let session_token = uuid::Uuid::new_v4().to_string();
    let token_hash = jottery_server::utils::crypto::hash_sha256(&session_token);
    let expires_at = chrono::Utc::now() + chrono::Duration::days(7);
    let session_id = uuid::Uuid::new_v4().to_string();
    let expires_at_str = expires_at.to_rfc3339();

    sqlx::query!(
        r#"INSERT INTO sessions (id, user_id, token_hash, created_at, expires_at, last_used_at)
           VALUES (?, ?, ?, ?, ?, ?)"#,
        session_id,
        user_id,
        token_hash,
        now,
        expires_at_str,
        now
    )
    .execute(pool)
    .await
    .expect("Failed to create session");

    session_token
}

// Helper to create a regular user for login tests
async fn create_test_user(pool: &SqlitePool, email: &str, password: &str, approved: bool) -> String {
    use jottery_server::utils::password::hash_password_with_params;

    let user_id = uuid::Uuid::new_v4().to_string();
    let password_hash = hash_password_with_params(password, 19456, 2, 1).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let approved_value = if approved { 1 } else { 0 };

    sqlx::query!(
        r#"INSERT INTO users (id, email, password_hash, approved, is_admin, is_active, created_at)
           VALUES (?, ?, ?, ?, 0, 1, ?)"#,
        user_id,
        email,
        password_hash,
        approved_value,
        now
    )
    .execute(pool)
    .await
    .expect("Failed to create user");

    user_id
}

// Helper to create a client for a user
async fn create_client_for_user(pool: &SqlitePool, user_id: &str) -> String {
    let client_id = uuid::Uuid::new_v4().to_string();
    let api_key = jottery_server::utils::crypto::hash_sha256(&uuid::Uuid::new_v4().to_string());
    let now = chrono::Utc::now().to_rfc3339();

    sqlx::query!(
        r#"INSERT INTO clients (id, user_id, api_key, device_name, device_type, created_at, last_seen_at, is_active)
           VALUES (?, ?, ?, ?, ?, ?, ?, 1)"#,
        client_id,
        user_id,
        api_key,
        "Test Device",
        "cli",
        now,
        now
    )
    .execute(pool)
    .await
    .expect("Failed to create client");

    client_id
}

// Helper to create notes for a user
async fn create_note_for_user(pool: &SqlitePool, user_id: &str, client_id: &str) {
    let note_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();

    sqlx::query!(
        r#"INSERT INTO notes (id, user_id, client_id, created_at, modified_at, server_modified_at, content, tags, pinned, deleted, version, server_version)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, 0, 1, 1)"#,
        note_id,
        user_id,
        client_id,
        now,
        now,
        now,
        "Test note content",
        "[]"
    )
    .execute(pool)
    .await
    .expect("Failed to create note");
}

// ========== Admin Stats Tests ==========

#[tokio::test]
async fn test_admin_stats_requires_authentication() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let request = Request::builder()
        .uri("/api/v1/admin/stats")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    pool.close().await;
}

#[tokio::test]
async fn test_admin_stats_success() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let session_token = create_admin_user_and_session(&pool).await;

    // Create some test data
    let user_id = create_test_user(&pool, "user@example.com", "password123", true).await;
    let client_id = create_client_for_user(&pool, &user_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;

    let request = Request::builder()
        .uri("/api/v1/admin/stats")
        .method("GET")
        .header("Authorization", format!("Bearer {}", session_token))
        .body(Body::empty())
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = parse_json_response(response.into_body()).await;

    assert!(body["users"].is_object());
    assert!(body["users"]["total"].as_i64().unwrap() >= 2); // admin + user + default admin
    assert!(body["devices"].is_object());
    assert!(body["notes"].is_object());
    assert_eq!(body["notes"]["total"], 2);
    assert!(body["storage"].is_object());

    pool.close().await;
}

// ========== User Login Tests ==========

#[tokio::test]
async fn test_user_login_success() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let email = "testuser@example.com";
    let password = "testpassword123";
    create_test_user(&pool, email, password, true).await;

    let request = Request::builder()
        .uri("/api/v1/user/login")
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "email": email,
                "password": password
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = parse_json_response(response.into_body()).await;
    assert!(body["sessionId"].is_string());
    assert!(body["expiresAt"].is_string());
    assert_eq!(body["user"]["email"], email);
    assert_eq!(body["user"]["isAdmin"], false);

    pool.close().await;
}

#[tokio::test]
async fn test_user_login_wrong_password() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let email = "testuser@example.com";
    create_test_user(&pool, email, "correctpassword", true).await;

    let request = Request::builder()
        .uri("/api/v1/user/login")
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "email": email,
                "password": "wrongpassword"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    pool.close().await;
}

#[tokio::test]
async fn test_user_login_nonexistent_user() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let request = Request::builder()
        .uri("/api/v1/user/login")
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "email": "nonexistent@example.com",
                "password": "password123"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    pool.close().await;
}

// ========== User Account Info Tests ==========

#[tokio::test]
async fn test_get_account_info_success() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let email = "testuser@example.com";
    let user_id = create_test_user(&pool, email, "password123", true).await;

    // Create session manually
    use jottery_server::db::SessionRepository;
    use jottery_server::models::CreateSessionParams;

    let session_token = uuid::Uuid::new_v4().to_string();
    let expires_at = chrono::Utc::now() + chrono::Duration::days(7);

    SessionRepository::create(
        &pool,
        CreateSessionParams {
            user_id: user_id.clone(),
            token: session_token.clone(),
            expires_at: expires_at.to_rfc3339(),
            user_agent: None,
            ip_address: None,
        },
    )
    .await
    .expect("Failed to create session");

    // Create some notes for this user
    let client_id = create_client_for_user(&pool, &user_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;

    let request = Request::builder()
        .uri("/api/v1/user/account")
        .method("GET")
        .header("Authorization", format!("Bearer {}", session_token))
        .body(Body::empty())
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = parse_json_response(response.into_body()).await;
    assert_eq!(body["email"], email);
    assert_eq!(body["noteCount"], 2);
    assert_eq!(body["attachmentCount"], 0);
    assert!(body["storageUsedBytes"].as_i64().unwrap() > 0, "notes take up space too");
    assert!(body["storageQuotaMb"].as_i64().unwrap() > 0);

    pool.close().await;
}

#[tokio::test]
async fn test_get_account_info_requires_authentication() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let request = Request::builder()
        .uri("/api/v1/user/account")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    pool.close().await;
}

// ========== Delete All Notes Tests ==========

#[tokio::test]
async fn test_delete_all_notes_success() {
    let pool = setup_test_db().await;

    let config = jottery_server::config::Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3030,
        max_payload_size: 5_242_880,
        cors_allowed_origins: None,
        session_expiry_days: 7,
        default_admin_email: "admin@localhost".to_string(),
        default_admin_password: None,
        argon2_m_cost: 19456,
        argon2_t_cost: 2,
        argon2_p_cost: 1,
        default_storage_quota_mb: 1000,
        default_max_upload_size_mb: 5,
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
        sealed_sync: false,
    };

    let (sync_broadcast, _) = broadcast::channel(100);
    let sse_tokens = jottery_server::api::sse::create_token_store();
    let app_state = Arc::new(jottery_server::AppState {
        pool: pool.clone(),
        sync_broadcast,
        config,
        sse_tokens,
        login_throttle: Default::default(),
        shutdown: Default::default(),
    });

    let app = jottery_server::app::build_app(app_state);

    let email = "testuser@example.com";
    let user_id = create_test_user(&pool, email, "password123", true).await;

    // Create session
    use jottery_server::db::SessionRepository;
    use jottery_server::models::CreateSessionParams;

    let session_token = uuid::Uuid::new_v4().to_string();
    let expires_at = chrono::Utc::now() + chrono::Duration::days(7);

    SessionRepository::create(
        &pool,
        CreateSessionParams {
            user_id: user_id.clone(),
            token: session_token.clone(),
            expires_at: expires_at.to_rfc3339(),
            user_agent: None,
            ip_address: None,
        },
    )
    .await
    .expect("Failed to create session");

    // Create notes
    let client_id = create_client_for_user(&pool, &user_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;
    create_note_for_user(&pool, &user_id, &client_id).await;

    // Verify notes exist
    let count_before = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM notes WHERE user_id = ?"
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count_before, 3);

    // Delete all notes
    let request = Request::builder()
        .uri("/api/v1/user/notes")
        .method("DELETE")
        .header("Authorization", format!("Bearer {}", session_token))
        .body(Body::empty())
        .unwrap();

    let response = app.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Verify notes are deleted
    let count_after = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM notes WHERE user_id = ?"
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count_after, 0);

    pool.close().await;
}

// ========== Counts for accounts that have moved to a sealed vault ==========

/// One account that has moved and one that hasn't, each with a note deleted for good,
/// and the first with every copy that isn't to be counted.
struct Counted {
    db: common::TestDb,
    app: axum::Router,
    moved: String,
    moved_key: String,
    legacy: String,
    legacy_key: String,
    admin: String,
}

async fn counted() -> Counted {
    use common::{fill_old_format, naming, put_sealed, sealed};

    let db = common::migrated_db().await;
    let app = common::app(&db.pool);
    let (moved, _, moved_key) = common::account(&db.pool).await;
    let (legacy, _, legacy_key) = common::account(&db.pool).await;
    for key in [&moved_key, &legacy_key] {
        fill_old_format(&app, key).await;
        // One in the bin, which the server can only see in the old format
        let mut binned = common::note("binned", "x", "2024-01-01T00:00:00Z");
        binned["deleted"] = json!(true);
        binned["deletedAt"] = json!("2024-01-01T00:00:00Z");
        common::push(&app, key, json!({ "notes": [binned] })).await;
    }
    common::moved(&app, &moved_key).await;

    // At generation 1: `n` with `f` already, and now two more notes, a version, a
    // search, a deleted note, and files that a version and nothing name
    let mut version = naming(sealed("version", "n:1", "v", &[]), &["of a version"]);
    version["noteId"] = json!("n");
    let mut gone = sealed("note", "gone", "r", &[]);
    gone["gone"] = json!(true);
    let items = [
        sealed("note", "a", "r", &[]),
        naming(sealed("note", "b", "r", &[]), &["f", "missing"]),
        sealed("search", "s", "r", &[]),
        version,
        gone,
    ];
    let files = ["of a version", "unused"];
    put_sealed(&db.pool, &moved, 1, items, &files).await;
    // The next copy, and one that an earlier move left
    common::prepare_move(&app, &moved_key).await;
    put_sealed(&db.pool, &moved, 5, [sealed("note", "x", "r", &[])], &["x"]).await;

    let admin = create_admin_user_and_session(&db.pool).await;
    Counted { db, app, moved, moved_key, legacy, legacy_key, admin }
}

impl Counted {
    async fn get(&self, uri: &str, bearer: &str) -> Value {
        let (status, body) = common::call(&self.app, "GET", uri, Some(bearer), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body
    }

    /// The counted size of the moved account's vault: its items, and three files.
    async fn vault_bytes(&self) -> i64 {
        let mut conn = self.db.pool.acquire().await.unwrap();
        let mut bytes = 3 * 40;
        for (kind, id) in [
            ("note", "n"),
            ("note", "a"),
            ("note", "b"),
            ("note", "gone"),
            ("search", "s"),
            ("version", "n:1"),
        ] {
            let size = jottery_server::db::ItemRepository::size(&mut conn, &self.moved, 1, kind, id)
                .await
                .unwrap();
            assert!(size > 0, "{kind} {id}");
            bytes += size;
        }
        bytes
    }
}

/// The text and tags of the old note, its version and the binned one, and the file.
const LEGACY_BYTES: i64 = (3 + 2) + (3 + 2) + (1 + 2) + 4;

#[tokio::test]
async fn an_account_sees_what_its_vault_in_use_holds() {
    let c = counted().await;

    let (_, token) = common::sign_in(&c.db.pool, &c.moved).await;
    let info = c.get("/api/v1/user/account", &token).await;
    // `n`, `a` and `b`, and the one file that they name and the server holds
    assert_eq!((&info["noteCount"], &info["attachmentCount"]), (&json!(3), &json!(1)));
    assert_eq!(info["storageUsedBytes"], c.vault_bytes().await);

    let (_, token) = common::sign_in(&c.db.pool, &c.legacy).await;
    let info = c.get("/api/v1/user/account", &token).await;
    assert_eq!((&info["noteCount"], &info["attachmentCount"]), (&json!(1), &json!(1)));
    assert_eq!(info["storageUsedBytes"], LEGACY_BYTES);
}

#[tokio::test]
async fn the_admin_dashboard_counts_each_account_where_its_notes_are() {
    let c = counted().await;

    let list = c.get("/api/v1/admin/users", &c.admin).await;
    let listed = |id: &str| {
        let users = list["users"].as_array().unwrap();
        users.iter().find(|user| user["id"] == id).unwrap()["noteCount"].clone()
    };
    assert_eq!((listed(&c.moved), listed(&c.legacy)), (json!(3), json!(1)));

    let stats = c.get(&format!("/api/v1/admin/users/{}", c.moved), &c.admin).await;
    assert_eq!(stats["stats"]["notes"]["count"], 3);
    assert_eq!(stats["stats"]["attachments"], json!({ "count": 1, "totalBytes": 40 }));
    let last_item: String =
        sqlx::query_scalar("SELECT max(received_at) FROM items WHERE user_id = ? AND generation = 1")
            .bind(&c.moved)
            .fetch_one(&c.db.pool)
            .await
            .unwrap();
    assert_eq!(stats["stats"]["lastSyncAt"], last_item);

    let stats = c.get(&format!("/api/v1/admin/users/{}", c.legacy), &c.admin).await;
    assert_eq!(stats["stats"]["notes"]["count"], 1);
    assert_eq!(stats["stats"]["attachments"], json!({ "count": 1, "totalBytes": 4 }));
    let last_note: String =
        sqlx::query_scalar("SELECT max(server_modified_at) FROM notes WHERE user_id = ?")
            .bind(&c.legacy)
            .fetch_one(&c.db.pool)
            .await
            .unwrap();
    assert_eq!(stats["stats"]["lastSyncAt"], last_note);

    let total = c.get("/api/v1/admin/stats", &c.admin).await;
    assert_eq!(total["notes"]["total"], 3 + 1);
    // An old file goes by the size its client gave, as before
    assert_eq!(total["storage"]["totalBytes"], c.vault_bytes().await + 4);
}

#[tokio::test]
async fn the_command_line_counts_the_same() {
    use jottery_server::services::AdminService;
    let c = counted().await;

    let stats = AdminService::get_stats(&c.db.pool).await.unwrap();

    assert_eq!((stats.total_notes, stats.deleted_notes), (3 + 1, 1));
    assert_eq!((stats.total_versions, stats.total_attachments), (1 + 1, 3 + 1));
    assert_eq!(stats.total_storage_bytes, c.vault_bytes().await + 4);
    let info = AdminService::get_user_info(&c.db.pool, &c.moved).await.unwrap();
    assert_eq!(info.note_count, 3);
}

#[tokio::test]
async fn a_devices_status_is_of_the_vault_in_use() {
    let c = counted().await;

    let moved = c.get("/api/v1/sync/status", &c.moved_key).await;
    assert_eq!(moved["noteCount"], 3);
    // With the binned one, as ever
    assert_eq!(c.get("/api/v1/sync/status", &c.legacy_key).await["noteCount"], 2);
}

#[tokio::test]
async fn an_emptied_account_counts_as_nothing() {
    let c = counted().await;
    // Even while its rows are being deleted
    sqlx::query("UPDATE vaults SET state = 'empty', key_id = NULL WHERE user_id = ?")
        .bind(&c.moved)
        .execute(&c.db.pool)
        .await
        .unwrap();

    let (_, token) = common::sign_in(&c.db.pool, &c.moved).await;
    let info = c.get("/api/v1/user/account", &token).await;
    for field in ["noteCount", "attachmentCount", "storageUsedBytes"] {
        assert_eq!(info[field], 0, "{field}");
    }
    let total = c.get("/api/v1/admin/stats", &c.admin).await;
    assert_eq!((&total["notes"]["total"], &total["storage"]["totalBytes"]), (&json!(1), &json!(4)));
}

#[tokio::test]
async fn the_last_change_is_the_item_with_the_highest_place() {
    let c = counted().await;
    // The server's clock was put back before the last one arrived
    let last: String = sqlx::query_scalar(
        "UPDATE items SET received_at = '2026-01-01T00:00:00+00:00'
         WHERE user_id = ?1 AND generation = 1
           AND seq = (SELECT max(seq) FROM items WHERE user_id = ?1 AND generation = 1)
         RETURNING received_at",
    )
    .bind(&c.moved)
    .fetch_one(&c.db.pool)
    .await
    .unwrap();

    let status = c.get("/api/v1/sync/status", &c.moved_key).await;
    assert_eq!(status["serverLastModified"], last);
}
