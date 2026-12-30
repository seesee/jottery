// How far the server reads a body that it has refused, and what that counts towards.
//
// The clock is stopped in every test here: it only moves when there is nothing left to
// do but wait, so none of them takes any time.

use axum::{
    body::{Body, Bytes},
    http::{Request, StatusCode},
    middleware::{from_fn_with_state, map_response},
    routing::put,
    Router,
};
use jottery_server::{
    request_limits::{enforce, RequestLimits},
    shutdown::Shutdown,
    unread_body::{discard, mark_device, Bounds, UnreadBodies},
};
use std::{
    io,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::mpsc::{self, Sender},
    time::{sleep, timeout, Instant},
};
use tokio_stream::wrappers::ReceiverStream;
use tower::ServiceExt;

const PIECE: usize = 1024;
const IDLE: Duration = Duration::from_secs(10);
const STRANGER_TIME: Duration = Duration::from_secs(30);
const REQUEST_TIME: Duration = Duration::from_secs(100);
const A_WHILE: Duration = Duration::from_secs(5);

const DEVICE: &str = "/api/v2/blobs/device";
const STRANGER: &str = "/api/v2/blobs/stranger";

struct Limits {
    in_flight: usize,
    bulk: usize,
    strangers: usize,
}

const ROOMY: Limits = Limits { in_flight: 10, bulk: 10, strangers: 10 };

/// Two routes that refuse a body without looking at it: one for a caller with a good key,
/// who may send 20 pieces more, and one for a caller without, who may send 5.
fn router(limits: Limits) -> Router {
    router_until(limits, Shutdown::default())
}

fn router_until(limits: Limits, shutdown: Shutdown) -> Router {
    let bodies = UnreadBodies::new(
        Bounds { bytes: 20 * PIECE as u64, idle: IDLE, total: Duration::MAX },
        Bounds { bytes: 5 * PIECE as u64, idle: IDLE, total: STRANGER_TIME },
        limits.strangers,
        shutdown,
    );
    let refuse = || put(|| async { StatusCode::PAYLOAD_TOO_LARGE });
    Router::new()
        .route(DEVICE, refuse())
        .layer(map_response(mark_device))
        .route(STRANGER, refuse())
        .layer(from_fn_with_state(bodies, discard))
        .layer(from_fn_with_state(
            RequestLimits::new(limits.in_flight, limits.bulk, REQUEST_TIME, REQUEST_TIME),
            enforce,
        ))
}

/// A request, and the end that sends its body: it closes when the server lets go of it.
fn request(uri: &str) -> (Request<Body>, Sender<io::Result<Bytes>>) {
    let (sender, pieces) = mpsc::channel(1);
    let body = Body::from_stream(ReceiverStream::new(pieces));
    (Request::builder().method("PUT").uri(uri).body(body).unwrap(), sender)
}

async fn send(app: &Router, request: Request<Body>) -> StatusCode {
    app.clone().oneshot(request).await.unwrap().status()
}

/// Send a request whose body is still to come.
async fn refused(app: &Router, uri: &str) -> Sender<io::Result<Bytes>> {
    let (request, sender) = request(uri);
    assert_eq!(send(app, request).await, StatusCode::PAYLOAD_TOO_LARGE);
    sender
}

fn piece() -> io::Result<Bytes> {
    Ok(Bytes::from_static(&[0; PIECE]))
}

