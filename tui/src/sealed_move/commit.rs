//! Steps 6 to 8 of a move: what the user agrees to, the commit, and what follows it.
//!
//! Once a commit was sent, only the vault says whether it was made. Nothing is believed of it otherwise,
//! and no answer hides that it may have been.

use std::collections::HashSet;

use anyhow::Result;

use super::{Agreed, End, Ended, LeftItem, MoveEvent, MovePurpose, MoveResult, MoveStop, Moving, Run};
use crate::crypto::sealed::wrap_sync_key;
use crate::repository::sealed_key::KeyPurpose;
use crate::repository::sealed_move::{MoveRow, FILE};
use crate::sealed_client::{Committed, MoveCommit, SealedSyncError, VaultRef};
use crate::sealed_join_rules::Situation;
use crate::sealed_replies::{Absent, ItemRef, VaultState};
use crate::sealed_sync::lock::SyncLock;
use crate::sealed_sync::run::{stop_for, StopReason, SyncStopped};
use crate::sealed_sync::{in_turn, JoinResult};
use crate::sealed_vault::{Envelope, FirstKey, OpenedWith, Reading, Wrapping};

/// Commits that are refused in a row, without the copy getting any further
const MAX_ROUNDS: usize = 10;
/// And all in all
const MAX_REFUSALS: usize = 100;
/// A password can be changed again while a key is wrapped with the last
const MAX_TEXTS: usize = 5;

/// What is known of a commit that went through
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// The server answered it, so what was there before is deleted too
    Confirmed,
    /// It was this call's, but its reply was lost
    Own,
    /// An earlier call's
    FoundAgain,
}

