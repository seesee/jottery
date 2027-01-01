//! What a move of an account has done so far (docs/sync-protocol.md, "Moving an account"): how far it
//! has read, and a row for every item and file that it has read. They are its only word for what the new
//! copy has to hold, so each is there before what it names is sent, and the cursor moves on only in
//! the transaction that says what became of a whole page.
//!
//! The rows are small, and say nothing of what an item holds but what the user has to know it by,
//! which is encrypted.

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use super::sealed::SealedSyncRepository;
use super::sealed_key::KeyPurpose;
use crate::crypto::{CryptoService, EncryptedData};
use crate::sealed_replies::ItemRef;

/// What files are named under, among the kinds of items
pub const FILE: &str = "file";

/// The pending key's move, but for the key
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRecord {
    pub purpose: KeyPurpose,
    pub key_id: String,
    pub move_id: String,
    pub generation: u64,
    pub cursor: String,
    /// A commit went out, and nothing has said since that it wasn't made
    pub is_commit_sent: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RowState {
    /// Read, and nothing more is known
    #[default]
    Named,
    Taken,
    /// The server has no such file, or no such item any more
    Absent,
    /// It can't be converted
    Left,
}

const STATES: [(RowState, &str); 4] =
    [(RowState::Named, "named"), (RowState::Taken, "taken"), (RowState::Absent, "absent"), (RowState::Left, "left")];

/// Why something can't be moved as it is
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftReason {
    Unreadable,
    /// No sealed account can have its id, or one that it names
    BadId,
    BadDate,
    TooLarge,
    /// The server finds it bad, and doesn't say why
    Refused,
}

const REASONS: [(LeftReason, &str); 5] = [
    (LeftReason::Unreadable, "unreadable"), (LeftReason::BadId, "badId"), (LeftReason::BadDate, "badDate"), (LeftReason::TooLarge, "tooLarge"),
    (LeftReason::Refused, "refused"),
];

impl LeftReason {
    fn as_str(self) -> &'static str {
        REASONS.iter().find(|(reason, _)| *reason == self).map_or("", |(_, name)| name)
    }
}

/// For the user to know something by, where it can be read. The title of a file is its name
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<DateTime<Utc>>,
}

impl About {
    /// As a row has it. None if there is nothing to tell
    pub fn sealed(&self, local_key: &[u8; 32]) -> Result<Option<String>> {
        if *self == Self::default() {
            return Ok(None);
        }
        Ok(Some(serde_json::to_string(&CryptoService::new().encrypt_text(&serde_json::to_string(self)?, local_key)?)?))
    }
}

/// What became of one item or file. migrations/028 says what each field is
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveRow {
    pub state: RowState,
    pub note_id: Option<String>,
    pub rev: Option<String>,
    pub size: Option<u64>,
    pub gone: bool,
    pub reason: Option<LeftReason>,
    pub field: Option<String>,
    pub has_earlier: bool,
    pub entry: Option<String>,
    pub about: Option<String>,
    pub can_copy: bool,
    pub copied_to: Option<String>,
    pub copied_from: Option<String>,
    pub copied_as: Option<String>,
}

impl MoveRow {
    pub fn about(&self, local_key: &[u8; 32]) -> About {
        let open = |stored: &str| {
            let text = CryptoService::new().decrypt_text(&serde_json::from_str::<EncryptedData>(stored)?, local_key)?;
            anyhow::Ok(serde_json::from_str(&text)?)
        };
        self.about.as_deref().and_then(|stored| open(stored).ok()).unwrap_or_default()
    }

    /// What the user agrees to leave behind. Of a file that can't be fetched there is no more to tell it
    /// by than why
    pub fn entry(&self) -> &str {
        self.entry.as_deref().unwrap_or_else(|| self.reason.map_or("", LeftReason::as_str))
    }
}

const COLUMNS: &str =
    "state, note_id, rev, size, gone, reason, field, has_earlier, entry, about, can_copy, copied_to, copied_from, copied_as";

fn state_of(name: &str) -> RowState {
    // One that isn't known is looked at again
    STATES.iter().find(|(_, known)| *known == name).map_or(RowState::Named, |(state, _)| *state)
}

