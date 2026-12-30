//! Keeping clients of the old sync format out of an account that has moved to a
//! sealed vault, where nothing reads what they would write.

use axum::{
    extract::{MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
};
use futures::StreamExt;
use sqlx::SqliteConnection;
use std::sync::Arc;

use crate::{
    api::middleware::ClientInfo,
    config::Config,
    db::VaultRepository,
    error::{AppError, AppResult},
    models::{Session, VaultState},
    AppState,
};

/// How a client that knows sealed vaults says so, by `2`, when it reads what an
/// account has in the old format in order to convert it.
pub const FORMAT_HEADER: &str = "jottery-format";

/// The routes that such a client reads it with.
const READS: [(Method, &str); 3] = [
    (Method::POST, "/api/v1/sync/pull"),
    (Method::GET, "/api/v1/sync/attachments/{id}"),
    (Method::GET, "/api/v1/auth/wrapped-key"),
];

/// The refusal that has an old client's user update it.
fn update_required() -> AppError {
    AppError::Coded {
        status: StatusCode::UPGRADE_REQUIRED,
        code: "update_required",
        message: "Your notes need a newer version of Jottery. Update it to keep syncing."
            .to_string(),
        extra: None,
    }
}

/// Whether the account can no longer use the old format: because it has moved, or
/// because no account can.
pub async fn is_closed(
    conn: &mut SqliteConnection,
    user_id: &str,
    config: &Config,
) -> Result<bool, sqlx::Error> {
    Ok(config.refuse_old_format || VaultRepository::has_moved(conn, user_id).await?)
}

/// Refuse a write in the old format to an account that can't use it any more.
///
/// Every such write calls this inside its own transaction, which has the write lock
/// from the start. The middleware has asked already, but the account can move between
/// that and the write, which would then land where nobody looks.
pub async fn require_open(
    conn: &mut SqliteConnection,
    user_id: &str,
    config: &Config,
) -> AppResult<()> {
    if is_closed(conn, user_id, config).await? {
        return Err(update_required());
    }
    Ok(())
}

/// Middleware for the routes of the old format. It goes inside the one that finds out
/// who is asking, so that nobody else learns anything about an account.
pub async fn refuse_old_clients(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> AppResult<Response> {
    let caller = request.extensions();
    let user_id = caller
        .get::<ClientInfo>()
        .map(|client| &client.user_id)
        .or_else(|| caller.get::<Session>().map(|session| &session.user_id))
        .cloned()
        .ok_or(AppError::Unauthorized)?;

    let mut conn = state.pool.acquire().await?;
    let refused = is_closed(&mut conn, &user_id, &state.config).await?
        && !(is_converting(&request)
            && VaultRepository::get(&mut conn, &user_id).await?.state == VaultState::Legacy);
    // Not kept while the request runs, or while its body arrives
    drop(conn);

    if refused {
        tracing::info!("Refusing the old sync format to user {}", user_id);
        discard_body(request, state.config.max_payload_size).await;
        return Err(update_required());
    }
    Ok(next.run(request).await)
}

/// Whether this is a new client reading the old copy.
fn is_converting(request: &Request) -> bool {
    let path = request.extensions().get::<MatchedPath>().map(MatchedPath::as_str);
    READS.iter().any(|(method, read)| request.method() == method && path == Some(*read))
        && request.headers().get_all(FORMAT_HEADER).iter().eq(["2"])
}

/// Read a body to its end, up to `limit` bytes, and drop it. A client that is answered
/// while it is still sending can lose the connection before it sees the answer, and an
/// old one with a large push waiting would never learn that it must be updated.
async fn discard_body(request: Request, limit: usize) {
    let mut body = request.into_body().into_data_stream();
    let mut read = 0;
    while let Some(Ok(chunk)) = body.next().await {
        read += chunk.len();
        if read > limit {
            break;
        }
    }
}
