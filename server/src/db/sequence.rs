//! Each account's change sequence, which orders everything a pull returns.

use sqlx::SqliteConnection;

/// Take the next position in a user's change sequence.
///
/// Must be called inside the write transaction. SQLite has one writer, so the
/// transaction holds the lock from here to its commit, which makes sequence
/// order the same as commit order. That is what lets a pull trust that every
/// row at or below a sequence it has seen is already visible.
pub(crate) async fn next_seq(conn: &mut SqliteConnection, user_id: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        "INSERT INTO sync_state (user_id, last_seq) VALUES (?, 1)
         ON CONFLICT(user_id) DO UPDATE SET last_seq = last_seq + 1
         RETURNING last_seq",
        user_id
    )
    .fetch_one(conn)
    .await
}

/// The highest position in a user's change sequence so far.
pub(crate) async fn last_seq(conn: &mut SqliteConnection, user_id: &str) -> Result<i64, sqlx::Error> {
    let last_seq = sqlx::query_scalar!(
        "SELECT last_seq FROM sync_state WHERE user_id = ?",
        user_id
    )
    .fetch_optional(conn)
    .await?;
    Ok(last_seq.unwrap_or(0))
}
