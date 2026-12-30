use axum::http::StatusCode;
use sqlx::{SqliteConnection, SqlitePool};

use super::vaults::ALREADY_EXPIRED;
use crate::{
    error::{AppError, AppResult},
    models::{MoveInfo, PreparedItem},
};

/// How a copy is deleted: each statement removes as many of its rows as it is told,
/// and this is how many `delete_in_batches` asks for. Few files go at a time, as each
/// can be large.
const COPY_BATCHES: [(&str, u64); 4] = [
    (
        "DELETE FROM items WHERE rowid IN (
             SELECT rowid FROM items WHERE user_id = ? AND generation = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM item_blobs WHERE (user_id, generation, kind, item_id, blob_id) IN (
             SELECT user_id, generation, kind, item_id, blob_id FROM item_blobs
             WHERE user_id = ? AND generation = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM unused_blobs WHERE (user_id, generation, blob_id) IN (
             SELECT user_id, generation, blob_id FROM unused_blobs
             WHERE user_id = ? AND generation = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM blobs WHERE rowid IN (
             SELECT rowid FROM blobs WHERE user_id = ? AND generation = ? LIMIT ?
         )",
        20,
    ),
];

/// The same for what an account has in the old tables. Rows that others refer to go
/// after those others, so that no batch grows by what it takes with it. Only a file
/// goes with its metadata, which belongs to one account and has that one file. The
/// change sequence isn't here, as the new vault goes on using it.
const OLD_COPY_BATCHES: [(&str, u64); 7] = [
    (
        "DELETE FROM note_versions WHERE rowid IN (
             SELECT rowid FROM note_versions WHERE user_id = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM note_attachments WHERE (user_id, note_id, attachment_id) IN (
             SELECT user_id, note_id, attachment_id FROM note_attachments
             WHERE user_id = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM attachments_meta WHERE rowid IN (
             SELECT rowid FROM attachments_meta WHERE user_id = ? LIMIT ?
         )",
        20,
    ),
    (
        "DELETE FROM notes WHERE rowid IN (
             SELECT rowid FROM notes WHERE user_id = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM saved_searches WHERE rowid IN (
             SELECT rowid FROM saved_searches WHERE user_id = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM note_deletions WHERE rowid IN (
             SELECT rowid FROM note_deletions WHERE user_id = ? LIMIT ?
         )",
        500,
    ),
    (
        "DELETE FROM wrapped_keys WHERE rowid IN (
             SELECT rowid FROM wrapped_keys WHERE user_id = ? LIMIT ?
         )",
        500,
    ),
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

/// Delete a copy a batch at a time, so that other writes get their turn. Each batch
/// checks again that the copy may go, and the rest stays if it may not. True if it
/// went whole.
pub(super) async fn delete_in_batches(
    pool: &SqlitePool,
    user_id: &str,
    copy: Doomed<'_>,
) -> Result<bool, sqlx::Error> {
    let batches: &[(&'static str, u64)] = match copy {
        Doomed::Sealed(_) => &COPY_BATCHES,
        Doomed::Old { .. } => &OLD_COPY_BATCHES,
    };
    for &(sql, limit) in batches {
        loop {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            if !copy.may_go(&mut tx, user_id).await? {
                return Ok(false);
            }
            let mut batch = sqlx::query(sql).bind(user_id);
            if let Doomed::Sealed(generation) = copy {
                batch = batch.bind(generation);
            }
            let deleted = batch.bind(limit as i64).execute(&mut *tx).await?.rows_affected();
            tx.commit().await?;
            if deleted < limit {
                break;
            }
        }
    }
    Ok(true)
}

/// A move, as the device doing it knows it.
#[derive(sqlx::FromRow)]
pub struct HeldMove {
    pub move_id: String,
    /// The one being prepared.
    pub generation: i64,
}

/// The move each account may have under way: a second copy of its vault, prepared
/// one generation up, where nothing but the move reads or writes.
pub struct MoveRepository;

impl MoveRepository {
    /// The account's move, if this device holds it.
    pub async fn held_by(
        conn: &mut SqliteConnection,
        user_id: &str,
        client_id: &str,
    ) -> Result<Option<HeldMove>, sqlx::Error> {
        sqlx::query_as(
            "SELECT move_id, generation FROM vault_moves WHERE user_id = ? AND client_id = ?",
        )
        .bind(user_id)
        .bind(client_id)
        .fetch_optional(conn)
        .await
    }

    /// The generation being prepared, if this device still holds this move, and
    /// `move_lost` otherwise. It counts as activity. A write calls this inside its
    /// own transaction, so that no other device can take over before it is done.
    pub async fn hold(
        conn: &mut SqliteConnection,
        user_id: &str,
        client_id: &str,
        move_id: &str,
    ) -> AppResult<i64> {
        sqlx::query_scalar(
            "UPDATE vault_moves SET active_at = ?
             WHERE user_id = ? AND client_id = ? AND move_id = ?
             RETURNING generation",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(user_id)
        .bind(client_id)
        .bind(move_id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| AppError::Coded {
            status: StatusCode::CONFLICT,
            code: "move_lost",
            message: "This device no longer holds the move".to_string(),
            extra: None,
        })
    }

    /// The refusal of whatever a move stands in the way of.
    pub fn in_progress(found: MoveInfo) -> AppError {
        AppError::Coded {
            status: StatusCode::CONFLICT,
            code: "move_in_progress",
            message: "The vault is being moved to a new copy".to_string(),
            extra: Some(serde_json::json!({
                "device": found.device,
                "lastActivity": found.last_activity,
            })),
        }
    }

    /// The generation for a new copy: above the account's `current` one and any
    /// that still has rows. What an abandoned move left is sealed under another
    /// key, so the two must never share a number, however slowly it is deleted.
    pub async fn next_generation(
        conn: &mut SqliteConnection,
        user_id: &str,
        current: i64,
    ) -> Result<i64, sqlx::Error> {
        let highest = Self::highest_below(conn, user_id, i64::MAX).await?;
        Ok(highest.map_or(current, |highest| highest.max(current)) + 1)
    }

    /// The highest generation below this one that has any rows.
    pub(super) async fn highest_below(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
    ) -> Result<Option<i64>, sqlx::Error> {
        // One query for each table, as each reads only the end of an index
        sqlx::query_scalar(
            "SELECT max(highest) FROM (
                 SELECT max(generation) AS highest FROM items
                 WHERE user_id = ?1 AND generation < ?2
                 UNION ALL
                 SELECT max(generation) FROM item_blobs WHERE user_id = ?1 AND generation < ?2
                 UNION ALL
                 SELECT max(generation) FROM blobs WHERE user_id = ?1 AND generation < ?2
                 UNION ALL
                 SELECT max(generation) FROM unused_blobs WHERE user_id = ?1 AND generation < ?2
             )",
        )
        .bind(user_id)
        .bind(generation)
        .fetch_one(conn)
        .await
    }

    /// Record that this device is moving the account to `generation`. The caller has
    /// checked, in the same write transaction, that there is no move.
    pub async fn start(
        conn: &mut SqliteConnection,
        user_id: &str,
        client_id: &str,
        generation: i64,
    ) -> Result<HeldMove, sqlx::Error> {
        let move_id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO vault_moves
                 (user_id, move_id, client_id, generation, started_at, active_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(&move_id)
        .bind(client_id)
        .bind(generation)
        .bind(&now)
        .bind(&now)
        .execute(conn)
        .await?;
        Ok(HeldMove { move_id, generation })
    }

    /// Forget the account's move, whoever holds it, and return its generation if there
    /// was one. The copy is left for `delete_copy`, once this has been committed.
    pub async fn end(
        conn: &mut SqliteConnection,
        user_id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        sqlx::query_scalar("DELETE FROM vault_moves WHERE user_id = ? RETURNING generation")
            .bind(user_id)
            .fetch_optional(conn)
            .await
    }

    /// The same for one with no activity since `cutoff`. It is one statement, so a
    /// device that comes back at the last moment either keeps its move or finds it gone.
    pub async fn end_idle(
        pool: &SqlitePool,
        user_id: &str,
        cutoff: &str,
    ) -> Result<bool, sqlx::Error> {
        let ended = sqlx::query("DELETE FROM vault_moves WHERE user_id = ? AND active_at < ?")
            .bind(user_id)
            .bind(cutoff)
            .execute(pool)
            .await?;
        Ok(ended.rows_affected() > 0)
    }

    /// Count what the copy has grown by, and return its new counted size. The
    /// total is kept rather than measured, as that would read the whole copy for
    /// each request.
    pub async fn grow(
        conn: &mut SqliteConnection,
        user_id: &str,
        bytes: i64,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(
            "UPDATE vault_moves SET prepared_bytes = prepared_bytes + ?
             WHERE user_id = ? RETURNING prepared_bytes",
        )
        .bind(bytes)
        .bind(user_id)
        .fetch_one(conn)
        .await
    }

    /// The items of a copy, without what is sealed in them: at most `limit` of those
    /// that come after this kind and id.
    pub async fn items(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        (kind, id): (&str, &str),
        limit: usize,
    ) -> Result<Vec<PreparedItem>, sqlx::Error> {
        sqlx::query_as(
            "SELECT kind, id, rev FROM items
             WHERE user_id = ? AND generation = ? AND (kind, id) > (?, ?)
             ORDER BY kind, id LIMIT ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .bind(limit as i64)
        .fetch_all(conn)
        .await
    }

    /// The ids of the files of a copy: at most `limit` of those that come after `id`.
    pub async fn blobs(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        id: &str,
        limit: usize,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT id FROM blobs WHERE user_id = ? AND generation = ? AND id > ?
             ORDER BY id LIMIT ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(id)
        .bind(limit as i64)
        .fetch_all(conn)
        .await
    }

    /// How many items and how many files a copy holds.
    pub async fn counts(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
    ) -> Result<(i64, i64), sqlx::Error> {
        sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM items WHERE user_id = ?1 AND generation = ?2),
                    (SELECT COUNT(*) FROM blobs WHERE user_id = ?1 AND generation = ?2)",
        )
        .bind(user_id)
        .bind(generation)
        .fetch_one(conn)
        .await
    }

    /// Delete all rows of a generation at once, for a transaction that is about to
    /// use its number for something else.
    pub async fn delete_leftovers(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
    ) -> Result<(), sqlx::Error> {
        for (sql, _) in COPY_BATCHES {
            // To SQLite, a negative limit is none
            sqlx::query(sql).bind(user_id).bind(generation).bind(-1).execute(&mut *conn).await?;
        }
        Ok(())
    }

    /// Delete all rows of a generation that nothing uses, a batch at a time.
    ///
    /// If the server stops half-way, no route reads the rows that are left. Nor do
    /// they come alive later: a new move gets a number above theirs, and a first key,
    /// whose number the client chooses, deletes what is there.
    pub async fn delete_copy(
        pool: &SqlitePool,
        user_id: &str,
        generation: i64,
    ) -> Result<(), sqlx::Error> {
        delete_in_batches(pool, user_id, Doomed::Sealed(generation)).await?;
        Ok(())
    }
}