/// The columns from `first` on
fn read_row(row: &Row<'_>, first: usize) -> rusqlite::Result<MoveRow> {
    let reason: Option<String> = row.get(first + 5)?;
    Ok(MoveRow {
        state: state_of(&row.get::<_, String>(first)?),
        note_id: row.get(first + 1)?,
        rev: row.get(first + 2)?,
        size: row.get::<_, Option<i64>>(first + 3)?.and_then(|size| size.try_into().ok()),
        gone: row.get(first + 4)?,
        reason: reason.and_then(|name| REASONS.iter().find(|(_, known)| *known == name).map(|(reason, _)| *reason)),
        field: row.get(first + 6)?,
        has_earlier: row.get(first + 7)?,
        entry: row.get(first + 8)?,
        about: row.get(first + 9)?,
        can_copy: row.get(first + 10)?,
        copied_to: row.get(first + 11)?,
        copied_from: row.get(first + 12)?,
        copied_as: row.get(first + 13)?,
    })
}

fn read_name(row: &Row<'_>) -> rusqlite::Result<ItemRef> {
    Ok(ItemRef { kind: row.get(0)?, id: row.get(1)? })
}

/// The versions of a deleted note go with it, so nothing of those is left behind
const GOES_WITH_ITS_NOTE: &str =
    "(kind = 'version' AND note_id IN (SELECT id FROM move_items WHERE kind = 'note' AND gone = 1 AND state = 'taken'))";

