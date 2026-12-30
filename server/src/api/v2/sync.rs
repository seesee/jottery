use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    Json,
};
use sqlx::SqliteConnection;
use std::{collections::BTreeSet, sync::Arc};

use super::{
    checks::{validate_items, Allowance},
    read_body, MAX_MISSING_BLOBS, NOTE, PAGE_BYTES, VERSION,
};
use crate::{
    api::{
        extractors::AuthClient,
        sse::SyncNotification,
        sync::{DEFAULT_PULL_LIMIT, MAX_PULL_LIMIT},
    },
    db::{last_seq, ItemRepository, VaultRepository},
    error::{AppError, AppResult},
    models::{
        AcceptedItem, RejectedItem, SealedItem, SealedPullRequest, SealedPullResponse,
        SealedPushRequest, SealedPushResponse, SkippedItem, VaultQuery,
    },
    AppState,
};

/// Where in the change sequence a page ended, and of which generation it was.
fn encode_cursor(generation: i64, seq: i64) -> String {
    format!("v2.{generation}.{seq}")
}

/// Where a pull of a generation starts from: just after this position. Any other cursor
/// than one the server gave for the same generation can't be trusted, so it counts as
/// the empty one: the positions of a copy prepared beside this vault are mixed with its
/// own. Nor can one ahead of the sequence, as after a restore from a backup. This can
/// only send too much, never too little.
pub(super) async fn cursor_start(
    conn: &mut SqliteConnection,
    user_id: &str,
    generation: i64,
    cursor: &str,
) -> Result<i64, sqlx::Error> {
    let seq = cursor
        .strip_prefix("v2.")
        .and_then(|rest| rest.split_once('.'))
        .filter(|(of, _)| of.parse() == Ok(generation))
        .and_then(|(_, seq)| seq.parse().ok())
        .filter(|seq| *seq >= 0);
    let last_seq = last_seq(conn, user_id).await?;
    Ok(seq.filter(|seq| *seq <= last_seq).unwrap_or(0))
}

enum Verdict {
    /// Accepted, and has to be stored.
    Store,
    /// Accepted, and held already, at this revision.
    Held(String),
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
        if let Some(head) = head {
            return Ok(Verdict::Held(head.rev));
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
        Some(head) if head.rev == item.rev => Verdict::Held(head.rev),
        Some(head) if item.ancestors.contains(&head.rev) => Verdict::Store,
        Some(_) => Verdict::Reject,
    })
}

/// Answer each refused item with the server's copy and the common version, until
/// the reply holds a page's worth: a small push of old revisions could otherwise
/// ask for the whole vault at once. The first always gets both, however large, so a
/// client that sends an item by itself always learns what it needs.
async fn reject(
    conn: &mut SqliteConnection,
    user_id: &str,
    generation: i64,
    refused: Vec<&SealedItem>,
) -> AppResult<Vec<RejectedItem>> {
    let mut rejected: Vec<RejectedItem> = Vec::new();
    let mut sent = 0;
    let mut full = false;
    for item in refused {
        let (kind, id) = (item.kind.as_str(), item.id.as_str());
        let mut reply =
            RejectedItem { kind: kind.to_string(), id: id.to_string(), head: None, ancestor: None };

        if !full {
            let common = if kind == NOTE {
                ItemRepository::common_version(&mut *conn, user_id, generation, item).await?
            } else {
                None
            };
            // Both or neither: a head without its version would look as if there
            // were no version
            sent += ItemRepository::size(&mut *conn, user_id, generation, kind, id).await?;
            if let Some(version) = &common {
                sent +=
                    ItemRepository::size(&mut *conn, user_id, generation, VERSION, version).await?;
            }
            full = !rejected.is_empty() && sent > PAGE_BYTES;
            if !full {
                reply.head =
                    ItemRepository::get(&mut *conn, user_id, generation, kind, id).await?;
                if let Some(version) = &common {
                    reply.ancestor =
                        ItemRepository::get(&mut *conn, user_id, generation, VERSION, version)
                            .await?;
                }
            }
        }
        rejected.push(reply);
    }
    Ok(rejected)
}

