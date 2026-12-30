use base64::{engine::general_purpose::STANDARD, Engine};
use futures::TryStreamExt;
use sqlx::SqliteConnection;
use std::collections::{HashMap, HashSet};

use super::next_seq;
use crate::{
    db::BlobRepository,
    error::{AppError, AppResult},
    models::SealedItem,
};

/// Earlier revisions as they are stored.
fn ancestors_text(item: &SealedItem) -> String {
    serde_json::json!(item.ancestors).to_string()
}

fn read_ancestors(text: &str) -> AppResult<Vec<String>> {
    serde_json::from_str(text)
        .map_err(|e| AppError::InternalError(format!("Stored ancestors: {e}")))
}

/// What storing an item takes, `data_len` being that of its decoded data. All
/// limits go by this, because a list of ids can take far more than the data: the
/// text of each file's link is in the table and again in its index.
pub fn counted_size(user_id: &str, item: &SealedItem, data_len: usize) -> i64 {
    // As `put` stores them: none for a deletion, and each file once
    let files: HashSet<&String> =
        if item.gone { HashSet::new() } else { item.blobs.iter().collect() };
    let link = user_id.len() + item.kind.len() + item.id.len();
    let links: usize = files.into_iter().map(|file| 2 * (link + file.len())).sum();

    (data_len + ancestors_text(item).len() + links) as i64
}

/// `counted_size` of the stored item `i`. It reads none of the data.
macro_rules! counted_size {
    () => {
        "length(i.data) + octet_length(i.ancestors) + 2 * (
             SELECT coalesce(sum(octet_length(l.user_id) + octet_length(l.kind)
                                 + octet_length(l.item_id) + octet_length(l.blob_id)), 0)
             FROM item_blobs l
             WHERE l.user_id = i.user_id AND l.generation = i.generation
               AND l.kind = i.kind AND l.item_id = i.id
         )"
    };
}

/// Moves the live items that name a file (`?4`) to the end of an account's sequence:
/// `?1` and the numbers after it, in the order they are in.
///
/// CROSS JOIN: the links of the file first, never every item of the account.
pub const TOUCH_ITEMS_NAMING: &str = "UPDATE items SET seq = ?1 + named.position
     FROM (
         SELECT i.kind, i.id, row_number() OVER (ORDER BY i.seq) - 1 AS position
         FROM item_blobs l
         CROSS JOIN items i ON i.user_id = l.user_id AND i.generation = l.generation
                     AND i.kind = l.kind AND i.id = l.item_id
         WHERE l.user_id = ?2 AND l.generation = ?3 AND l.blob_id = ?4 AND NOT i.gone
     ) AS named
     WHERE items.user_id = ?2 AND items.generation = ?3 AND items.kind = named.kind
       AND items.id = named.id";

/// The versions of a note, oldest first. Without the `+` SQLite would read every item
/// of the account in the order it has already, rather than sort these few.
pub const VERSIONS_OF_NOTE: &str = "SELECT rev, id FROM items
     WHERE user_id = ? AND generation = ? AND note_id = ? AND kind = 'version'
     ORDER BY +seq";

/// The files that the items of one page name.
///
/// CROSS JOIN: the items of the page first, never every link of the account.
pub const LINKS_OF_PAGE: &str = "SELECT l.kind, l.item_id, l.blob_id FROM items i
     CROSS JOIN item_blobs l ON l.user_id = i.user_id AND l.generation = i.generation
                      AND l.kind = i.kind AND l.item_id = i.id
     WHERE i.user_id = ? AND i.generation = ? AND i.seq > ? AND i.seq <= ?
     ORDER BY l.blob_id";

