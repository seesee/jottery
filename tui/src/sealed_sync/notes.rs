//! What a sync does with a note that a server has, whether it was pulled, came back with a
//! refused push, or was asked for. `decide_pull` decides, and this carries it out. All of it
//! runs in the caller's transaction, which reads the note, its history, its conflict and its
//! deletion, and stores them together.

use anyhow::Result;

use super::run::Run;
use crate::chain::{beside, is_cut_before, place_on, ChainItem};
use crate::crypto::sealed::new_token;
use crate::models::sync::{AttachmentRef, ConflictData};
use crate::models::Note;
use crate::pull_rules::{decide_pull, LocalItem, PullAction, RemoteItem};
use crate::repository::sealed::{encrypt_extra, ItemKind};
use crate::repository::sealed_state::{has_same_contents, has_same_dates, has_same_flags, HeldNote, KeptFor};
use crate::repository::sync::SyncRepository;
use crate::repository::{self, StoredNote};
use crate::sealed_body::{as_read_back, Body, DeletionBody, NoteBody, VersionBody};
use crate::sealed_items::{deletion_from, note_from, stored_chain, SealedItems};
use crate::ui::operations::sync::{encrypt_tags, readable_part, servers_side, state_of_servers_side};

/// The server's copy of a note, once it has opened
#[derive(Clone, Copy)]
pub enum TheirNote<'a> {
    Live(&'a NoteBody),
    Gone(&'a DeletionBody),
}

impl<'a> TheirNote<'a> {
    /// None for the body of anything else
    pub fn of(body: &'a Body) -> Option<Self> {
        match body {
            Body::Note(note) => Some(Self::Live(note)),
            Body::Deletion(deletion) => Some(Self::Gone(deletion)),
            Body::Version(_) | Body::Search(_) => None,
        }
    }
}

/// How the copy got here
#[derive(Default)]
pub struct Arrival<'a> {
    /// As the answer to a push, so what is to go up again goes in another round
    pub is_answer: bool,
    /// The version that both sides were built on, as the server has it
    pub ancestor: Option<&'a VersionBody>,
}

/// What a server's copy of a note says about the one here, if that was all taken by the server
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trace {
    /// It was built on that, or there is something unsent, which the rules are for
    Known,
    /// Its chain doesn't reach back that far. As far as anyone can tell nothing went wrong
    TooFarBack,
    /// The server lied, or was put back to a backup
    Lost,
}

/// A stored note as a body, as another device would read it. None if no body can have what is
/// stored, and it is then like no other.
pub fn own_body(run: &Run<'_>, id: &str) -> Option<NoteBody> {
    let row = run.notes().stored(id).ok()??;
    // Whether the list is known to be complete has no part in what the note says
    let row = StoredNote { attachments_complete: true, ..row };
    let body = SealedItems::new(run.key, &run.keys).body_of_note(&row).ok()?;
    match as_read_back(&Body::Note(body))? {
        Body::Note(body) => Some(body),
        _ => None,
    }
}

/// Settle a conflict from before this device joined, in the caller's transaction. Its other side
/// isn't what this account has, and goes into the note's history, unless what the account has was built
/// on it: `chain` is that copy's, and `body` what it says. The note itself is unsent, and the rules say what
/// becomes of it.
pub fn end_old_conflict(run: &mut Run<'_>, id: &str, chain: &[String], body: Option<&NoteBody>) -> Result<()> {
    if !run.notes().is_in_conflict(id)? {
        return Ok(());
    }
    let held = run.notes().held(id, run.key)?;
    if held.conflict.as_ref().is_some_and(|conflict| is_from_here(conflict, run)) {
        return Ok(());
    }
    let mut meeting = Meeting { run, id, held, token: chain.first().cloned().unwrap_or_default(), chain: chain.to_vec() };
    meeting.keep_lost_side(body)?;
    SyncRepository::new(meeting.run.conn).clear_conflict(id)
}

