use axum::http::StatusCode;
use sqlx::{SqliteConnection, SqlitePool};

use super::moves::{delete_in_batches, Doomed, MoveRepository};
use crate::{
    error::{AppError, AppResult},
    models::{MoveInfo, Vault, VaultState},
};

/// The expiry of an old copy that is to go at once: a time long past rather than the
/// current one, which a clock put back a moment later would make seem still to come.
/// Only a replaced key and the deletion of an account's notes set it, so it stands for
/// the user's own wish, whatever has become of the account since.
pub(super) const ALREADY_EXPIRED: &str = "1970-01-01T00:00:00+00:00";

/// A copy that a move has prepared, and the key it is sealed under.
///
/// Deliberately not `Debug`, so that a `{:?}` can't log the wrapped key or key id.
pub struct PreparedCopy<'a> {
    pub generation: i64,
    pub key_id: &'a str,
    pub wrapped_key: &'a str,
    /// Its counted size.
    pub bytes: i64,
}

/// Each account's sealed vault. These take a connection rather than the pool, so
/// that a write can check the vault inside its own transaction.
pub struct VaultRepository;

impl VaultRepository {
    /// The account's vault. One with no row has not moved: it is `legacy` if it
    /// holds anything in the old format, and `empty` otherwise, at generation 0.
    pub async fn get(conn: &mut SqliteConnection, user_id: &str) -> Result<Vault, sqlx::Error> {
        let stored: Option<Vault> = sqlx::query_as(
            "SELECT state, generation, key_id, wrapped_key, key_updated_at
             FROM vaults WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(vault) = stored {
            return Ok(vault);
        }

        let has_old_data: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM notes WHERE user_id = ?1)
                 OR EXISTS (SELECT 1 FROM note_versions WHERE user_id = ?1)
                 OR EXISTS (SELECT 1 FROM saved_searches WHERE user_id = ?1)
                 OR EXISTS (SELECT 1 FROM note_deletions WHERE user_id = ?1)
                 OR EXISTS (SELECT 1 FROM wrapped_keys WHERE user_id = ?1)",
        )
        .bind(user_id)
        .fetch_one(conn)
        .await?;