#[tokio::test(start_paused = true)]
async fn only_so_much_is_read() {
    let app = router(ROOMY);
    for (uri, most) in [(DEVICE, 20), (STRANGER, 5)] {
        let sender = refused(&app, uri).await;
        let mut sent = 0;
        while sent < 100 && sender.send(piece()).await.is_ok() {
            sent += 1;
        }
        // One more shows that it is too much, and the channel holds another
        assert!((most..=most + 2).contains(&sent), "{uri}: {sent}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_stops_sending_is_cut_off() {
    let app = router(ROOMY);
    for uri in [DEVICE, STRANGER] {
        let sender = refused(&app, uri).await;
        // Anything that arrives starts the wait again
        sleep(A_WHILE).await;
        sender.send(piece()).await.unwrap();
        let since = Instant::now();

        sender.closed().await;

        assert_eq!(since.elapsed().as_secs(), IDLE.as_secs(), "{uri}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_body_sent_a_little_at_a_time_ends_with_the_requests_own_time() {
    let app = router(ROOMY);
    for (uri, time) in [(DEVICE, REQUEST_TIME), (STRANGER, STRANGER_TIME)] {
        let since = Instant::now();
        let sender = refused(&app, uri).await;

        // Nothing in them, so that they don't count towards the amount
        while sender.send(Ok(Bytes::new())).await.is_ok() {
            tokio::select! {
                _ = sleep(A_WHILE) => {}
                _ = sender.closed() => {}
            }
        }

        assert_eq!(since.elapsed().as_secs(), time.as_secs(), "{uri}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_body_still_counts_as_a_request() {
    for uri in [DEVICE, STRANGER] {
        let app = router(Limits { in_flight: 1, ..ROOMY });
        let sender = refused(&app, uri).await;

        assert_eq!(send(&app, request(uri).0).await, StatusCode::SERVICE_UNAVAILABLE, "{uri}");

        drop(sender);
        sleep(Duration::from_millis(1)).await;
        assert_eq!(send(&app, request(uri).0).await, StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_devices_refused_body_keeps_its_turn_until_its_end() {
    let app = router(Limits { bulk: 1, ..ROOMY });
    let sender = refused(&app, DEVICE).await;

    let mut next = Box::pin(send(&app, request(DEVICE).0));
    assert!(timeout(A_WHILE, &mut next).await.is_err(), "two had a turn at once");

    drop(sender);
    assert_eq!(next.await, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(start_paused = true)]
async fn a_strangers_refused_body_keeps_no_device_waiting() {
    for proxied in [false, true] {
        let app = router(Limits { bulk: 1, ..ROOMY });
        let (mut stranger, _sender) = request(STRANGER);
        if proxied {
            stranger.headers_mut().insert("x-forwarded-for", "192.0.2.1".parse().unwrap());
        }
        let refusal = tokio::spawn({
            let app = app.clone();
            async move { send(&app, stranger).await }
        });
        sleep(Duration::from_millis(1)).await;
        assert_eq!(refusal.is_finished(), !proxied);

        let since = Instant::now();
        refused(&app, DEVICE).await;
        assert_eq!(since.elapsed(), Duration::ZERO, "proxied: {proxied}");
    }
}

#[tokio::test(start_paused = true)]
async fn only_so_many_strangers_are_read_for() {
    let app = router(Limits { strangers: 1, ..ROOMY });
    let first = refused(&app, STRANGER).await;
    let since = Instant::now();

    let second = refused(&app, STRANGER).await;

    second.closed().await;
    assert_eq!(since.elapsed(), Duration::ZERO);
    assert!(!first.is_closed());
}

#[tokio::test(start_paused = true)]
async fn a_proxy_gets_the_answer_after_the_body() {
    let app = router(ROOMY);
    for uri in [DEVICE, STRANGER] {
        let (mut request, sender) = request(uri);
        request.headers_mut().insert("x-forwarded-for", "192.0.2.1".parse().unwrap());
        let mut answer = Box::pin(send(&app, request));

        assert!(timeout(A_WHILE, &mut answer).await.is_err(), "{uri}: answered at once");

        drop(sender);
        assert_eq!(answer.await, StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_more_is_read_once_the_server_is_to_stop() {
    for uri in [DEVICE, STRANGER] {
        let shutdown = Shutdown::default();
        let app = router_until(ROOMY, shutdown.clone());
        let sender = refused(&app, uri).await;
        let (mut proxied, _rest) = request(uri);
        proxied.headers_mut().insert("x-forwarded-for", "192.0.2.1".parse().unwrap());
        let mut answer = Box::pin(send(&app, proxied));
        assert!(timeout(A_WHILE, &mut answer).await.is_err(), "{uri}: answered at once");
        let since = Instant::now();

        shutdown.trigger();

        sender.closed().await;
        assert_eq!(answer.await, StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
        assert_eq!(since.elapsed(), Duration::ZERO, "{uri}");
    }
}

/// A piece that is counted for as long as it is held.
struct Counted(Arc<AtomicUsize>);

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &[0]
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn what_is_read_is_not_kept() {
    let app = router(ROOMY);
    let sender = refused(&app, DEVICE).await;
    let held = Arc::new(AtomicUsize::new(0));

    for _ in 0..10 * PIECE {
        held.fetch_add(1, Ordering::SeqCst);
        sender.send(Ok(Bytes::from_owner(Counted(held.clone())))).await.unwrap();
        // One in the channel, and one on its way out
        assert!(held.load(Ordering::SeqCst) <= 2);
    }
}
