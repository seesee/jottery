//! Copies of the notes that no sealed account can have as they are, for their ids or those of their
//! files. Each is another note of this vault, with its history and files as the server has them, and
//! goes up with everything else that is new here once this device has joined.
//!
//! The ids follow from the old ones and from what is in the note, so a state of it is copied once,
//! whatever comes in between. Until the commit a copy follows its note: each time that the server has
//! another state of that, the copy is brought up to date. One that the user has touched meanwhile
//! stays, and the new state is copied beside it.

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::sending::file;
use super::source::{hash_of, ItemCopy, SourceItem};
use super::{Ended, Moving};
use crate::models::Note;
use crate::repository::attachment::{AttachmentRepository, EncryptedFile};
use crate::repository::note_version::{NoteVersionRepository, StoredVersion};
use crate::repository::sealed_move::{LeftReason, MoveRow, RowState, FILE};
use crate::repository::{History, NoteRepository, SavedSearchRepository};
use crate::sealed_body::{AttachmentBody, NoteBody, VersionBody};
use crate::sealed_client::SealedSyncError;
use crate::sealed_items::{note_from, SealedItems};
use crate::sealed_replies::ItemRef;

/// What tells whether the user has touched a copy: everything that they can change, and its date
fn mark_of(note: &Note) -> Result<String> {
    let state = (
        (&note.content, &note.tags, &note.attachments, note.syntax_name(), note.word_wrap, &note.color, note.modified_at),
        (note.pinned, note.archived, note.archived_at, note.locked, note.locked_at, note.deleted, note.deleted_at),
    );
    Ok(hash_of(&[&serde_json::to_vec(&state)?]))
}

/// A copy that is ready to be stored
struct Ready {
    /// As the record calls them
    versions: Vec<(ItemRef, StoredVersion, String)>,
    note: Note,
}

