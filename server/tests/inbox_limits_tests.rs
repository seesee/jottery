// The inbox item limit holds when submissions arrive together, and a token is
// found by index rather than a scan of every account.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::json;

async fn token_for(app: &axum::Router, email: &str, password: &str) -> String {
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/user/login",
        None,
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let session = body["sessionId"].as_str().unwrap().to_string();

    let (status, body) = call(app, "POST", "/api/v1/user/inbox-token", Some(&session), None).await;
    assert!(status.is_success(), "{status} {body}");
    body["token"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submissions_sent_together_cannot_overshoot_the_item_limit() {
    let db = migrated_db().await;
    let app = app(&db.pool);
    let email = format!("{}@example.com", new_id());
    let password = random_password();
    let user_id = create_user(&db.pool, &email, &password).await;
    sqlx::query("UPDATE users SET inbox_max_items = 3 WHERE id = ?")
        .bind(&user_id)
        .execute(&db.pool)
        .await
        .unwrap();
    let token = token_for(&app, &email, &password).await;

    let submissions = (0..12).map(|n| {
        let app = app.clone();
        let token = token.clone();
        tokio::spawn(async move {
            call(&app, "POST", "/api/v1/inbox", Some(&token), Some(json!({ "content": format!("item {n}") })))
                .await
                .0
        })
    });
    let statuses: Vec<StatusCode> = futures::future::join_all(submissions)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM inbox_items WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(stored, 3, "statuses: {statuses:?}");
    assert_eq!(statuses.iter().filter(|s| s.is_success()).count(), 3, "{statuses:?}");
    assert!(
        statuses.iter().all(|s| s.is_success() || *s == StatusCode::TOO_MANY_REQUESTS),
        "{statuses:?}"
    );
}

#[tokio::test]
async fn an_inbox_token_is_looked_up_by_index() {
    let db = migrated_db().await;

    let plan: Vec<String> = sqlx::query_as::<_, (i64, i64, i64, String)>(
        "EXPLAIN QUERY PLAN SELECT id FROM users WHERE inbox_token_hash = 'x'",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.3)
    .collect();

    assert!(
        plan.iter().any(|step| step.contains("USING INDEX") || step.contains("USING COVERING INDEX")),
        "{plan:?}"
    );
}