        Ok(Vault {
            state: if has_old_data { VaultState::Legacy } else { VaultState::Empty },
            generation: 0,
            key_id: None,
            wrapped_key: None,
            key_updated_at: None,
        })
    }

    /// Whether the account has ever moved to a sealed vault, even if it has been emptied
    /// since. What is in the old tables is then no longer its notes.
    pub async fn has_moved(
        conn: &mut SqliteConnection,
        user_id: &str,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM vaults WHERE user_id = ?)")
            .bind(user_id)
            .fetch_one(conn)
            .await
    }

    /// `vault_changed` unless the account is ready at exactly this generation and
    /// key. A write calls this inside its own transaction, so that the vault
    /// can't change between the check and the write.
    pub async fn require(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        key_id: &str,
    ) -> AppResult<()> {
        let vault = Self::get(conn, user_id).await?;
        if vault.state == VaultState::Ready
            && vault.generation == generation
            && vault.key_id.as_deref() == Some(key_id)
        {
            return Ok(());
        }

        Err(Self::changed())
    }

    pub fn changed() -> AppError {
        AppError::Coded {
            status: StatusCode::CONFLICT,
            code: "vault_changed",
            message: "The vault on the server has changed".to_string(),
            extra: None,
        }
    }

    pub fn key_changed() -> AppError {
        AppError::Coded {
            status: StatusCode::CONFLICT,
            code: "key_changed",
            message: "The wrapped key has changed since it was read".to_string(),
            extra: None,
        }
    }

    /// Make the account ready under its first key; `vault_changed` if it is ready
    /// already. The caller has checked, in the same transaction, the rest of what
    /// makes it empty: a `legacy` account has no row for this statement to see.
    pub async fn put_first_key(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        key_id: &str,
        wrapped_key: &str,
        now: &str,
    ) -> AppResult<()> {
        let written = sqlx::query(
            "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key, key_updated_at)
             VALUES (?, 'ready', ?, ?, ?, ?)
             ON CONFLICT(user_id) DO UPDATE SET
               state = excluded.state,
               generation = excluded.generation,
               key_id = excluded.key_id,
               wrapped_key = excluded.wrapped_key,
               key_updated_at = excluded.key_updated_at
             WHERE vaults.state = 'empty'",
        )
        .bind(user_id)
        .bind(generation)
        .bind(key_id)
        .bind(wrapped_key)
        .bind(now)
        .execute(conn)
        .await?;
        if written.rows_affected() == 0 {
            return Err(Self::changed());
        }
        Ok(())
    }

    /// Replace the wrapped copy of a ready vault's key. The key itself, and so its
    /// id and generation, stay: `vault_changed` unless the vault is ready at
    /// exactly these.
    pub async fn replace_wrapped_key(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        key_id: &str,
        wrapped_key: &str,
        now: &str,
    ) -> AppResult<()> {
        let written = sqlx::query(
            "UPDATE vaults SET wrapped_key = ?, key_updated_at = ?
             WHERE user_id = ? AND state = 'ready' AND generation = ? AND key_id = ?",
        )
        .bind(wrapped_key)
        .bind(now)
        .bind(user_id)
        .bind(generation)
        .bind(key_id)
        .execute(conn)
        .await?;
        if written.rows_affected() == 0 {
            return Err(Self::changed());
        }
        Ok(())
    }

    /// The move under way for the account, as the device `client_id` is told of it.
    pub async fn current_move(
        conn: &mut SqliteConnection,
        user_id: &str,
        client_id: &str,
    ) -> Result<Option<MoveInfo>, sqlx::Error> {
        // `IS` rather than `=`: the device may have been removed, leaving NULL
        sqlx::query_as(
            "SELECT c.device_name AS device, m.started_at, m.active_at AS last_activity,
                    m.client_id IS ?2 AS mine
             FROM vault_moves m
             LEFT JOIN clients c ON c.id = m.client_id
             WHERE m.user_id = ?1",
        )
        .bind(user_id)
        .bind(client_id)
        .fetch_optional(conn)
        .await
    }

    /// When the wrapped copy of the account's key was last written, exactly as the
    /// server gives it to clients. `None` if it has no key, as an account that hasn't
    /// moved may not.
    pub async fn key_time(
        conn: &mut SqliteConnection,
        user_id: &str,
        vault: &Vault,
    ) -> Result<Option<String>, sqlx::Error> {
        if vault.state != VaultState::Legacy {
            return Ok(vault.key_updated_at.clone());
        }
        sqlx::query_scalar("SELECT updated_at FROM wrapped_keys WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(conn)
            .await
    }

    /// Whether anything a pull returns has changed after the sequence `from`, in the
    /// old tables for an account that hasn't moved.
    pub async fn has_changed_since(
        conn: &mut SqliteConnection,
        user_id: &str,
        vault: &Vault,
        from: i64,
    ) -> Result<bool, sqlx::Error> {
        if vault.state == VaultState::Legacy {
            // What `cursor_page` reads. A file isn't here: one that arrives late gives
            // its note a new sequence
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM notes WHERE user_id = ?1 AND change_seq > ?2)
                     OR EXISTS (SELECT 1 FROM note_versions WHERE user_id = ?1 AND change_seq > ?2)
                     OR EXISTS (SELECT 1 FROM saved_searches WHERE user_id = ?1 AND change_seq > ?2)
                     OR EXISTS (SELECT 1 FROM note_deletions WHERE user_id = ?1 AND change_seq > ?2)",
            )
            .bind(user_id)
            .bind(from)
        } else {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM items
                                WHERE user_id = ? AND generation = ? AND seq > ?)",
            )
            .bind(user_id)
            .bind(vault.generation)
            .bind(from)
        }
        .fetch_one(conn)
        .await
    }

    /// Make a prepared copy the account's vault, in place of whatever it has. The
    /// caller has checked in the same transaction that it may, and ends the move.
    /// What is in the old tables is kept until `keep_old_copy_until`, or may go at once.
    pub async fn switch(
        conn: &mut SqliteConnection,
        user_id: &str,
        copy: &PreparedCopy<'_>,
        now: &str,
        keep_old_copy_until: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key, key_updated_at,
                                 old_copy_expires_at)
             VALUES (?, 'ready', ?, ?, ?, ?, ?)
             ON CONFLICT(user_id) DO UPDATE SET
               generation = excluded.generation,
               key_id = excluded.key_id,
               wrapped_key = excluded.wrapped_key,
               key_updated_at = excluded.key_updated_at,
               old_copy_expires_at = excluded.old_copy_expires_at",
        )
        .bind(user_id)
        .bind(copy.generation)
        .bind(copy.key_id)
        .bind(copy.wrapped_key)
        .bind(now)
        .bind(keep_old_copy_until.unwrap_or(ALREADY_EXPIRED))
        .execute(&mut *conn)
        .await?;

        sqlx::query("UPDATE users SET storage_used_bytes = ? WHERE id = ?")
            .bind(copy.bytes)
            .bind(user_id)
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Make the account empty, at a generation above its own and above `seen`, and
    /// return that. From here on no route reads anything it had: the caller deletes
    /// the rows once this has been committed, and housekeeping whatever is left.
    ///
    /// It works on an account that hasn't moved as well, and gives up its notes too.
    pub async fn empty(
        conn: &mut SqliteConnection,
        user_id: &str,
        seen: i64,
    ) -> Result<i64, sqlx::Error> {
        let generation = sqlx::query_scalar(
            "INSERT INTO vaults (user_id, state, generation, old_copy_expires_at)
             VALUES (?1, 'empty', ?2 + 1, ?3)
             ON CONFLICT(user_id) DO UPDATE SET
               state = excluded.state,
               generation = max(excluded.generation, vaults.generation + 1),
               key_id = NULL,
               wrapped_key = NULL,
               key_updated_at = NULL,
               old_copy_expires_at = excluded.old_copy_expires_at
             RETURNING generation",
        )
        .bind(user_id)
        .bind(seen)
        .bind(ALREADY_EXPIRED)
        .fetch_one(&mut *conn)
        .await?;

        sqlx::query("UPDATE users SET storage_used_bytes = 0 WHERE id = ?")
            .bind(user_id)
            .execute(conn)
            .await?;
        Ok(generation)
    }

    /// Delete the wrapped key from before the account moved, if it is still kept.
    pub async fn delete_old_key(
        conn: &mut SqliteConnection,
        user_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM wrapped_keys WHERE user_id = ?")
            .bind(user_id)
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Delete every generation that is neither the one in use nor held by a move.
    pub async fn delete_unused_generations(
        pool: &SqlitePool,
        user_id: &str,
    ) -> Result<(), sqlx::Error> {
        Self::delete_generations_below(pool, user_id, i64::MAX).await
    }

    /// Delete every generation below this one that nothing uses.
    pub async fn delete_generations_below(
        pool: &SqlitePool,
        user_id: &str,
        generation: i64,
    ) -> Result<(), sqlx::Error> {
        let mut below = generation;
        loop {
            let mut conn = pool.acquire().await?;
            let found = MoveRepository::highest_below(&mut conn, user_id, below).await?;
            drop(conn);
            let Some(found) = found else {
                return Ok(());
            };
            MoveRepository::delete_copy(pool, user_id, found).await?;
            // Down from there even if it had to stay, so that this ends
            below = found;
        }
    }

    /// Delete what an account that has moved still has in the old tables, wrapped key
    /// included, if the time it is kept until has passed. One that hasn't moved has no
    /// such time, so calling this for it does nothing.
    pub async fn delete_old_copy(pool: &SqlitePool, user_id: &str) -> Result<(), sqlx::Error> {
        let now = chrono::Utc::now().to_rfc3339();
        while delete_in_batches(pool, user_id, Doomed::Old { now: &now }).await? {
            // One statement, so that nothing can arrive between the check and the write.
            // If something has arrived in a table already finished, the copy stays due
            // and is gone over again. Versions and links can't be there without a note,
            // nor a file without its metadata
            let cleared = sqlx::query(
                "UPDATE vaults SET old_copy_expires_at = NULL
                 WHERE user_id = ?1 AND old_copy_expires_at <= ?2
                   AND (state = 'ready' OR old_copy_expires_at = ?3)
                   AND NOT EXISTS (SELECT 1 FROM notes WHERE user_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM attachments_meta WHERE user_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM saved_searches WHERE user_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM note_deletions WHERE user_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM wrapped_keys WHERE user_id = ?1)",
            )
            .bind(user_id)
            .bind(&now)
            .bind(ALREADY_EXPIRED)
            .execute(pool)
            .await?
            .rows_affected();
            if cleared > 0 {
                break;
            }
        }
        Ok(())
    }
}
