//! What a sealed sync has to do: which items and files are still to go up, and which files are
//! still to come. A vault can hold tens of thousands of notes, so whatever takes reading them
//! all is read a part at a time, and the user's own saves go in between two parts.
//!
//! Only names are given. An item is read when its turn comes, as it can change until then.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, OptionalExtension};

use super::note::IN_CONFLICT;
use super::sealed::{ItemKind, SealedSyncRepository};
use crate::models::sync::ConflictData;
use crate::models::Attachment;

/// Rows at a time
const PART: usize = 300;

/// Where the last part ended. The next one begins after that
#[derive(Default)]
pub struct Place(String);

/// A note that has something to go up
pub struct UnsentNote {
    pub id: String,
    /// Whether its list of files is known to be all of them
    pub has_whole_list: bool,
}

/// The files that a note, or a conflict's other side, names
pub struct NamedFiles {
    pub note_id: String,
    pub attachments: Vec<Attachment>,
    /// The other side's, whose names are encrypted
    pub theirs: Vec<Attachment>,
}

/// What can name a file
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedBy {
    Notes,
    Versions,
}

/// Whether the server has a note or is to have it, so that its files belong there. One that
/// waits for the user doesn't go, and one that another device deleted only stays here.
fn belongs_there() -> String {
    format!(
        "NOT {IN_CONFLICT} AND NOT (
            (notes.deleted_elsewhere = 1 OR notes.id IN (SELECT id FROM held_deletions))
            AND notes.needs_sync = 0 AND notes.synced_at IS NOT NULL
        )"
    )
}

fn attachments_in(json: &str) -> Vec<Attachment> {
    serde_json::from_str(json).unwrap_or_default()
}