impl Moving<'_, '_, '_> {
    fn notes(&self) -> NoteRepository<'_> {
        NoteRepository::new(self.run.joiner.conn)
    }

    pub(super) fn make_copies(&mut self, left: &[(ItemRef, MoveRow)]) -> Ended<()> {
        let mut wanted = HashSet::new();
        for (name, row) in left.iter().filter(|(_, row)| row.can_copy) {
            let versions = self.run.sealed().version_rows(&name.id)?;
            let came = row.copied_to.as_deref().map(|copy| self.files_that_came(copy)).transpose()?.unwrap_or_default();
            let is_copied = row.copied_to.is_some() && row.copied_from.as_deref() == Some(row.entry())
                && versions.iter().all(|(_, version)| version.copied_to == row.copied_to) && came.is_empty();
            // A version or a file that can't be copied is no reason to try for ever
            let mut has = row.entry().to_string();
            versions.iter().map(|(version, _)| &version.id).chain(&came).for_each(|id| has.extend(["\n", id]));
            if self.run.copied.insert(name.id.clone(), has.clone()) != Some(has) && !is_copied {
                wanted.insert(name.id.clone());
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }

        let (mut notes, mut versions) = (HashMap::new(), HashMap::<String, Vec<SourceItem>>::new());
        self.keep_alive()?;
        let mut pages = self.pages(String::new())?;
        while let Some(page) = pages.next(self.run, &self.source)? {
            for item in page.items {
                if item.is_version() {
                    if let Some(id) = item.note_id.clone().filter(|id| wanted.contains(id)) {
                        versions.entry(id).or_default().push(item);
                    }
                } else if !item.is_gone && item.name.kind == "note" && wanted.contains(&item.name.id) {
                    notes.insert(item.name.id.clone(), item);
                }
            }
            self.keep_alive()?;
        }
        for (id, note) in notes {
            self.keep_copy(&note, versions.remove(&id).unwrap_or_default())?;
        }
        Ok(())
    }

    /// Files that the account lacked as a note was copied, and has by now: the copy names them, and the
    /// server clears away what only the note's old name has
    fn files_that_came(&self, copy: &str) -> Result<Vec<String>> {
        let lacking = AttachmentRepository::new(self.run.joiner.conn).lacking_of(copy)?;
        let mut came = Vec::new();
        if !lacking.is_empty() {
            self.run.sealed().each_move_row(|name, state, _| {
                let is_there = name.kind == FILE && matches!(state, RowState::Taken | RowState::Left);
                came.extend(Some(name.id).filter(|id| is_there && self.source.file_in_copy(id).is_some_and(|id| lacking.contains(&id))));
            })?;
        }
        Ok(came)
    }

    fn keep_copy(&mut self, source: &SourceItem, mut versions: Vec<SourceItem>) -> Ended<()> {
        // Of two with one name the last counts
        let last: HashMap<String, usize> = versions.iter().enumerate().map(|(at, version)| (version.name.id.clone(), at)).collect();
        let mut at = 0;
        versions.retain(|version| {
            at += 1;
            last[&version.name.id] + 1 == at
        });
        loop {
            if let Some(id) = self.try_to_keep_copy(source, &versions)? {
                if let Some(id) = id.filter(|id| !self.run.copied_notes.contains(id)) {
                    self.run.copied_notes.push(id);
                }
                return Ok(());
            }
        }
    }

    /// The copy's id, or that it can't be made. None if the user has changed it just now, so that what to do
    /// with it is another question.
    fn try_to_keep_copy(&mut self, source: &SourceItem, versions: &[SourceItem]) -> Ended<Option<Option<String>>> {
        let (key, entry) = (self.run.joiner.key, source.entry());
        let row = self.row(&source.name)?.unwrap_or_default();
        let held = row.copied_to.as_deref().map(|id| self.notes().get_if_readable(id, key)).transpose()?.flatten();
        let is_current = row.copied_to.is_some() && row.copied_from.as_ref() == Some(&entry);
        let is_untouched = |held: &Note| anyhow::Ok(Some(mark_of(held)?) == row.copied_as);
        let is_behind = !is_current && held.as_ref().map(is_untouched).transpose()?.unwrap_or(false);

        let to = row.copied_to.as_deref().filter(|_| is_current || is_behind);
        let Some(copy) = self.source.copy_note(source, to) else {
            return Ok(Some(None));
        };
        let id = copy.body.id.clone();
        let histories: Vec<_> = versions.iter().filter_map(|version| Some((&version.name, self.source.copy_version(version, &id)?))).collect();
        // One that the user has deleted isn't made again
        let is_wanted = held.is_some() || self.notes().exists(&id)? || !is_current && !self.run.sealed().is_deletion_recorded(&id)?;
        let files = if is_wanted { self.keep_files(&copy, &histories)? } else { Vec::new() };
        let Ready { versions, note } = self.prepare(&copy, &histories, held.as_ref())?;

        let is_kept = self.store(|| {
            let conn = self.run.joiner.conn;
            let (notes, history, attachments, sealed) =
                (self.notes(), NoteVersionRepository::new(conn), AttachmentRepository::new(conn), self.run.sealed());
            let now = notes.get_if_readable(&id, key)?;
            if is_behind && !now.as_ref().map(is_untouched).transpose()?.unwrap_or(false) {
                return Ok(false);
            }
            // Nothing named them until now
            for file in &files {
                if !attachments.is_held(file)? {
                    return Ok(false);
                }
            }
            let is_there = notes.exists(&id)?;
            let is_new = !is_there && !is_current && !sealed.is_deletion_recorded(&id)?;
            if is_new {
                notes.create_as_given(&note, key)?;
            } else if let Some(now) = now.as_ref().filter(|_| is_behind) {
                notes.change(now, key, History::Unchanged, |copy| {
                    *copy = Note {
                        content_hash: copy.content_hash.take(), parent_hash: copy.parent_hash.take(), hash_chain: copy.hash_chain.take(),
                        sync_hash: copy.sync_hash.take(), synced_at: copy.synced_at, accepted_token: copy.accepted_token.take(),
                        created_at: copy.created_at, version: copy.version.max(note.version), ..note.clone()
                    };
                    Ok(())
                })?;
            }
            if is_new || is_there {
                for (_, version, other_key) in &versions {
                    history.insert_unless_kept(version, other_key)?;
                }
            }
            for name in std::iter::once(&source.name).chain(versions.iter().map(|(name, ..)| name)) {
                let Some(mut row) = sealed.move_row(name)? else {
                    continue;
                };
                row.copied_to = Some(id.clone());
                if *name == source.name && !is_current {
                    row.copied_from = Some(entry.clone());
                    // As it was made. What is stored can be from an earlier move, with the user's text in it
                    row.copied_as = Some(mark_of(&note)?);
                }
                sealed.put_move_row(name, &row)?;
            }
            Ok(true)
        })?;
        Ok(is_kept.then_some(Some(id)))
    }

    /// Fetch and store the files of a copy before the note that names them. One at a time, as there can be
    /// many, and each can be large. Gives those that were stored.
    fn keep_files(&mut self, copy: &ItemCopy<NoteBody>, histories: &[(&ItemRef, ItemCopy<VersionBody>)]) -> Ended<Vec<String>> {
        let named = copy.body.attachments.iter().chain(histories.iter().flat_map(|(_, version)| &version.body.attachments));
        let named: HashMap<&str, &AttachmentBody> = named.map(|file| (file.id.as_str(), file)).collect();
        let places = copy.files.iter().chain(histories.iter().flat_map(|(_, version)| &version.files));
        let places: HashMap<&str, &str> = places.map(|(from, to)| (to.as_str(), from.as_str())).collect();
        let mut kept = Vec::new();
        for (to, from) in places {
            let Some(file) = self.file_for_copy(from, to, named.get(to).copied())? else {
                continue;
            };
            self.store(|| {
                let attachments = AttachmentRepository::new(self.run.joiner.conn);
                if attachments.is_held(to)? {
                    return Ok(());
                }
                attachments.insert(&file)?;
                // The note may never come, and the end of the next sync removes what nothing names then
                self.run.sealed().free_file(to)
            })?;
            kept.push(to.to_string());
        }
        Ok(kept)
    }

    /// Encrypt what takes long, before the vault is taken for writing
    fn prepare(&self, copy: &ItemCopy<NoteBody>, histories: &[(&ItemRef, ItemCopy<VersionBody>)], held: Option<&Note>) -> Result<Ready> {
        let now = (self.run.joiner.clock)();
        let note = Note { needs_sync: true, synced_at: None, accepted_token: None, sync_hash: None, ..note_from(&copy.body, held, now) };
        let items = SealedItems::new(self.run.joiner.key, &self.pending.keys);
        let versions = histories.iter()
            .map(|(name, version)| {
                let mut stored = items.version_from(&version.body, None)?;
                // Each device that copies it would make another, and the history would have it once for each
                stored.content_hash = stored.content_hash.filter(|_| version.has_token);
                Ok(((*name).clone(), stored, version.other_key.clone()))
            })
            .collect::<Result<_>>()?;
        Ok(Ready { versions, note })
    }

    /// None if this vault has it, or the server hasn't, or it doesn't open: then the copy lacks it, as its
    /// note does.
    fn file_for_copy(&mut self, from: &str, to: &str, body: Option<&AttachmentBody>) -> Ended<Option<EncryptedFile>> {
        let (Some(body), attachments) = (body, AttachmentRepository::new(self.run.joiner.conn)) else {
            return Ok(None);
        };
        if attachments.is_held(to)? {
            return Ok(None);
        }
        self.keep_alive()?;
        let stored = match self.fetch_file(from) {
            Ok(stored) => stored,
            Err(end) => match end.answer() {
                Some(SealedSyncError::TooLarge | SealedSyncError::ReplyTooLarge | SealedSyncError::BadRequest | SealedSyncError::CannotAsk) => None,
                _ => return Err(end),
            },
        };
        let Some(bytes) = stored.and_then(|stored| self.source.open_file(from, &stored)) else {
            return Ok(None);
        };
        Ok(Some(attachments.encrypted(to, &body.filename, &body.mime_type, body.size, &bytes, self.run.joiner.key)?))
    }

    // ------------------------------------------------------------ Whether it's here

    /// Whether this vault has one that a sealed account could take, for the user to know that it isn't lost
    pub(super) fn is_held_here(&self, name: &ItemRef, row: &MoveRow) -> Result<bool> {
        if row.gone || matches!(row.reason, Some(LeftReason::TooLarge | LeftReason::Refused)) {
            return Ok(false); // As this one would be
        }
        let (conn, key) = (self.run.joiner.conn, self.run.joiner.key);
        let items = SealedItems::new(key, &self.pending.keys);
        // What an item has from before is made into tokens as this device joins
        let token = || hash_of(&[name.id.as_bytes()]);
        Ok(match name.kind.as_str() {
            "note" => self.notes().stored(&name.id)?.is_some_and(|mut note| {
                (note.content_hash, note.parent_hash, note.hash_chain) = (Some(token()), None, None);
                items.seal_note(&note).is_ok()
            }),
            "version" => NoteVersionRepository::new(conn).stored(&name.id)?.is_some_and(|mut version| {
                (version.content_hash, version.parent_hash) = (Some(token()), None);
                items.seal_version(&version).is_ok()
            }),
            "search" => SavedSearchRepository::new(conn).stored(&name.id)?.is_some_and(|mut search| {
                (search.content_hash, search.parent_hash, search.hash_chain) = (Some(token()), None, None);
                items.seal_search(&search).is_ok()
            }),
            _ if *name == file(&name.id) => {
                let held = AttachmentRepository::new(conn).get(&name.id, key).ok().flatten();
                held.is_some_and(|(.., bytes)| items.seal_file(&name.id, &bytes).is_ok())
            }
            _ => false,
        })
    }
}
