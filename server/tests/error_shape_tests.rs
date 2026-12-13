// Every error from the API has one shape, `{ "error": "..." }`, whoever produced
// it: a handler, an auth layer, or the framework refusing a request it couldn't
// read. Clients shouldn't need a second parser for the requests they got wrong.

mod common;

use axum::{
    body::Body,
    http::{header::CONTENT_TYPE, Request, StatusCode},
    Router,
};
use common::*;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

/// Send a request and return its status, content type and raw body.
async fn send(app: &Router, request: Request<Body>) -> (StatusCode, String, Vec<u8>) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = response.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, content_type, body)
}

fn assert_error_shape(content_type: &str, body: &[u8]) {
    assert!(content_type.starts_with("application/json"), "content type {content_type:?}");
    let value: Value = serde_json::from_slice(body)
        .unwrap_or_else(|_| panic!("not JSON: {:?}", String::from_utf8_lossy(body)));
    let message = value["error"].as_str().expect("no error string");
    assert!(!message.is_empty());
}

fn login(content_type: &str, body: &'static str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_400_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);

    let (status, content_type, body) = send(&app, login("application/json", "{\"email\": ")).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn a_body_missing_a_field_is_a_422_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);

    let (status, content_type, body) =
        send(&app, login("application/json", "{\"email\": \"a@example.com\"}")).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn the_wrong_content_type_is_a_415_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);

    let (status, content_type, body) = send(&app, login("text/plain", "{}")).await;

    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn a_missing_query_parameter_is_a_400_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let request = Request::builder().uri("/api/v1/sync/events").body(Body::empty()).unwrap();

    let (status, content_type, body) = send(&app, request).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn the_wrong_method_is_a_405_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let request = Request::builder()
        .method("PUT")
        .uri("/api/v1/auth/login")
        .body(Body::empty())
        .unwrap();

    let (status, content_type, body) = send(&app, request).await;

    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn a_body_over_the_limit_is_a_413_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let huge: &'static str = Box::leak(format!("{{\"email\": \"{}\"}}", "a".repeat(100_000)).into_boxed_str());

    let (status, content_type, body) = send(&app, login("application/json", huge)).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn a_request_without_credentials_is_a_401_in_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);

    for uri in [
        "/api/v1/sync/status",
        "/api/v1/sync/events/token",
        "/api/v1/user/account",
        "/api/v1/admin/me",
        "/api/v1/inbox/status",
    ] {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let (status, content_type, body) = send(&app, request).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_error_shape(&content_type, &body);
    }
}

#[tokio::test]
async fn an_unknown_api_path_has_the_error_shape() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let request = Request::builder().uri("/api/v1/nothing-here").body(Body::empty()).unwrap();

    let (status, content_type, body) = send(&app, request).await;

    // Which status is the router's business (today its fallback sits behind an
    // auth layer); the shape is what this checks.
    assert!(status.is_client_error(), "{status}");
    assert_error_shape(&content_type, &body);
}

#[tokio::test]
async fn a_handlers_own_error_is_left_as_it_was() {
    let db = migrated_db().await;
    let app = app(&db.pool);

    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(serde_json::json!({ "email": "nobody@example.com", "password": random_password() })),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, serde_json::json!({ "error": "Unauthorized" }));
}

#[tokio::test]
async fn a_successful_response_is_left_alone() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let request = Request::builder().uri("/health").body(Body::empty()).unwrap();

    let (status, _, body) = send(&app, request).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"OK");
}
