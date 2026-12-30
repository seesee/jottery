use base64::{engine::general_purpose::STANDARD, Engine};
use sqlx::SqliteConnection;
use std::collections::{HashMap, HashSet};

use crate::{
    api::sync::next_seq,
    error::{AppError, AppResult},
    models::SealedItem,
};

/// The stored copy that a push is judged against, without its data.
#[derive(sqlx::FromRow)]
pub struct ItemHead {
    pub rev: String,
    pub gone: bool,
}

/// One page of a vault's items.
pub struct ItemPage {
    pub items: Vec<SealedItem>,
    /// The sequence of the last item, or where the page started if it has none.
    pub end: i64,
    /// How many items come after it.
    pub remaining: i64,
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    kind: String,
    id: String,
    note_id: Option<String>,
    rev: String,
    ancestors: String,
    gone: bool,
    data: Vec<u8>,
}

impl ItemRow {
    fn into_item(self, blobs: Vec<String>) -> AppResult<SealedItem> {
        let ancestors = serde_json::from_str(&self.ancestors)
            .map_err(|e| AppError::InternalError(format!("Stored ancestors: {e}")))?;
        Ok(SealedItem {
            kind: self.kind,
            id: self.id,
            note_id: self.note_id,
            rev: self.rev,
            ancestors,
            blobs,
            gone: self.gone,
            data: STANDARD.encode(self.data),
        })
    }
}

/// Sealed items, by account and generation. These take a connection rather than
/// the pool, so that they run in the transaction that checked the vault.
pub struct ItemRepository;

