//! Reading what is left of a request's body once the request has been answered.
//!
//! A request can be refused before its body has been read. hyper then closes the
//! connection, and because bytes are still coming in, the system resets it: a client
//! that sends everything before it reads never sees the answer. So the rest is read
//! and dropped, a piece at a time, within bounds. A client that goes past them loses
//! the connection, as it would without this.

use axum::{
    body::{Body, BodyDataStream, HttpBody},
    extract::{Request, State},
    http::{header::EXPECT, HeaderMap},
    middleware::Next,
    response::Response,
};
use futures::{stream, StreamExt};
use std::{
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};
use tokio::{
    sync::Semaphore,
    time::{timeout, timeout_at, Instant},
};

use crate::{api::v2::items_body_limit, config::Config, request_limits::Places, shutdown::Shutdown};

/// How long a client may send nothing.
const IDLE: Duration = Duration::from_secs(10);

/// How much is read for a caller without a working key. A device whose key was revoked
/// should learn it, and at the default upload limit of 5 MB what it sends fits, base64
/// included. Beyond that it learns it from its next request without a body.
const STRANGER_BYTES: u64 = 8 * 1024 * 1024;

/// How long a caller without a working key may take in all.
const STRANGER_TIME: Duration = Duration::from_secs(30);

/// How many callers without a working key are read for at once. No more wait: the rest
/// are cut off.
const MAX_STRANGERS: usize = 8;

/// How far the rest of a body is read.
#[derive(Clone, Copy)]
pub struct Bounds {
    pub bytes: u64,
    /// Without anything arriving.
    pub idle: Duration,
    /// In all. The time limit of the request itself holds as well.
    pub total: Duration,
}

/// The bounds for each kind of caller.
#[derive(Clone)]
pub struct UnreadBodies {
    device: Bounds,
    stranger: Bounds,
    strangers: Arc<Semaphore>,
    shutdown: Shutdown,
}

impl UnreadBodies {
    pub fn new(
        device: Bounds,
        stranger: Bounds,
        max_strangers: usize,
        shutdown: Shutdown,
    ) -> Self {
        Self { device, stranger, strangers: Arc::new(Semaphore::new(max_strangers)), shutdown }
    }

    /// A device gets the largest body that any route takes, which is `MAX_PAYLOAD_SIZE`
    /// or more, for what is left after the refusal: it could have had as much read by
    /// sending something acceptable. Likewise it has until the request's own time is up.
    pub fn from_config(config: &Config, shutdown: Shutdown) -> Self {
        Self::new(
            Bounds { bytes: items_body_limit(config) as u64, idle: IDLE, total: Duration::MAX },
            Bounds { bytes: STRANGER_BYTES, idle: IDLE, total: STRANGER_TIME },
            MAX_STRANGERS,
            shutdown,
        )
    }
}

/// Marks the answer to a caller whose key was good.
#[derive(Clone)]
struct FromDevice;

/// Middleware for just inside the one that checks the key: whatever answers from there on
/// is answering a device that may sync.
pub async fn mark_device(mut response: Response) -> Response {
    response.extensions_mut().insert(FromDevice);
    response
}

/// Middleware that reads and drops what the routes inside it leave of a body. It goes
/// outside the one that checks the key, whose refusals can be lost as well.
pub async fn discard(
    State(bodies): State<UnreadBodies>,
    request: Request,
    next: Next,
) -> Response {
    if request.body().is_end_stream() {
        return next.run(request).await;
    }
    let places = request.extensions().get::<Places>().cloned();
    let behind_proxy = is_behind_proxy(request.headers());
    let asks_first = asks_first(request.headers());

    let (parts, body) = request.into_parts();
    let (lent, body) = lend(body);
    let mut response = next.run(Request::from_parts(parts, lent)).await;

    let is_device = response.extensions_mut().remove::<FromDevice>().is_some();
    let bounds = if is_device { bodies.device } else { bodies.stranger };
    // Nothing is left if it was read to its end, or if something is still reading it
    let Some(Ok(Loan { asked, unread: Some(body) })) =
        Arc::into_inner(body).map(Mutex::into_inner)
    else {
        return response;
    };
    // The client is waiting to be told whether to send it, and has its answer. Reading
    // would make hyper tell it to go on
    if asks_first && !asked {
        return response;
    }
    // One that is known to be too long would be cut off in any case
    if body.is_end_stream() || HttpBody::size_hint(&body).lower() > bounds.bytes {
        return response;
    }

    let stranger = if is_device {
        None
    } else {
        // Reading for just anyone mustn't keep a device waiting for its turn
        if let Some(places) = &places {
            places.give_up_turn();
        }
        let Ok(place) = bodies.strangers.try_acquire_owned() else {
            return response;
        };
        Some(place)
    };
    let until = places.as_ref().map(Places::until);
    let reading = async move {
        tokio::select! {
            _ = read_out(body, bounds, until) => {}
            _ = bodies.shutdown.triggered() => {}
        }
        // It counts as a request until here
        drop((places, stranger));
    };

    if behind_proxy {
        reading.await;
    } else {
        // hyper sends the answer in the meantime, and closes only when the body is dropped
        tokio::spawn(reading);
    }
    response
}

/// Whether a proxy passed this request on. The answer then has to wait for the rest of
/// the body: Caddy, for one, is done with a request once it has the answer, and closes
/// its own connection to a client that is still sending. A client that claims this
/// falsely only makes itself wait.
fn is_behind_proxy(headers: &HeaderMap) -> bool {
    headers.contains_key("x-forwarded-for")
}

/// Whether the client sends its body only once it is told to (`Expect: 100-continue`).
fn asks_first(headers: &HeaderMap) -> bool {
    headers.get(EXPECT).is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"))
}

async fn read_out(mut body: BodyDataStream, bounds: Bounds, until: Option<Instant>) {
    let mut left = bounds.bytes;
    let reading = timeout(bounds.total, async {
        while let Ok(Some(Ok(piece))) = timeout(bounds.idle, body.next()).await {
            match left.checked_sub(piece.len() as u64) {
                Some(rest) => left = rest,
                None => break,
            }
        }
    });
    // Running out of time is as good a reason to stop as any
    match until {
        Some(until) => drop(timeout_at(until, reading).await),
        None => drop(reading.await),
    }
}

/// What became of a body that was handed on.
struct Loan {
    /// Whether anyone has tried to read it.
    asked: bool,
    /// The rest of it: `None` once it has come to its end.
    unread: Option<BodyDataStream>,
}

/// A body to hand on, and what gives back the part of it that nobody read.
fn lend(body: Body) -> (Body, Arc<Mutex<Loan>>) {
    let loan = Arc::new(Mutex::new(Loan { asked: false, unread: Some(body.into_data_stream()) }));
    let shared = loan.clone();
    let lent = stream::poll_fn(move |cx| {
        let mut loan = shared.lock().expect("body lock");
        loan.asked = true;
        let Some(unread) = loan.unread.as_mut() else {
            return Poll::Ready(None);
        };
        let piece = unread.poll_next_unpin(cx);
        if matches!(piece, Poll::Ready(None | Some(Err(_)))) {
            loan.unread = None;
        }
        piece
    });
    (Body::from_stream(lent), loan)
}