#[cfg(test)]
thread_local! {
    /// How often all notes and versions were read to see what names a file
    pub static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl SealedSyncRepository<'_> {
    /// One part of what a query gives, with the id that each row starts with. `query` has a
    /// condition on that id last, as `after`, and is in its order. None once there is no more.
    fn part<T>(
        &self,
        place: &mut Option<Place>,
        query: &str,
        read: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<Vec<T>>> {
        let Some(after) = place else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare_cached(&format!("{query} LIMIT {PART}"))?;
        let rows = stmt.query_map(params![after.0], |row| Ok((row.get::<_, String>(0)?, read(row)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        *place = rows.last().filter(|_| rows.len() == PART).map(|(id, _)| Place(id.clone()));
        Ok(Some(rows.into_iter().map(|(_, row)| row).collect()))
    }

    /// Notes that are to go up. One that waits for the user to settle a conflict isn't.
    pub fn unsent_notes(&self, place: &mut Option<Place>) -> Result<Option<Vec<UnsentNote>>> {
        let query = format!(
            "SELECT id, (needs_sync = 1 OR synced_at IS NULL) AND NOT {IN_CONFLICT}, attachments_complete
             FROM notes WHERE id > ?1 ORDER BY id"
        );
        let part = self.part(place, &query, |row| {
            let note = UnsentNote { id: row.get(0)?, has_whole_list: row.get::<_, i32>(2)? != 0 };
            Ok(row.get::<_, bool>(1)?.then_some(note))
        })?;
        Ok(part.map(|notes| notes.into_iter().flatten().collect()))
    }

    /// Notes with a version that the server hasn't got. A version that only this device may have
    /// never goes.
    pub fn notes_with_unsent_versions(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT note_id FROM note_versions
             WHERE pushed = 0 AND version_key NOT LIKE note_id || ':local:%' ORDER BY note_id",
        )?;
        let ids = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Deletions the server hasn't got. One whose item is here again is over.
    pub fn unsent_deletions(&self) -> Result<Vec<(ItemKind, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, id FROM note_deletions WHERE synced = 0
                AND NOT (kind = 'note' AND id IN (SELECT id FROM notes))
                AND NOT (kind = 'search' AND id IN (SELECT id FROM saved_searches))
             ORDER BY id",
        )?;
        let ids = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn unsent_searches(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM saved_searches WHERE needs_sync = 1 OR synced_at IS NULL ORDER BY id")?;
        let ids = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Files here that the server isn't known to have, whether or not anything names them
    pub fn unsent_files(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM attachments WHERE pushed IN (0, 2)")?;
        let ids = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// The files of notes that belong on the server
    pub fn files_of_sent_notes(&self, place: &mut Option<Place>) -> Result<Option<Vec<Attachment>>> {
        let query = format!(
            "SELECT id, CASE WHEN {} THEN attachments ELSE '[]' END FROM notes WHERE id > ?1 ORDER BY id",
            belongs_there()
        );
        let part = self.part(place, &query, |row| Ok(attachments_in(&row.get::<_, String>(1)?)))?;
        Ok(part.map(|lists| lists.into_iter().flatten().collect()))
    }

    /// The same of the versions of those notes, and of one that waits in a conflict if the server of
    /// this account has it: its versions go as well
    pub fn files_of_sent_versions(&self, key_id: &str, generation: u64, place: &mut Option<Place>) -> Result<Option<Vec<Attachment>>> {
        let query = format!(
            "SELECT version_key,
                CASE WHEN version_key NOT LIKE note_id || ':local:%' AND ({} OR {IN_CONFLICT} AND attachments_complete = 1)
                    THEN note_versions.attachments ELSE '[]' END,
                (SELECT conflict_data FROM note_sync_metadata
                 WHERE note_id = notes.id AND last_sync_status = 'conflict' AND note_versions.attachments != '[]')
             FROM note_versions JOIN notes ON notes.id = note_id WHERE version_key > ?1 ORDER BY version_key",
            belongs_there()
        );
        let part = self.part(place, &query, |row| {
            let conflict = row.get::<_, Option<String>>(2)?;
            let goes = conflict.is_none_or(|json| {
                serde_json::from_str::<ConflictData>(&json).is_ok_and(|conflict| conflict.lets_versions_go(key_id, generation))
            });
            Ok(if goes { attachments_in(&row.get::<_, String>(1)?) } else { Vec::new() })
        })?;
        Ok(part.map(|lists| lists.into_iter().flatten().collect()))
    }

    /// The files that each note names, and the other side of the conflict it waits in, which the
    /// user may keep
    pub fn files_of_notes(&self, place: &mut Option<Place>) -> Result<Option<Vec<NamedFiles>>> {
        let part = self.part(
            place,
            "SELECT id, attachments, (
                SELECT conflict_data FROM note_sync_metadata WHERE note_id = notes.id AND last_sync_status = 'conflict'
             ) FROM notes WHERE id > ?1 ORDER BY id",
            |row| {
                let theirs: Option<ConflictData> = row.get::<_, Option<String>>(2)?.and_then(|json| serde_json::from_str(&json).ok());
                let theirs = theirs.map(|conflict| conflict.server_attachments).unwrap_or_default();
                Ok(NamedFiles {
                    note_id: row.get(0)?,
                    attachments: attachments_in(&row.get::<_, String>(1)?),
                    theirs: theirs.into_iter().map(|file| Attachment {
                        id: file.id, filename: file.filename, mime_type: file.mime_type, size: file.size, data: file.data,
                        thumbnail_data: None,
                    }).collect(),
                })
            },
        )?;
        Ok(part)
    }

    /// A note that named this file was removed, or is still to come. The end of the next sync looks whether
    /// anything else names it.
    pub fn free_file(&self, id: &str) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO freed_files (id) VALUES (?1)", params![id])?;
        Ok(())
    }

    /// The same of what the server did, or of a side of a conflict that is over. If the server isn't
    /// known to have the file it stays, as a version from another device can still name it.
    fn free_file_of_server(&self, id: &str) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO freed_files (id) SELECT id FROM attachments WHERE id = ?1 AND pushed = 1", params![id])?;
        Ok(())
    }

    /// A note gets the list `taken` from the server, in place of the one in its row.
    pub(super) fn free_files_not_in(&self, taken: &[Attachment], stored: &str) -> Result<()> {
        for file in attachments_in(stored) {
            if !taken.iter().any(|other| other.id == file.id) {
                self.free_file_of_server(&file.id)?;
            }
        }
        Ok(())
    }

    /// The other side of a note's conflict is about to go, or to be replaced. Only a sealed sync
    /// fetches its files, and looks for what nothing names.
    pub(super) fn free_files_of_conflict(&self, note_id: &str) -> Result<()> {
        if self.is_joined()? {
            for file in self.files_of_conflict(note_id)? {
                self.free_file_of_server(&file)?;
            }
        }
        Ok(())
    }

    /// The files that the other side of a note's conflict names, if it waits in one
    pub(super) fn files_of_conflict(&self, note_id: &str) -> Result<Vec<String>> {
        let conflict = self.conn
            .query_row(
                "SELECT conflict_data FROM note_sync_metadata WHERE note_id = ?1 AND last_sync_status = 'conflict'",
                params![note_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|json| serde_json::from_str::<ConflictData>(&json).ok());
        Ok(conflict.map(|conflict| conflict.server_attachments.into_iter().map(|file| file.id).collect()).unwrap_or_default())
    }

    pub fn freed_files(&self) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM freed_files")?;
        let ids = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Take those out of `files` that anything in one part of `place` names: notes with the
    /// other sides of their conflicts, or versions. A list that can't be read names whatever id
    /// is in it. False once there is no more.
    pub fn drop_named(&self, files: &mut HashSet<String>, of: NamedBy, place: &mut Option<Place>) -> Result<bool> {
        let query = match of {
            NamedBy::Notes => {
                "SELECT id, attachments || COALESCE((
                    SELECT conflict_data FROM note_sync_metadata WHERE note_id = notes.id AND last_sync_status = 'conflict'
                 ), '') FROM notes WHERE id > ?1 ORDER BY id"
            }
            NamedBy::Versions => "SELECT version_key, attachments FROM note_versions WHERE version_key > ?1 ORDER BY version_key",
        };
        #[cfg(test)]
        if place.as_ref().is_some_and(|place| place.0.is_empty()) && of == NamedBy::Notes {
            LOOKS.set(LOOKS.get() + 1);
        }
        let part = self.part(place, query, |row| row.get::<_, String>(1))?;
        for text in part.iter().flatten().filter(|text| *text != "[]") {
            files.retain(|id| !text.contains(id.as_str()));
        }
        Ok(part.is_some())
    }

    /// Something that changes with every change to the vault, from here or from elsewhere
    pub fn state_of_vault(&self) -> Result<(i64, u64)> {
        let others = self.conn.query_row("PRAGMA data_version", [], |row| row.get(0))?;
        Ok((others, self.conn.total_changes()))
    }

    /// Of the freed files, `unnamed` go, and the others were named by something else all along.
    pub fn remove_freed_files(&self, unnamed: &HashSet<String>) -> Result<()> {
        for id in unnamed {
            self.conn.execute("DELETE FROM attachments WHERE id = ?1", params![id])?;
        }
        self.conn.execute("DELETE FROM freed_files", [])?;
        Ok(())
    }

    /// Whether one of these notes, their history or the other side of a conflict of theirs names
    /// a file. No file is fetched for the history, so one that isn't kept for it is lost.
    pub fn do_name_file(&self, note_ids: &[String], id: &str) -> Result<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM notes WHERE id = ?1 AND instr(attachments, ?2) > 0)
                 OR EXISTS (SELECT 1 FROM note_versions WHERE note_id = ?1 AND instr(attachments, ?2) > 0)
                 OR EXISTS (
                    SELECT 1 FROM note_sync_metadata
                    WHERE note_id = ?1 AND last_sync_status = 'conflict' AND instr(conflict_data, ?2) > 0
                 )",
        )?;
        for note_id in note_ids {
            if stmt.query_row(params![note_id, id], |row| row.get(0))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Place {
    pub fn start() -> Option<Self> {
        Some(Self::default())
    }
}
