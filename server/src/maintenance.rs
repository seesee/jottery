//! Periodic housekeeping, kept out of the request path.

use sqlx::SqlitePool;
use std::time::Duration;

use crate::api::{sync::record_tombstone, v2::MOVE_RETENTION_DAYS};
use crate::db::{
    AttachmentRepository, BlobRepository, MoveRepository, SessionRepository, UserRepository,
    VaultRepository,
};

/// How often housekeeping runs.
const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// How long a soft-deleted note stays on the server before it is purged.
const DELETED_NOTE_RETENTION_DAYS: i64 = 30;

/// A batch of an account's notes that have been in the bin since before a time.
pub const BINNED_NOTES: &str = "SELECT id, deleted_at FROM notes
     WHERE user_id = ? AND deleted = 1 AND server_modified_at < ?
     LIMIT ?";

/// Notes purged per transaction, so that other writers aren't held up for long.
const PURGE_BATCH_SIZE: i64 = 500;

/// How long an attachment or a sealed file nothing references is kept before it is
/// deleted. This covers a device that is still catching up and re-links it.
const UNREFERENCED_ATTACHMENT_RETENTION_DAYS: i64 = 7;

/// Run housekeeping now and then every hour, for the life of the process.
pub fn spawn(pool: SqlitePool) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(INTERVAL);
        loop {
            interval.tick().await;
            if let Err(e) = run_once(&pool).await {
                tracing::warn!("Housekeeping failed: {}", e);
            }
        }
    });
}

/// One housekeeping pass.
pub async fn run_once(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let users: Vec<String> = sqlx::query_scalar("SELECT id FROM users").fetch_all(pool).await?;
    for user_id in &users {
        // What fails for one account mustn't keep every other from its turn
        if let Err(e) = tidy_account(pool, user_id).await {
            tracing::warn!("Housekeeping failed for user {}: {}", user_id, e);
        }
    }

    let purged = AttachmentRepository::purge_unreferenced(
        pool,
        chrono::Duration::days(UNREFERENCED_ATTACHMENT_RETENTION_DAYS),
    )
    .await?;
    if purged > 0 {
        tracing::info!("Purged {} attachments nothing references", purged);
    }

    refresh_storage_used(pool).await?;

    // A session is otherwise only removed if its token is presented after it expires
    let expired = SessionRepository::delete_expired(pool).await?;
    if expired > 0 {
        tracing::info!("Removed {} expired sessions", expired);
    }

    Ok(())
}

/// Remove what one account no longer needs. Each step takes the write lock for no more
/// than a batch at a time, and checks what it is about to delete once it has it.
async fn tidy_account(pool: &SqlitePool, user_id: &str) -> Result<(), sqlx::Error> {
    let before = |days| (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();

    purge_deleted_notes(pool, user_id).await?;

    // Its copy then goes as one that nothing uses
    if MoveRepository::end_idle(pool, user_id, &before(MOVE_RETENTION_DAYS)).await? {
        tracing::info!("Ended an idle move of user {}", user_id);
    }
    VaultRepository::delete_unused_generations(pool, user_id).await?;
    VaultRepository::delete_old_copy(pool, user_id).await?;

    let cutoff = before(UNREFERENCED_ATTACHMENT_RETENTION_DAYS);
    let deleted = BlobRepository::delete_unused(pool, user_id, &cutoff).await?;
    if deleted > 0 {
        tracing::info!("Deleted {} files of user {} that nothing names", deleted, user_id);
    }
    Ok(())
}

/// Bring each user's stored usage back to what's really there. A push only adds to
/// it, which overcounts edits and doesn't see deletions. Each user is measured
/// outside any write transaction, so that this doesn't hold the write lock while it
/// reads. What a push adds in between is put right by the next pass.
async fn refresh_storage_used(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let users = sqlx::query!("SELECT id, storage_quota_mb FROM users")
        .fetch_all(pool)
        .await?;

    for user in users {
        let used = match refresh_account_storage(pool, &user.id).await {
            Ok(used) => used,
            Err(e) => {
                tracing::warn!("Couldn't measure the storage of user {}: {}", user.id, e);
                continue;
            }
        };

        if user.storage_quota_mb.is_some_and(|quota| used > quota * 1024 * 1024) {
            tracing::warn!("User {} is over their storage quota: {} bytes", user.id, used);
        }
    }

    Ok(())
}

async fn refresh_account_storage(pool: &SqlitePool, user_id: &str) -> Result<i64, sqlx::Error> {
    let used = UserRepository::measure_storage(pool, user_id).await?;
    sqlx::query!("UPDATE users SET storage_used_bytes = ? WHERE id = ?", used, user_id)
        .execute(pool)
        .await?;
    Ok(used)
}

/// Delete a user's notes that have sat in the recycle bin past the retention period,
/// so they don't accumulate on the server indefinitely.
///
/// Not those of an account that has moved to a sealed vault: they are part of the old
/// copy that is kept for recovery, and nobody would read the tombstones.
///
/// The period runs from when the server last changed the note. `deleted_at` comes
/// from the client, and a note that arrives with an old one must still stay long
/// enough for other devices to see it.
///
/// Each note leaves a tombstone in the same transaction. A device that was offline
/// for the whole retention period would otherwise keep the note live for ever, and
/// push it back to every device on its next edit.
async fn purge_deleted_notes(pool: &SqlitePool, user_id: &str) -> Result<(), sqlx::Error> {
    let mut purged = 0;

    loop {
        let now = chrono::Utc::now();
        let cutoff = (now - chrono::Duration::days(DELETED_NOTE_RETENTION_DAYS)).to_rfc3339();
        let now = now.to_rfc3339();

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        if VaultRepository::has_moved(&mut tx, user_id).await? {
            break;
        }

        let due: Vec<(String, Option<String>)> = sqlx::query_as(BINNED_NOTES)
            .bind(user_id)
            .bind(&cutoff)
            .bind(PURGE_BATCH_SIZE)
            .fetch_all(&mut *tx)
            .await?;

        for (id, deleted_at) in &due {
            let deleted_at = deleted_at.as_deref().unwrap_or(&now);
            sqlx::query!("DELETE FROM notes WHERE id = ? AND user_id = ?", id, user_id)
                .execute(&mut *tx)
                .await?;
            record_tombstone(&mut tx, user_id, id, deleted_at, None, &now).await?;
        }

        tx.commit().await?;

        purged += due.len();
        if (due.len() as i64) < PURGE_BATCH_SIZE {
            break;
        }
    }

    if purged > 0 {
        tracing::info!(
            "Purged {} notes of user {} deleted more than {} days ago",
            purged,
            user_id,
            DELETED_NOTE_RETENTION_DAYS
        );
    }
    Ok(())
}
