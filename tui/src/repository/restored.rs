//! What a backup gives back to a device that has joined a sealed account.
//!
//! An item that the vault lacks is what it was in the backup, under its token, and no edit: a
//! newer state or a deletion on the server wins. One that takes the place of another state here
//! is a change like any other, on top of what was here. The backup's word for what a server had
//! accepted isn't taken, as that was some time ago, and maybe another server.

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::params;

use super::change::{give, has_same_contents, is_same_state, Standing};
use super::saved_search::SearchSyncState;
use super::sealed::SealedSyncRepository;
use super::sealed_state::KeptFor;
use super::{NoteRepository, SavedSearchRepository};
use crate::chain::{repair_chain, ChainItem};
use crate::crypto::{CryptoService, EncryptedData};
use crate::models::sync::SyncSavedSearch;
use crate::models::Note;

/// Where a change stands that replaces the state with `token` by one from a backup. It has seen
/// all that the backup's had.
fn on_top_of(token: &str, chain: &[String], accepted: Option<&String>, backups: &[String]) -> Standing {
    let mut joined = chain.to_vec();
    for entry in backups {
        if !joined.contains(entry) {
            joined.push(entry.clone());
        }
    }
    Standing {
        content_hash: Some(token.to_string()),
        parent_hash: None,
        hash_chain: Some(joined),
        accepted_token: accepted.cloned(),
    }
}

/// Whether the backup's state was built on the one here, so that it is the later one of the two
fn is_later(backups: &[String], token: &str) -> bool {
    backups.iter().skip(1).any(|entry| entry == token)
}

impl NoteRepository<'_> {
    /// Store a note from a backup. Says whether the note is here now: one that was deleted there as
    /// well as here stays away.
    pub fn restore_joined(&self, backed_up: &Note, now: DateTime<Utc>, key: &[u8; 32]) -> Result<bool> {
        let held = self.held(&backed_up.id, key)?;
        let mut note = backed_up.clone();
        let backups = repair_chain(&ChainItem {
            content_hash: note.content_hash.as_deref(),
            hash_chain: note.hash_chain.as_deref(),
            ..Default::default()
        });

        let Some(row) = &held.row else {
            let Some(deletion) = &held.deletion else {
                note.accepted_token = None;
                self.create_as_given(&note, key)?;
                self.date_in_bin(&note)?;
                return Ok(true);
            };
            if note.deleted_elsewhere && !note.needs_sync {
                return Ok(false);
            }
            let standing = on_top_of(&held.token, &held.chain, held.accepted.as_ref(), &backups);
            give(&mut note, standing.next(), standing.accepted_token);
            note.deleted_elsewhere = false;
            self.create_as_given(&note, key)?;
            SealedSyncRepository::new(self.conn).take_deletion(deletion.kind, &note.id)?;
            self.date_in_bin(&note)?;
            return Ok(true);
        };

        // A deletion that another device made, and that was undone here since or is known
        if note.deleted_elsewhere && !note.needs_sync {
            return Ok(true);
        }
        if let Some(here) = &held.note {
            // Which a restore never changed for a note that is here
            note.created_at = here.created_at;
            if is_same_state(here, &note) {
                return Ok(true);
            }
        }
        if !held.note.as_ref().is_some_and(|here| has_same_contents(here, &note)) {
            self.keep_in_history(&held, &note.id, KeptFor::All, now, key)?;
        }
        if is_later(&backups, &held.token) {
            // The date is part of the state that the token stands for
            note.created_at = backed_up.created_at;
            note.accepted_token = if note.needs_sync { held.accepted.clone() } else { None };
        } else {
            let standing = on_top_of(&held.token, &held.chain, held.accepted.as_ref(), &backups);
            give(&mut note, standing.next(), standing.accepted_token);
            note.deleted_elsewhere = row.deleted_elsewhere;
        }
        note.version = note.version.max(row.version);
        // The server dropped its versions with it
        if held.is_deleted_elsewhere {
            self.send_versions_again(&note.id)?;
        }
        self.store_as_given(&note, key)?;
        self.set_created_at(&note)?;
        self.date_in_bin(&note)?;
        Ok(true)
    }

    /// A backup can be old, and a note in its bin shouldn't vanish at the next unlock, with a
    /// deletion behind it, because of a date from back then.
    fn date_in_bin(&self, note: &Note) -> Result<()> {
        if note.deleted { self.mark_arrived_in_bin(&note.id) } else { Ok(()) }
    }

    /// Have it found out whether the server has what came out of a backup, by a pull from the
    /// beginning. If it doesn't have it, `send_what_nobody_has` sends it.
    pub fn compare_restored(&self, versions: &[String]) -> Result<()> {
        let mut version = self.conn.prepare("UPDATE note_versions SET pushed = 0 WHERE version_key = ?1")?;
        for key in versions {
            version.execute(params![key])?;
        }
        SealedSyncRepository::new(self.conn).begin_full_pull()
    }
}

impl SavedSearchRepository<'_> {
    /// Store a search from a backup, in stored form, if it's later than the one here. Says
    /// whether it was stored.
    pub fn restore_joined(&self, backed_up: &SyncSavedSearch, state: &SearchSyncState, key: &[u8; 32]) -> Result<bool> {
        let held = self.held(&backed_up.id, key)?;
        // As the server had it, or had had it, but for what it lacked
        let is_settled = !state.needs_sync || (state.sync_hash.is_some() && state.sync_hash == state.content_hash);
        let mut state = SearchSyncState { sync_hash: None, needs_sync: !is_settled, ..state.clone() };
        let mut synced_at = is_settled.then_some(*backed_up.modified_at);
        if let Some(held) = &held {
            let backups = repair_chain(&ChainItem {
                content_hash: state.content_hash.as_deref(),
                hash_chain: state.hash_chain.as_deref(),
                ..Default::default()
            });
            let here = &held.row;
            let says_the_same = here.deleted == backed_up.deleted
                && here.sort_order == backed_up.order
                && is_same_text(&here.name, &backed_up.name, key)
                && is_same_text(&here.query, &backed_up.query, key);
            if says_the_same {
                return Ok(false);
            }
            if is_later(&backups, &held.token) {
                state.sync_hash = held.accepted.clone().filter(|_| state.needs_sync);
            } else {
                let standing = on_top_of(&held.token, &held.chain, held.accepted.as_ref(), &backups);
                let revision = standing.next();
                state = SearchSyncState {
                    content_hash: Some(revision.content_hash),
                    parent_hash: revision.parent_hash,
                    hash_chain: Some(revision.hash_chain),
                    sync_hash: standing.accepted_token,
                    needs_sync: true,
                    ..state
                };
                synced_at = None;
            }
        }
        if !self.apply_stored(backed_up, state.needs_sync, synced_at)? {
            return Ok(false);
        }
        self.set_sync_state(&backed_up.id, &state, key)?;
        Ok(true)
    }
}

/// Two that don't open are the same only as they are.
fn is_same_text(one: &str, other: &str, key: &[u8; 32]) -> bool {
    let text = |stored: &str| {
        let encrypted: EncryptedData = serde_json::from_str(stored).ok()?;
        CryptoService::new().decrypt_text(&encrypted, key).ok()
    };
    one == other || text(one).is_some_and(|one| Some(one) == text(other))
}
