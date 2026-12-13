// An event stream is held open for as long as the client likes and doesn't count
// against the in-flight request cap, so the number one device or one account can
// hold has its own limit. And a stream that falls behind must say so: a missed
// "pull" is the one thing the stream exists to prevent.

mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::Response,
    Router,
};
use common::*;
use http_body_util::BodyExt;
use jottery_server::{
    api::sse::{create_token_store, MAX_STREAMS_PER_DEVICE, MAX_STREAMS_PER_USER},
    app::build_app,
    AppState, SyncBroadcast, SyncNotification,
};
use sqlx::SqlitePool;
use std::{sync::Arc, time::Duration};
use tokio::sync::broadcast;
use tower::ServiceExt;

async fn token(app: &Router, key: &str) -> String {
    let (status, body) = call(app, "GET", "/api/v1/sync/events/token", Some(key), None).await;
    assert_eq!(status, StatusCode::OK);
    body["token"].as_str().unwrap().to_string()
}

async fn connect(app: &Router, token: &str) -> Response {
    let uri = format!("/api/v1/sync/events?token={token}");
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn user_with_device(pool: &SqlitePool) -> (String, String, String) {
    let user = create_user(pool, &format!("{}@example.com", new_id()), &random_password()).await;
    let (device, key) = create_device(pool, &user).await;
    (user, device, key)
}

#[tokio::test]
async fn a_device_can_hold_only_so_many_streams() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let (_, _, key) = user_with_device(&db.pool).await;
    let token = token(&app, &key).await;

    let mut open = Vec::new();
    for _ in 0..MAX_STREAMS_PER_DEVICE {
        let stream = connect(&app, &token).await;
        assert_eq!(stream.status(), StatusCode::OK);
        open.push(stream);
    }

    let refused = connect(&app, &token).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers().contains_key("retry-after"));
    let body: serde_json::Value =
        serde_json::from_slice(&refused.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["code"], "rate_limited");
}

#[tokio::test]
async fn closing_a_stream_makes_room_for_another() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let (_, _, key) = user_with_device(&db.pool).await;
    let token = token(&app, &key).await;

    let mut open = Vec::new();
    for _ in 0..MAX_STREAMS_PER_DEVICE {
        open.push(connect(&app, &token).await);
    }
    assert_eq!(connect(&app, &token).await.status(), StatusCode::TOO_MANY_REQUESTS);

    drop(open.pop());

    assert_eq!(connect(&app, &token).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_refused_stream_takes_no_place() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let (_, _, key) = user_with_device(&db.pool).await;
    let token = token(&app, &key).await;

    let mut open = Vec::new();
    for _ in 0..MAX_STREAMS_PER_DEVICE {
        open.push(connect(&app, &token).await);
    }
    for _ in 0..3 {
        assert_eq!(connect(&app, &token).await.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    drop(open.pop());

    assert_eq!(connect(&app, &token).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_account_can_hold_only_so_many_streams_across_its_devices() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let (user, _, first_key) = user_with_device(&db.pool).await;
    let (_, _, bystander_key) = user_with_device(&db.pool).await;

    let mut keys = vec![first_key];
    while keys.len() * MAX_STREAMS_PER_DEVICE <= MAX_STREAMS_PER_USER {
        keys.push(create_device(&db.pool, &user).await.1);
    }

    let mut open = Vec::new();
    let mut refused = 0;
    for key in &keys {
        let token = token(&app, key).await;
        for _ in 0..MAX_STREAMS_PER_DEVICE {
            let stream = connect(&app, &token).await;
            match stream.status() {
                StatusCode::OK => open.push(stream),
                StatusCode::TOO_MANY_REQUESTS => refused += 1,
                other => panic!("unexpected status {other}"),
            }
        }
    }

    assert_eq!(open.len(), MAX_STREAMS_PER_USER);
    assert_eq!(refused, keys.len() * MAX_STREAMS_PER_DEVICE - MAX_STREAMS_PER_USER);

    // Another account is not affected
    let token = token(&app, &bystander_key).await;
    assert_eq!(connect(&app, &token).await.status(), StatusCode::OK);
}

/// The first frame of a stream, or None if nothing arrives in time.
async fn first_frame(stream: Response) -> Option<String> {
    let mut body = stream.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame()).await.ok()??;
    let bytes = frame.unwrap().into_data().unwrap();
    Some(String::from_utf8(bytes.to_vec()).unwrap())
}

fn app_with_channel(pool: &SqlitePool, capacity: usize) -> (Router, SyncBroadcast) {
    let (sync_broadcast, _) = broadcast::channel(capacity);
    let app = build_app(Arc::new(AppState {
        pool: pool.clone(),
        config: test_config(),
        sync_broadcast: sync_broadcast.clone(),
        sse_tokens: create_token_store(),
        login_throttle: Default::default(),
        shutdown: Default::default(),
    }));
    (app, sync_broadcast)
}

#[tokio::test]
async fn a_stream_that_falls_behind_is_told_to_pull() {
    let db = migrated_db().await;
    let (app, channel) = app_with_channel(&db.pool, 4);
    let (_, _, key) = user_with_device(&db.pool).await;
    let token = token(&app, &key).await;
    let stream = connect(&app, &token).await;
    assert_eq!(stream.status(), StatusCode::OK);

    // More than the channel holds, all about somebody else: whatever this device
    // missed is gone, and it can't know that none of it was its own.
    for _ in 0..10 {
        channel
            .send(SyncNotification {
                user_id: "someone-else".to_string(),
                source_client_id: "their-device".to_string(),
            })
            .unwrap();
    }

    let frame = first_frame(stream).await.expect("nothing was sent after the stream lagged");
    assert!(frame.contains("event: sync"), "{frame}");
    assert!(frame.contains("data: pull"), "{frame}");
}

#[tokio::test]
async fn a_stream_hears_about_another_device_of_the_same_account() {
    let db = migrated_db().await;
    let (app, channel) = app_with_channel(&db.pool, 4);
    let (user, _, key) = user_with_device(&db.pool).await;
    let token = token(&app, &key).await;
    let stream = connect(&app, &token).await;

    channel
        .send(SyncNotification { user_id: user, source_client_id: "another-device".to_string() })
        .unwrap();

    let frame = first_frame(stream).await.expect("no notification arrived");
    assert!(frame.contains("data: pull"), "{frame}");
}
