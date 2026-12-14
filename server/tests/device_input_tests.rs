// A device's name and type are checked the same way wherever they come in:
// registration, cloning and an admin's rename.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::json;

struct Fixture {
    _db: TestDb,
    app: axum::Router,
    email: String,
    password: String,
    api_key: String,
    device_id: String,
    admin_session: String,
}

async fn setup() -> Fixture {
    let db = migrated_db().await;
    let app = app(&db.pool);

    let email = format!("{}@example.com", new_id());
    let password = random_password();
    let user_id = create_user(&db.pool, &email, &password).await;
    let (device_id, api_key) = create_device(&db.pool, &user_id).await;

    let admin_email = format!("{}@example.com", new_id());
    let admin_password = random_password();
    let admin = create_user(&db.pool, &admin_email, &admin_password).await;
    sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
        .bind(&admin)
        .execute(&db.pool)
        .await
        .unwrap();
    let (_, body) = call(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(json!({ "email": admin_email, "password": admin_password })),
    )
    .await;

    Fixture {
        admin_session: body["sessionId"].as_str().unwrap().to_string(),
        _db: db,
        app,
        email,
        password,
        api_key,
        device_id,
    }
}

#[tokio::test]
async fn an_admin_rename_is_checked_like_registration() {
    let f = setup().await;
    let uri = format!("/api/v1/admin/devices/{}", f.device_id);

    for name in ["x".repeat(300), "bad\u{0007}name".to_string(), "<script>x</script>".to_string()] {
        let (status, _) = call(&f.app, "PATCH", &uri, Some(&f.admin_session), Some(json!({ "name": name }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
    }

    let (status, _) =
        call(&f.app, "PATCH", &uri, Some(&f.admin_session), Some(json!({ "name": "Laptop" }))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_device_type_must_be_short_and_plain() {
    let f = setup().await;

    for device_type in ["x".repeat(100), "web\u{0000}".to_string(), "<img src=x>".to_string()] {
        let (status, _) = call(
            &f.app,
            "POST",
            "/api/v1/auth/register-device",
            None,
            Some(json!({ "email": f.email, "password": f.password, "deviceName": "Phone", "deviceType": device_type })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "register: {device_type:?}");

        let (status, _) = call(
            &f.app,
            "POST",
            "/api/v1/auth/clone-device",
            None,
            Some(json!({ "apiKey": f.api_key, "deviceName": "Phone", "deviceType": device_type })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "clone: {device_type:?}");
    }

    for device_type in ["web", "ios", "tui", "android", ""] {
        let (status, body) = call(
            &f.app,
            "POST",
            "/api/v1/auth/register-device",
            None,
            Some(json!({ "email": f.email, "password": f.password, "deviceName": "Phone", "deviceType": device_type })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{device_type:?}: {body}");
    }
}
