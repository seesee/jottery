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
    max_item_bytes, read_body, MAX_ID_LENGTH, MAX_KIND_LENGTH, MAX_LIST_BYTES, MAX_MISSING_BLOBS,
    MAX_PUSH_ITEMS, MIN_SEALED_BYTES, PAGE_BYTES, REV_LENGTH,
};
use crate::{
    api::{
        extractors::AuthClient,
        sse::SyncNotification,
        sync::{last_seq, DEFAULT_PULL_LIMIT, MAX_PULL_LIMIT},
    },
    config::Config,
    db::{counted_size, ItemRepository, VaultRepository},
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

const NOTE: &str = "note";
const VERSION: &str = "version";

pub(super) fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LENGTH && !id.chars().any(char::is_control)
}

fn is_rev(rev: &str) -> bool {
    rev.len() == REV_LENGTH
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

/// Check every item of one request, and pair each with its counted size. The other
/// number is the size of them all.
pub(super) fn validate_items<'a>(
    items: &'a [SealedItem],
    user_id: &str,
    config: &Config,
) -> AppResult<(Vec<(&'a SealedItem, i64)>, i64)> {
    if items.len() > MAX_PUSH_ITEMS {
        return Err(AppError::PayloadTooLarge(format!(
            "A request holds at most {MAX_PUSH_ITEMS} items"
        )));
    }

    let mut seen = HashSet::new();
    let sized: Vec<_> = items
        .iter()
        .map(|item| {
            let data = validate_item(item, config)?;
            // The reply names an item by these, so it couldn't say which one it means
            if !seen.insert((&item.kind, &item.id)) {
                return Err(AppError::BadRequest("The same item is there twice".to_string()));
            }
            Ok((item, counted_size(user_id, item, data.len())))
        })
        .collect::<AppResult<_>>()?;
    let size = sized.iter().map(|(_, size)| size).sum();
    Ok((sized, size))
}

/// What an account may still store. It is read inside the push's transaction, so
/// that two pushes can't both take the last of it.
pub(super) struct Allowance {
    max_upload_mb: i64,
    used: i64,
    /// In bytes; `None` when quotas aren't enforced.
    quota: Option<i64>,
    /// What this push has stored so far.
    growth: i64,
}

impl Allowance {
    pub(super) async fn read(
        conn: &mut SqliteConnection,
        user_id: &str,
        config: &Config,
    ) -> Result<Self, sqlx::Error> {
        let (max_upload_mb, quota_mb, used): (i64, Option<i64>, i64) = sqlx::query_as(
            "SELECT max_upload_size_mb, storage_quota_mb, storage_used_bytes
             FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_one(conn)
        .await?;
        let quota_mb = quota_mb.unwrap_or(config.default_storage_quota_mb);

        Ok(Self {
            max_upload_mb,
            used,
            quota: config.enforce_storage_quota.then_some(quota_mb * 1024 * 1024),
            growth: 0,
        })
    }

    /// The limit on one push, whatever becomes of its items.
    pub(super) fn check_push(&self, items: usize, size: i64) -> AppResult<()> {
        self.check_items(items, size, self.max_upload_mb)
    }

    /// The limit on what one request adds to a copy being prepared. A page of a pull
    /// always fits: the account's own limit may have been lowered since it stored what
    /// it is moving, and whatever couldn't be sent would be lost.
    pub(super) fn check_prepared(&self, items: usize, size: i64) -> AppResult<()> {
        self.check_items(items, size, self.max_upload_mb.max(PAGE_BYTES / (1024 * 1024)))
    }

    /// An item by itself may be as large as items can be. One over the account's limit
    /// could otherwise never be sent, however the device divided what it has.
    fn check_items(&self, items: usize, size: i64, limit_mb: i64) -> AppResult<()> {
        if items > 1 && size > limit_mb * 1024 * 1024 {
            return Err(AppError::PayloadTooLarge(format!(
                "The upload is over your limit of {limit_mb}MB"
            )));
        }
        Ok(())
    }

    /// The limit on one file, in bytes: the account's, up to the server's own.
    pub(super) fn file_limit(&self, config: &Config) -> usize {
        let account = usize::try_from(self.max_upload_mb).unwrap_or(0);
        account.saturating_mul(1024 * 1024).min(config.max_payload_size)
    }

    /// The limit on a copy being prepared, by its whole size: the quota, or twice
    /// what the vault in use takes if that is more. The two aren't added up, and
    /// sealing can make the same notes larger, so a full account could otherwise
    /// never move.
    pub(super) fn check_copy(&self, size: i64) -> AppResult<()> {
        if self.quota.is_some_and(|quota| size > quota.max(self.used.saturating_mul(2))) {
            return Err(AppError::StorageQuotaExceeded);
        }
        Ok(())
    }

    /// Count an item that is about to be stored, unless it would pass the quota. A
    /// deletion isn't counted, so that a full account can still make room.
    fn charge(&mut self, item: &SealedItem, size: i64) -> AppResult<()> {
        if item.gone {
            return Ok(());
        }
        self.add(size)
    }

    /// Count what is about to be stored against the quota.
    pub(super) fn add(&mut self, size: i64) -> AppResult<()> {
        self.growth += size;
        if self.quota.is_some_and(|quota| self.used + self.growth > quota) {
            return Err(AppError::StorageQuotaExceeded);
        }
        Ok(())
    }

    /// Housekeeping corrects this to what is really stored, every hour.
    pub(super) async fn save(
        &self,
        conn: &mut SqliteConnection,
        user_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE users SET storage_used_bytes = storage_used_bytes + ? WHERE id = ?")
            .bind(self.growth)
            .bind(user_id)
            .execute(conn)
            .await?;
        Ok(())
    }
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
