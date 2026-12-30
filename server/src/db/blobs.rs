use sqlx::{SqliteConnection, SqlitePool};

use super::moves::BATCH_BYTES;

/// How many files housekeeping deletes in one transaction, if `BATCH_BYTES` doesn't end
/// it first.
const FILE_BATCH: i64 = 20;

/// Sealed files, by account and generation, and which of them no item names.
///
/// A row of `blobs` is written once and never updated, as SQLite would rewrite
/// the whole file with it. So whether anything names a file is kept beside it, in
/// `unused_blobs`, and every write of a link keeps that right.
pub struct BlobRepository;

impl BlobRepository {
    /// Store a file unless one is held under its id; true if it was new. One that
    /// no item names yet is marked as unused from `now`.
    pub async fn put(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        id: &str,
        data: &[u8],
        now: &str,
    ) -> Result<bool, sqlx::Error> {
        let stored = sqlx::query(
            "INSERT OR IGNORE INTO blobs (user_id, generation, id, data, received_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(generation)
        .bind(id)
        .bind(data)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        if stored.rows_affected() == 0 {
            return Ok(false);
        }

        Self::mark_unnamed(conn, user_id, generation, &[id.to_string()], now).await?;
        Ok(true)
    }

    pub async fn get(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        id: &str,
    ) -> Result<Option<Vec<u8>>, sqlx::Error> {
        sqlx::query_scalar("SELECT data FROM blobs WHERE user_id = ? AND generation = ? AND id = ?")
            .bind(user_id)
            .bind(generation)
            .bind(id)
            .fetch_optional(conn)
            .await
    }

    /// Start a held file's unused time again, if nothing names it: the one case
    /// where a mark doesn't keep its time. A device that uploads it again is about
    /// to push what names it, and housekeeping mustn't remove it first.
    pub async fn renew_unused(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        id: &str,
        now: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE unused_blobs SET since = ?
             WHERE user_id = ? AND generation = ? AND blob_id = ?",
        )
        .bind(now)
        .bind(user_id)
        .bind(generation)
        .bind(id)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Mark as unused from `now` those of these files that are held and that no
    /// item names. One marked already keeps its time.
    pub(super) async fn mark_unnamed(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        ids: &[String],
        now: &str,
    ) -> Result<(), sqlx::Error> {
        // CROSS JOIN: the ids first, then each file by its key, never the reverse
        sqlx::query(
            "INSERT OR IGNORE INTO unused_blobs (user_id, generation, blob_id, since)
             SELECT b.user_id, b.generation, b.id, ?4
             FROM json_each(?3) j
             CROSS JOIN blobs b
               ON b.user_id = ?1 AND b.generation = ?2 AND b.id = j.value
             WHERE NOT EXISTS (
                 SELECT 1 FROM item_blobs l
                 WHERE l.user_id = b.user_id AND l.generation = b.generation
                   AND l.blob_id = b.id
             )",
        )
        .bind(user_id)
        .bind(generation)
        .bind(serde_json::json!(ids).to_string())
        .bind(now)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Unmark the files that an item names.
    pub(super) async fn unmark_named_by(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        kind: &str,
        item_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "DELETE FROM unused_blobs
             WHERE user_id = ?1 AND generation = ?2 AND blob_id IN (
                 SELECT blob_id FROM item_blobs
                 WHERE user_id = ?1 AND generation = ?2 AND kind = ?3 AND item_id = ?4
             )",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(item_id)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Work out the marks for a whole generation, for when its links have changed
    /// by other means than one item at a time.
    pub async fn refresh_references(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "DELETE FROM unused_blobs
             WHERE user_id = ? AND generation = ? AND EXISTS (
                 SELECT 1 FROM item_blobs l
                 WHERE l.user_id = unused_blobs.user_id
                   AND l.generation = unused_blobs.generation
                   AND l.blob_id = unused_blobs.blob_id
             )",
        )
        .bind(user_id)
        .bind(generation)
        .execute(&mut *conn)
        .await?;

        sqlx::query(
            "INSERT OR IGNORE INTO unused_blobs (user_id, generation, blob_id, since)
             SELECT b.user_id, b.generation, b.id, ?
             FROM blobs b
             WHERE b.user_id = ? AND b.generation = ? AND NOT EXISTS (
                 SELECT 1 FROM item_blobs l
                 WHERE l.user_id = b.user_id AND l.generation = b.generation
                   AND l.blob_id = b.id
             )",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(user_id)
        .bind(generation)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Delete the files of the vault in use that nothing has named since before
    /// `cutoff`, and return how many went. Each batch looks again, under the write lock,
    /// for a mark that is still old enough and for a live item that names the file, as
    /// a device can send either in between.
    ///
    /// The files of a copy that a move is preparing are never touched: they can arrive
    /// long before the notes that name them, and the move's device counts them.
    pub async fn delete_unused(
        pool: &SqlitePool,
        user_id: &str,
        cutoff: &str,
    ) -> Result<u64, sqlx::Error> {
        let mut deleted = 0;
        loop {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let mut due: Vec<(i64, String, i64)> = sqlx::query_as(
                "SELECT u.generation, u.blob_id, coalesce((
                     SELECT length(b.data) FROM blobs b
                     WHERE b.user_id = u.user_id AND b.generation = u.generation
                       AND b.id = u.blob_id
                 ), 0)
                 FROM vaults v
                 JOIN unused_blobs u ON u.user_id = v.user_id AND u.generation = v.generation
                 WHERE v.user_id = ? AND v.state = 'ready' AND u.since < ?
                   AND NOT EXISTS (
                       SELECT 1 FROM item_blobs l
                       JOIN items i ON i.user_id = l.user_id AND i.generation = l.generation
                                   AND i.kind = l.kind AND i.id = l.item_id
                       WHERE l.user_id = u.user_id AND l.generation = u.generation
                         AND l.blob_id = u.blob_id AND NOT i.gone
                   )
                 LIMIT ?",
            )
            .bind(user_id)
            .bind(cutoff)
            .bind(FILE_BATCH)
            .fetch_all(&mut *tx)
            .await?;

            // One goes whatever its size
            let mut bytes = 0;
            let fitting = due.iter().take_while(|(_, _, size)| {
                let fits = bytes == 0 || bytes + size <= BATCH_BYTES;
                bytes += size;
                fits
            });
            due.truncate(fitting.count());

            for (generation, id, _) in &due {
                for sql in [
                    "DELETE FROM blobs WHERE user_id = ? AND generation = ? AND id = ?",
                    "DELETE FROM unused_blobs WHERE user_id = ? AND generation = ? AND blob_id = ?",
                ] {
                    sqlx::query(sql)
                        .bind(user_id)
                        .bind(generation)
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            tx.commit().await?;

            deleted += due.len() as u64;
            if due.is_empty() {
                return Ok(deleted);
            }
        }
    }
}