/// One note, and what a server's copy of it means here
struct Meeting<'r, 'a> {
    run: &'r mut Run<'a>,
    id: &'r str,
    held: HeldNote,
    token: String,
    chain: Vec<String>,
}

pub fn apply_note(run: &mut Run<'_>, id: &str, theirs: TheirNote<'_>, arrival: &Arrival<'_>) -> Result<()> {
    let held = run.notes().held(id, run.key)?;
    let (token, chain) = match theirs {
        TheirNote::Live(body) => (&body.content_hash, &body.hash_chain),
        TheirNote::Gone(body) => (&body.content_hash, &body.hash_chain),
    };
    let chain = stored_chain(token, chain);
    let remote = match theirs {
        TheirNote::Live(_) => RemoteItem::Live { token: token.clone(), chain: chain.clone() },
        TheirNote::Gone(_) => RemoteItem::Gone { token: token.clone(), chain: chain.clone() },
    };
    // Another device deleted this state, and the user is to say what comes of that. As with a note
    // that is in the bin for such a deletion, a server that is behind it says nothing
    let is_behind = matches!(theirs, TheirNote::Live(_)) && !held.is_unsent && held.waiting_deletion.contains(token);
    if is_behind {
        return Ok(());
    }
    let action = decide_pull(&held.local(), &remote);
    let meeting = Meeting { run, id, held, token: token.clone(), chain };

    if meeting.held.row.is_some() && meeting.held.token == meeting.token {
        return meeting.with_same_state(theirs, action);
    }
    match (action, theirs) {
        (PullAction::Report, _) => Ok(()), // Only for what didn't open
        // Whoever deleted it sends that again, say the rules. But what an account of version 1 had deleted it knew as
        // it was moved, so the note came back later. And when its time in the bin was up, it would go for everybody
        (PullAction::Ignore, TheirNote::Live(body)) if meeting.run.is_joining && meeting.held.is_deleted_elsewhere && !meeting.held.is_only_binned() => {
            meeting.take(body, arrival)
        }
        (PullAction::Ignore, theirs) => meeting.ignore(theirs, arrival),
        (PullAction::Take, TheirNote::Live(body)) => meeting.take(body, arrival),
        (PullAction::Push, TheirNote::Live(body)) if meeting.has_side_moved_on() => meeting.conflict(body, arrival),
        (PullAction::Push, _) => meeting.push(arrival),
        (PullAction::Conflict, TheirNote::Live(body)) => meeting.conflict(body, arrival),
        (PullAction::Rebase, TheirNote::Gone(body)) => meeting.rebase(body),
        (PullAction::Delete, TheirNote::Gone(_)) => meeting.delete(),
        (PullAction::ResendDeletion, _) => meeting.resend_deletion(arrival),
        // The rules give none of these for the other kind of copy
        (PullAction::Take | PullAction::Conflict, TheirNote::Gone(_)) | (PullAction::Rebase | PullAction::Delete, TheirNote::Live(_)) => Ok(()),
    }
}

impl Meeting<'_, '_> {
    /// Both sides have the same revision. A revision is one state, so there is little to do.
    fn with_same_state(mut self, theirs: TheirNote<'_>, action: PullAction) -> Result<()> {
        let TheirNote::Live(body) = theirs else {
            return Ok(());
        };
        let now = self.run.now();
        if self.held.is_in_conflict {
            // The server took this side, so the other one, which never has the same token, is over
            self.keep_lost_side(Some(body))?;
            if self.own_body().is_some_and(|own| has_same_contents(&own, body) && has_same_flags(&own, body)) {
                return self.take_over(body);
            }
            // It holds something else under this token. This side wasn't in step yet, so that waits
            // until it is
            return self.run.notes().mark_accepted(self.id, &self.token, &self.held.chain, now);
        }
        if action != PullAction::Take {
            return Ok(());
        }
        // It's there, whatever a deletion that is still held here says
        self.run.notes().forget_held_deletion(self.id)?;
        // A flag from before there were tokens can differ under the same one
        match self.own_body() {
            // Nor did a hash from before move with every date, and version 1 merged chains on each device
            Some(own) if has_same_contents(&own, body) && has_same_flags(&own, body) && has_same_dates(&own, body) && self.held.chain == self.chain => {
                // While joining, it may be in the bin for a deletion that this account knows nothing of.
                // And what the server lacked has arrived, if the answer to that was lost
                if self.run.is_joining || self.held.lacked.is_some() {
                    self.run.notes().mark_accepted(self.id, &self.token, &self.held.chain, now)?;
                }
                self.run.notes().mark_known(self.id, &self.token)?;
                self.let_versions_go()
            }
            // It says the same. Nobody is to be asked about its dates and chain, also if it's open
            Some(own) if has_same_contents(&own, body) && has_same_flags(&own, body) => self.take_over(body),
            _ => self.take(body, &Arrival::default()),
        }
    }

