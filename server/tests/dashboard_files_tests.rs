// How the server sends the admin dashboard and user portal: where it finds
// them, the headers that protect them, how long a browser may keep them, and a
// 404 for an asset that isn't there.

mod common;

use axum::{body::Body, http::Request, Router};
use common::*;
use jottery_server::config::Config;
use std::path::PathBuf;
use tower::ServiceExt;

/// A dashboard bundle of our own, so the tests don't depend on `admin/dist`
/// having been built.
fn bundle() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dist-{}", new_id()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><title>bundle</title>").unwrap();
    std::fs::write(dir.join("assets/index-abc123.js"), "console.log(1)").unwrap();
    dir
}

async fn dashboard_app() -> (TestDb, Router) {
    let db = migrated_db().await;
    let config = Config { admin_dist_dir: bundle(), ..test_config() };
    let app = app_with(&db.pool, config);
    (db, app)
}

async fn get(app: &Router, uri: &str) -> (axum::http::StatusCode, axum::http::HeaderMap, String) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

fn header(headers: &axum::http::HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .map(|value| value.to_str().unwrap().to_string())
        .unwrap_or_default()
}

#[tokio::test]
async fn the_dashboard_is_served_from_the_configured_directory() {
    let (_db, app) = dashboard_app().await;

    for path in ["/admin/", "/user/", "/admin/users", "/user/account"] {
        let (status, _, body) = get(&app, path).await;
        assert_eq!(status, 200, "{path}");
        assert!(body.contains("<title>bundle</title>"), "{path}: {body}");
    }
}

#[tokio::test]
async fn a_missing_asset_is_a_404_not_the_page() {
    let (_db, app) = dashboard_app().await;

    for path in ["/admin/assets/index-old.js", "/user/assets/index-old.js"] {
        let (status, _, body) = get(&app, path).await;
        assert_eq!(status, 404, "{path}");
        assert!(!body.contains("<title>bundle</title>"), "{path}");
    }

    let (status, _, body) = get(&app, "/admin/assets/index-abc123.js").await;
    assert_eq!(status, 200);
    assert_eq!(body, "console.log(1)");
}

#[tokio::test]
async fn hashed_assets_are_cached_and_the_page_is_revalidated() {
    let (_db, app) = dashboard_app().await;

    for path in ["/admin/assets/index-abc123.js", "/user/assets/index-abc123.js"] {
        let (_, headers, _) = get(&app, path).await;
        assert_eq!(header(&headers, "cache-control"), "public, max-age=31536000, immutable", "{path}");
    }
    for path in ["/admin/", "/user/account"] {
        let (_, headers, _) = get(&app, path).await;
        assert_eq!(header(&headers, "cache-control"), "no-cache", "{path}");
    }

    // A 404 must not be kept for a year
    let (_, headers, _) = get(&app, "/admin/assets/index-old.js").await;
    assert_ne!(header(&headers, "cache-control"), "public, max-age=31536000, immutable");

    // API responses still aren't stored
    let (_, headers, _) = get(&app, "/api/v1/user/account").await;
    assert!(header(&headers, "cache-control").contains("no-store"));
}

#[tokio::test]
async fn the_dashboard_policy_sets_the_directives_that_have_no_fallback() {
    let (_db, app) = dashboard_app().await;

    for path in ["/admin/", "/user/"] {
        let (_, headers, _) = get(&app, path).await;
        let csp = header(&headers, "content-security-policy");
        for directive in [
            "default-src 'self'",
            "script-src 'self'",
            "style-src 'self'",
            "object-src 'none'",
            "base-uri 'self'",
            "form-action 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(csp.contains(directive), "{path}: {directive} missing from {csp}");
        }
        assert!(!csp.contains("style-src 'self' 'unsafe-inline'"), "{csp}");

        assert_eq!(header(&headers, "referrer-policy"), "no-referrer");
        assert_eq!(
            header(&headers, "permissions-policy"),
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
        );
    }
}

#[tokio::test]
async fn the_default_directory_is_the_one_beside_the_server_source() {
    let config = Config::from_lookup(|_| None);
    assert_eq!(
        config.admin_dist_dir,
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("admin/dist")
    );

    let config = Config::from_lookup(|name| (name == "ADMIN_DIST_DIR").then(|| "/srv/dist".to_string()));
    assert_eq!(config.admin_dist_dir, PathBuf::from("/srv/dist"));
}