/// The deleted notes that still have versions, and the counted size of those.
///
/// CROSS JOIN: the notes first, never every version of the account.
pub const DELETED_NOTES_VERSIONS: &str = concat!(
    "SELECT n.id, sum(",
    counted_size!(),
    ") FROM items n
     CROSS JOIN items i ON i.user_id = n.user_id AND i.generation = n.generation
                 AND i.note_id = n.id AND i.kind = 'version'
     WHERE n.user_id = ? AND n.generation = ? AND n.kind = 'note' AND n.gone
     GROUP BY n.id"
);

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
        let ancestors = read_ancestors(&self.ancestors)?;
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
        generation: i64,
        item: &SealedItem,
        now: &str,
    ) -> AppResult<()> {
        let data = STANDARD
            .decode(&item.data)
            .map_err(|_| AppError::BadRequest("An item's data isn't base64".to_string()))?;
        let seq = next_seq(&mut *conn, user_id).await?;

        sqlx::query(
            "INSERT INTO items (user_id, generation, kind, id, note_id, rev, ancestors, gone,
                                data, seq, received_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(user_id, generation, kind, id) DO UPDATE SET
               note_id = excluded.note_id,
               rev = excluded.rev,
               ancestors = excluded.ancestors,
               gone = excluded.gone,
               data = excluded.data,
               seq = excluded.seq,
               received_at = excluded.received_at",
        )
        .bind(user_id)
        .bind(generation)
        .bind(&item.kind)
        .bind(&item.id)
        .bind(&item.note_id)
        .bind(&item.rev)
        .bind(ancestors_text(item))
        .bind(item.gone)
        .bind(data)
        .bind(seq)
        .bind(now)
        .execute(&mut *conn)
        .await?;

        let named: Vec<String> = sqlx::query_scalar(
            "DELETE FROM item_blobs
             WHERE user_id = ? AND generation = ? AND kind = ? AND item_id = ?
             RETURNING blob_id",
        )
        .bind(user_id)
        .bind(generation)
        .bind(&item.kind)
        .bind(&item.id)
        .fetch_all(&mut *conn)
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

        // Those it names now are in use; of those it named, some may not be
        BlobRepository::unmark_named_by(&mut *conn, user_id, generation, &item.kind, &item.id)
            .await?;
        BlobRepository::mark_unnamed(conn, user_id, generation, &named, now).await?;

        Ok(())
    }

    /// Give every live item that names a file a new sequence, so that the next
    /// pull of each device brings it, one that found the file missing fetches it,
    /// and a move in progress sees that its copy is behind. True if there was
    /// any. Run it in a write transaction, as `put`.
    pub async fn touch_items_naming(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        blob_id: &str,
    ) -> Result<bool, sqlx::Error> {
        // The first of a run of numbers, one for each item in the order they are
        // in: a page of a pull ends at a number, so no two may share one
        let first = next_seq(&mut *conn, user_id).await?;
        let items = sqlx::query(TOUCH_ITEMS_NAMING)
            .bind(first)
            .bind(user_id)
            .bind(generation)
            .bind(blob_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();

        // `next_seq` counted one of them
        if items > 1 {
            sqlx::query("UPDATE sync_state SET last_seq = last_seq + ? WHERE user_id = ?")
                .bind(items as i64 - 1)
                .bind(user_id)
                .execute(conn)
                .await?;
        }
        Ok(items > 0)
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

    /// The counted size of a stored item; nought for one that isn't there.
    pub async fn size(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        kind: &str,
        id: &str,
    ) -> Result<i64, sqlx::Error> {
        let size: Option<i64> = sqlx::query_scalar(concat!(
            "SELECT ",
            counted_size!(),
            " FROM items i WHERE i.user_id = ? AND i.generation = ? AND i.kind = ? AND i.id = ?"
        ))
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .fetch_optional(conn)
        .await?;
        Ok(size.unwrap_or(0))
    }

    /// The counted size of what is in the vaults in use, items and files: one account's,
    /// or everybody's. An account that hasn't moved or is empty has nothing there. A
    /// copy being prepared isn't in use.
    pub async fn stored_size(
        conn: &mut SqliteConnection,
        user_id: Option<&str>,
    ) -> Result<i64, sqlx::Error> {
        // CROSS JOIN: the vaults first, then only what is at their generations
        sqlx::query_scalar(concat!(
            "SELECT coalesce((SELECT sum(",
            counted_size!(),
            ") FROM vaults v
               CROSS JOIN items i ON i.user_id = v.user_id AND i.generation = v.generation
               WHERE v.state = 'ready' AND (?1 IS NULL OR v.user_id = ?1)), 0)
             + coalesce((
               SELECT sum(length(b.data)) FROM vaults v
               CROSS JOIN blobs b ON b.user_id = v.user_id AND b.generation = v.generation
               WHERE v.state = 'ready' AND (?1 IS NULL OR v.user_id = ?1)), 0)"
        ))
        .bind(user_id)
        .fetch_one(conn)
        .await
    }

    /// The id of the newest stored version of a note that is in the history of both
    /// the `pushed` revision and the server's. A version carries the revision of the
    /// state it holds, which is what makes this possible.
    pub async fn common_version(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        pushed: &SealedItem,
    ) -> AppResult<Option<String>> {
        let head: Option<(String, String)> = sqlx::query_as(
            "SELECT rev, ancestors FROM items
             WHERE user_id = ? AND generation = ? AND kind = 'note' AND id = ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(&pushed.id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((head_rev, head_ancestors)) = head else {
            return Ok(None);
        };
        let mut in_head: HashSet<String> = read_ancestors(&head_ancestors)?.into_iter().collect();
        in_head.insert(head_rev);

        let mut versions: HashMap<String, String> = sqlx::query_as(VERSIONS_OF_NOTE)
            .bind(user_id)
            .bind(generation)
            .bind(&pushed.id)
            .fetch_all(conn)
            .await?
            .into_iter()
            .collect();

        Ok([&pushed.rev]
            .into_iter()
            .chain(&pushed.ancestors)
            .filter(|rev| in_head.contains(*rev))
            .find_map(|rev| versions.remove(rev)))
    }

    /// Remove a note's versions, with their links.
    pub async fn delete_versions(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        note_id: &str,
        now: &str,
    ) -> Result<(), sqlx::Error> {
        // The links first: which they are is known only while the versions are there
        let named: Vec<String> = sqlx::query_scalar(
            "DELETE FROM item_blobs
             WHERE user_id = ?1 AND generation = ?2 AND kind = 'version' AND item_id IN (
                 SELECT id FROM items
                 WHERE user_id = ?1 AND generation = ?2 AND note_id = ?3 AND kind = 'version'
             )
             RETURNING blob_id",
        )
        .bind(user_id)
        .bind(generation)
        .bind(note_id)
        .fetch_all(&mut *conn)
        .await?;

        sqlx::query(
            "DELETE FROM items
             WHERE user_id = ? AND generation = ? AND note_id = ? AND kind = 'version'",
        )
        .bind(user_id)
        .bind(generation)
        .bind(note_id)
        .execute(&mut *conn)
        .await?;

        BlobRepository::mark_unnamed(conn, user_id, generation, &named, now).await
    }

    /// Remove the versions of every deleted note, with their links, and return their
    /// counted size. A push does this one note at a time; a prepared copy is written in
    /// any order, and no route lets a client remove a version later.
    pub async fn delete_versions_of_deleted_notes(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        now: &str,
    ) -> Result<i64, sqlx::Error> {
        let notes: Vec<(String, i64)> = sqlx::query_as(DELETED_NOTES_VERSIONS)
            .bind(user_id)
            .bind(generation)
            .fetch_all(&mut *conn)
            .await?;

        let mut bytes = 0;
        for (note_id, size) in notes {
            Self::delete_versions(&mut *conn, user_id, generation, &note_id, now).await?;
            bytes += size;
        }
        Ok(bytes)
    }

    /// The files an item names that the server doesn't hold: the first `limit` of
    /// them, by id.
    pub async fn missing_blobs(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        kind: &str,
        id: &str,
        limit: usize,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT l.blob_id FROM item_blobs l
             WHERE l.user_id = ? AND l.generation = ? AND l.kind = ? AND l.item_id = ?
               AND NOT EXISTS (
                   SELECT 1 FROM blobs b
                   WHERE b.user_id = l.user_id AND b.generation = l.generation
                     AND b.id = l.blob_id
               )
             ORDER BY l.blob_id LIMIT ?",
        )
        .bind(user_id)
        .bind(generation)
        .bind(kind)
        .bind(id)
        .bind(limit as i64)
        .fetch_all(conn)
        .await
    }

    /// The items after the sequence `from`: at most `limit` of them, and at most
    /// `max_bytes` by `counted_size` unless the first alone has more. Run it in a
    /// transaction, so that all it reads is of the same moment.
    pub async fn page(
        conn: &mut SqliteConnection,
        user_id: &str,
        generation: i64,
        from: i64,
        limit: i64,
        max_bytes: i64,
    ) -> AppResult<ItemPage> {
        // Where it ends is decided before anything is loaded, and by reading sizes
        // only as far as that
        let mut end = from;
        let mut bytes = 0;
        let mut upcoming = sqlx::query_as::<_, (i64, i64)>(concat!(
            "SELECT i.seq, ",
            counted_size!(),
            " FROM items i
             WHERE i.user_id = ? AND i.generation = ? AND i.seq > ? ORDER BY i.seq LIMIT ?"
        ))
        .bind(user_id)
        .bind(generation)
        .bind(from)
        .bind(limit)
        .fetch(&mut *conn);
        while let Some((seq, size)) = upcoming.try_next().await? {
            bytes += size;
            if end > from && bytes > max_bytes {
                break;
            }
            end = seq;
        }
        drop(upcoming);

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

        let links: Vec<(String, String, String)> = sqlx::query_as(LINKS_OF_PAGE)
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