impl Moving<'_, '_, '_> {
    pub(super) fn carry_out(mut self, turn: &SyncLock) -> Ended<MoveResult> {
        let (mut refusals, mut all, mut is_first, mut changed_at) = (0, 0, true, None::<String>);
        loop {
            self.read_on()?;
            // The account was written to, and this has read that
            if changed_at.take().is_some_and(|before| before != self.cursor) {
                refusals = 0;
            }
            self.ask_for_files(is_first)?;
            is_first = false;
            if self.has_found_sought()? {
                refusals = 0;
            }
            let mut refused_again = |reason| {
                (refusals, all) = (refusals + 1, all + 1);
                if refusals >= MAX_ROUNDS || all >= MAX_REFUSALS { Err(End::stopped(reason)) } else { Ok(()) }
            };
            let Some(copy) = self.compare_copy()? else {
                refused_again(MoveStop::CopyIncomplete)?;
                continue;
            };

            let left = self.run.sealed().left_rows()?;
            let agreed: HashSet<(&ItemRef, &str)> = self.run.request.agreed.iter().map(|Agreed { name, entry }| (name, entry.as_str())).collect();
            if !left.iter().all(|(name, row)| agreed.contains(&(name, row.entry()))) {
                self.run.tell(true);
                return Ok(MoveResult::NeedsAgreement(self.list_left(left)?));
            }
            if self.run.request.copy_notes {
                self.make_copies(&left)?;
            }

            let wrapped_key = self.text_for_commit()?;
            // Before it's sent, so that not even a crash leaves it unsaid
            self.store(|| self.run.sealed().mark_commit_sent(true))?;
            if self.run.joiner.link.is_cancelled() {
                self.run.take_doubt_back();
                return Err(SealedSyncError::Cancelled.into());
            }
            self.run.account.require_sync_on().inspect_err(|_| self.run.take_doubt_back())?;
            let (files, items): (Vec<ItemRef>, Vec<ItemRef>) = left.iter().map(|(name, _)| name.clone()).partition(|name| name.kind == FILE);
            let left_behind = Absent { items, blobs: files.into_iter().map(|file| file.id).collect() };
            let key_updated_at = self.run.present.as_ref().and_then(|present| present.key_updated_at.clone());
            let commit = MoveCommit {
                move_id: &self.pending.started.move_id,
                key_id: self.pending.keys.key_id(),
                wrapped_key: &wrapped_key,
                key_updated_at: key_updated_at.as_deref(),
                items: copy.items,
                blobs: copy.blobs,
                read_up_to: &self.cursor,
                left_behind: &left_behind,
            };
            let (sure, may_be_done) = (self.run.sure.clone(), self.run.may_be_done.clone());
            let answered = self.run.ask_by(&sure, |account| {
                let answer = account.client.commit_move(&commit);
                if answer.as_ref().map_or_else(|error| !is_refusal(*error), |answer| matches!(answer, Committed::Done(..))) {
                    may_be_done.set(true);
                }
                Ok(answer?)
            });
            if !self.run.may_be_done.get() {
                self.run.take_doubt_back();
            }
            let end = match answered {
                Ok(Committed::Done(..)) => {
                    // To believe this would be to join with a key that the account doesn't have
                    let found = self.run.ask_by(&sure, |account| account.read_situation())?;
                    if self.run.has_moved(&found) {
                        return self.run.finish(turn, &found, Commit::Confirmed);
                    }
                    return Err(End::stopped(MoveStop::NotCommitted));
                }
                Ok(Committed::Lacks(absent)) => {
                    refused_again(MoveStop::CopyIncomplete)?;
                    self.send_absent(&absent.items, &absent.blobs)?;
                    continue;
                }
                Err(end) => end,
            };
            match end.answer().filter(|error| is_refusal(*error)) {
                Some(SealedSyncError::CopyChanged) => {
                    refused_again(MoveStop::KeepsChanging)?;
                    changed_at = Some(self.cursor.clone());
                }
                Some(SealedSyncError::KeyChanged) => {
                    refused_again(MoveStop::KeepsChanging)?;
                    self.open_changed_key()?;
                }
                Some(SealedSyncError::CopyIncomplete) => refused_again(MoveStop::CopyIncomplete)?,
                Some(SealedSyncError::TooLarge) if !left.is_empty() => return Err(End::stopped(MoveStop::TooMuchLeft)),
                _ => return Err(end),
            }
        }
    }

    /// Another wrapping of the same key. Whoever wrote it, what was sent is still good.
    fn open_changed_key(&mut self) -> Ended<()> {
        let found = self.run.read_account()?;
        let Some(vault) = found.vault.as_ref().filter(|_| super::misfit(self.run.request.purpose, found.situation).is_none()) else {
            return Err(SealedSyncError::MoveLost.into()); // For the account to be looked at afresh
        };
        self.run.open_present(vault).map_err(|end| match end {
            // It was right when the move began
            End::Said(result) if matches!(*result, MoveResult::WrongPassword) => End::said(MoveResult::NeedsPassword),
            end => end,
        })
    }

    /// What the new copy's key is given to the account as. One under this vault's password is known
    /// again from here on. If that was changed since the move began, what it owes the key goes instead,
    /// but not in place of a password that never was this vault's: the user named that for the account.
    ///
    /// That one isn't remembered as this device's. To have an own text that doesn't open is to have one
    /// from before a change of the vault's password, which is then wrapped again.
    fn text_for_commit(&mut self) -> Ended<String> {
        let (vault, chosen) = (self.pending.vault(), self.run.request.chosen());
        let is_chosen = self.run.request.purpose == MovePurpose::ReplaceKey && self.run.request.new_password.is_some();
        let present = self.run.present.as_ref().and_then(|present| present.wrapped_key.clone()).unwrap_or_default();
        let is_accounts = self.run.envelope.is_none() && (is_chosen || !self.run.sealed().is_own_wrapping(&present)?);
        for _ in 0..MAX_TEXTS {
            let owed = || Ok(if is_accounts { None } else { self.run.sealed().owed_key(&vault)?.map(|owed| owed.wrapped_key) });
            let before = Ended::<Option<String>>::from(owed())?;
            let text = match &before {
                Some(owed) => owed.clone(),
                None => match self.run.wrapped.as_ref().filter(|(of, _)| *of == vault) {
                    Some((_, wrapped)) => wrapped.clone(),
                    None => {
                        let wrapped = wrap_sync_key(&self.pending.sync_key, chosen, &self.run.user_id, vault.generation)?;
                        self.run.wrapped = Some((vault.clone(), wrapped.clone()));
                        wrapped
                    }
                },
            };
            let is_current = self.store(|| {
                if is_accounts {
                    return Ok(true);
                }
                let sealed = self.run.sealed();
                if sealed.owed_key(&vault)?.map(|owed| owed.wrapped_key) != before {
                    return Ok(false);
                }
                match (&before, &self.run.envelope) {
                    (None, Some(envelope)) if Envelope::now(self.run.joiner.conn)? != *envelope => return Ok(false),
                    (None, None) => return Ok(true), // Not the vault's, so it isn't to be known as that
                    _ => {}
                }
                sealed.remember_wrapping(&vault, &text)?;
                Ok(true)
            })?;
            if is_current {
                return Ok(text);
            }
            if before.is_none() && self.run.sealed().owed_key(&vault)?.is_none() {
                break;
            }
        }
        Err(End::said(MoveResult::NeedsPassword))
    }

    fn list_left(&self, left: Vec<(ItemRef, MoveRow)>) -> Result<Vec<LeftItem>> {
        left.into_iter().map(|(name, row)| {
            let about = row.about(self.run.joiner.key);
            let is_copied = name.kind != "note" || row.copied_from == row.entry;
            Ok(LeftItem {
                is_held_here: self.is_held_here(&name, &row)?,
                entry: row.entry().to_string(),
                reason: row.reason.unwrap_or(crate::repository::sealed_move::LeftReason::Unreadable),
                field: row.field,
                title: about.title,
                date: about.date,
                note_id: row.note_id,
                size: row.size,
                is_gone: row.gone,
                has_earlier: row.has_earlier,
                can_copy: row.can_copy,
                copied_to: row.copied_to.filter(|_| is_copied),
                name,
            })
        }).collect()
    }
}

