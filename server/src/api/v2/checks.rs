//! What a request may hold, and what an account may store.

use base64::{engine::general_purpose::STANDARD, Engine};
use sqlx::SqliteConnection;
use std::collections::HashSet;

use super::{
    max_item_bytes, MAX_ID_LENGTH, MAX_KIND_LENGTH, MAX_LIST_BYTES, MAX_PUSH_ITEMS,
    MIN_SEALED_BYTES, PAGE_BYTES, REV_LENGTH, VERSION,
};
use crate::{
    config::Config,
    db::counted_size,
    error::{AppError, AppResult},
    models::SealedItem,
};

pub(super) fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LENGTH && !id.chars().any(char::is_control)
}

fn is_rev(rev: &str) -> bool {
    rev.len() == REV_LENGTH
        && rev.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Check all of an item that the server can see, and return its decoded data. The
/// kind isn't checked against a list, so that clients can add one.
fn validate_item(item: &SealedItem, config: &Config) -> AppResult<Vec<u8>> {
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
    pub(super) fn charge(&mut self, item: &SealedItem, size: i64) -> AppResult<()> {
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
