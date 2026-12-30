use axum::http::StatusCode;
use futures::TryStreamExt;
use sqlx::{SqliteConnection, SqlitePool};

use super::deletion::{delete_in_batches, Doomed, COPY_BATCHES};
use crate::{
    error::{AppError, AppResult},
    models::{Absent, ItemName, LeftBehind, MoveInfo, PreparedItem, Vault, VaultState},
};

/// The items of the vault in use (`?3`) that the copy (`?2`) lacks.
pub const ABSENT_ITEMS: &str = "SELECT l.kind, l.id FROM items l
     WHERE l.user_id = ?1 AND l.generation = ?3
       AND NOT EXISTS (SELECT 1 FROM items p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.kind = l.kind
                         AND p.id = l.id)
       AND NOT (l.kind = 'version' AND EXISTS (
           SELECT 1 FROM items n
           WHERE n.user_id = ?1 AND n.generation = ?2 AND n.kind = 'note' AND n.id = l.note_id
             AND n.gone))
     ORDER BY l.kind, l.id";

/// Its files that the copy lacks, whether or not an item names them.
pub const ABSENT_BLOBS: &str = "SELECT l.id FROM blobs l
     WHERE l.user_id = ?1 AND l.generation = ?3
       AND NOT EXISTS (SELECT 1 FROM blobs p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.id = l.id)
     ORDER BY l.id";

/// The same for a vault in the old tables, where a deletion is what is a deleted note
/// here. Without the `+`, SQLite would read every account's rows in the order asked for.
pub const ABSENT_OLD_ITEMS: [&str; 4] = [
    "SELECT 'note' AS kind, l.id FROM notes l
     WHERE l.user_id = ?1
       AND NOT EXISTS (SELECT 1 FROM items p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.kind = 'note'
                         AND p.id = l.id)
     ORDER BY +l.id",
    "SELECT 'note' AS kind, l.id FROM note_deletions l
     WHERE l.user_id = ?1
       AND NOT EXISTS (SELECT 1 FROM items p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.kind = 'note'
                         AND p.id = l.id)
       AND NOT EXISTS (SELECT 1 FROM notes n WHERE n.user_id = ?1 AND n.id = l.id)
     ORDER BY +l.id",
    "SELECT 'search' AS kind, l.id FROM saved_searches l
     WHERE l.user_id = ?1
       AND NOT EXISTS (SELECT 1 FROM items p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.kind = 'search'
                         AND p.id = l.id)
     ORDER BY +l.id",
    "SELECT 'version' AS kind, l.version_key AS id FROM note_versions l
     WHERE l.user_id = ?1
       AND NOT EXISTS (SELECT 1 FROM items p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.kind = 'version'
                         AND p.id = l.version_key)
       AND NOT EXISTS (SELECT 1 FROM items n
                       WHERE n.user_id = ?1 AND n.generation = ?2 AND n.kind = 'note'
                         AND n.id = l.note_id AND n.gone)
     ORDER BY l.version_key",
];

/// The files in the old tables, but for those that were announced and never arrived.
pub const ABSENT_OLD_BLOBS: &str = "SELECT l.attachment_id FROM attachments_meta l
     WHERE l.user_id = ?1
       AND NOT EXISTS (SELECT 1 FROM blobs p
                       WHERE p.user_id = ?1 AND p.generation = ?2 AND p.id = l.attachment_id)
       AND EXISTS (SELECT 1 FROM attachments_data d WHERE d.id = l.id)
     ORDER BY l.attachment_id";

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

    /// What the account's vault holds and the copy being prepared at `generation` lacks, but
    /// for what is left behind on purpose: at most `limit` items and files together, the
    /// items first. The ids are the same in both, whichever way the vault is moved. The
    /// versions of a note that is deleted in the copy aren't missing, as they go with it.
    pub async fn absent(
        conn: &mut SqliteConnection,
        user_id: &str,
        vault: &Vault,
        generation: i64,
        left_behind: &LeftBehind,
        limit: usize,
    ) -> Result<Absent, sqlx::Error> {
        // The old tables have no generation
        let (items_sql, blobs_sql, live) = if vault.state == VaultState::Legacy {
            (&ABSENT_OLD_ITEMS[..], ABSENT_OLD_BLOBS, None)
        } else {
            (&[ABSENT_ITEMS][..], ABSENT_BLOBS, Some(vault.generation))
        };

        // One row at a time, as what is left behind can be most of a vault
        let mut items: Vec<ItemName> = Vec::new();
        for &sql in items_sql {
            let mut query = sqlx::query_as(sql).bind(user_id).bind(generation);
            if let Some(live) = live {
                query = query.bind(live);
            }
            let mut rows = query.fetch(&mut *conn);
            while items.len() < limit {
                let Some(item) = rows.try_next().await? else { break };
                if !left_behind.items.contains(&item) {
                    items.push(item);
                }
            }
        }
        let mut blobs: Vec<String> = Vec::new();
        let mut query = sqlx::query_scalar(blobs_sql).bind(user_id).bind(generation);
        if let Some(live) = live {
            query = query.bind(live);
        }
        let mut rows = query.fetch(conn);
        while items.len() + blobs.len() < limit {
            let Some(id) = rows.try_next().await? else { break };
            if !left_behind.blobs.contains(&id) {
                blobs.push(id);
            }
        }
        Ok(Absent { items, blobs })
    }

    /// Delete all rows of a generation at once, for a transaction that is about to
    /// use its number for something else. The caller has run `delete_copy` first, so
    /// that little is left to do while it has the write lock.
    pub async fn delete_leftovers(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
    ) -> Result<(), sqlx::Error> {
        for (sql, _) in COPY_BATCHES {
            // To SQLite, a negative limit is none
            sqlx::query(sql)
                .bind(user_id)
                .bind(-1)
                .bind(i64::MAX)
                .bind(generation)
                .execute(&mut *conn)
                .await?;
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