/// Whether the server said no. After any other failure of a commit it can have made it
fn is_refusal(error: SealedSyncError) -> bool {
    !error.may_have_taken_effect() && !super::is_retried(error)
}

/// What ended a move, with the word that it may have gone through. None if that can't be said of it: it asks for something
fn unsure(end: End) -> Option<MoveResult> {
    let (reason, retry_after, error) = match end {
        End::Said(result) => match *result {
            MoveResult::Stopped { reason, retry_after, error, .. } => (reason, retry_after, error),
            _ => return None,
        },
        End::Error(error) => {
            let SyncStopped { reason, retry_after } = stop_for(&error);
            (MoveStop::Sync(reason), retry_after, Some(error))
        }
    };
    Some(MoveResult::Stopped { reason, retry_after, error, may_be_done: true })
}

// ---------------------------------------------------------------- Once it is committed

impl Run<'_, '_> {
    /// Whether the vault says that the move went through. If it's as it was before, nothing came of any commit.
    pub(super) fn has_moved(&self, found: &Reading) -> bool {
        if super::misfit(self.request.purpose, found.situation).is_none() {
            self.may_be_done.set(false);
            self.take_doubt_back();
        }
        found.situation == Situation::Committed
    }

    /// No commit was made, also if the user has stopped this. If that can't be stored, it only stays in doubt
    fn take_doubt_back(&self) {
        if self.record().is_ok_and(|record| record.is_some_and(|record| record.is_commit_sent)) {
            let _ = self.sure.store(|| self.sealed().mark_commit_sent(false));
        }
    }

    /// Nobody is told that nothing came of a commit if something may have. The vault says more, if it can be had
    pub(super) fn settled(&mut self, turn: &SyncLock, ended: Ended<MoveResult>) -> Ended<MoveResult> {
        if !self.may_be_done.get() || matches!(ended, Ok(MoveResult::Done { .. })) {
            return ended;
        }
        let sure = self.sure.clone();
        let why = match sure.require_sync_on().and_then(|()| sure.read_situation()) {
            Ok(found) if self.has_moved(&found) => match self.finish(turn, &found, Commit::Own) {
                Ok(done) => return Ok(done),
                Err(end) => end,
            },
            Ok(_) if !self.may_be_done.get() => return ended,
            Ok(found) => End::stopped(super::misfit(self.request.purpose, found.situation).unwrap_or(MoveStop::NotCommitted)),
            Err(error) => End::Error(error),
        };
        unsure(ended.map_or_else(|end| end, End::said)).or_else(|| unsure(why)).map_or_else(|| Err(End::stopped(MoveStop::NotCommitted)), Ok)
    }

