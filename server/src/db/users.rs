use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::collections::HashMap;
use uuid::Uuid;

use super::{ItemRepository, VaultRepository};
use crate::{config::Config, models::User};

/// How many notes an account has, `$user` being the SQL for its id. An account that has
/// moved is counted in its sealed vault alone, as its old notes may still be kept. The
/// server can't tell there which are in the bin, so they count until deleted for good.
macro_rules! note_count {
    ($user:literal) => {
        concat!(
            "CASE WHEN EXISTS (SELECT 1 FROM vaults v WHERE v.user_id = ",
            $user,
            ") THEN (
                 SELECT COUNT(*) FROM vaults v
                 JOIN items i ON i.user_id = v.user_id AND i.generation = v.generation
                 WHERE v.user_id = ",
            $user,
            " AND v.state = 'ready' AND i.kind = 'note' AND NOT i.gone
             ) ELSE (
                 SELECT COUNT(*) FROM notes n WHERE n.user_id = ",
            $user,
            " AND n.deleted = 0
             ) END"
        )
    };
}

/// User repository for database operations
pub struct UserRepository;

impl UserRepository {
    /// Create a new user, with the limits new accounts get on this server. Returns
    /// `None` if the address is taken, in any case. The check is part of the insert,
    /// so that two registrations at once can't both pass it.
    pub async fn create(
        pool: &SqlitePool,
        email: &str,
        password_hash: &str,
        config: &Config,
    ) -> Result<Option<User>, sqlx::Error> {
        let id = Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();

        let inserted = sqlx::query!(
            r#"
            INSERT INTO users (
                id, email, password_hash, created_at, approved, is_admin, is_active,
                storage_quota_mb, max_upload_size_mb, inbox_max_items, inbox_max_size_mb
            )
            SELECT ?1, ?2, ?3, ?4, 0, 0, 1, ?5, ?6, ?7, ?8
            WHERE NOT EXISTS (SELECT 1 FROM users WHERE email = ?2 COLLATE NOCASE)
            "#,
            id,
            email,
            password_hash,
            now,
            config.default_storage_quota_mb,
            config.default_max_upload_size_mb,
            config.default_inbox_max_items,
            config.default_inbox_max_size_mb
        )
        .execute(pool)
        .await?;

        if inserted.rows_affected() == 0 {
            return Ok(None);
        }

        Self::get_by_id(pool, &id).await.map(Some)
    }

    /// Get user by ID
    pub async fn get_by_id(pool: &SqlitePool, id: &str) -> Result<User, sqlx::Error> {
        sqlx::query_as!(
            User,
            r#"SELECT * FROM users WHERE id = ?"#,
            id
        )
        .fetch_one(pool)
        .await
    }

    /// Get user by email
    pub async fn get_by_email(pool: &SqlitePool, email: &str) -> Result<User, sqlx::Error> {
        Self::find_by_email(pool, email)
            .await?
            .ok_or(sqlx::Error::RowNotFound)
    }

    /// Find a user by email, if there is one, whatever case it was typed in. Accounts
    /// that differ only by case can exist from before that was refused, so the exact
    /// address wins: anything else would lock one of them out.
    pub async fn find_by_email(pool: &SqlitePool, email: &str) -> Result<Option<User>, sqlx::Error> {
        let email = email.trim();

        sqlx::query_as!(
            User,
            r#"SELECT * FROM users WHERE email = ?1 COLLATE NOCASE
               ORDER BY email = ?1 DESC, created_at
               LIMIT 1"#,
            email
        )
        .fetch_optional(pool)
        .await
    }

    /// Check if email exists, in any case
    pub async fn email_exists(pool: &SqlitePool, email: &str) -> Result<bool, sqlx::Error> {
        let email = email.trim();
        let result = sqlx::query!(
            r#"SELECT COUNT(*) as count FROM users WHERE email = ? COLLATE NOCASE"#,
            email
        )
        .fetch_one(pool)
        .await?;

        Ok(result.count > 0)
    }

    /// Get all users (for admin)
    pub async fn get_all(pool: &SqlitePool) -> Result<Vec<User>, sqlx::Error> {
        sqlx::query_as!(
            User,
            r#"SELECT * FROM users ORDER BY created_at DESC"#
        )
        .fetch_all(pool)
        .await
    }

