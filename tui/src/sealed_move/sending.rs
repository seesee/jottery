//! Steps 4 to 6.3 of a move: read on in the copy in use, send what is there, and hold the new copy
//! against the record.

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::source::{hash_of, Present as SourceOf, SourceItem, Trouble};
use super::{Ended, Moving, Pages, KEEP_ALIVE};
use crate::repository::sealed_move::{About, LeftReason, MoveRow, RowState, FILE};
use crate::sealed_client::{counted_size, SealedSyncError};
use crate::sealed_items::SealedItem;
use crate::sealed_replies::ItemRef;
use crate::sealed_sync::items_at_most;
use crate::sealed_sync::run::{StopReason, SyncStopped};

/// The server takes 16 MiB, and a slow line has to get it there in time
const REQUEST_BYTES: usize = 4 * 1024 * 1024;
const REQUEST_ITEMS: usize = 1000;
/// An item has at most 1 MiB of them (docs/sync-protocol.md, "Items")
const MAX_ANCESTORS: usize = 47_662;
/// How many items to ask for by their names before they are sent
const ASKED_AT_ONCE: usize = 100;

pub fn file(id: &str) -> ItemRef {
    ItemRef { kind: FILE.to_string(), id: id.to_string() }
}

/// What the new copy holds, by its own list
pub struct Copy {
    pub items: usize,
    pub blobs: usize,
}

/// What became of a page's items
type Settled = HashMap<ItemRef, MoveRow>;