    /// Its versions had to wait if its list of files wasn't known to be whole. It is now.
    fn let_versions_go(&mut self) -> Result<()> {
        if self.held.row.as_ref().is_some_and(|row| !row.attachments_complete) {
            self.run.has_more_to_push |= !self.run.versions().unsent_ids(self.id)?.is_empty();
        }
        Ok(())
    }

    fn own_body(&self) -> Option<NoteBody> {
        own_body(self.run, self.id)
    }

    fn trace(&self) -> Trace {
        let LocalItem::Live { unsent, only_binned, .. } = self.held.local() else {
            return Trace::Known;
        };
        let is_built_on = |token: &String| self.chain.contains(token);
        if (unsent && !only_binned) || is_built_on(&self.held.token) || self.held.lacked.as_ref().or(self.held.accepted.as_ref()).is_some_and(is_built_on) {
            Trace::Known
        } else if is_cut_before(&self.chain, &self.held.chain) {
            Trace::TooFarBack
        } else {
            Trace::Lost
        }
    }

    /// Only what a server is known to have accepted. That isn't known of a state from a backup,
    /// though it counts as accepted for as long as nothing is unsent. What another server had says
    /// nothing of this one, and a deletion from before doesn't name what it deleted. Nor does a server
    /// lose what it lacked already, and sending that again makes up for it unless a deletion wins.
    fn name_as_lost(&mut self) {
        if !self.run.is_joining && self.held.lacked.is_none() && self.held.row.as_ref().is_some_and(|row| row.accepted_token.is_some()) {
            self.run.outcome.lost_by_server.insert(self.id.to_string());
        }
    }

    /// The other side of a conflict that is about to be replaced, or to end without anybody being
    /// asked, goes into the note's history. It needn't if the server's copy was built on it:
    /// another device then knew it. But if its token stood for two states, that device can have known the
    /// other one. Such a side is kept unless the note, `body` (the server's copy) or the history has its contents.
    fn keep_lost_side(&mut self, body: Option<&NoteBody>) -> Result<()> {
        let Some(conflict) = &self.held.conflict else {
            return Ok(());
        };
        let token = conflict.server_content_hash.as_ref().filter(|token| !token.is_empty());
        // With the copy's own token it's the same state, or this is the second one
        let is_twofold = token.is_some_and(|token| *token == self.token || self.held.twofold_token.as_ref() == Some(token));
        if !is_twofold && token.is_some_and(|token| self.chain.contains(token)) {
            return Ok(());
        }
        let side = match servers_side(&self.run.crypto, self.run.key, conflict) {
            Ok(Some(side)) => side,
            Ok(None) => return Ok(()), // A deletion says nothing
            Err(e) => {
                (self.run.log)(&format!("Sealed sync - The other side of the conflict of note {} can't all be read: {e}", self.id));
                let Some(part) = readable_part(&self.run.crypto, self.run.key, conflict) else { return Ok(()) };
                // It isn't the state that the server has under that hash
                let state = Note { content_hash: Some(new_token()), parent_hash: None, ..state_of_servers_side(conflict, part) };
                self.run.has_more_to_push |= self.run.versions().keep_state(&state, self.run.now(), self.run.key)?;
                return Ok(());
            }
        };
        let mut state = state_of_servers_side(conflict, side);
        if is_twofold {
            let says_the_same = |note: &Note| {
                let mut note = note.clone();
                note.set_syntax_name(&note.syntax_name()); // As a conflict's side is read
                repository::has_same_contents(&state, &note)
            };
            let copy = body.map(|body| note_from(body, None, self.run.now()));
            if self.held.note.iter().chain(&copy).any(says_the_same) {
                return Ok(());
            }
            // Who looks for that token is to find the one that the server has
            (state.content_hash, state.parent_hash) = (Some(new_token()), None);
        }
        let is_kept = self.run.versions().keep_state(&state, self.run.now(), self.run.key)?;
        self.run.has_more_to_push |= is_kept;
        Ok(())
    }