    /// The account has the key that this device made. Nothing is given up from here on: the key is tried
    /// with the password, and this device joins with it. Whatever keeps it from that, the account has moved.
    pub(super) fn finish(&mut self, turn: &SyncLock, found: &Reading, commit: Commit) -> Ended<MoveResult> {
        let (Some(vault), Some(own)) = (&found.vault, self.sealed().vault_to_come()?) else {
            return Err(SealedSyncError::UnreadableReply.into());
        };
        let VaultState::Ready(key) = &vault.state else {
            return Err(SealedSyncError::UnreadableReply.into());
        };
        if vault.generation != own.generation {
            return Err(SealedSyncError::UnreadableReply.into());
        }
        if commit != Commit::FoundAgain {
            self.tell(true);
        }
        // Joining forgets them
        let left_behind = self.sealed().left_rows()?.len();
        let record = self.record()?.filter(|record| record.purpose == KeyPurpose::Replace && commit != Commit::Confirmed);
        let may_hold_old_copies = record.is_some_and(|record| !self.commit_again(&record.move_id, &own, &key.wrapped_key));
        let join = self.join_moved(turn, found, &own, commit).unwrap_or_else(|end| {
            let error = match end {
                End::Error(error) => error,
                End::Said(_) => SyncStopped::from(StopReason::Failed).into(),
            };
            JoinResult::Stopped {
                stop: stop_for(&error), error: Some(error), sync: None, is_in: self.sealed().is_joined().unwrap_or(false), is_in_now: false,
                has_own_key: self.sealed().vault_to_come().is_ok_and(|vault| vault.is_some()),
            }
        });
        Ok(MoveResult::Done { join, left_behind, may_hold_old_copies })
    }

    fn join_moved(&mut self, turn: &SyncLock, found: &Reading, own: &VaultRef, commit: Commit) -> Ended<JoinResult> {
        let (joiner, chosen) = (self.joiner, self.request.chosen());
        // The key that is stored here is damaged, and the account's is the same
        if self.open_pending()?.is_none() {
            return Ok(in_turn::join(turn, joiner, Some(chosen), &mut |items, left| (self.on_event)(MoveEvent::Joining { items, left })));
        }
        let mut made = self.wrapped.clone().zip(self.envelope.clone())
            .map(|((vault, wrapped_key), envelope)| Wrapping { vault, wrapped_key, envelope });
        let sure = self.sure.clone();
        let key = match self.ask_by(&sure, |account| account.own_key_wrapped_once(found.clone(), chosen, &mut made))? {
            FirstKey::Stored(key) => Some(key).filter(|key| !matches!(key.opened, OpenedWith::Unknown)),
            FirstKey::NeedsPassword(_) => None,
            FirstKey::NotEmpty(_) => return Err(SyncStopped::from(StopReason::Moving).into()),
        };
        let is_opened = key.is_some();
        if let Some(key) = key {
            let joined = in_turn::join_with(turn, joiner, &key, &mut |items, left| (self.on_event)(MoveEvent::Joining { items, left }));
            if !matches!(joined, JoinResult::NeedsPassword { .. }) {
                return Ok(joined);
            }
        }
        let is_in = self.sealed().is_joined()?;
        // It was this vault's, and has been changed since. What the account has can be under the new one
        // already, and only that says so
        if self.envelope.is_some() && !self.is_vaults_password(chosen)? && self.sealed().owed_key(own)?.is_none() {
            return Ok(JoinResult::NeedsPassword { has_own_key: true, is_in });
        }
        // Typed now, for a commit from before, and it opens neither the account's key nor this vault
        if !is_opened && self.envelope.is_none() && commit == Commit::FoundAgain {
            return Ok(JoinResult::WrongPassword { has_own_key: true, is_in });
        }
        // Under a password that isn't this vault's. That stays, and this device remembers that they differ
        Ok(in_turn::join_with_own_key(turn, joiner, &mut |items, left| (self.on_event)(MoveEvent::Joining { items, left })))
    }

    /// The same commit once more, for the server to finish deleting. It knows it by its key.
    fn commit_again(&self, move_id: &str, own: &VaultRef, wrapped_key: &str) -> bool {
        let commit = MoveCommit {
            move_id, key_id: &own.key_id, wrapped_key, key_updated_at: None, items: 0, blobs: 0, read_up_to: "", left_behind: &Absent::default(),
        };
        matches!(self.sure.client.commit_move(&commit), Ok(Committed::Done(generation, _)) if generation == own.generation)
    }
}
