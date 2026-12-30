//! Sealed files, sent and stored as they are.

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};
use futures::StreamExt;
use std::sync::Arc;

use super::{
    sync::{is_id, Allowance},
    MIN_SEALED_BYTES,
};
use crate::{
    api::{extractors::AuthClient, middleware::ClientInfo, sse::SyncNotification},
    db::{BlobRepository, ItemRepository, VaultRepository},
    error::{AppError, AppResult},
    models::VaultQuery,
    request_limits::BULK_TIMEOUT,
    AppState,
};

const BYTES: &str = "application/octet-stream";

fn check_id(id: &str) -> AppResult<()> {
    if !is_id(id) {
        return Err(AppError::BadRequest("Invalid file id".to_string()));
    }
    Ok(())
}

/// How long the sender says the body is, if it does.
fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers.get(header::CONTENT_LENGTH)?.to_str().ok()?.parse().ok()
}

fn over_limit() -> AppError {
    AppError::PayloadTooLarge("The file is over the upload limit".to_string())
}

/// Take the rest of a body that was answered without being read, and drop it. A
/// connection closed on a client that is still sending can lose it the answer, and
/// it would then send the file again, to the same end. Nothing is kept, and it
/// stops after `limit` bytes or the time any upload gets.
async fn discard(body: Body, limit: usize) {
    let mut chunks = body.into_data_stream();
    let mut left = limit;
    let rest = async {
        while let Some(Ok(chunk)) = chunks.next().await {
            let Some(after) = left.checked_sub(chunk.len()) else {
                break;
            };
            left = after;
        }
    };
    // Whether it got to the end is of no interest
    let _ = tokio::time::timeout(BULK_TIMEOUT, rest).await;
}

/// The body, read no further than `limit` bytes.
async fn read_file(body: Body, limit: usize) -> AppResult<Bytes> {
    let mut request = Request::new(body);
    // In place of the app's limit, which is far smaller than a file's
    DefaultBodyLimit::max(limit).apply(&mut request);
    Bytes::from_request(request, &()).await.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            over_limit()
        } else {
            AppError::BadRequest("The file can't be read".to_string())
        }
    })
}

/// Store one file: 201 if it is new, and 200 if one is held under its id, which
/// stays as it is.
pub async fn put_blob(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Path(id): Path<String>,
    Query(vault): Query<VaultQuery>,
    request: Request,
) -> AppResult<StatusCode> {
    let (parts, body) = request.into_parts();
    let mut unread = Some(body);
    let answer = store(&state, &client, &id, &vault, &parts.headers, &mut unread).await;
    if let Some(body) = unread {
        tokio::spawn(discard(body, state.config.max_payload_size));
    }
    answer
}

/// `put_blob`, taking the body only if it comes to reading it.
async fn store(
    state: &AppState,
    client: &ClientInfo,
    id: &str,
    vault: &VaultQuery,
    headers: &HeaderMap,
    unread: &mut Option<Body>,
) -> AppResult<StatusCode> {
    check_id(id)?;
    let user_id = client.user_id.as_str();

    // Whatever can be answered without the body is, before any of it is read. The
    // connection goes back first: a slow upload mustn't hold one
    let (held, mut allowance) = {
        let mut conn = state.pool.acquire().await?;
        VaultRepository::require(&mut conn, user_id, vault.generation, &vault.key_id).await?;
        let held = BlobRepository::holds(&mut conn, user_id, vault.generation, id).await?;
        (held, Allowance::read(&mut conn, user_id, &state.config).await?)
    };

    if held {
        let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
        VaultRepository::require(&mut tx, user_id, vault.generation, &vault.key_id).await?;
        // Housekeeping may have removed it since, and then the body is wanted
        if BlobRepository::holds(&mut tx, user_id, vault.generation, id).await? {
            let now = chrono::Utc::now().to_rfc3339();
            BlobRepository::renew_unused(&mut tx, user_id, vault.generation, id, &now).await?;
            tx.commit().await?;
            return Ok(StatusCode::OK);
        }
    }

    let account = usize::try_from(allowance.max_upload_mb).unwrap_or(0);
    let limit = account.saturating_mul(1024 * 1024).min(state.config.max_payload_size);
    let over_quota = |_: &AppError| {
        tracing::warn!("Refusing a file from user {}: over its quota", user_id)
    };
    if let Some(length) = declared_length(headers) {
        if length > limit as u64 {
            return Err(over_limit());
        }
        // Only to refuse early: what is stored is charged in the transaction
        allowance.add(length as i64).inspect_err(over_quota)?;
    }
    let Some(body) = unread.take() else {
        return Err(AppError::InternalError("A file's body was taken twice".to_string()));
    };
    let data = read_file(body, limit).await?;
    if data.len() < MIN_SEALED_BYTES {
        return Err(AppError::BadRequest("The file is too short to be sealed".to_string()));
    }

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    VaultRepository::require(&mut tx, user_id, vault.generation, &vault.key_id).await?;
    let now = chrono::Utc::now().to_rfc3339();
    if !BlobRepository::put(&mut tx, user_id, vault.generation, id, &data, &now).await? {
        // Another request stored it while this body was arriving
        BlobRepository::renew_unused(&mut tx, user_id, vault.generation, id, &now).await?;
        tx.commit().await?;
        return Ok(StatusCode::OK);
    }
    // A refusal here drops the transaction, and the file with it
    let mut allowance = Allowance::read(&mut tx, user_id, &state.config).await?;
    allowance.add(data.len() as i64).inspect_err(over_quota)?;
    allowance.save(&mut tx, user_id).await?;
    let named =
        ItemRepository::touch_items_naming(&mut tx, user_id, vault.generation, id).await?;
    tx.commit().await?;

    tracing::info!(
        "Stored a sealed file of {} bytes from user {} (client {})",
        data.len(),
        user_id,
        client.client_id
    );
    if named {
        // It fails only when nobody is listening
        let _ = state.sync_broadcast.send(SyncNotification {
            user_id: client.user_id.clone(),
            source_client_id: client.client_id.clone(),
        });
    }

    Ok(StatusCode::CREATED)
}

/// One file, exactly as it was sent.
pub async fn get_blob(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Path(id): Path<String>,
    Query(vault): Query<VaultQuery>,
) -> AppResult<impl IntoResponse> {
    check_id(&id)?;

    // One transaction, so that the file is of the vault that was checked
    let mut tx = state.pool.begin().await?;
    VaultRepository::require(&mut tx, &client.user_id, vault.generation, &vault.key_id).await?;
    let data = BlobRepository::get(&mut tx, &client.user_id, vault.generation, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;
    drop(tx);

    Ok(([(header::CONTENT_TYPE, BYTES), (header::CACHE_CONTROL, "no-store")], data))
}