    fn ignore(self, theirs: TheirNote<'_>, arrival: &Arrival<'_>) -> Result<()> {
        let TheirNote::Gone(body) = theirs else {
            return Ok(());
        };
        if self.held.row.is_some() {
            return Ok(());
        }
        // It's gone on both sides, so versions that came by themselves belong to nobody
        self.run.sealed().take_waiting_versions(self.id)?;
        // The server has a deletion already, and it does as well as this one
        if self.held.deletion.is_some() && arrival.is_answer {
            self.run.sealed().record_deletion(&deletion_from(body, ItemKind::Note, self.id))?;
        }
        Ok(())
    }

    fn take(mut self, body: &NoteBody, arrival: &Arrival<'_>) -> Result<()> {
        // It's a conflict the moment the user types, so it's one now
        if self.held.row.is_some() && self.run.link.gate.would_be_overwritten(self.id, body.locked, body.archived) {
            return self.conflict(body, arrival);
        }
        self.keep_lost_side(Some(body))?;
        self.take_over(body)
    }

    /// Store the server's copy over this one, whatever is open. The other side of a conflict is to be in
    /// the history by now.
    fn take_over(mut self, body: &NoteBody) -> Result<()> {
        let now = self.run.now();
        let trace = self.trace();
        // One token is one state, so with another under it, this one is known to nobody
        let is_other_state = self.held.token == self.token;
        // The person once chose this one of two under one token, and the chain may mean the other
        let is_one_of_two = !self.held.token.is_empty() && self.held.twofold_token.as_ref() == Some(&self.held.token);
        let has_other_contents = is_other_state || is_one_of_two;
        let is_lost = is_other_state || trace == Trace::Lost;
        let kept_for = match trace {
            _ if self.held.row.is_none() => None,
            _ if has_other_contents => Some(KeptFor::AllDespiteToken),
            // The chain has the deletion's token. Whether anybody has this text it doesn't say
            Trace::Known if self.held.is_deleted_elsewhere => Some(KeptFor::All),
            Trace::Known => None,
            // Whoever wrote the newer ones may have had it, so only this device keeps it
            Trace::TooFarBack => Some(KeptFor::ThisDevice),
            Trace::Lost => Some(KeptFor::All),
        };
        if let Some(kept_for) = kept_for.filter(|_| self.own_body().is_none_or(|own| !has_same_contents(&own, body))) {
            let is_made = self.run.notes().keep_in_history(&self.held, self.id, kept_for, now, self.run.key)?;
            self.run.has_more_to_push |= is_made && kept_for != KeptFor::ThisDevice;
            if is_lost {
                self.name_as_lost();
            }
        }
        let taken = Note { hash_chain: Some(self.chain.clone()), ..note_from(body, self.held.note.as_ref(), now) };
        self.run.notes().take_from_server(&taken, &self.held, now, self.run.key)?;
        if trace == Trace::Lost {
            // It may have lost those too
            self.run.notes().send_versions_again(self.id)?;
        }
        super::versions::apply_waiting(self.run, self.id)?;
        self.let_versions_go()?;
        self.run.outcome.pulled += 1;
        self.run.outcome.pulled_notes += 1;
        Ok(())
    }

