//! Deleting a whole copy of a vault, which can be large, without holding up every other
//! write meanwhile.

use sqlx::{SqliteConnection, SqlitePool};
use std::time::{Duration, Instant};

/// The expiry of an old copy that is to go at once: a time long past rather than the
/// current one, which a clock put back a moment later would make seem still to come.
/// Only a replaced key and the deletion of an account's notes set it, so it stands for
/// the user's own wish, whatever has become of the account since.
pub(super) const ALREADY_EXPIRED: &str = "1970-01-01T00:00:00+00:00";

/// About how much data one batch of a deletion takes with it, by the size of the rows.
/// Everything deleted is overwritten, and copied to the journal first, so a batch
/// without this limit could hold up every other write for as long as a gigabyte takes.
pub(super) const BATCH_BYTES: i64 = 50 * 1024 * 1024;

/// A statement that deletes one batch of an account's rows from a table, and how many
/// rows that is at most. It takes the user (`?1`), the rows (`?2`), the bytes (`?3`)
/// and, for a sealed copy, the generation (`?4`). One row goes whatever its size.
macro_rules! batch {
    ($rows:literal, $table:literal, $key:literal, $size:literal) => {
        batch!($rows, $table, $key, $size, "")
    };
    ($rows:literal, $table:literal, $key:literal, $size:literal, $of_copy:literal) => {
        (
            concat!(
                "DELETE FROM ", $table, " WHERE (", $key, ") IN (
                     SELECT ", $key, " FROM (
                         SELECT ", $key, ", row_number() OVER batch AS place,
                                sum(bytes) OVER batch AS total
                         FROM (SELECT ", $key, ", ", $size, " AS bytes FROM ", $table, "
                               WHERE user_id = ?1", $of_copy, " LIMIT ?2)
                         WINDOW batch AS (ROWS UNBOUNDED PRECEDING)
                     ) WHERE total <= ?3 OR place = 1
                 )"
            ),
            $rows,
        )
    };
}

/// How a copy is deleted. The size is that of what can be large in a row, and is known
/// without reading it.
pub(super) const COPY_BATCHES: [(&str, i64); 4] = [
    batch!(
        500,
        "items",
        "rowid",
        "length(data) + octet_length(ancestors)",
        " AND generation = ?4"
    ),
    batch!(
        500,
        "item_blobs",
        "user_id, generation, kind, item_id, blob_id",
        "0",
        " AND generation = ?4"
    ),
    batch!(500, "unused_blobs", "user_id, generation, blob_id", "0", " AND generation = ?4"),
    batch!(20, "blobs", "rowid", "length(data)", " AND generation = ?4"),
];

/// The same for what an account has in the old tables. Rows that others refer to go
/// after those others, so that no batch grows by what it takes with it. Only a file
/// goes with its metadata, which belongs to one account and has that one file. The
/// change sequence isn't here, as the new vault goes on using it.
const OLD_COPY_BATCHES: [(&str, i64); 7] = [
    batch!(
        500,
        "note_versions",
        "rowid",
        "octet_length(content) + octet_length(tags) + octet_length(attachments)"
    ),
    batch!(500, "note_attachments", "user_id, note_id, attachment_id", "0"),
    batch!(
        20,
        "attachments_meta",
        "rowid",
        "coalesce((SELECT length(d.data) FROM attachments_data d
                   WHERE d.id = attachments_meta.id), 0)"
    ),
    batch!(
        500,
        "notes",
        "rowid",
        "octet_length(content) + octet_length(tags) + coalesce(octet_length(hash_chain), 0)"
    ),
    batch!(500, "saved_searches", "rowid", "octet_length(name) + octet_length(query)"),
    batch!(500, "note_deletions", "rowid", "0"),
    batch!(500, "wrapped_keys", "rowid", "0"),
];

/// A copy of an account's vault that is to be deleted.
#[derive(Clone, Copy)]
pub(super) enum Doomed<'a> {
    /// A sealed one, by its generation.
    Sealed(i64),
    /// The one in the old tables, if the time it is kept until has passed by `now`.
    Old { now: &'a str },
}

impl Doomed<'_> {
    /// Whether nothing needs it. A sealed copy is needed if it is a ready account's
    /// current one or being prepared; an empty account has a generation too, but
    /// nothing in it. The old one is all there is of an account that hasn't moved, which
    /// has no row here. An account can be emptied before it has gone, and is no longer
    /// ready then; it says so by the time it sets.
    async fn may_go(self, conn: &mut SqliteConnection, user_id: &str) -> Result<bool, sqlx::Error> {
        match self {
            Doomed::Sealed(generation) => sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM vaults
                                    WHERE user_id = ?1 AND generation = ?2 AND state = 'ready')
                    AND NOT EXISTS (SELECT 1 FROM vault_moves
                                    WHERE user_id = ?1 AND generation = ?2)",
            )
            .bind(user_id)
            .bind(generation),
            Doomed::Old { now } => sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM vaults
                                WHERE user_id = ? AND old_copy_expires_at <= ?
                                  AND (state = 'ready' OR old_copy_expires_at = ?))",
            )
            .bind(user_id)
            .bind(now)
            .bind(ALREADY_EXPIRED),
        }
        .fetch_one(conn)
        .await
    }
}

/// Let other writes in after a batch that began at this time. SQLite's lock has no queue:
/// whoever waits for it looks again every so often, up to 100 ms apart, and as a rule
/// never finds it free in the instant between two batches. So the lock stays free for as
/// long as the batch held it, up to a time in which everyone looks.
pub(super) async fn give_way(began: Instant) {
    tokio::time::sleep(began.elapsed().min(Duration::from_millis(200))).await;
}

/// Delete a copy a batch at a time, so that other writes get their turn. Each batch
/// checks again that the copy may go, and the rest stays if it may not. True if it
/// went whole.
pub(super) async fn delete_in_batches(
    pool: &SqlitePool,
    user_id: &str,
    copy: Doomed<'_>,
) -> Result<bool, sqlx::Error> {
    let batches: &[(&'static str, i64)] = match copy {
        Doomed::Sealed(_) => &COPY_BATCHES,
        Doomed::Old { .. } => &OLD_COPY_BATCHES,
    };
    for &(sql, rows) in batches {
        loop {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let began = Instant::now();
            if !copy.may_go(&mut tx, user_id).await? {
                return Ok(false);
            }
            let mut batch = sqlx::query(sql).bind(user_id).bind(rows).bind(BATCH_BYTES);
            if let Doomed::Sealed(generation) = copy {
                batch = batch.bind(generation);
            }
            let deleted = batch.execute(&mut *tx).await?.rows_affected();
            tx.commit().await?;
            // Not when it was less than asked for: its size may have ended it
            if deleted == 0 {
                break;
            }
            give_way(began).await;
        }
    }
    Ok(true)
}