impl ItemRepository {
    /// Insert or replace, with its links. The caller has decided that it may, in
    /// the same write transaction: `next_seq` relies on that.
    pub async fn put(
        conn: &mut SqliteConnection,
        user_id: &str,
        client_id: &str,
        generation: i64,
        item: &SealedItem,
        now: &str,
    ) -> AppResult<()> {
        let data = STANDARD
            .decode(&item.data)
            .map_err(|_| AppError::BadRequest("An item's data isn't base64".to_string()))?;
        let ancestors = serde_json::json!(item.ancestors).to_string();
        let seq = next_seq(&mut *conn, user_id).await?;

        sqlx::query(
            "INSERT INTO items (user_id, generation, kind, id, note_id, rev, ancestors, gone,
                                data, seq, client_id, received_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(user_id, generation, kind, id) DO UPDATE SET
               note_id = excluded.note_id,
               rev = excluded.rev,
               ancestors = excluded.ancestors,
               gone = excluded.gone,
               data = excluded.data,
               seq = excluded.seq,
               client_id = excluded.client_id,
               received_at = excluded.received_at",
        )
        .bind(user_id)
        .bind(generation)
        .bind(&item.kind)
        .bind(&item.id)
        .bind(&item.note_id)
        .bind(&item.rev)
        .bind(ancestors)
        .bind(item.gone)
        .bind(data)
        .bind(seq)
        .bind(client_id)
        .bind(now)
        .execute(&mut *conn)
        .await?;

        sqlx::query(
            "DELETE FROM item_blobs
             WHERE user_id = ? AND generation = ? AND kind = ? AND item_id = ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(&item.kind)
        .bind(&item.id)
        .execute(&mut *conn)
        .await?;

        // A deleted item needs no files, whatever it says
        let blobs = if item.gone { &[][..] } else { &item.blobs };
        for blob_id in blobs {
            // It may name the same file twice
            sqlx::query(
                "INSERT OR IGNORE INTO item_blobs (user_id, generation, kind, item_id, blob_id)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(generation)
            .bind(&item.kind)
            .bind(&item.id)
            .bind(blob_id)
            .execute(&mut *conn)
            .await?;
        }

        Ok(())
    }

    pub async fn get(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        kind: &str,
        id: &str,
    ) -> AppResult<Option<SealedItem>> {
        let row: Option<ItemRow> = sqlx::query_as(
            "SELECT kind, id, note_id, rev, ancestors, gone, data FROM items
             WHERE user_id = ? AND generation = ? AND kind = ? AND id = ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };

        let blobs = sqlx::query_scalar(
            "SELECT blob_id FROM item_blobs
             WHERE user_id = ? AND generation = ? AND kind = ? AND item_id = ?
             ORDER BY blob_id",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .fetch_all(conn)
        .await?;

        row.into_item(blobs).map(Some)
    }

    pub async fn head(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        kind: &str,
        id: &str,
    ) -> Result<Option<ItemHead>, sqlx::Error> {
        sqlx::query_as(
            "SELECT rev, gone FROM items
             WHERE user_id = ? AND generation = ? AND kind = ? AND id = ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .fetch_optional(conn)
        .await
    }

    /// The newest stored version of a note that is in the history of both the
    /// `pushed` revision and the server's `head`. A version carries the revision
    /// of the state it holds, which is what makes this possible.
    pub async fn common_version(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        pushed: &SealedItem,
        head: &SealedItem,
    ) -> AppResult<Option<SealedItem>> {
        let versions: HashMap<String, String> = sqlx::query_as(
            "SELECT rev, id FROM items
             WHERE user_id = ? AND generation = ? AND note_id = ? AND kind = 'version'
             ORDER BY seq",
        )
        .bind(user_id)
        .bind(generation)
        .bind(&head.id)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .collect();

        let in_head: HashSet<&String> = head.ancestors.iter().chain([&head.rev]).collect();
        let common = [&pushed.rev]
            .into_iter()
            .chain(&pushed.ancestors)
            .filter(|rev| in_head.contains(rev))
            .find_map(|rev| versions.get(rev));

        match common {
            Some(id) => Self::get(conn, user_id, generation, "version", id).await,
            None => Ok(None),
        }
    }

    /// Remove a note's versions, with their links.
    pub async fn delete_versions(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        note_id: &str,
    ) -> Result<(), sqlx::Error> {
        // The links first: which they are is known only while the versions are there
        sqlx::query(
            "DELETE FROM item_blobs
             WHERE user_id = ?1 AND generation = ?2 AND kind = 'version' AND item_id IN (
                 SELECT id FROM items
                 WHERE user_id = ?1 AND generation = ?2 AND note_id = ?3 AND kind = 'version'
             )",
        )
        .bind(user_id)
        .bind(generation)
        .bind(note_id)
        .execute(&mut *conn)
        .await?;

        sqlx::query(
            "DELETE FROM items
             WHERE user_id = ? AND generation = ? AND note_id = ? AND kind = 'version'",
        )
        .bind(user_id)
        .bind(generation)
        .bind(note_id)
        .execute(conn)
        .await?;

        Ok(())
    }

    /// The files an item names that the server doesn't hold.
    pub async fn missing_blobs(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        kind: &str,
        id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT l.blob_id FROM item_blobs l
             WHERE l.user_id = ? AND l.generation = ? AND l.kind = ? AND l.item_id = ?
               AND NOT EXISTS (
                   SELECT 1 FROM blobs b
                   WHERE b.user_id = l.user_id AND b.generation = l.generation
                     AND b.id = l.blob_id
               )",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .fetch_all(conn)
        .await
    }

    /// The items after the sequence `from`: at most `limit` of them, and at most
    /// `max_bytes` of data unless the first alone has more. Run it in a
    /// transaction, so that all it reads is of the same moment.
    pub async fn page(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        from: i64,
        limit: i64,
        max_bytes: i64,
    ) -> AppResult<ItemPage> {
        let upcoming: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT seq, length(data) FROM items
             WHERE user_id = ? AND generation = ? AND seq > ? ORDER BY seq LIMIT ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(from)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;

        let mut end = from;
        let mut bytes = 0;
        for (index, (seq, size)) in upcoming.into_iter().enumerate() {
            bytes += size;
            if index > 0 && bytes > max_bytes {
                break;
            }
            end = seq;
        }

        let rows: Vec<ItemRow> = sqlx::query_as(
            "SELECT kind, id, note_id, rev, ancestors, gone, data FROM items
             WHERE user_id = ? AND generation = ? AND seq > ? AND seq <= ? ORDER BY seq",
        )
        .bind(user_id)
        .bind(generation)
        .bind(from)
        .bind(end)
        .fetch_all(&mut *conn)
        .await?;

        let links: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT l.kind, l.item_id, l.blob_id FROM items i
             JOIN item_blobs l ON l.user_id = i.user_id AND l.generation = i.generation
                              AND l.kind = i.kind AND l.item_id = i.id
             WHERE i.user_id = ? AND i.generation = ? AND i.seq > ? AND i.seq <= ?
             ORDER BY l.blob_id",
        )
        .bind(user_id)
        .bind(generation)
        .bind(from)
        .bind(end)
        .fetch_all(&mut *conn)
        .await?;
        let mut blobs: HashMap<(String, String), Vec<String>> = HashMap::new();
        for (kind, item_id, blob_id) in links {
            blobs.entry((kind, item_id)).or_default().push(blob_id);
        }

        let remaining = sqlx::query_scalar(
            "SELECT COUNT(*) FROM items WHERE user_id = ? AND generation = ? AND seq > ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(end)
        .fetch_one(conn)
        .await?;

        let items = rows
            .into_iter()
            .map(|row| {
                let blobs = blobs.remove(&(row.kind.clone(), row.id.clone())).unwrap_or_default();
                row.into_item(blobs)
            })
            .collect::<AppResult<_>>()?;

        Ok(ItemPage { items, end, remaining })
    }
}
