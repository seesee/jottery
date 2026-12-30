//! Sealed files, sent and stored as they are.

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{header, StatusCode},
    response::IntoResponse,
};
use std::sync::Arc;

use super::{
    sync::{is_id, Allowance},
    MIN_SEALED_BYTES,
};
use crate::{
    api::{extractors::AuthClient, sse::SyncNotification},
    db::{BlobRepository, ItemRepository, VaultRepository},
    error::{AppError, AppResult},
    models::VaultQuery,
    AppState,
};

const BYTES: &str = "application/octet-stream";

fn check_id(id: &str) -> AppResult<()> {
    if !is_id(id) {
        return Err(AppError::BadRequest("Invalid file id".to_string()));
    }
    Ok(())
}

/// The body, read no further than `limit` bytes.
async fn read_file(mut request: Request, limit: usize) -> AppResult<Bytes> {
    // In place of the app's limit, which is far smaller than a file's
    DefaultBodyLimit::max(limit).apply(&mut request);
    Bytes::from_request(request, &()).await.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            AppError::PayloadTooLarge("The file is over the upload limit".to_string())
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
    check_id(&id)?;
    let user_id = client.user_id.as_str();

    // The vault is checked before any of the body is read, so that an upload for
    // one that has changed isn't taken in first. The connection goes back before
    // the read: a slow upload mustn't hold one
    let limit = {
        let mut conn = state.pool.acquire().await?;
        VaultRepository::require(&mut conn, user_id, vault.generation, &vault.key_id).await?;
        let allowance = Allowance::read(&mut conn, user_id, &state.config).await?;
        let account = usize::try_from(allowance.max_upload_mb).unwrap_or(0);
        account.saturating_mul(1024 * 1024).min(state.config.max_payload_size)
    };
    let data = read_file(request, limit).await?;
    if data.len() < MIN_SEALED_BYTES {
        return Err(AppError::BadRequest("The file is too short to be sealed".to_string()));
    }

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    VaultRepository::require(&mut tx, user_id, vault.generation, &vault.key_id).await?;
    let now = chrono::Utc::now().to_rfc3339();
    if !BlobRepository::put(&mut tx, user_id, vault.generation, &id, &data, &now).await? {
        BlobRepository::renew_unused(&mut tx, user_id, vault.generation, &id, &now).await?;
        tx.commit().await?;
        return Ok(StatusCode::OK);
    }
    // A refusal here drops the transaction, and the file with it
    let mut allowance = Allowance::read(&mut tx, user_id, &state.config).await?;
    allowance.add(data.len() as i64).inspect_err(|_| {
        tracing::warn!("Refusing a file from user {}: over its quota", user_id)
    })?;
    allowance.save(&mut tx, user_id).await?;
    let named =
        ItemRepository::touch_items_naming(&mut tx, user_id, vault.generation, &id).await?;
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