    /// Approve a user. `approved_by` is the admin who did, if it was one: the
    /// command line has no account behind it.
    pub async fn approve(
        pool: &SqlitePool,
        user_id: &str,
        approved_by: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = chrono::Utc::now().to_rfc3339();

        sqlx::query!(
            r#"
            UPDATE users
            SET approved = 1, approved_at = ?, approved_by = ?
            WHERE id = ?
            "#,
            now,
            approved_by,
            user_id
        )
        .execute(pool)
        .await?;

        Ok(())
    }

    /// What a user holds on the server, in bytes. For an account that has moved, that is
    /// its vault, by the size that pushes are counted at. For any other, it is blobs, and
    /// the content and tags of notes and versions. Reads every note, so it isn't for the
    /// request path.
    pub async fn measure_storage(pool: &SqlitePool, user_id: &str) -> Result<i64, sqlx::Error> {
        // One transaction, so that an account that moves meanwhile isn't measured in
        // tables it no longer uses
        let mut tx = pool.begin().await?;
        if VaultRepository::has_moved(&mut tx, user_id).await? {
            return ItemRepository::stored_size(&mut tx, Some(user_id)).await;
        }

        sqlx::query_scalar(
            "SELECT
               COALESCE((SELECT SUM(LENGTH(content) + LENGTH(tags)) FROM notes WHERE user_id = ?1), 0)
             + COALESCE((SELECT SUM(LENGTH(content) + LENGTH(tags)) FROM note_versions WHERE user_id = ?1), 0)
             + COALESCE((SELECT SUM(LENGTH(d.data)) FROM attachments_meta m
                         JOIN attachments_data d ON d.id = m.id WHERE m.user_id = ?1), 0)",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
    }

    /// What the statistics give as stored, in bytes: the vaults of the accounts that have
    /// moved, and the files of the others, by the sizes their clients gave.
    pub async fn total_storage(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
        let mut tx = pool.begin().await?;
        let old_files: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(size), 0) FROM attachments_meta
             WHERE user_id NOT IN (SELECT user_id FROM vaults)",
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok(old_files + ItemRepository::stored_size(&mut tx, None).await?)
    }

    /// Set a user's password, which also satisfies a forced change.
    pub async fn set_password(
        conn: &mut SqliteConnection,
        user_id: &str,
        password_hash: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"UPDATE users SET password_hash = ?, must_change_password = 0 WHERE id = ?"#,
            password_hash,
            user_id
        )
        .execute(conn)
        .await?;

