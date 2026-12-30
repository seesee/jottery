use axum::{
    extract::{rejection::JsonRejection, State},
    http::{header::IF_MATCH, HeaderMap, StatusCode},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::read_body;
use crate::{
    api::{
        auth::{validate_wrapped_blob, write_condition, WriteCondition},
        extractors::AuthClient,
    },
    config::Config,
    db::{MoveRepository, VaultRepository},
    error::{AppError, AppResult},
    models::{VaultResponse, VaultState},
    AppState,
};

/// The largest whole number a JavaScript client holds exactly.
pub const MAX_GENERATION: i64 = (1 << 53) - 1;

/// Deliberately not `Debug`, so that a `{:?}` can't log the wrapped key or key id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutKeyRequest {
    generation: i64,
    key_id: String,
    wrapped_key: String,
    /// As on the old route: `true` overwrites the wrapped copy, and `false` writes
    /// only if the account has no key yet.
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyResponse {
    pub(super) generation: i64,
    /// What a client sends as `If-Match` to write only over this wrapped key.
    pub(super) key_updated_at: Option<String>,
}

/// Reject a key id no client could have derived, or a wrapped key none could open.
pub(super) fn validate_key(key_id: &str, wrapped_key: &str) -> AppResult<()> {
    // Sixteen bytes as base64url without padding, and no other spelling of them
    if !URL_SAFE_NO_PAD.decode(key_id).is_ok_and(|bytes| bytes.len() == 16) {
        return Err(AppError::BadRequest("Invalid key id".to_string()));
    }
    validate_wrapped_blob(wrapped_key)
}

/// Refuse what would give an account a sealed vault, or a new one, on a server where that
/// is turned off.
pub(super) fn require_sealed_sync(config: &Config) -> AppResult<()> {
    if config.sealed_sync {
        return Ok(());
    }
    Err(AppError::Coded {
        status: StatusCode::FORBIDDEN,
        code: "sealed_sync_off",
        message: "Sealed sync is turned off on this server".to_string(),
        extra: None,
    })
}

/// Where the account stands, its wrapped key, and any move in progress.
pub async fn get_vault(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
) -> AppResult<Json<VaultResponse>> {
    // One transaction, so that the vault and the move are of the same moment
    let mut tx = state.pool.begin().await?;
    let vault = VaultRepository::get(&mut tx, &client.user_id).await?;
    let in_progress =
        VaultRepository::current_move(&mut tx, &client.user_id, &client.client_id).await?;

    Ok(Json(VaultResponse { vault, in_progress, sealed_sync: state.config.sealed_sync }))
}

/// Store the account's first key, or wrap the one it has again: a repair, or a
/// change of password. A new key for an account that has one takes a move.
pub async fn put_key(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    headers: HeaderMap,
    body: Result<Json<PutKeyRequest>, JsonRejection>,
) -> AppResult<Json<KeyResponse>> {
    let req = read_body(body)?;
    let generation = req.generation;
    if !(1..=MAX_GENERATION).contains(&generation) {
        return Err(AppError::BadRequest("Invalid generation".to_string()));
    }
    validate_key(&req.key_id, &req.wrapped_key)?;
    // The old route takes a write with no condition, for clients already released.
    // There are none here.
    if req.replace.is_none() && !headers.contains_key(IF_MATCH) {
        return Err(AppError::BadRequest(
            "Say which key to write over, with If-Match or replace".to_string(),
        ));
    }
    let condition = write_condition(&headers, req.replace)?;

    if matches!(condition, WriteCondition::IfAbsent) && state.config.sealed_sync {
        // What an ended move left there, if its deletion was cut short. It can be a whole
        // vault, so it goes in batches, before this takes the write lock for itself.
        // Nothing that is in use goes, whatever the account turns out to have
        MoveRepository::delete_copy(&state.pool, &client.user_id, generation).await?;
    }

    // The write lock from the start, so that what is checked here still holds when
    // the key is written: of two devices, only one can find the account empty
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let vault = VaultRepository::get(&mut tx, &client.user_id).await?;
    let now = chrono::Utc::now().to_rfc3339();

    if matches!(condition, WriteCondition::IfAbsent)
        && vault.state == VaultState::Empty
        // An account emptied at some generation doesn't go back below it
        && generation >= vault.generation
    {
        require_sealed_sync(&state.config)?;
        // An account can be emptied during a move. What is being prepared is sealed
        // under a key of its own, and may be at the very generation named here
        let in_progress =
            VaultRepository::current_move(&mut tx, &client.user_id, &client.client_id).await?;
        if let Some(found) = in_progress {
            return Err(MoveRepository::in_progress(found));
        }
        // Anything still there is sealed under a lost key, and would be in the new vault
        MoveRepository::delete_leftovers(&mut tx, &client.user_id, generation).await?;
        VaultRepository::put_first_key(
            &mut tx,
            &client.user_id,
            generation,
            &req.key_id,
            &req.wrapped_key,
            &now,
        )
        .await?;
    } else {
        VaultRepository::require(&mut tx, &client.user_id, generation, &req.key_id).await?;
        let lost = match condition {
            WriteCondition::Always => false,
            WriteCondition::IfUnchangedSince(read) => vault.key_updated_at.as_deref() != Some(read),
            // The account has its first key already
            WriteCondition::IfAbsent => true,
        };
        if lost {
            return Err(VaultRepository::key_changed());
        }
        VaultRepository::replace_wrapped_key(
            &mut tx,
            &client.user_id,
            generation,
            &req.key_id,
            &req.wrapped_key,
            &now,
        )
        .await?;
    }
    // Only once this has succeeded may the reply say that the key is stored
    tx.commit().await?;

    tracing::info!("Sealed key stored for user_id={}", client.user_id);

    Ok(Json(KeyResponse { generation, key_updated_at: Some(now) }))
}
