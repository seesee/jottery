// A refusal has to reach a client that is still sending. Over real connections: with a
// request made in memory there is no connection to lose.

mod common;

use axum::{
    http::StatusCode,
    middleware::{from_fn_with_state, map_response},
    routing::put,
    Router,
};
use common::*;
use jottery_server::{
    api::v2::items_body_limit,
    config::Config,
    request_limits::{enforce, RequestLimits},
    unread_body::{discard, mark_device, Bounds, UnreadBodies},
};
use serde_json::Value;
use std::{future::Future, io, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream},
};

const MB: usize = 1024 * 1024;

/// How long an exchange may take before the test fails.
const STUCK: Duration = Duration::from_secs(60);

/// What the system may hold of a body at either end. Left to itself Linux takes several
/// MB, so that a client could send all of a refused body before the connection is reset,
/// and still read the answer that came before that.
const SOCKET_BUFFER: u32 = 64 * 1024;

/// Far more than fits in the buffers, and less than is read for a caller without a key.
const LARGE: usize = 7 * MB;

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

    let address = serve(app);
    let f = Fixture { db, address, user, device, key, vault };
    f.run("UPDATE users SET max_upload_size_mb = 1 WHERE id = ?", &f.user).await;
    f
}

/// The app on a real port.
fn serve(app: Router) -> SocketAddr {
    let socket = TcpSocket::new_v4().unwrap();
    // Connections get the listener's
    socket.set_recv_buffer_size(SOCKET_BUFFER).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(64).unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await
    });
    address
}

async fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    let socket = TcpSocket::new_v4()?;
    socket.set_send_buffer_size(SOCKET_BUFFER)?;
    socket.connect(address).await
}

fn head(method: &str, uri: &str, key: &str, length: usize) -> String {
    head_with(method, uri, key, &format!("Content-Length: {length}\r\n"))
}

/// As `head`, with these lines in place of the length.
fn head_with(method: &str, uri: &str, key: &str, lines: &str) -> String {
    format!(
        "{method} {uri} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {key}\r\n\
         Content-Type: application/json\r\n{lines}\r\n"
    )
}

/// `length` bytes, in chunks.
fn chunked(length: usize) -> Vec<u8> {
    const CHUNK: usize = 64 * 1024;
    let mut body = Vec::new();
    for from in (0..length).step_by(CHUNK) {
        let size = CHUNK.min(length - from);
        body.extend(format!("{size:x}\r\n").into_bytes());
        body.extend(vec![b'x'; size]);
        body.extend(b"\r\n");
    }
    body.extend(b"0\r\n\r\n");
    body
}

/// Only so that nothing waits for ever.
async fn in_time<T>(exchange: impl Future<Output = T>) -> T {
    tokio::time::timeout(STUCK, exchange).await.expect("no end to the exchange")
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
    write_all_then_read(f, &head(method, uri, key, length), &vec![b'x'; length]).await
}

async fn write_all_then_read(
    f: &Fixture,
    head: &str,
    body: &[u8],
) -> io::Result<(StatusCode, Value)> {
    in_time(async {
        let mut stream = connect(f.address).await?;
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(body).await?;
        read_answer(&mut stream).await
    })
    .await
}

#[tokio::test]
async fn a_client_that_sends_a_large_file_first_sees_that_it_is_too_large() {
    let f = setup().await;

    let (status, body) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, LARGE).await.expect("no answer");

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body["error"].is_string(), "{body}");
}

#[tokio::test]
async fn it_sees_that_the_vault_has_changed() {
    let f = setup().await;
    let uri = format!("/api/v2/blobs/f?generation=9&keyId={}", f.vault.1);

    let (status, body) =
        write_then_read(&f, "PUT", &uri, &f.key, LARGE).await.expect("no answer");

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "vault_changed");
}

