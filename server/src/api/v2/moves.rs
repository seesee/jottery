//! Moving a vault: preparing a second copy of it, sealed under a new key, beside
//! the one in use, and the switch to that copy. One device does it, and until the
//! switch nothing else changes.

use axum::{
    extract::{rejection::JsonRejection, Path, Query, Request, State},
    http::StatusCode,
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::{
    blobs::{check_id, read_file},
    checks::{validate_items, Allowance},
    read_body,
    sync::cursor_start,
    vault::{require_sealed_sync, validate_key, KeyResponse, MAX_GENERATION},
    MAX_ABSENT, MAX_LIST_BYTES, MOVE_IDLE_MINUTES, MOVE_PAGE_ENTRIES, OLD_COPY_RETENTION_DAYS,
};
use crate::{
    api::{
        extractors::AuthClient, sse::SyncNotification, sync::cursor_start as old_cursor_start,
    },
    db::{
        BlobRepository, HeldMove, ItemRepository, MoveRepository, PreparedCopy, VaultRepository,
    },
    error::{AppError, AppResult},
    models::{LeftBehind, MoveInfo, PreparedItem, SealedItem, VaultState},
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

/// The last entry of a page, where the next one goes on: an entry rather than a
/// count, as more can arrive meanwhile. A client is given it as text to send back,
/// in base64url because an id can hold characters that a URL can't.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Entry {
    Item(String, String),
    Blob(String),
}

impl Entry {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::json!(self).to_string())
    }

    fn decode(text: &str) -> Option<Self> {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(text).ok()?).ok()
    }
}

#[derive(Deserialize)]
pub struct InspectQuery {
    /// The last page's `after`; absent for the first.
    after: Option<String>,
}

/// What has arrived, for a device that carries on after an interruption: a page of
/// it, the items first and then the files.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentsResponse {
    move_id: String,
    generation: i64,
    items: Vec<PreparedItem>,
    blobs: Vec<String>,
    /// What to ask for the next page with, if there is one.
    after: Option<String>,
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