    /// Whether the server's copy was built on the side that the user is to choose about. This
    /// device can know that copy already, from a backup of another, but the user hasn't seen it.
    fn has_side_moved_on(&self) -> bool {
        self.held.is_in_conflict && self.held.conflict.as_ref().is_some_and(|conflict| {
            is_from_here(conflict, self.run) && conflict.server_content_hash.as_ref().is_some_and(|side| *side != self.token && self.chain.contains(side))
        })
    }

    /// The server is behind this device.
    fn push(self, arrival: &Arrival<'_>) -> Result<()> {
        // What is chosen in a conflict goes up on top of the side it was with
        if self.held.is_in_conflict {
            return Ok(());
        }
        let is_known = self.held.is_unsent && self.held.accepted.as_ref() == Some(&self.token);
        if is_known {
            self.run.has_more_to_push |= arrival.is_answer;
            return Ok(());
        }
        self.run.has_more_to_push = true;
        self.run.notes().mark_unsent(self.id, &self.held.token, Some(&self.token))
    }

    fn conflict(mut self, body: &NoteBody, arrival: &Arrival<'_>) -> Result<()> {
        // Two devices can have done the same to a note, or have copied one as they moved the account. There is
        // nothing to choose between then ("The same note on both sides" in docs/sync-protocol.md)
        if self.own_body().is_some_and(|own| has_same_contents(&own, body) && has_same_flags(&own, body)) {
            self.keep_lost_side(Some(body))?;
            self.send_all_of_it()?;
            return self.take_over(body);
        }
        self.stand_beside()?;
        let theirs = self.their_side(body, arrival)?;
        // As the same side can come again, with the same token
        if self.held.conflict.as_ref().is_some_and(|conflict| is_from_here(conflict, self.run) && conflict.has_same_servers_side(&theirs)) {
            return Ok(());
        }
        self.keep_lost_side(Some(body))?;
        self.run.outcome.conflicts.insert(self.id.to_string());
        self.run.notes().put_in_conflict(self.id, &self.held.token, self.held.accepted.as_deref(), &theirs)
    }

    /// The two sides of a conflict never have one token, and this side's chain doesn't hold the other's. Or the
    /// same copy coming again, a newer one or joining again would end it with nobody asked ("The same note on
    /// both sides" in docs/sync-protocol.md).
    fn stand_beside(&mut self) -> Result<()> {
        let Some(revision) = beside(&self.held.chain, &self.chain, &new_token()) else {
            return Ok(());
        };
        self.run.notes().put_beside(self.id, &revision, Some(&self.token))?;
        (self.held.token, self.held.chain, self.held.accepted) = (revision.content_hash, revision.hash_chain, None);
        Ok(())
    }

    /// Whoever pushes a note hears which of its files the server lacks, and this one isn't pushed. The server can
    /// have removed a file that it had, as nothing there named it while the note waited in a conflict. Until it
    /// has them, they aren't tidied away here either.
    fn send_all_of_it(&mut self) -> Result<()> {
        let files = self.held.note.iter().flat_map(|note| &note.attachments);
        for file in files.filter(|file| !self.run.sent_files.contains(&file.id)) {
            self.run.files().mark_owed(&file.id)?;
            self.run.has_more_to_push |= self.run.files().is_owed(&file.id)?;
        }
        // And the steps of its history that only this device has
        self.run.has_more_to_push |= !self.run.versions().unsent_ids(self.id)?.is_empty();
        Ok(())
    }