#[tokio::test]
async fn it_sees_that_its_key_is_no_longer_good() {
    let f = setup().await;

    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), "unknown", LARGE).await.expect("no answer");
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    f.run("UPDATE clients SET is_active = 0 WHERE id = ?", &f.device).await;
    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, LARGE).await.expect("no answer");
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn it_sees_that_its_account_is_deactivated() {
    let f = setup().await;
    f.run("UPDATE users SET is_active = 0 WHERE id = ?", &f.user).await;

    let (status, _) =
        write_then_read(&f, "PUT", &f.file_uri(), &f.key, LARGE).await.expect("no answer");

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn every_route_with_a_body_gets_its_refusal_through() {
    let f = setup().await;
    for (method, uri, length, expected) in [
        ("PUT", "/api/v2/vault/key", LARGE, StatusCode::PAYLOAD_TOO_LARGE),
        ("POST", "/api/v2/vault/next", LARGE, StatusCode::PAYLOAD_TOO_LARGE),
        ("POST", "/api/v2/sync/pull", LARGE, StatusCode::PAYLOAD_TOO_LARGE),
        ("POST", "/api/v2/vault/next/commit", 20 * MB, StatusCode::PAYLOAD_TOO_LARGE),
        ("PUT", "/api/v2/vault/next/blobs/f?moveId=none", LARGE, StatusCode::CONFLICT),
        // Not even a route's own method
        ("PUT", "/api/v2/sync/push", LARGE, StatusCode::METHOD_NOT_ALLOWED),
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
            write_then_read(&f, method, uri, &f.key, limit + LARGE).await.expect("no answer");
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
    }
}

#[tokio::test]
async fn a_client_that_reads_while_it_sends_is_answered_at_once_and_can_go_on() {
    let f = setup().await;
    let mut stream = connect(f.address).await.unwrap();
    let length = LARGE;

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
    let (refusal, next) = in_time(exchange).await.unwrap();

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

#[tokio::test]
async fn a_client_behind_a_proxy_is_answered_as_well() {
    let f = setup().await;
    let lines = format!("Content-Length: {LARGE}\r\nX-Forwarded-For: 192.0.2.1\r\n");
    for (key, expected) in
        [(f.key.as_str(), StatusCode::PAYLOAD_TOO_LARGE), ("unknown", StatusCode::UNAUTHORIZED)]
    {
        let head = head_with("PUT", &f.file_uri(), key, &lines);
        let (status, _) =
            write_all_then_read(&f, &head, &vec![b'x'; LARGE]).await.expect("no answer");
        assert_eq!(status, expected);
    }
}

#[tokio::test]
async fn a_body_of_unknown_length_is_read_to_its_end_too() {
    let f = setup().await;
    let head = head_with("PUT", &f.file_uri(), &f.key, "Transfer-Encoding: chunked\r\n");

    let (refusal, next) = in_time(async {
        let mut stream = connect(f.address).await?;
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&chunked(LARGE)).await?;
        let refusal = read_answer(&mut stream).await?;
        stream.write_all(self::head("GET", "/api/v2/vault", &f.key, 0).as_bytes()).await?;
        io::Result::Ok((refusal, read_answer(&mut stream).await?))
    })
    .await
    .expect("no answer");

    assert_eq!(refusal.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(next.0, StatusCode::OK);
}

#[tokio::test]
async fn a_client_that_asks_first_is_not_told_to_send_a_refused_body() {
    let f = setup().await;
    for proxy in ["", "X-Forwarded-For: 192.0.2.1\r\n"] {
        let lines = format!("Content-Length: {LARGE}\r\nExpect: 100-continue\r\n{proxy}");
        let head = head_with("PUT", &f.file_uri(), "unknown", &lines);

        let answer = in_time(async {
            let mut stream = connect(f.address).await?;
            stream.write_all(head.as_bytes()).await?;
            let answer = read_answer(&mut stream).await?;
            // Nor does the server wait for it
            let mut rest = Vec::new();
            stream.read_to_end(&mut rest).await?;
            assert!(rest.is_empty());
            io::Result::Ok(answer)
        })
        .await
        .expect("no answer");

        // Not 100, which would come before it
        assert_eq!(answer.0, StatusCode::UNAUTHORIZED, "{proxy}");
    }
}

#[tokio::test]
async fn a_client_that_asked_and_was_told_to_send_gets_its_refusal() {
    let f = setup().await;
    let lines = format!("Content-Length: {LARGE}\r\nExpect: 100-continue\r\n");
    let head = head_with("PUT", &f.file_uri(), &f.key, &lines);

    let (go_on, refusal) = in_time(async {
        let mut stream = connect(f.address).await?;
        stream.write_all(head.as_bytes()).await?;
        let go_on = read_answer(&mut stream).await?;
        stream.write_all(&vec![b'x'; LARGE]).await?;
        io::Result::Ok((go_on, read_answer(&mut stream).await?))
    })
    .await
    .expect("no answer");

    assert_eq!(go_on.0, StatusCode::CONTINUE);
    assert_eq!(refusal.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_client_that_hangs_up_gives_its_places_back() {
    // Only one request at a time, and no other way to end than the client's leaving
    let ages = Duration::from_secs(60 * 60);
    let bounds = Bounds { bytes: u64::MAX, idle: ages, total: ages };
    let refuse = || put(|| async { StatusCode::PAYLOAD_TOO_LARGE });
    let app = Router::new()
        .route("/api/v2/blobs/device", refuse())
        .layer(map_response(mark_device))
        .route("/api/v2/blobs/stranger", refuse())
        .layer(from_fn_with_state(
            UnreadBodies::new(bounds, bounds, 1, Default::default()),
            discard,
        ))
        .layer(from_fn_with_state(RequestLimits::new(1, 1, ages, ages), enforce));
    let address = serve(app);

    for uri in ["/api/v2/blobs/device", "/api/v2/blobs/stranger"] {
        for proxy in ["", "X-Forwarded-For: 192.0.2.1\r\n"] {
            let lines = format!("Content-Length: {LARGE}\r\n{proxy}");
            let mut stream = connect(address).await.unwrap();
            stream.write_all(head_with("PUT", uri, "", &lines).as_bytes()).await.unwrap();
            stream.write_all(&vec![b'x'; MB]).await.unwrap();
            if proxy.is_empty() {
                let answer = in_time(read_answer(&mut stream)).await.unwrap();
                assert_eq!(answer.0, StatusCode::PAYLOAD_TOO_LARGE);
            }
            drop(stream);

            // Refused for want of a place until the server has seen it leave
            in_time(async {
                loop {
                    let mut next = connect(address).await.unwrap();
                    next.write_all(head("PUT", uri, "", 0).as_bytes()).await.unwrap();
                    let (status, _) = read_answer(&mut next).await.unwrap();
                    if status == StatusCode::PAYLOAD_TOO_LARGE {
                        break;
                    }
                    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                }
            })
            .await;
        }
    }
}