/// Deliberately not `Debug`, so that a `{:?}` can't log the wrapped key or key id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitRequest {
    move_id: String,
    /// The key the copy is sealed under.
    key_id: String,
    wrapped_key: String,
    /// The time of the wrapped key the device read when it started, as the server gave
    /// it; absent if the account had none.
    key_updated_at: Option<String>,
    /// How many of each the device has sent.
    items: i64,
    blobs: i64,
    /// The cursor the live copy was read up to: one of the old format's pull for an
    /// account that hasn't moved, and of the sealed one otherwise.
    read_up_to: String,
    /// What the copy lacks on purpose, as the device couldn't open or convert it.
    #[serde(default)]
    left_behind: Option<LeftBehind>,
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
    require_sealed_sync(&state.config)?;
    let (user_id, client_id) = (client.user_id.as_str(), client.client_id.as_str());

    // The write lock from the start, so that of two devices only one finds no move
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    // An account emptied during a move has nothing left to move. The move is ended
    // all the same, by its own device too, as it would keep a first key out
    let vault = VaultRepository::get(&mut tx, user_id).await?;
    let is_empty = vault.state == VaultState::Empty;
    if !is_empty {
        if let Some(held) = MoveRepository::held_by(&mut tx, user_id, client_id).await? {
            MoveRepository::hold(&mut tx, user_id, client_id, &held.move_id).await?;
            tx.commit().await?;
            return Ok((StatusCode::CREATED, Json(held.into())));
        }
    }
    let ended = match VaultRepository::current_move(&mut tx, user_id, client_id).await? {
        None => None,
        Some(found) if found.mine || (take_over && is_abandoned(&found)) => {
            MoveRepository::end(&mut tx, user_id).await?
        }
        Some(other) => return Err(MoveRepository::in_progress(other)),
    };
    let started = if is_empty {
        None
    } else {
        let generation =
            MoveRepository::next_generation(&mut tx, user_id, vault.generation).await?;
        // A client couldn't hold it exactly. Only one that made up its numbers gets here
        if generation > MAX_GENERATION {
            return Err(AppError::BadRequest("No generation is left".to_string()));
        }
        Some(MoveRepository::start(&mut tx, user_id, client_id, generation).await?)
    };
    tx.commit().await?;

    if let Some(generation) = ended {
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

/// This device's move, and a page of what has arrived of its copy.
pub async fn inspect(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Query(InspectQuery { after }): Query<InspectQuery>,
) -> AppResult<Json<ContentsResponse>> {
    // Everything comes after empty names, as no item or file has one
    let after = match after {
        None => Entry::Item(String::new(), String::new()),
        Some(text) => Entry::decode(&text)
            .ok_or_else(|| AppError::BadRequest("Invalid place in the list".to_string()))?,
    };

    // One transaction, so that both lists are of the move that was found
    let mut tx = state.pool.begin().await?;
    let HeldMove { move_id, generation } =
        MoveRepository::held_by(&mut tx, &client.user_id, &client.client_id)
            .await?
            .ok_or_else(|| AppError::NotFound("This device has no move under way".to_string()))?;

    // One entry more than fits tells whether this is the last page
    let mut items = Vec::new();
    if let Entry::Item(kind, id) = &after {
        items = MoveRepository::items(
            &mut tx,
            &client.user_id,
            generation,
            (kind, id),
            MOVE_PAGE_ENTRIES + 1,
        )
        .await?;
    }
    let after_blob = if let Entry::Blob(id) = &after { id } else { "" };
    let room = (MOVE_PAGE_ENTRIES + 1).saturating_sub(items.len());
    let mut blobs =
        MoveRepository::blobs(&mut tx, &client.user_id, generation, after_blob, room).await?;

    let has_more = items.len() + blobs.len() > MOVE_PAGE_ENTRIES;
    if has_more && blobs.pop().is_none() {
        items.pop();
    }
    let last = match (blobs.last(), items.last()) {
        (Some(id), _) => Some(Entry::Blob(id.clone())),
        (None, Some(item)) => Some(Entry::Item(item.kind.clone(), item.id.clone())),
        (None, None) => None,
    };
    let after = last.filter(|_| has_more).map(|entry| entry.encode());

    Ok(Json(ContentsResponse { move_id, generation, items, blobs, after }))
}

/// Give up a move, and delete its copy.
pub async fn abandon(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Query(MoveQuery { move_id }): Query<MoveQuery>,
) -> AppResult<StatusCode> {
    let user_id = client.user_id.as_str();

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let generation = MoveRepository::hold(&mut tx, user_id, &client.client_id, &move_id).await?;
    MoveRepository::end(&mut tx, user_id).await?;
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
    allowance.check_prepared(items.len(), size)?;

    let now = chrono::Utc::now().to_rfc3339();
    let mut growth = 0;
    for (item, size) in sized {
        growth += size
            - ItemRepository::size(&mut tx, user_id, generation, &item.kind, &item.id).await?;
        ItemRepository::put(&mut tx, user_id, generation, item, &now).await?;
    }
    // A refusal here drops the transaction, and all it has stored
    allowance.check_copy(MoveRepository::grow(&mut tx, user_id, growth).await?)?;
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
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    MoveRepository::hold(&mut tx, user_id, client_id, &move_id).await?;
    tx.commit().await?;
    // Not the account's own limit, which may have been lowered since it stored this file
    let data = read_file(request, state.config.max_payload_size).await?;

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let generation = MoveRepository::hold(&mut tx, user_id, client_id, &move_id).await?;
    let now = chrono::Utc::now().to_rfc3339();
    let is_new = BlobRepository::put(&mut tx, user_id, generation, &id, &data, &now).await?;
    if is_new {
        let total = MoveRepository::grow(&mut tx, user_id, data.len() as i64).await?;
        // A refusal here drops the transaction, and the file with it
        Allowance::read(&mut tx, user_id, &state.config).await?.check_copy(total)?;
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

/// Make the copy the account's vault, if it is still a copy of all there is.
///
/// Everything is checked and changed in one transaction that has the write lock from
/// the start, so any other write is either before it, and seen here, or after it. A
/// later one of this version of the API is refused for naming the old vault. One in
/// the old format names none, and checks in its own transaction with `require_open`.
pub async fn commit(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    body: Result<Json<CommitRequest>, JsonRejection>,
) -> AppResult<Json<KeyResponse>> {
    let mut req = read_body(body)?;
    validate_key(&req.key_id, &req.wrapped_key)?;
    let left_behind = req.left_behind.take().unwrap_or_default();
    if left_behind.longest_list() > MAX_LIST_BYTES {
        return Err(AppError::PayloadTooLarge("Too much is left behind".to_string()));
    }
    let (user_id, client_id) = (client.user_id.as_str(), client.client_id.as_str());

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let vault = VaultRepository::get(&mut tx, user_id).await?;
    if vault.state == VaultState::Ready && vault.key_id.as_ref() == Some(&req.key_id) {
        let held = MoveRepository::held_by(&mut tx, user_id, client_id).await?;
        if held.is_some_and(|held| held.move_id == req.move_id) {
            return Err(AppError::BadRequest("A key can't be replaced by itself".to_string()));
        }
        // Waited for, as the deletions need the write lock
        tx.rollback().await?;
        // The switch was made, but the reply never arrived. What follows it may not
        // have been finished either
        delete_earlier_copies(&state, user_id, vault.generation).await?;
        return Ok(Json(KeyResponse {
            generation: vault.generation,
            key_updated_at: vault.key_updated_at,
        }));
    }

    // In this order, so that a client is told first of what it has to put right first
    let generation = MoveRepository::hold(&mut tx, user_id, client_id, &req.move_id).await?;
    if vault.state == VaultState::Empty {
        return Err(VaultRepository::changed());
    }
    // The new key would be wrapped with a password that is no longer the account's
    if VaultRepository::key_time(&mut tx, user_id, &vault).await? != req.key_updated_at {
        return Err(VaultRepository::key_changed());
    }
    let conflict = |code, message: &str, extra| AppError::Coded {
        status: StatusCode::CONFLICT,
        code,
        message: message.to_string(),
        extra,
    };
    // A cursor the server didn't give for this vault reads as the very start, as it does
    // for a pull
    let read_up_to = if vault.state == VaultState::Legacy {
        old_cursor_start(&mut tx, user_id, &req.read_up_to, None).await?
    } else {
        cursor_start(&mut tx, user_id, vault.generation, &req.read_up_to).await?
    };
    if VaultRepository::has_changed_since(&mut tx, user_id, &vault, read_up_to).await? {
        return Err(conflict("copy_changed", "The vault has changed since it was read", None));
    }
    if MoveRepository::counts(&mut tx, user_id, generation).await? != (req.items, req.blobs) {
        return Err(conflict("copy_incomplete", "The new copy doesn't hold what was sent", None));
    }
    // The device counts what it has sent, and can be wrong about what it had to send.
    // After this there is no other copy of what is missing
    let absent =
        MoveRepository::absent(&mut tx, user_id, &vault, generation, &left_behind, MAX_ABSENT)
            .await?;
    if !absent.is_empty() {
        return Err(conflict(
            "copy_incomplete",
            "The new copy lacks something that the vault holds",
            Some(serde_json::json!({ "absent": absent })),
        ));
    }

    let now = chrono::Utc::now();
    let is_upgrade = vault.state == VaultState::Legacy;
    let keep_old_copy_until = is_upgrade
        .then(|| (now + chrono::Duration::days(OLD_COPY_RETENTION_DAYS)).to_rfc3339());
    let now = now.to_rfc3339();

    let dropped =
        ItemRepository::delete_versions_of_deleted_notes(&mut tx, user_id, generation, &now)
            .await?;
    let bytes = MoveRepository::grow(&mut tx, user_id, -dropped).await?;
    MoveRepository::end(&mut tx, user_id).await?;
    let copy = PreparedCopy {
        generation,
        key_id: &req.key_id,
        wrapped_key: &req.wrapped_key,
        bytes,
    };
    VaultRepository::switch(&mut tx, user_id, &copy, &now, keep_old_copy_until.as_deref()).await?;
    if !is_upgrade {
        // A device's old route still reads it, so it doesn't wait for the rest
        VaultRepository::delete_old_key(&mut tx, user_id).await?;
    }
    tx.commit().await?;

    // Before anything else can fail. It fails only when nobody is listening
    let _ = state.sync_broadcast.send(SyncNotification {
        user_id: client.user_id.clone(),
        source_client_id: client.client_id.clone(),
    });
    tracing::info!(
        "User {} (client {}) moved to generation {}: {} items, {} files, {} bytes",
        user_id,
        client_id,
        generation,
        req.items,
        req.blobs,
        bytes
    );

    delete_earlier_copies(&state, user_id, generation).await?;
    Ok(Json(KeyResponse { generation, key_updated_at: Some(now) }))
}

/// Delete what the account had before `generation`. The reply to a commit waits for
/// this, as someone replacing a leaked key is told that nothing under it is left. After
/// an upgrade the old copy hasn't expired, and stays.
async fn delete_earlier_copies(
    state: &AppState,
    user_id: &str,
    generation: i64,
) -> Result<(), sqlx::Error> {
    VaultRepository::delete_generations_below(&state.pool, user_id, generation).await?;
    VaultRepository::delete_old_copy(&state.pool, user_id).await
}