impl SealedSyncRepository<'_> {
    /// The move that this device has in this account, as far as it knows. A first key is none.
    pub fn move_record(&self, user_id: &str) -> Result<Option<MoveRecord>> {
        let record = self.conn
            .query_row(
                "SELECT purpose, key_id, move_id, generation, cursor, commit_sent FROM pending_key WHERE user_id = ?1 AND move_id IS NOT NULL",
                params![user_id],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?, row.get::<_, i64>(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let Some((purpose, key_id, move_id, generation, cursor, is_commit_sent)) = record else {
            return Ok(None);
        };
        let purpose = KeyPurpose::of(&purpose).filter(|purpose| *purpose != KeyPurpose::First);
        purpose.map(|purpose| Ok(MoveRecord { purpose, key_id, move_id, generation: generation.try_into()?, cursor, is_commit_sent })).transpose()
    }

    /// Goes before the commit, so that not even a crash makes it unsaid
    pub fn mark_commit_sent(&self, is_sent: bool) -> Result<()> {
        self.conn.execute("UPDATE pending_key SET commit_sent = ?1 WHERE commit_sent <> ?1", params![is_sent])?;
        Ok(())
    }

    pub fn set_move_cursor(&self, cursor: &str) -> Result<()> {
        self.conn.execute("UPDATE pending_key SET cursor = ?1", params![cursor])?;
        Ok(())
    }

    pub fn move_row(&self, name: &ItemRef) -> Result<Option<MoveRow>> {
        Ok(self.conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM move_items WHERE kind = ?1 AND id = ?2"))?
            .query_row(params![name.kind, name.id], |row| read_row(row, 0))
            .optional()?)
    }

    /// Put a name into the record, unless it's there.
    pub fn name_move_row(&self, name: &ItemRef, note_id: Option<&str>) -> Result<()> {
        self.conn
            .prepare_cached("INSERT OR IGNORE INTO move_items (kind, id, state, note_id) VALUES (?1, ?2, 'named', ?3)")?
            .execute(params![name.kind, name.id, note_id])?;
        Ok(())
    }

    pub fn put_move_row(&self, name: &ItemRef, row: &MoveRow) -> Result<()> {
        let state = STATES.iter().find(|(state, _)| *state == row.state).map_or("named", |(_, name)| name);
        self.conn
            .prepare_cached(&format!(
                "INSERT OR REPLACE INTO move_items (kind, id, {COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"
            ))?
            .execute(params![
                name.kind, name.id, state, row.note_id, row.rev, row.size.map(i64::try_from).transpose()?, row.gone, row.reason.map(LeftReason::as_str),
                row.field, row.has_earlier, row.entry, row.about, row.can_copy, row.copied_to, row.copied_from, row.copied_as,
            ])?;
        Ok(())
    }

    /// An item that the account has no more.
    pub fn mark_move_row_absent(&self, name: &ItemRef) -> Result<()> {
        self.conn.execute("UPDATE move_items SET state = 'absent' WHERE kind = ?1 AND id = ?2", params![name.kind, name.id])?;
        Ok(())
    }

    /// Hear of every name, with its state and what the new copy has of it, and nothing that is large.
    pub fn each_move_row(&self, mut hear: impl FnMut(ItemRef, RowState, Option<String>)) -> Result<()> {
        let mut statement = self.conn.prepare("SELECT kind, id, state, rev FROM move_items ORDER BY kind, id")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            hear(read_name(row)?, state_of(&row.get::<_, String>(2)?), row.get(3)?);
        }
        Ok(())
    }

    pub fn count_move_rows(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM move_items", [], |row| row.get::<_, i64>(0))?.try_into()?)
    }

    /// Files that the server may have by now. `is_first`: those too that it has, and couldn't be moved.
    pub fn files_to_ask_for(&self, is_first: bool) -> Result<Vec<ItemRef>> {
        let states = if is_first { "('absent', 'named', 'left')" } else { "('absent', 'named')" };
        let mut statement = self.conn.prepare(&format!("SELECT kind, id FROM move_items WHERE kind = 'file' AND state IN {states} ORDER BY id"))?;
        let names = statement.query_map([], read_name)?;
        Ok(names.collect::<rusqlite::Result<_>>()?)
    }

    /// Everything that the new copy will lack although the account has it
    pub fn left_rows(&self) -> Result<Vec<(ItemRef, MoveRow)>> {
        self.rows_where(&format!("state = 'left' AND NOT {GOES_WITH_ITS_NOTE}"), &[])
    }

    /// The versions that the account has of a note
    pub fn version_rows(&self, note_id: &str) -> Result<Vec<(ItemRef, MoveRow)>> {
        self.rows_where("kind = 'version' AND note_id = ?1 AND state <> 'absent'", params![note_id])
    }

    fn rows_where(&self, condition: &str, parameters: &[&dyn rusqlite::ToSql]) -> Result<Vec<(ItemRef, MoveRow)>> {
        let mut statement = self.conn.prepare(&format!("SELECT kind, id, {COLUMNS} FROM move_items WHERE {condition} ORDER BY kind, id"))?;
        let rows = statement.query_map(parameters, |row| Ok((read_name(row)?, read_row(row, 2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether the server refuses whatever it's sent, which says nothing of what that was
    pub fn is_all_refused(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM move_items WHERE reason = 'refused') AND NOT EXISTS (SELECT 1 FROM move_items WHERE state = 'taken')",
            [], |row| row.get(0),
        )?)
    }

    /// What the new copy takes so far
    pub fn copy_bytes(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT COALESCE(SUM(size), 0) FROM move_items WHERE state = 'taken'", [], |row| row.get::<_, i64>(0))?.try_into()?)
    }

    /// Forget a move with its key. Only once the vault was read, and doesn't name that key.
    pub fn discard_move(&self, user_id: &str, key_id: &str) -> Result<()> {
        if self.pending_key_id(user_id)?.as_deref() == Some(key_id) {
            self.forget_pending_key()?;
        }
        Ok(())
    }

    /// Whether a note was deleted for good here.
    pub fn is_deletion_recorded(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM note_deletions WHERE id = ?1)", params![id], |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::sealed::generate_sync_key;
    use crate::db::Database;
    use crate::repository::sealed_key::PendingKey;
    use crate::test_support::made_up;

    fn named(kind: &str, id: &str) -> ItemRef {
        ItemRef { kind: kind.to_string(), id: id.to_string() }
    }

    #[test]
    fn what_became_of_an_item_is_read_back_as_it_was_stored() {
        let db = Database::in_memory(&made_up()).unwrap();
        let sealed = SealedSyncRepository::new(db.connection());
        let text = |name: &str| Some(name.to_string());
        let about = About { title: text("groceries"), date: Some("2026-12-30T12:00:00Z".parse().unwrap()) };
        let row = MoveRow {
            state: RowState::Left, note_id: text("a"), rev: text("b"), size: Some(5), gone: true, reason: Some(LeftReason::BadId), field: text("c"),
            has_earlier: true, entry: text("d"), about: about.sealed(&[7; 32]).unwrap(), can_copy: true, copied_to: text("e"), copied_from: text("f"),
            copied_as: text("g"),
        };
        assert!(!row.about.as_ref().unwrap().contains("groceries"));
        sealed.put_move_row(&named("note", "x"), &row).unwrap();
        sealed.name_move_row(&named("note", "x"), None).unwrap();
        assert_eq!(sealed.move_row(&named("note", "x")).unwrap(), Some(row.clone()));
        assert_eq!((row.about(&[7; 32]), row.about(&[8; 32])), (about, About::default()));
        assert_eq!(MoveRow { entry: None, ..row }.entry(), "badId");

        for (state, _) in STATES {
            sealed.put_move_row(&named("note", "y"), &MoveRow { state, ..Default::default() }).unwrap();
            assert_eq!(sealed.move_row(&named("note", "y")).unwrap().unwrap().state, state);
        }
    }

    /// Nobody is asked about the history of a note that is deleted, as it goes with that.
    #[test]
    fn a_version_is_left_behind_unless_its_note_is_gone_in_the_new_copy() {
        let db = Database::in_memory(&made_up()).unwrap();
        let sealed = SealedSyncRepository::new(db.connection());
        for (note, state, gone, is_asked) in [
            ("gone", RowState::Taken, true, false), ("live", RowState::Taken, false, true), ("not there", RowState::Left, true, true),
        ] {
            sealed.put_move_row(&named("note", note), &MoveRow { state, gone, ..Default::default() }).unwrap();
            let version = named("version", &format!("{note}:1"));
            sealed.put_move_row(&version, &MoveRow { state: RowState::Left, note_id: Some(note.to_string()), ..Default::default() }).unwrap();
            assert_eq!(sealed.left_rows().unwrap().iter().any(|(name, _)| *name == version), is_asked, "{note}");
        }
    }

    #[test]
    fn only_the_move_that_is_named_is_forgotten() {
        let db = Database::in_memory(&made_up()).unwrap();
        let sealed = SealedSyncRepository::new(db.connection());
        let user_id = made_up();
        let made = || PendingKey {
            user_id: user_id.clone(), purpose: KeyPurpose::Replace, sync_key: generate_sync_key(), generation: 3, move_id: Some("the move".to_string()),
        };
        let pending = made();
        sealed.save_pending_key(&pending, &[7; 32]).unwrap();
        sealed.set_move_cursor("here").unwrap();
        sealed.name_move_row(&named("file", "x"), None).unwrap();
        let record = MoveRecord {
            purpose: KeyPurpose::Replace, key_id: pending.key_id(), move_id: "the move".to_string(), generation: 3, cursor: "here".to_string(), is_commit_sent: false,
        };
        assert_eq!(sealed.move_record(&pending.user_id).unwrap(), Some(record.clone()));
        assert_eq!(sealed.move_record(&made_up()).unwrap(), None);

        sealed.discard_move(&pending.user_id, "another key").unwrap();
        assert_eq!((sealed.move_record(&pending.user_id).unwrap(), sealed.count_move_rows().unwrap()), (Some(record), 1));
        // Another key for the same move doesn't go over the one that there is
        assert!(!sealed.save_pending_key(&made(), &[7; 32]).unwrap());
        assert_eq!(sealed.pending_key_id(&pending.user_id).unwrap(), Some(pending.key_id()));
        // A later one starts with nothing of this
        assert!(sealed.save_pending_key(&PendingKey { move_id: Some("the next move".to_string()), ..made() }, &[7; 32]).unwrap());
        let record = sealed.move_record(&pending.user_id).unwrap().unwrap();
        assert_eq!((record.cursor.as_str(), sealed.count_move_rows().unwrap()), ("", 0));
        sealed.discard_move(&pending.user_id, &record.key_id).unwrap();
        assert_eq!(sealed.move_record(&pending.user_id).unwrap(), None);
    }
}
