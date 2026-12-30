// A refusal has to reach a client that is still sending. Over real connections: with a
// request made in memory there is no connection to lose.

mod common;

use axum::http::StatusCode;
use common::*;
use jottery_server::{api::v2::items_body_limit, config::Config};
use serde_json::Value;
use std::{io, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const MB: usize = 1024 * 1024;

/// Only so that a test that would wait for ever fails instead.
const STUCK: Duration = Duration::from_secs(60);

struct Fixture {
    db: TestDb,
    address: SocketAddr,
    user: String,
    device: String,
    key: String,
    vault: (i64, String),
}

impl Fixture {
    fn file_uri(&self) -> String {
        let (generation, key_id) = &self.vault;
        format!("/api/v2/blobs/f?generation={generation}&keyId={key_id}")
    }

    async fn run(&self, sql: &'static str, id: &str) {
        sqlx::query(sql).bind(id).execute(&self.db.pool).await.unwrap();
    }
}

async fn setup() -> Fixture {
    setup_with(test_config()).await
}

/// The server on a real port, and an account with a limit of 1 MB for an upload.
async fn setup_with(config: Config) -> Fixture {
    let db = migrated_db().await;
    let app = app_with(&db.pool, config);
    let email = format!("{}@example.com", new_id());
    let user = create_user(&db.pool, &email, &random_password()).await;
    let (device, key) = create_device(&db.pool, &user).await;
    let vault = ready_vault(&app, &key).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await
    });

    let f = Fixture { db, address, user, device, key, vault };
    f.run("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?", &f.user).await;
    f
}

fn head(method: &str, uri: &str, key: &str, length: usize) -> String {
    format!(
        "{method} {uri} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {key}\r\n\
         Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
    )
}

/// One answer, and nothing after it.
async fn read_answer(stream: &mut TcpStream) -> io::Result<(StatusCode, Value)> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await?);
    }
    let head = String::from_utf8(head).unwrap().to_lowercase();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

/// Send a whole request before reading any of the answer, as many HTTP clients do.
async fn write_then_read(
    f: &Fixture,
    method: &str,
    uri: &str,
    key: &str,
    length: usize,
) -> io::Result<(StatusCode, Value)> {
    let exchange = async {
        let mut stream = TcpStream::connect(f.address).await?;
        stream.write_all(head(method, uri, key, length).as_bytes()).await?;
        stream.write_all(&vec![b'x'; length]).await?;
        read_answer(&mut stream).await
    };
    tokio::time::timeout(STUCK, exchange).await.expect("no end to the request")
}

#[tokio::test]
async fn a_client_that_sends_a_large_file_first_sees_that_it_is_too_large() {
    let f = setup().await;

    let (status, body) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, 3 * MB).await.expect("no answer");

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body["error"].is_string(), "{body}");
}

#[tokio::test]
async fn it_sees_that_the_vault_has_changed() {
    let f = setup().await;
    let uri = format!("/api/v2/blobs/f?generation=9&keyId={}", f.vault.1);

    let (status, body) =
        write_then_read(&f, "PUT", &uri, &f.key, 3 * MB).await.expect("no answer");

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "vault_changed");
}

#[tokio::test]
async fn it_sees_that_its_key_is_no_longer_good() {
    let f = setup().await;

    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), "unknown", 3 * MB).await.expect("no answer");
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    f.run("UPDATE clients SET is_active = 0 WHERE id = ?", &f.device).await;
    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, 3 * MB).await.expect("no answer");
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn it_sees_that_its_account_is_deactivated() {
    let f = setup().await;
    f.run("UPDATE users SET is_active = 0 WHERE id = ?", &f.user).await;

    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, 3 * MB).await.expect("no answer");

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn every_route_with_a_body_gets_its_refusal_through() {
    let f = setup().await;
    for (method, uri, length, expected) in [
        ("PUT", "/api/v2/vault/key", 3 * MB, StatusCode::PAYLOAD_TOO_LARGE),
        ("POST", "/api/v2/vault/next", 3 * MB, StatusCode::PAYLOAD_TOO_LARGE),
        ("POST", "/api/v2/sync/pull", 3 * MB, StatusCode::PAYLOAD_TOO_LARGE),
        ("POST", "/api/v2/vault/next/commit", 20 * MB, StatusCode::PAYLOAD_TOO_LARGE),
        ("PUT", "/api/v2/vault/next/blobs/f?moveId=none", 3 * MB, StatusCode::CONFLICT),
        // Not even a route's own method
        ("PUT", "/api/v2/sync/push", 3 * MB, StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let (status, _) = write_then_read(&f, method, uri, &f.key, length)
            .await
            .unwrap_or_else(|e| panic!("no answer from {method} {uri}: {e}"));
        assert_eq!(status, expected, "{method} {uri}");
    }
}

#[tokio::test]
async fn a_push_over_the_body_limit_sees_that_it_is_too_large() {
    let config = Config { max_payload_size: MB, max_note_content_size: MB, ..test_config() };
    let limit = items_body_limit(&config);
    let f = setup_with(config).await;

    for uri in ["/api/v2/sync/push", "/api/v2/vault/next/items"] {
        let method = if uri.ends_with("push") { "POST" } else { "PUT" };
        let (status, _) =
            write_then_read(&f, method, uri, &f.key, limit + 3 * MB).await.expect("no answer");
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
    }
}

#[tokio::test]
async fn a_client_that_reads_while_it_sends_is_answered_at_once_and_can_go_on() {
    let f = setup().await;
    let mut stream = TcpStream::connect(f.address).await.unwrap();
    let length = 3 * MB;

    // Enough to be refused, but not all of it: the rest goes only after the answer
    let sent = 2 * MB;
    let exchange = async {
        stream.write_all(head("PUT", &f.file_uri(), &f.key, length).as_bytes()).await?;
        stream.write_all(&vec![b'x'; sent]).await?;
        let refusal = read_answer(&mut stream).await?;
        stream.write_all(&vec![b'x'; length - sent]).await?;

        // The connection is as good as new
        stream.write_all(head("GET", "/api/v2/vault", &f.key, 0).as_bytes()).await?;
        io::Result::Ok((refusal, read_answer(&mut stream).await?))
    };
    let (refusal, next) =
        tokio::time::timeout(STUCK, exchange).await.expect("no answer").unwrap();

    assert_eq!(refusal.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(next.0, StatusCode::OK);
    assert_eq!(next.1["state"], "ready");
}

#[tokio::test]
async fn a_caller_the_server_does_not_know_is_cut_off_much_sooner() {
    let f = setup().await;

    // Far less than a device may send, and refused all the same
    let refused = write_then_read(&f, "PUT", &f.file_uri(), "unknown", 40 * MB).await;
    assert!(refused.is_err(), "the server read it all: {refused:?}");

    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, 40 * MB).await.expect("no answer");
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_device_that_sends_more_than_any_upload_may_take_is_cut_off() {
    let config = Config { max_payload_size: MB, max_note_content_size: MB, ..test_config() };
    let most = items_body_limit(&config);
    let f = setup_with(config).await;

    let refused = write_then_read(&f, "PUT", &f.file_uri(), &f.key, most + 40 * MB).await;

    assert!(refused.is_err(), "the server read it all: {refused:?}");
}
