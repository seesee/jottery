use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use sqlx::SqliteConnection;
use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

use super::{
    max_item_bytes, read_body, MAX_ID_LENGTH, MAX_KIND_LENGTH, MAX_LIST_BYTES, MAX_REV_LENGTH,
    MIN_SEALED_BYTES, PAGE_BYTES,
};
use crate::{
    api::{
        extractors::AuthClient,
        sse::SyncNotification,
        sync::{cursor_start, encode_cursor, DEFAULT_PULL_LIMIT, MAX_PULL_LIMIT},
    },
    config::Config,
    db::{ItemRepository, VaultRepository},
    error::{AppError, AppResult},
    models::{
        AcceptedItem, RejectedItem, SealedItem, SealedPullRequest, SealedPullResponse,
        SealedPushRequest, SealedPushResponse, SkippedItem, VaultQuery,
    },
    AppState,
};

const NOTE: &str = "note";
const VERSION: &str = "version";

fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LENGTH && !id.chars().any(char::is_control)
}

fn is_rev(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= MAX_REV_LENGTH
        && rev.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Check all of an item that the server can see, and return its decoded data. The
/// kind isn't checked against a list, so that clients can add one.
pub fn validate_item(item: &SealedItem, config: &Config) -> AppResult<Vec<u8>> {
    let bad = |problem: &str| Err(AppError::BadRequest(problem.to_string()));
    let too_large = |problem: &str| Err(AppError::PayloadTooLarge(problem.to_string()));

    if item.kind.is_empty()
        || item.kind.len() > MAX_KIND_LENGTH
        || !item.kind.bytes().all(|b| b.is_ascii_lowercase())
    {
        return bad("Invalid kind");
    }
    if !is_id(&item.id) {
        return bad("Invalid id");
    }
    if !item.note_id.as_deref().is_none_or(is_id) {
        return bad("Invalid note id");
    }
    if item.kind == VERSION {
        if item.note_id.is_none() {
            return bad("A version must name its note");
        }
        // They go when their note does, and are never replaced
        if item.gone {
            return bad("A version can't be deleted by itself");
        }
    }
    if !is_rev(&item.rev) || !item.ancestors.iter().all(|rev| is_rev(rev)) {
        return bad("Invalid revision");
    }
    if !item.blobs.iter().all(|id| is_id(id)) {
        return bad("Invalid file id");
    }
    for list in [&item.ancestors, &item.blobs] {
        if list.iter().map(String::len).sum::<usize>() > MAX_LIST_BYTES {
            return too_large("An item names too many revisions or files");
        }
    }

    let Ok(data) = STANDARD.decode(&item.data) else {
        return bad("An item's data isn't base64");
    };
    if data.len() < MIN_SEALED_BYTES {
        return bad("An item's data is too short to be sealed");
    }
    if data.len() > max_item_bytes(config) {
        return too_large("An item is too large");
    }
    Ok(data)
}

/// How much data a push carries, decoded.
struct PushSize {
    total: i64,
    /// What counts towards the quota. A deletion doesn't, so that a full account
    /// can still make room.
    growth: i64,
}

fn validate_push(items: &[SealedItem], config: &Config) -> AppResult<PushSize> {
    let mut size = PushSize { total: 0, growth: 0 };
    let mut seen = HashSet::new();
    for item in items {
        let bytes = validate_item(item, config)?.len() as i64;
        // The reply names an item by these, so it couldn't say which one it means
        if !seen.insert((&item.kind, &item.id)) {
            return Err(AppError::BadRequest("The same item is there twice".to_string()));
        }
        size.total += bytes;
        if !item.gone {
            size.growth += bytes;
        }
    }
    Ok(size)
}

/// Refuse a push that is over the account's upload limit, or would take it past an
/// enforced quota; otherwise count it. Housekeeping corrects the count to what is
/// really stored, every hour.
async fn count_storage(
    conn: &mut SqliteConnection,
    user_id: &str,
    size: &PushSize,
    config: &Config,
) -> AppResult<()> {
    let (max_upload_mb, quota_mb, used): (i64, Option<i64>, i64) = sqlx::query_as(
        "SELECT max_upload_size_mb, storage_quota_mb, storage_used_bytes FROM users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    if size.total > max_upload_mb * 1024 * 1024 {
        return Err(AppError::PayloadTooLarge(format!(
            "The upload is over your limit of {max_upload_mb}MB"
        )));
    }

    let quota_mb = quota_mb.unwrap_or(config.default_storage_quota_mb);
    if config.enforce_storage_quota
        && size.growth > 0
        && used + size.growth > quota_mb * 1024 * 1024
    {
        tracing::warn!(
            "Refusing a sealed push from user {}: {} bytes used, {} more would pass the {}MB quota",
            user_id,
            used,
            size.growth,
            quota_mb
        );
        return Err(AppError::StorageQuotaExceeded);
    }

    sqlx::query("UPDATE users SET storage_used_bytes = storage_used_bytes + ? WHERE id = ?")
        .bind(size.growth)
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

enum Verdict {
    /// Accepted, and has to be stored.
    Store,
    /// Accepted, and held already.
    Held,
    Reject,
    Skip,
}

/// Whether the server takes an item. No clocks are involved: a revision is newer
/// only if it is built on the one the server holds. A deletion is a revision too.
async fn judge(
    conn: &mut SqliteConnection,
    user_id: &str,
    generation: i64,
    item: &SealedItem,
) -> AppResult<Verdict> {
    let head = ItemRepository::head(&mut *conn, user_id, generation, &item.kind, &item.id).await?;

    if item.kind == VERSION {
        if head.is_some() {
            return Ok(Verdict::Held);
        }
        let note_id = item.note_id.as_deref().unwrap_or_default();
        let note = ItemRepository::head(conn, user_id, generation, NOTE, note_id).await?;
        return Ok(match note {
            Some(note) if !note.gone => Verdict::Store,
            _ => Verdict::Skip,
        });
    }

    Ok(match head {
        None => Verdict::Store,
        Some(head) if head.rev == item.rev => Verdict::Held,
        Some(head) if item.ancestors.contains(&head.rev) => Verdict::Store,
        Some(_) => Verdict::Reject,
    })
}

/// Store the items that are built on the server's copies, and answer the rest with
/// those copies.
pub async fn push(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    body: Result<Json<SealedPushRequest>, JsonRejection>,
) -> AppResult<Json<SealedPushResponse>> {
    let SealedPushRequest { generation, key_id, items } = read_body(body)?;
    // All that can fail on the input alone, before taking the write lock
    let size = validate_push(&items, &state.config)?;
    let user_id = client.user_id.as_str();

    // One transaction, with the write lock from the start: the vault and the heads
    // can't change between being read and being written over, and a pull never sees
    // half a push
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    VaultRepository::require(&mut tx, user_id, generation, &key_id).await?;
    count_storage(&mut tx, user_id, &size, &state.config).await?;
    let now = chrono::Utc::now().to_rfc3339();

    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    let mut skipped = Vec::new();
    let mut stored = 0;

    // Versions last, as each needs its note
    let (versions, others): (Vec<_>, Vec<_>) =
        items.iter().partition(|item| item.kind == VERSION);
    for item in others.into_iter().chain(versions) {
        match judge(&mut tx, user_id, generation, item).await? {
            Verdict::Store => {
                ItemRepository::put(&mut tx, user_id, &client.client_id, generation, item, &now)
                    .await?;
                if item.gone && item.kind == NOTE {
                    ItemRepository::delete_versions(&mut tx, user_id, generation, &item.id).await?;
                }
                stored += 1;
                accepted.push(item);
            }
            Verdict::Held => accepted.push(item),
            Verdict::Reject => refused.push(item),
            Verdict::Skip => skipped.push(item),
        }
    }

    // Now that every version is in, as the common one may have come with this push
    let mut rejected = Vec::new();
    for item in refused {
        let head = ItemRepository::get(&mut tx, user_id, generation, &item.kind, &item.id)
            .await?
            .ok_or(AppError::InternalServerError)?;
        let ancestor = if item.kind == NOTE {
            ItemRepository::common_version(&mut tx, user_id, generation, item, &head).await?
        } else {
            None
        };
        rejected.push(RejectedItem {
            kind: item.kind.clone(),
            id: item.id.clone(),
            head,
            ancestor,
        });
    }

    let mut missing_blobs = BTreeSet::new();
    for item in &accepted {
        missing_blobs.extend(
            ItemRepository::missing_blobs(&mut tx, user_id, generation, &item.kind, &item.id)
                .await?,
        );
    }

    tx.commit().await?;

    tracing::info!(
        "Sealed push from user {} (client {}): {} items, {} bytes; {} stored, {} rejected, {} skipped",
        user_id,
        client.client_id,
        items.len(),
        size.total,
        stored,
        rejected.len(),
        skipped.len()
    );
    if stored > 0 {
        // It fails only when nobody is listening
        let _ = state.sync_broadcast.send(SyncNotification {
            user_id: client.user_id.clone(),
            source_client_id: client.client_id.clone(),
        });
    }

    Ok(Json(SealedPushResponse {
        accepted: accepted
            .into_iter()
            .map(|item| AcceptedItem {
                kind: item.kind.clone(),
                id: item.id.clone(),
                rev: item.rev.clone(),
            })
            .collect(),
        rejected,
        skipped: skipped
            .into_iter()
            .map(|item| SkippedItem { kind: item.kind.clone(), id: item.id.clone() })
            .collect(),
        missing_blobs: missing_blobs.into_iter().collect(),
    }))
}

/// One page of what has changed since a cursor, in the order it was stored.
pub async fn pull(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    body: Result<Json<SealedPullRequest>, JsonRejection>,
) -> AppResult<Json<SealedPullResponse>> {
    let req = read_body(body)?;
    let limit = req.limit.unwrap_or(DEFAULT_PULL_LIMIT).clamp(1, MAX_PULL_LIMIT);
    let user_id = client.user_id.as_str();

    // One transaction, so that the page is of the vault that was checked
    let mut tx = state.pool.begin().await?;
    VaultRepository::require(&mut tx, user_id, req.generation, &req.key_id).await?;
    let from = cursor_start(&mut tx, user_id, &req.cursor, None).await?;
    let page =
        ItemRepository::page(&mut tx, user_id, req.generation, from, limit, PAGE_BYTES).await?;
    let inbox_count = sqlx::query_scalar("SELECT COUNT(*) FROM inbox_items WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    drop(tx);

    tracing::info!(
        "Sealed pull from user {} (client {}): {} items after {}, {} remaining",
        user_id,
        client.client_id,
        page.items.len(),
        from,
        page.remaining
    );

    Ok(Json(SealedPullResponse {
        items: page.items,
        next_cursor: encode_cursor(page.end),
        has_more: page.remaining > 0,
        remaining: page.remaining,
        inbox_count,
    }))
}

/// One item again, for a client whose copy didn't open.
pub async fn get_item(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
    Path((kind, id)): Path<(String, String)>,
    Query(vault): Query<VaultQuery>,
) -> AppResult<Json<SealedItem>> {
    let mut tx = state.pool.begin().await?;
    VaultRepository::require(&mut tx, &client.user_id, vault.generation, &vault.key_id).await?;
    ItemRepository::get(&mut tx, &client.user_id, vault.generation, &kind, &id)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::NotFound("Item not found".to_string()))
}