    /// Everything that the server's copy says, as a conflict holds it: encrypted like a row
    fn their_side(&self, body: &NoteBody, arrival: &Arrival<'_>) -> Result<ConflictData> {
        let (key, crypto, now) = (self.run.key, &self.run.crypto, self.run.now());
        let encrypted = |text: &str| Ok::<_, anyhow::Error>(serde_json::to_string(&crypto.encrypt_text(text, key)?)?);
        let taken = note_from(body, None, now);
        let attachments = taken.attachments.iter()
            .map(|file| Ok(AttachmentRef {
                id: file.id.clone(),
                // A name can look like something encrypted itself, so it goes in quotes
                filename: encrypted(&serde_json::to_string(&file.filename)?)?,
                mime_type: file.mime_type.clone(),
                size: file.size,
                data: file.data.clone(),
            }))
            .collect::<Result<_>>()?;
        let mut theirs = ConflictData {
            note_id: self.id.to_string(),
            server_content: encrypted(&body.content)?,
            server_tags: encrypt_tags(crypto, key, &body.tags)?,
            server_modified_at: body.modified_at,
            server_version: body.version,
            server_attachments: attachments,
            server_pinned: body.pinned,
            server_archived: body.archived,
            server_archived_at: body.archived_at,
            server_locked: body.locked,
            server_locked_at: body.locked_at,
            server_syntax_language: body.syntax_language.clone(),
            server_word_wrap: body.word_wrap,
            server_show_preview: None, // Each device's own
            server_color: body.color.clone(),
            detected_at: now,
            server_deleted_at: None,
            server_created_at: Some(body.created_at),
            server_in_bin: Some(body.deleted),
            server_binned_at: body.deleted_at,
            server_extra: encrypt_extra(crypto, &taken.extra, &taken.attachments, key)?,
            server_key_id: Some(self.run.vault.key_id.clone()),
            server_generation: Some(self.run.vault.generation),
            server_content_hash: Some(self.token.clone()),
            server_parent_hash: body.parent_hash.clone(),
            server_hash_chain: Some(self.chain.clone()),
            ancestor_hash: None,
            ancestor_content: None,
            ancestor_tags: None,
        };
        self.add_ancestor(&mut theirs, arrival.ancestor)?;
        Ok(theirs)
    }

    /// The newest state that both sides were built on, of those whose text is known: from the
    /// server, from the history here, or from the conflict before this one. It only helps the user
    /// to compare, so none is no fault.
    fn add_ancestor(&self, theirs: &mut ConflictData, given: Option<&VersionBody>) -> Result<()> {
        let place = |hash: Option<&String>| {
            let hash = hash.filter(|hash| self.chain.contains(*hash))?;
            self.held.chain.iter().position(|token| token == hash)
        };
        if let Some(before) = &self.held.conflict {
            theirs.ancestor_hash = before.ancestor_hash.clone().filter(|_| place(before.ancestor_hash.as_ref()).is_some() && before.ancestor_content.is_some());
            if theirs.ancestor_hash.is_some() {
                theirs.ancestor_content = before.ancestor_content.clone();
                theirs.ancestor_tags = before.ancestor_tags.clone();
            }
        }
        let items = SealedItems::new(self.run.key, &self.run.keys);
        let mut versions = self.run.versions().all_stored(self.id)?;
        if let Some(given) = given.filter(|given| given.note_id == self.id) {
            versions.push(items.version_from(given, None)?);
        }
        for version in versions {
            let Some(its) = place(version.content_hash.as_ref()) else {
                continue;
            };
            if place(theirs.ancestor_hash.as_ref()).is_some_and(|best| best <= its) {
                continue;
            }
            // An old version whose tags can't be read is still worth showing
            let tags = items.body_of_version(&version).ok()
                .and_then(|body| encrypt_tags(&self.run.crypto, self.run.key, &body.tags).ok());
            theirs.ancestor_hash = version.content_hash;
            theirs.ancestor_content = Some(version.content);
            theirs.ancestor_tags = tags;
        }
        Ok(())
    }

    /// The server's copy is a deletion, and there is an edit here that it doesn't know of.
    fn rebase(mut self, body: &DeletionBody) -> Result<()> {
        if self.held.is_in_conflict {
            // The user is still to choose, now between this side and the deletion
            let theirs = self.their_deletion(body)?;
            if self.held.conflict.as_ref().is_some_and(|conflict| is_from_here(conflict, self.run) && conflict.has_same_servers_side(&theirs)) {
                return Ok(());
            }
            self.keep_lost_side(None)?;
            self.run.outcome.conflicts.insert(self.id.to_string());
            self.run.notes().put_in_conflict(self.id, &self.held.token, self.held.accepted.as_deref(), &theirs)?;
            return self.run.notes().send_versions_again(self.id);
        }
        let item = ChainItem { accepted_token: self.held.accepted.as_deref(), ..Default::default() };
        self.run.notes().rebase_on_deletion(self.id, &place_on(&item, &self.chain, &new_token()))?;
        self.run.has_more_to_push = true;
        Ok(())
    }