        Ok(())
    }

    /// Deactivate a user
    pub async fn deactivate(conn: &mut SqliteConnection, user_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"UPDATE users SET is_active = 0 WHERE id = ?"#,
            user_id
        )
        .execute(conn)
        .await?;

        Ok(())
    }

    /// Reactivate a user
    pub async fn activate(pool: &SqlitePool, user_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"UPDATE users SET is_active = 1 WHERE id = ?"#,
            user_id
        )
        .execute(pool)
        .await?;

        Ok(())
    }

    /// Update last login timestamp
    pub async fn update_last_login(pool: &SqlitePool, user_id: &str) -> Result<(), sqlx::Error> {
        let now = chrono::Utc::now().to_rfc3339();

        sqlx::query!(
            r#"UPDATE users SET last_login_at = ? WHERE id = ?"#,
            now,
            user_id
        )
        .execute(pool)
        .await?;

        Ok(())
    }

    /// Get user count by approval status
    pub async fn get_count_by_status(
        pool: &SqlitePool,
    ) -> Result<(i64, i64, i64), sqlx::Error> {
        let total = sqlx::query!(r#"SELECT COUNT(*) as count FROM users"#)
            .fetch_one(pool)
            .await?
            .count;

        let approved = sqlx::query!(r#"SELECT COUNT(*) as count FROM users WHERE approved = 1"#)
            .fetch_one(pool)
            .await?
            .count;

        let pending = sqlx::query!(r#"SELECT COUNT(*) as count FROM users WHERE approved = 0"#)
            .fetch_one(pool)
            .await?
            .count;

        Ok((total, approved, pending))
    }

    /// Get note count for a user
    pub async fn get_note_count(pool: &SqlitePool, user_id: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(concat!("SELECT ", note_count!("?1")))
            .bind(user_id)
            .fetch_one(pool)
            .await
    }

    /// The note count of every user, by id
    pub async fn note_counts(pool: &SqlitePool) -> Result<HashMap<String, i64>, sqlx::Error> {
        let counts: Vec<(String, i64)> =
            sqlx::query_as(concat!("SELECT u.id, ", note_count!("u.id"), " FROM users u"))
                .fetch_all(pool)
                .await?;
        Ok(counts.into_iter().collect())
    }

    /// How many files a user's notes have, not counting deleted notes and versions, and
    /// their size in bytes
    pub async fn attachment_stats(
        pool: &SqlitePool,
        user_id: &str,
    ) -> Result<(i64, i64), sqlx::Error> {
        sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM (
                 SELECT m.size FROM attachments_meta m
                 WHERE m.user_id = ?1
                   AND NOT EXISTS (SELECT 1 FROM vaults WHERE user_id = ?1)
                   AND EXISTS (
                       SELECT 1 FROM note_attachments na
                       JOIN notes n ON n.id = na.note_id AND n.user_id = na.user_id
                       WHERE na.user_id = ?1 AND na.attachment_id = m.attachment_id
                         AND n.deleted = 0
                   )
                 UNION ALL
                 SELECT length(b.data) FROM vaults v
                 JOIN blobs b ON b.user_id = v.user_id AND b.generation = v.generation
                 WHERE v.user_id = ?1 AND v.state = 'ready' AND EXISTS (
                     SELECT 1 FROM item_blobs l
                     JOIN items i ON i.user_id = l.user_id AND i.generation = l.generation
                                 AND i.kind = l.kind AND i.id = l.item_id
                     WHERE l.user_id = b.user_id AND l.generation = b.generation
                       AND l.blob_id = b.id AND l.kind = 'note' AND NOT i.gone
                 )
             )",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await
    }

    /// When the server last stored a change to a user's notes, if it has any. In a vault
    /// that is the time of the last item in order, as looking for the latest time would
    /// read every item, sealed text and all.
    pub async fn last_change(
        pool: &SqlitePool,
        user_id: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT CASE WHEN EXISTS (SELECT 1 FROM vaults WHERE user_id = ?1) THEN (
                 SELECT i.received_at FROM vaults v
                 JOIN items i ON i.user_id = v.user_id AND i.generation = v.generation
                 WHERE v.user_id = ?1 AND v.state = 'ready'
                 ORDER BY i.seq DESC LIMIT 1
             ) ELSE (
                 SELECT MAX(server_modified_at) FROM notes WHERE user_id = ?1
             ) END",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await
    }

    /// Get device count for a user
    pub async fn get_device_count(pool: &SqlitePool, user_id: &str) -> Result<i64, sqlx::Error> {
        let result = sqlx::query!(
            r#"SELECT COUNT(*) as count FROM clients WHERE user_id = ? AND is_active = 1"#,
            user_id
        )
        .fetch_one(pool)
        .await?;

        Ok(result.count)
    }

    /// Delete all notes and related data for a user within a transaction
    ///
    /// Every statement filters on the owner. Note ids are only unique per user,
    /// so matching on a note id alone would reach into other accounts.
    ///
    /// Deleting attachment metadata cascades to the blobs and to
    /// `note_attachments`.
    ///
    /// Returns the number of notes deleted.
    pub async fn delete_all_notes_data(
        tx: &mut Transaction<'_, Sqlite>,
        user_id: &str,
    ) -> Result<u64, sqlx::Error> {
        sqlx::query!("DELETE FROM note_versions WHERE user_id = ?", user_id)
            .execute(&mut **tx)
            .await?;

        sqlx::query!("DELETE FROM attachments_meta WHERE user_id = ?", user_id)
            .execute(&mut **tx)
            .await?;

        let result = sqlx::query!("DELETE FROM notes WHERE user_id = ?", user_id)
            .execute(&mut **tx)
            .await?;

        Ok(result.rows_affected())
    }

    /// Delete all user account data within a transaction
    ///
    /// Deletes in the correct order:
    /// 1. All notes data (via delete_all_notes_data)
    /// 2. Sessions
    /// 3. Clients (devices)
    /// 4. User record
    pub async fn delete_account_data(
        tx: &mut Transaction<'_, Sqlite>,
        user_id: &str,
    ) -> Result<(), sqlx::Error> {
        // Delete all notes and related data
        Self::delete_all_notes_data(tx, user_id).await?;

        // Delete sessions
        sqlx::query!("DELETE FROM sessions WHERE user_id = ?", user_id)
            .execute(&mut **tx)
            .await?;

        // Delete clients (devices)
        sqlx::query!("DELETE FROM clients WHERE user_id = ?", user_id)
            .execute(&mut **tx)
            .await?;

        // Delete the user record
        sqlx::query!("DELETE FROM users WHERE id = ?", user_id)
            .execute(&mut **tx)
            .await?;

        Ok(())
    }
}
