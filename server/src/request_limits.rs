//! Limits on requests as a whole, so that no burst of them can take the server down.

use axum::{
    extract::{Request, State},
    http::{header, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

/// Requests handled at once. More are refused, not queued: the point is to stay up.
/// An event stream only counts until its response starts.
const MAX_IN_FLIGHT: usize = 256;

/// Pushes, pulls, files and moves handled at once. Each can hold tens of MB, so these
/// wait their turn rather than fail a device's sync. A body isn't read until its
/// turn comes.
const MAX_BULK_IN_FLIGHT: usize = 8;

/// How long a request gets, including reading its body. This is what ends a body
/// sent a byte at a time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a push, pull, file or move gets, including the wait for its turn. A real
/// sync can be large and on a slow connection.
const BULK_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The routes that carry a vault's worth of data, or that can delete one.
fn is_bulk(path: &str) -> bool {
    matches!(
        path,
        "/api/v1/sync/push"
            | "/api/v1/sync/pull"
            | "/api/v2/sync/push"
            | "/api/v2/sync/pull"
            | "/api/v2/vault/next"
            | "/api/v2/vault/next/items"
            | "/api/v2/vault/next/commit"
    ) || path.starts_with("/api/v2/items/")
        || path.starts_with("/api/v2/blobs/")
        || path.starts_with("/api/v2/vault/next/blobs/")
}

#[derive(Clone)]
pub struct RequestLimits {
    in_flight: Arc<Semaphore>,
    bulk_in_flight: Arc<Semaphore>,
    timeout: Duration,
    bulk_timeout: Duration,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self::new(MAX_IN_FLIGHT, MAX_BULK_IN_FLIGHT, REQUEST_TIMEOUT, BULK_TIMEOUT)
    }
}

impl RequestLimits {
    pub fn new(
        in_flight: usize,
        bulk_in_flight: usize,
        timeout: Duration,
        bulk_timeout: Duration,
    ) -> Self {
        Self {
            in_flight: Arc::new(Semaphore::new(in_flight)),
            bulk_in_flight: Arc::new(Semaphore::new(bulk_in_flight)),
            timeout,
            bulk_timeout,
        }
    }
}

/// What a request holds while it runs, also to be found in its extensions. It is given
/// back when the last copy goes, so whoever works on after the answer keeps one.
#[derive(Clone)]
pub(crate) struct Places {
    _in_flight: Arc<OwnedSemaphorePermit>,
    turn: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    until: Instant,
}

impl Places {
    /// When the request's time is up.
    pub(crate) fn until(&self) -> Instant {
        self.until
    }

    /// Let the next bulk request have its turn, before this one has ended.
    pub(crate) fn give_up_turn(&self) {
        self.turn.lock().expect("turn lock").take();
    }
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::RETRY_AFTER, "1")],
        Json(json!({ "error": message })),
    )
        .into_response()
}

/// Middleware that applies the limits. A health check is exempt: a server that's
/// busy isn't dead, and shouldn't get restarted for being busy.
pub async fn enforce(
    State(limits): State<RequestLimits>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if path == "/health" {
        return next.run(request).await;
    }

    let Ok(in_flight) = limits.in_flight.clone().try_acquire_owned() else {
        tracing::warn!("Refusing a request: {} already in flight", MAX_IN_FLIGHT);
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "The server is busy");
    };

    let bulk = is_bulk(path);
    let until = Instant::now() + if bulk { limits.bulk_timeout } else { limits.timeout };
    let finished = tokio::time::timeout_at(until, async {
        // The semaphore is never closed, so this can't fail
        let turn = if bulk { limits.bulk_in_flight.acquire_owned().await.ok() } else { None };
        let places = Places {
            _in_flight: Arc::new(in_flight),
            turn: Arc::new(Mutex::new(turn)),
            until,
        };
        request.extensions_mut().insert(places.clone());
        let response = next.run(request).await;
        drop(places);
        response
    })
    .await;

    finished.unwrap_or_else(|_| refuse(StatusCode::REQUEST_TIMEOUT, "The request took too long"))
}