    /// A deletion as a conflict's other side. It has no text, and `ConflictData::is_deletion`
    /// tells it from an empty note.
    fn their_deletion(&self, body: &DeletionBody) -> Result<ConflictData> {
        Ok(ConflictData {
            note_id: self.id.to_string(),
            server_content: serde_json::to_string(&self.run.crypto.encrypt_text("", self.run.key)?)?,
            server_tags: Vec::new(),
            server_modified_at: body.deleted_at,
            server_version: self.held.row.as_ref().map_or(1, |row| row.version),
            server_attachments: Vec::new(),
            server_pinned: false,
            server_archived: false,
            server_archived_at: None,
            server_locked: false,
            server_locked_at: None,
            server_syntax_language: None,
            server_word_wrap: None,
            server_show_preview: None,
            server_color: None,
            detected_at: self.run.now(),
            server_deleted_at: Some(body.deleted_at),
            server_created_at: None,
            server_in_bin: None,
            server_binned_at: None,
            server_extra: None,
            server_key_id: Some(self.run.vault.key_id.clone()),
            server_generation: Some(self.run.vault.generation),
            server_content_hash: Some(self.token.clone()),
            server_parent_hash: self.chain.get(1).cloned(),
            server_hash_chain: Some(self.chain.clone()),
            ancestor_hash: None,
            ancestor_content: None,
            ancestor_tags: None,
        })
    }

    /// Nothing the server says takes a note away at once. One that the user can see waits for the
    /// end of the pull, which knows how many there are, or for the user's answer. One that is in
    /// the bin stays there for its 30 days.
    fn delete(mut self) -> Result<()> {
        // One that waits for the user's yes is no news
        if !self.run.notes().holds_deletion(self.id, &self.token)? && self.trace() == Trace::Lost {
            // One from version 1 names nothing that it deleted. A note of that time, out of a backup, can meet it at
            // any time. Version 1's hashes are longer than tokens
            let is_from_before = self.chain.len() == 1 && self.held.accepted.as_ref().is_some_and(|hash| hash.len() == 44);
            if !is_from_before {
                self.name_as_lost();
            }
            // It had this very state. Who wins isn't changed by that, but nobody else has the text
            if self.held.is_lacked_state_lost {
                self.run.outcome.lost_by_server.insert(self.id.to_string());
            }
        }
        self.keep_lost_side(None)?;
        self.run.sealed().take_waiting_versions(self.id)?;
        if self.held.row.as_ref().is_some_and(|row| row.deleted) {
            return self.run.notes().bin_as_deleted(self.id, &self.chain, self.run.now());
        }
        self.run.notes().hold_sealed_deletion(self.id, &self.chain)
    }

    /// This device deleted the note for good, and the server is still at what that was built on.
    fn resend_deletion(self, arrival: &Arrival<'_>) -> Result<()> {
        let Some(mut deletion) = self.held.deletion else {
            return Ok(());
        };
        let is_known = !deletion.sent && deletion.accepted_token.as_ref() == Some(&self.token);
        if is_known && !arrival.is_answer {
            return Ok(());
        }
        deletion.sent = false;
        deletion.accepted_token = Some(self.token);
        self.run.has_more_to_push = true;
        self.run.sealed().record_deletion(&deletion)
    }
}

/// Whether a conflict's other side came from the account and generation that this sync is of.
/// One from before this device joined is replaced, whatever it says.
fn is_from_here(conflict: &ConflictData, run: &Run<'_>) -> bool {
    conflict.is_from(&run.vault.key_id, run.vault.generation)
}
