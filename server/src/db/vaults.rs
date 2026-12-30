use axum::http::StatusCode;
use sqlx::SqliteConnection;

use crate::{
    error::{AppError, AppResult},
    models::{MoveInfo, Vault, VaultState},
};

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
}