/// The files that the accepted items name and the server lacks, as far as one reply
/// goes. They are found from what is stored, so a small push can ask about a lot.
async fn missing_blobs(
    conn: &mut SqliteConnection,
    user_id: &str,
    generation: i64,
    accepted: &[(&SealedItem, String)],
) -> AppResult<Vec<String>> {
    let mut missing = BTreeSet::new();
    for (item, _) in accepted {
        // The whole limit for each, not what is left of it: some may be in already,
        // and a reply with room left has to mean that there are no more
        let ids = ItemRepository::missing_blobs(
            &mut *conn,
            user_id,
            generation,
            &item.kind,
            &item.id,
            MAX_MISSING_BLOBS,
        )
        .await?;
        for id in ids {
            missing.insert(id);
            if missing.len() == MAX_MISSING_BLOBS {
                return Ok(missing.into_iter().collect());
            }
        }
    }
    Ok(missing.into_iter().collect())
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
    let user_id = client.user_id.as_str();
    let (sized, size) = validate_items(&items, user_id, &state.config)?;

    // One transaction, with the write lock from the start: the vault and the heads
    // can't change between being read and being written over, and a pull never sees
    // half a push
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    VaultRepository::require(&mut tx, user_id, generation, &key_id).await?;
    let mut allowance = Allowance::read(&mut tx, user_id, &state.config).await?;
    allowance.check_push(items.len(), size)?;
    let now = chrono::Utc::now().to_rfc3339();

    // Each with the revision that is stored now. A version isn't replaced, so that may
    // not be the one that was sent
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    let mut skipped = Vec::new();
    let mut stored = 0;

    // Versions last, as each needs its note
    let (versions, others): (Vec<_>, Vec<_>) =
        sized.into_iter().partition(|(item, _)| item.kind == VERSION);
    for (item, size) in others.into_iter().chain(versions) {
        match judge(&mut tx, user_id, generation, item).await? {
            Verdict::Store => {
                // A refusal here drops the transaction, and all it has stored
                allowance.charge(item, size).inspect_err(|_| {
                    tracing::warn!("Refusing a sealed push from user {}: over its quota", user_id)
                })?;
                ItemRepository::put(&mut tx, user_id, generation, item, &now).await?;
                if item.gone && item.kind == NOTE {
                    ItemRepository::delete_versions(&mut tx, user_id, generation, &item.id, &now)
                        .await?;
                }
                stored += 1;
                accepted.push((item, item.rev.clone()));
            }
            Verdict::Held(rev) => accepted.push((item, rev)),
            Verdict::Reject => refused.push(item),
            Verdict::Skip => skipped.push(item),
        }
    }

    allowance.save(&mut tx, user_id).await?;

    // Now that every version is in, as the common one may have come with this push
    let rejected = reject(&mut tx, user_id, generation, refused).await?;

    let missing_blobs = missing_blobs(&mut tx, user_id, generation, &accepted).await?;

    tx.commit().await?;

    tracing::info!(
        "Sealed push from user {} (client {}): {} items, {} bytes; {} stored, {} rejected, {} skipped",
        user_id,
        client.client_id,
        items.len(),
        size,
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
            .map(|(item, rev)| AcceptedItem { kind: item.kind.clone(), id: item.id.clone(), rev })
            .collect(),
        rejected,
        skipped: skipped
            .into_iter()
            .map(|item| SkippedItem { kind: item.kind.clone(), id: item.id.clone() })
            .collect(),
        missing_blobs,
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
    let from = cursor_start(&mut tx, user_id, req.generation, &req.cursor).await?;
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
        next_cursor: encode_cursor(req.generation, page.end),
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