impl Moving<'_, '_, '_> {
    /// Store something of this move. Another one, or none, means that this device has left the account since.
    pub(super) fn store<T>(&self, store: impl FnOnce() -> Result<T>) -> Result<T> {
        self.run.account.store(|| {
            if self.run.sealed().pending_key_id(&self.run.user_id)?.as_deref() != Some(self.pending.keys.key_id()) {
                return Err(SyncStopped::from(StopReason::Left).into());
            }
            store()
        })
    }

    pub(super) fn row(&self, name: &ItemRef) -> Result<Option<MoveRow>> {
        self.run.sealed().move_row(name)
    }

    /// The server takes a move for abandoned that it hears nothing of.
    pub(super) fn keep_alive(&mut self) -> Ended<()> {
        if self.run.pace.now().saturating_sub(self.run.active_at) < KEEP_ALIVE {
            return Ok(());
        }
        if self.run.start_move(false)?.move_id != self.pending.started.move_id {
            return Err(SealedSyncError::MoveLost.into());
        }
        self.run.active_at = self.run.pace.now();
        Ok(())
    }

    /// The pages of the account after a cursor
    pub(super) fn pages(&self, cursor: String) -> Result<Pages> {
        let mut sent = Vec::new();
        if self.source.counts_notes_only() {
            self.run.sealed().each_move_row(|name, state, _| {
                if name.kind == FILE && state == RowState::Taken {
                    sent.push(name.id);
                }
            })?;
        }
        Ok(Pages::from(cursor, &self.source, sent))
    }

    // ------------------------------------------------------------ Reading and sending

    pub(super) fn read_on(&mut self) -> Ended<()> {
        if self.cursor.is_empty() {
            (self.run.progress.read, self.run.progress.of) = (0, None);
        }
        self.keep_alive()?;
        let mut pages = self.pages(self.cursor.clone())?;
        while let Some(page) = pages.next(self.run, &self.source)? {
            self.run.progress.read += page.counted;
            if let Some(remaining) = page.remaining {
                self.run.progress.of = Some(self.run.progress.read + remaining);
            }
            if !page.items.is_empty() || page.next_cursor != self.cursor {
                self.take_page(page.items, Some(&page.next_cursor))?;
            }
            self.cursor = page.next_cursor;
            self.run.tell(false);
            self.keep_alive()?;
        }
        Ok(())
    }

    /// Send what a page has. All of it is named in the record before that, and the record says what became
    /// of each before the cursor goes past it. Without a cursor, these were asked for by their names.
    fn take_page(&mut self, items: Vec<SourceItem>, next_cursor: Option<&str>) -> Ended<()> {
        let mut files: Vec<(String, MoveRow)> = Vec::new();
        let mut before: HashMap<ItemRef, MoveRow> = HashMap::new();
        let mut named_by: HashMap<&str, Vec<&SourceItem>> = HashMap::new();
        for item in &items {
            item.files.iter().for_each(|file| named_by.entry(file).or_default().push(item));
        }
        self.store(|| {
            let sealed = self.run.sealed();
            for item in &items {
                if let Some(row) = sealed.move_row(&item.name)? {
                    before.insert(item.name.clone(), row);
                }
                sealed.name_move_row(&item.name, item.note_id.as_deref())?;
            }
            for (id, by) in &named_by {
                let note_id = by[0].note_id.as_ref().unwrap_or(&by[0].name.id);
                let row = sealed.move_row(&file(id))?.unwrap_or_else(|| MoveRow { note_id: Some(note_id.clone()), ..Default::default() });
                sealed.name_move_row(&file(id), Some(note_id))?;
                files.push((id.to_string(), row));
            }
            Ok(())
        })?;
        files.sort_unstable_by(|(one, _), (other, _)| one.cmp(other));

        let settled = self.send_items(&items, &before)?;
        for (id, row) in files.into_iter().filter(|(_, row)| row.state != RowState::Taken) {
            let title = named_by[id.as_str()].iter().find_map(|item| self.source.name_of_file(item, &id));
            self.settle_file(&id, &row, title)?;
        }
        self.store(|| {
            let sealed = self.run.sealed();
            settled.iter().try_for_each(|(name, row)| sealed.put_move_row(name, row))?;
            next_cursor.map_or(Ok(()), |cursor| sealed.set_move_cursor(cursor))
        })?;
        Ok(())
    }

    fn send_items(&mut self, items: &[SourceItem], before: &HashMap<ItemRef, MoveRow>) -> Ended<Settled> {
        let sources: HashMap<&ItemRef, (usize, &SourceItem)> = items.iter().enumerate().map(|(at, item)| (&item.name, (at, item))).collect();
        let mut settled = Settled::new();
        let (mut group, mut size) = (Vec::new(), 0);
        for (at, item) in items.iter().enumerate() {
            // Of two with one name the last counts
            if sources[&item.name].0 == at {
                match self.source.seal(item) {
                    Ok(sealed) => {
                        size += counted_size(&sealed);
                        group.push(sealed);
                    }
                    Err(refused) => {
                        let row = self.left(item, before.get(&item.name), &refused.trouble)?;
                        settled.insert(item.name.clone(), MoveRow { can_copy: refused.can_copy, ..row });
                    }
                }
            }
            if size < REQUEST_BYTES && group.len() < REQUEST_ITEMS && at + 1 < items.len() {
                continue;
            }
            size = 0;
            for (sealed, reason) in self.send(std::mem::take(&mut group), &mut settled)? {
                let counted = counted_size(&sealed) as u64;
                let name = ItemRef::from(&sealed);
                let reason = if reason == LeftReason::TooLarge { self.send_shortened(sealed, &mut settled)? } else { Some(reason) };
                if let Some(reason) = reason {
                    let row = self.left(sources[&name].1, before.get(&name), &Trouble::of(reason))?;
                    settled.insert(name, MoveRow { size: Some(counted), ..row });
                }
            }
        }
        Ok(settled)
    }

    /// The row of an item that can't be converted
    fn left(&self, item: &SourceItem, before: Option<&MoveRow>, trouble: &Trouble) -> Result<MoveRow> {
        let before = before.cloned().unwrap_or_default();
        Ok(MoveRow {
            state: RowState::Left,
            note_id: item.note_id.clone(),
            gone: item.is_gone,
            reason: Some(trouble.reason),
            field: trouble.field.clone(),
            has_earlier: before.state == RowState::Taken || before.has_earlier,
            entry: Some(item.entry()),
            about: self.source.about(item).sealed(self.run.joiner.key)?,
            copied_to: before.copied_to,
            copied_from: before.copied_from,
            copied_as: before.copied_as,
            ..Default::default()
        })
    }

    /// Send items, in halves where the server refuses several. Gives those that it refuses by themselves.
    fn send(&mut self, items: Vec<SealedItem>, settled: &mut Settled) -> Ended<Vec<(SealedItem, LeftReason)>> {
        let (mut waiting, mut refused) = (vec![items], Vec::new());
        while let Some(mut part) = waiting.pop() {
            if part.is_empty() {
                continue;
            }
            self.keep_alive()?;
            let move_id = self.pending.started.move_id.clone();
            let reason = match self.run.ask(|account| Ok(account.client.put_move_items(&move_id, &part)?)) {
                Ok(()) => {
                    self.take(part, settled);
                    continue;
                }
                Err(end) => match end.answer() {
                    Some(SealedSyncError::TooLarge) => LeftReason::TooLarge,
                    Some(SealedSyncError::BadRequest) => LeftReason::Refused,
                    _ => return Err(end),
                },
            };
            if part.len() == 1 {
                refused.extend(part.pop().map(|item| (item, reason)));
                continue;
            }
            let second = part.split_off(part.len().div_ceil(2));
            waiting.extend([second, part]);
        }
        Ok(refused)
    }

    fn take(&mut self, sent: Vec<SealedItem>, settled: &mut Settled) {
        self.run.active_at = self.run.pace.now();
        for item in sent {
            let row = MoveRow {
                state: RowState::Taken, rev: Some(item.rev.clone()), size: Some(counted_size(&item) as u64), note_id: item.note_id.clone(), gone: item.gone,
                ..Default::default()
            };
            if settled.insert(ItemRef { kind: item.kind, id: item.id }, row).is_none() {
                self.run.progress.sent += 1;
            }
        }
        self.run.tell(false);
    }

    /// Send an item that is too large by itself with as many of its ancestors as the server takes. The
    /// oldest, at the end, are the least loss. No reply says how many that is, so it's found by halves.
    /// Gives why it isn't taken with none of them either.
    fn send_shortened(&mut self, mut item: SealedItem, settled: &mut Settled) -> Ended<Option<LeftReason>> {
        let ancestors = std::mem::take(&mut item.ancestors);
        if ancestors.is_empty() {
            return Ok(Some(LeftReason::TooLarge));
        }
        let mut refusal_with = |count: usize| {
            let shortened = SealedItem { ancestors: ancestors[..count].to_vec(), ..item.clone() };
            Ok::<_, super::End>(self.send(vec![shortened], settled)?.pop().map(|(_, reason)| reason))
        };
        // The rest is only worth the asking if it's taken with none
        if let Some(refusal) = refusal_with(0)? {
            return Ok(Some(refusal));
        }
        let (mut taken, mut refused) = (0, ancestors.len().min(MAX_ANCESTORS + 1));
        while taken + 1 < refused {
            let middle = (taken + refused) / 2;
            match refusal_with(middle)? {
                Some(_) => refused = middle,
                None => taken = middle,
            }
        }
        Ok(None)
    }

    // ------------------------------------------------------------ Files

    /// Fetch a file and send it, and store what became of it at once: it's the longest that anything takes.
    /// One at a time, as they can be large. `title` is what a note calls it.
    fn settle_file(&mut self, id: &str, before: &MoveRow, title: Option<String>) -> Ended<()> {
        let mut row = MoveRow { note_id: before.note_id.clone(), ..self.send_file(id)? };
        if row.state != RowState::Taken {
            // It can arrive later, and not be movable then
            row.about = match &before.about {
                Some(about) => Some(about.clone()),
                None => About { title, date: None }.sealed(self.run.joiner.key)?,
            };
        }
        if row != *before {
            self.store(|| self.run.sealed().put_move_row(&file(id), &row))?;
        }
        Ok(())
    }

    fn send_file(&mut self, id: &str) -> Ended<MoveRow> {
        let left = |trouble: Trouble, stored: Option<&[u8]>| MoveRow {
            state: RowState::Left, reason: Some(trouble.reason), field: trouble.field, entry: stored.map(|stored| hash_of(&[stored])),
            size: stored.map(|stored| stored.len() as u64), ..Default::default()
        };
        self.keep_alive()?;
        let stored = match self.fetch_file(id) {
            Ok(Some(stored)) => stored,
            Ok(None) => return Ok(MoveRow { state: RowState::Absent, ..Default::default() }),
            Err(end) => return match end.answer().and_then(file_trouble) {
                Some(trouble) => Ok(left(trouble, None)),
                None => Err(end),
            },
        };
        let sealed = match self.source.seal_file(id, &stored) {
            Ok(sealed) => sealed,
            Err(trouble) => return Ok(left(trouble, Some(&stored))),
        };
        self.keep_alive()?;
        let (size, move_id) = (sealed.len() as u64, self.pending.started.move_id.clone());
        if let Err(end) = self.run.ask(|account| Ok(account.client.put_move_blob(&move_id, id, sealed.clone())?)) {
            return match end.answer().and_then(file_trouble) {
                Some(trouble) => Ok(left(trouble, Some(&stored))),
                None => Err(end),
            };
        }
        self.run.active_at = self.run.pace.now();
        self.run.progress.files += 1;
        self.run.tell(false);
        Ok(MoveRow { state: RowState::Taken, size: Some(size), ..Default::default() })
    }

    /// A file as the account has it, encrypted
    pub(super) fn fetch_file(&mut self, id: &str) -> Ended<Option<Vec<u8>>> {
        match &self.source.present {
            SourceOf::Ready { vault, .. } => self.run.ask(|account| Ok(account.client.blob(vault, id)?)),
            SourceOf::Old { .. } => self.run.ask(|account| Ok(account.client.old_file(id)?)),
        }
    }

    /// Step 6.2: files that the server didn't have can have arrived. Once in a call also those that couldn't
    /// be moved.
    pub(super) fn ask_for_files(&mut self, is_first: bool) -> Ended<()> {
        for name in self.run.sealed().files_to_ask_for(is_first)? {
            if let Some(row) = self.row(&name)? {
                self.settle_file(&name.id, &row, None)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ What the new copy has

    /// Step 6.3: hold the list of the new copy against the record, and send what isn't there. None if
    /// anything was missing: it has to be looked at again.
    pub(super) fn compare_copy(&mut self) -> Ended<Option<Copy>> {
        let (mut items, mut blobs) = (HashMap::new(), HashSet::new());
        let most = items_at_most(self.run.sealed().count_move_rows()?) as usize;
        // Counted as they are read: the same ones can come again under another place each time
        let (mut after, mut followed, mut read) = (None::<String>, HashSet::new(), 0);
        loop {
            let page = self.run.ask(|account| Ok(account.client.list_move(after.as_deref())?))?;
            let page = page.filter(|page| page.started.move_id == self.pending.started.move_id).ok_or(SealedSyncError::MoveLost)?;
            read += page.items.len() + page.blobs.len();
            items.extend(page.items);
            blobs.extend(page.blobs);
            let Some(next) = page.after else {
                break;
            };
            if !followed.insert(next.clone()) || read > most {
                return Err(SealedSyncError::UnreadableReply.into());
            }
            after = Some(next);
        }
        if items.keys().any(|name| name.kind == FILE) {
            return Err(SealedSyncError::UnreadableReply.into());
        }

        let (mut known, mut missing, mut missing_files, mut unsettled) = (0, Vec::new(), Vec::new(), Vec::new());
        self.run.sealed().each_move_row(|name, state, rev| {
            let is_file = name.kind == FILE;
            let is_there = if is_file { blobs.contains(&name.id) } else { items.get(&name).is_some_and(|listed| Some(listed) == rev.as_ref()) };
            known += usize::from(if is_file { is_there } else { items.contains_key(&name) });
            match state {
                RowState::Taken if !is_there && is_file => missing_files.push(name),
                RowState::Taken if !is_there => missing.push(name),
                // A stop can leave one named with nothing said of what became of it
                RowState::Named if !is_file => unsettled.push(name),
                _ => {}
            }
        })?;
        let copy = Copy { items: items.len(), blobs: blobs.len() };
        // Named before it was sent, all of it. So a part of the record is lost, and what else it had can't be known
        let is_lost = !self.has_read_again && known < copy.items + copy.blobs;
        if !is_lost && missing.is_empty() && missing_files.is_empty() && unsettled.is_empty() {
            // A server that refuses whatever it's sent says nothing of what it was sent
            if self.run.sealed().is_all_refused()? {
                return Err(SealedSyncError::UnreadableReply.into());
            }
            return Ok(Some(copy));
        }

        for name in missing_files {
            let row = self.row(&name)?.unwrap_or_default();
            self.settle_file(&name.id, &MoveRow { state: RowState::Named, ..row }, None)?;
        }
        let can_ask = matches!(self.source.present, SourceOf::Ready { .. });
        // After the last page that is for good
        if self.has_read_again && !can_ask && !unsettled.is_empty() {
            self.mark_absent(&unsettled)?;
            unsettled.clear();
        }
        let to_ask = [missing, unsettled].concat();
        if is_lost || !can_ask && !to_ask.is_empty() {
            self.has_read_again = true;
            self.read_from_the_start()?;
        } else {
            self.send_again(&to_ask)?;
        }
        Ok(None)
    }

    fn mark_absent(&self, names: &[ItemRef]) -> Result<()> {
        self.store(|| names.iter().try_for_each(|name| self.run.sealed().mark_move_row_absent(name)))
    }

    fn read_from_the_start(&mut self) -> Result<()> {
        self.cursor.clear();
        self.store(|| self.run.sealed().set_move_cursor(""))
    }

    /// Ask a sealed account for items by their names, and send them. The server of an old one can't be asked
    /// that, so everything is read again.
    fn send_again(&mut self, names: &[ItemRef]) -> Ended<()> {
        let SourceOf::Ready { vault, .. } = &self.source.present else {
            if !names.is_empty() {
                self.read_from_the_start()?;
            }
            return Ok(());
        };
        let vault = vault.clone();
        for some in names.chunks(ASKED_AT_ONCE) {
            let (mut found, mut absent) = (Vec::new(), Vec::new());
            for name in some {
                match self.run.ask(|account| Ok(account.client.item(&vault, &name.kind, &name.id)?)) {
                    Ok(Some(item)) => found.push(self.source.sealed_item(item)?),
                    Ok(None) => absent.push(name.clone()),
                    // A name that can't be asked for is as good as none
                    Err(end) if end.answer() == Some(SealedSyncError::CannotAsk) => absent.push(name.clone()),
                    Err(end) => return Err(end),
                }
            }
            self.take_page(found, None)?;
            // The server has it no more, so the copy needn't
            self.mark_absent(&absent)?;
        }
        Ok(())
    }

    /// Send what the server says that the vault has and the copy hasn't. This device's record was wrong
    /// then, or nothing names it.
    pub(super) fn send_absent(&mut self, items: &[ItemRef], blobs: &[String]) -> Ended<()> {
        let files: Vec<ItemRef> = blobs.iter().map(|id| file(id)).collect();
        let items: Vec<ItemRef> = items.iter().filter(|name| name.kind != FILE).cloned().collect();
        let mut sought = Vec::new();
        for name in items.iter().chain(&files) {
            if !self.row(name)?.is_some_and(|row| matches!(row.state, RowState::Taken | RowState::Left)) {
                sought.push(name.clone());
            }
        }
        self.sought = sought;
        self.store(|| files.iter().try_for_each(|name| self.run.sealed().name_move_row(name, None)))?;
        for name in files {
            let row = self.row(&name)?.unwrap_or_default();
            self.settle_file(&name.id, &MoveRow { state: RowState::Named, ..row }, None)?;
        }
        self.send_again(&items)
    }

    /// Whether any of what the server said was absent was there, so that the copy has got further.
    pub(super) fn has_found_sought(&mut self) -> Result<bool> {
        let before = self.found.len();
        for name in std::mem::take(&mut self.sought) {
            if self.row(&name)?.is_some_and(|row| matches!(row.state, RowState::Taken | RowState::Left)) {
                self.found.insert(name);
            }
        }
        Ok(self.found.len() > before)
    }
}

/// What only says something of the file itself
fn file_trouble(error: SealedSyncError) -> Option<Trouble> {
    match error {
        SealedSyncError::TooLarge | SealedSyncError::ReplyTooLarge => Some(Trouble::of(LeftReason::TooLarge)),
        SealedSyncError::BadRequest => Some(Trouble::of(LeftReason::Refused)),
        SealedSyncError::CannotAsk => Some(Trouble { reason: LeftReason::BadId, field: Some("id".to_string()) }),
        _ => None,
    }
}
