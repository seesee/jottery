//! Moving a vault: preparing a second copy of it, sealed under a new key, beside
//! the one in use. One device does it, and until the switch nothing else changes.

use axum::{
    extract::{rejection::JsonRejection, Path, Query, Request, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::{
    blobs::{check_id, read_file},
    read_body,
    sync::{validate_items, Allowance},
    MOVE_IDLE_MINUTES,
};
use crate::{
    api::extractors::AuthClient,
    db::{BlobRepository, HeldMove, ItemRepository, MoveRepository, VaultRepository},
    error::{AppError, AppResult},
    models::{MoveInfo, PreparedItem, SealedItem, VaultState},
    AppState,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRequest {
    /// Start afresh in place of another device's move, if that has gone quiet.
    #[serde(default)]
    take_over: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartResponse {
    move_id: String,
    /// The one to prepare.
    generation: i64,
}

impl From<HeldMove> for StartResponse {
    fn from(HeldMove { move_id, generation }: HeldMove) -> Self {
        Self { move_id, generation }
    }
}

/// What has arrived, for a device that carries on after an interruption.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentsResponse {
    move_id: String,
    generation: i64,
    items: Vec<PreparedItem>,
    blobs: Vec<String>,
}

/// Which move a request belongs to. One that was taken over is refused.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveQuery {
    move_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutItemsRequest {
    move_id: String,
    items: Vec<SealedItem>,
}

/// Whether another device may take this move over: the one doing it has been
/// removed, or has done nothing for a while.
fn is_abandoned(found: &MoveInfo) -> bool {
    found.device.is_none()
        || chrono::DateTime::parse_from_rfc3339(&found.last_activity).ok().is_none_or(|active| {
            chrono::Utc::now().signed_duration_since(active)
                >= chrono::Duration::minutes(MOVE_IDLE_MINUTES)
        })
}

/// Start a move, or return the one this device has under way.
pub async fn start(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    body: Result<Json<StartRequest>, JsonRejection>,
) -> AppResult<(StatusCode, Json<StartResponse>)> {
    let StartRequest { take_over } = read_body(body)?;
    let (user_id, client_id) = (client.user_id.as_str(), client.client_id.as_str());

    // The write lock from the start, so that of two devices only one finds no move
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(held) = MoveRepository::held_by(&mut tx, user_id, client_id).await? {
        MoveRepository::hold(&mut tx, user_id, client_id, &held.move_id).await?;
        tx.commit().await?;
        return Ok((StatusCode::CREATED, Json(held.into())));
    }
    let abandoned = match VaultRepository::current_move(&mut tx, user_id, client_id).await? {
        None => None,
        Some(other) if take_over && is_abandoned(&other) => {
            Some(MoveRepository::end(&mut tx, user_id).await?)
        }
        Some(other) => return Err(MoveRepository::in_progress(other)),
    };

    // An account emptied during a move has nothing left to move either, but is
    // freed of the abandoned one, which would keep a first key out
    let vault = VaultRepository::get(&mut tx, user_id).await?;
    let started = if vault.state == VaultState::Empty {
        None
    } else {
        let generation =
            MoveRepository::next_generation(&mut tx, user_id, vault.generation).await?;
        Some(MoveRepository::start(&mut tx, user_id, client_id, generation).await?)
    };
    tx.commit().await?;

    if let Some(generation) = abandoned {
        MoveRepository::delete_copy(&state.pool, user_id, generation).await?;
    }
    let started = started.ok_or_else(VaultRepository::changed)?;

    tracing::info!(
        "User {} (client {}) is moving to generation {}",
        user_id,
        client_id,
        started.generation
    );
    Ok((StatusCode::CREATED, Json(started.into())))
}

/// This device's move, and what has arrived of its copy.
pub async fn inspect(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
) -> AppResult<Json<ContentsResponse>> {
    // One transaction, so that both lists are of the move that was found
    let mut tx = state.pool.begin().await?;
    let HeldMove { move_id, generation } =
        MoveRepository::held_by(&mut tx, &client.user_id, &client.client_id)
            .await?
            .ok_or_else(|| AppError::NotFound("This device has no move under way".to_string()))?;
    let items = MoveRepository::items(&mut tx, &client.user_id, generation).await?;
    let blobs = MoveRepository::blobs(&mut tx, &client.user_id, generation).await?;

    Ok(Json(ContentsResponse { move_id, generation, items, blobs }))
}

/// Give up a move, and delete its copy.
pub async fn abandon(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Query(MoveQuery { move_id }): Query<MoveQuery>,
) -> AppResult<StatusCode> {
    let user_id = client.user_id.as_str();

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    MoveRepository::hold(&mut tx, user_id, &client.client_id, &move_id).await?;
    let generation = MoveRepository::end(&mut tx, user_id).await?;
    tx.commit().await?;
    MoveRepository::delete_copy(&state.pool, user_id, generation).await?;

    tracing::info!("User {} (client {}) abandoned a move", user_id, client.client_id);
    Ok(StatusCode::NO_CONTENT)
}

/// Add items to the copy. They aren't judged as pushed ones are: the device decides
/// what the copy holds, so each replaces what is there under its id.
pub async fn put_items(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    body: Result<Json<PutItemsRequest>, JsonRejection>,
) -> AppResult<StatusCode> {
    let PutItemsRequest { move_id, items } = read_body(body)?;
    let (user_id, client_id) = (client.user_id.as_str(), client.client_id.as_str());
    let (sized, size) = validate_items(&items, user_id, &state.config)?;

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let generation = MoveRepository::hold(&mut tx, user_id, client_id, &move_id).await?;
    let allowance = Allowance::read(&mut tx, user_id, &state.config).await?;
    allowance.check_upload(size)?;

    let now = chrono::Utc::now().to_rfc3339();
    let mut growth = 0;
    for (item, size) in sized {
        growth += size
            - ItemRepository::size(&mut tx, user_id, generation, &item.kind, &item.id).await?;
        ItemRepository::put(&mut tx, user_id, client_id, generation, item, &now).await?;
    }
    // The copy has the quota to itself, whatever the vault in use takes, or a full
    // account could never move. A refusal drops the transaction, and all it stored
    allowance.check_quota(MoveRepository::grow(&mut tx, user_id, growth).await?)?;
    tx.commit().await?;

    tracing::info!(
        "User {} (client {}) prepared {} items, {} bytes",
        user_id,
        client_id,
        items.len(),
        size
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Add one file to the copy: 201 if it is new, and 200 if one is held there under
/// its id, which stays as it is.
pub async fn put_blob(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Path(id): Path<String>,
    Query(MoveQuery { move_id }): Query<MoveQuery>,
    request: Request,
) -> AppResult<StatusCode> {
    check_id(&id)?;
    let (user_id, client_id) = (client.user_id.as_str(), client.client_id.as_str());

    // Before any of the body is read, as for an ordinary file. It also counts as
    // activity, so that a slow upload doesn't cost the device its move
    let limit = {
        let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
        MoveRepository::hold(&mut tx, user_id, client_id, &move_id).await?;
        let allowance = Allowance::read(&mut tx, user_id, &state.config).await?;
        tx.commit().await?;
        allowance.file_limit(&state.config)
    };
    let data = read_file(request, limit).await?;

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let generation = MoveRepository::hold(&mut tx, user_id, client_id, &move_id).await?;
    let now = chrono::Utc::now().to_rfc3339();
    let is_new = BlobRepository::put(&mut tx, user_id, generation, &id, &data, &now).await?;
    if is_new {
        let total = MoveRepository::grow(&mut tx, user_id, data.len() as i64).await?;
        // A refusal here drops the transaction, and the file with it
        Allowance::read(&mut tx, user_id, &state.config).await?.check_quota(total)?;
    } else {
        BlobRepository::renew_unused(&mut tx, user_id, generation, &id, &now).await?;
    }
    tx.commit().await?;

    if !is_new {
        return Ok(StatusCode::OK);
    }
    tracing::info!(
        "User {} (client {}) prepared a file of {} bytes",
        user_id,
        client_id,
        data.len()
    );
    Ok(StatusCode::CREATED)
}
