//! The files of a sealed sync. One never changes, so it goes up once, and before the items that
//! name it. They are read, sealed, sent and stored one at a time, as each can take 100 MB, and
//! none of that with the database held.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;

use super::lock::while_no_note_is_open;
use super::records::is_held_now;
use super::run::{stop_for, Run, StopReason, SyncStopped};
use crate::models::Attachment;
use crate::repository::sealed::ItemKind;
use crate::repository::sealed_work::{NamedBy, Place};
use crate::sealed_client::SealedSyncError;
use crate::sealed_items::SealedItems;
use crate::ui::operations::sync::filename_from_sync;

/// Why a file is held back that a full account has no room for
pub const STORAGE_QUOTA: &str = "storage_quota_exceeded";

/// What is known of files that didn't come, for as long as the program runs
#[derive(Default)]
pub struct FileMemory {
    /// The account it's of
    joining: String,
    /// Files that the server didn't have. They are asked for again once an item that names them
    /// comes again
    absent: HashSet<String>,
    /// Files that couldn't be fetched for now. They come last the next time, so that no file
    /// waits for ever behind them
    failed_last: HashSet<String>,
}

impl FileMemory {
    /// Ask for all of them again.
    pub fn forget(&mut self) {
        *self = Self::default();
    }

    fn of(&mut self, joining: &str) -> &mut Self {
        if self.joining != joining {
            *self = Self { joining: joining.to_string(), ..Default::default() };
        }
        self
    }
}

// ---------------------------------------------------------------- Sending

/// The files that this device has, that the server isn't known to have, and that something names
/// which belongs there.
pub fn files_to_send(run: &Run<'_>) -> Result<Vec<String>> {
    let sealed = run.sealed();
    let mut unsent: BTreeSet<String> = run.read(|| sealed.unsent_files())?.into_iter().collect();
    let mut to_send = Vec::new();
    let mut take = |named: Vec<Attachment>, unsent: &mut BTreeSet<String>| {
        to_send.extend(named.iter().filter_map(|file| unsent.take(&file.id)));
    };
    // Reading all of it is worth it only if there is something to find
    let mut place = Place::start();
    while !unsent.is_empty() {
        let Some(named) = run.read(|| sealed.files_of_sent_notes(&mut place))? else { break };
        take(named, &mut unsent);
    }
    let mut place = Place::start();
    while !unsent.is_empty() {
        let Some(named) = run.read(|| sealed.files_of_sent_versions(&run.vault.key_id, run.vault.generation, &mut place))? else { break };
        take(named, &mut unsent);
    }
    Ok(to_send)
}

enum UploadEnd {
    Sent,
    Refused,
    Lost,
}

/// Send some files, and say how many went. One that the server doesn't take is held back, and
/// one that has no answer waits for the next sync. Neither stops the others, but two in a row
/// without an answer end the files of this sync, as do a server that is busy and an account that
/// is full.
pub fn send_files(run: &mut Run<'_>, ids: &[String]) -> Result<usize> {
    let mut sent = 0;
    let mut was_lost = false;
    for id in ids {
        if run.has_ended_sending {
            break;
        }
        if run.sent_files.contains(id) || run.given_up.contains(&(ItemKind::File, id.clone())) {
            continue;
        }
        if is_held_now(run.read(|| run.sealed().held_back_item(ItemKind::File, id))?.as_ref(), None, run.now()) {
            continue;
        }
        let end = send_file(run, id)?;
        sent += matches!(end, UploadEnd::Sent) as usize;
        let is_lost = matches!(end, UploadEnd::Lost);
        run.has_ended_sending |= is_lost && was_lost;
        was_lost = is_lost;
    }
    Ok(sent)
}

fn send_file(run: &mut Run<'_>, id: &str) -> Result<UploadEnd> {
    run.read(|| Ok(()))?; // Still this vault and account?
    // Not in a transaction, as opening a large file takes a while
    let sealed = match run.files().get(id, run.key) {
        Ok(Some((_, _, _, data))) => SealedItems::new(run.key, &run.keys).seal_file(id, &data),
        Ok(None) => return Ok(UploadEnd::Refused), // Deleted since
        Err(error) if error.downcast_ref::<rusqlite::Error>().is_some() => return Err(error),
        Err(_) => {
            // Its row is damaged, and will be the next time
            run.hold_back(ItemKind::File, id, None, "data")?;
            return Ok(UploadEnd::Refused);
        }
    };
    let sealed = match sealed {
        Ok(sealed) => sealed,
        Err(unsendable) => {
            run.hold_back(ItemKind::File, id, None, unsendable.field)?;
            return Ok(UploadEnd::Refused);
        }
    };
    if let Err(error) = run.client.put_blob(&run.vault, id, sealed) {
        return upload_failed(run, id, error);
    }
    run.sent_files.insert(id.to_string());
    run.store(|run| {
        run.files().mark_pushed(id)?;
        run.sealed().forget_lost_uploads(id)?;
        run.clear_records(ItemKind::File, id)
    })?;
    run.got_through()?;
    run.hold_accused()?;
    Ok(UploadEnd::Sent)
}

/// What is about the account or this device is an error, and ends the sync.
fn upload_failed(run: &mut Run<'_>, id: &str, error: SealedSyncError) -> Result<UploadEnd> {
    use SealedSyncError as E;
    let stop = SyncStopped::from(error);
    match error {
        E::BadRequest => {
            run.got_through()?;
            run.accuse(ItemKind::File, id, None)?;
            Ok(UploadEnd::Refused)
        }
        E::TooLarge => {
            run.got_through()?;
            run.hold_back(ItemKind::File, id, None, "too_large")?;
            Ok(UploadEnd::Refused)
        }
        E::StorageQuotaExceeded => {
            run.got_through()?;
            run.hold_back(ItemKind::File, id, None, STORAGE_QUOTA)?;
            run.has_ended_sending = true;
            run.go_on_without(stop);
            Ok(UploadEnd::Refused)
        }
        // That says nothing about the file
        E::Busy { .. } => {
            run.has_ended_sending = true;
            run.go_on_without(stop);
            Ok(UploadEnd::Refused)
        }
        _ if stop.is_passing() => {
            run.go_on_without(stop);
            run.given_up.insert((ItemKind::File, id.to_string()));
            run.lost_uploads.push((id.to_string(), lost_as(stop.reason)));
            Ok(UploadEnd::Lost)
        }
        _ => Err(error.into()),
    }
}

fn lost_as(reason: StopReason) -> &'static str {
    match reason {
        StopReason::TimedOut => "timed_out",
        StopReason::ServerError => "server_error",
        StopReason::Offline => "offline",
        StopReason::ReplyTooLarge => "reply_too_large",
        _ => "unreadable_reply",
    }
}

/// Send those of the files that the server named as missing which this device has.
pub fn send_named(run: &mut Run<'_>) -> Result<usize> {
    if run.missing.is_empty() {
        return Ok(0);
    }
    let missing = std::mem::take(&mut run.missing);
    let ids: Vec<String> = files_to_send(run)?.into_iter().filter(|id| missing.contains(id)).collect();
    send_files(run, &ids)
}

// ---------------------------------------------------------------- Fetching

/// An item that names files came again, which is how the server says that one has arrived.
pub fn may_have_arrived<'i>(run: &Run<'_>, ids: impl Iterator<Item = &'i str>) {
    let mut refusals = run.link.refused_uploads();
    let absent = &mut refusals.sealed_files.of(&run.joining).absent;
    ids.for_each(|id| {
        absent.remove(id);
    });
}

struct LackingFile {
    file: Attachment,
    note_ids: Vec<String>,
}

fn lacking_files(run: &Run<'_>) -> Result<Vec<LackingFile>> {
    let sealed = run.sealed();
    let held: HashSet<String> = run.read(|| run.files().list_ids())?.into_iter().collect();
    let mut lacking: Vec<LackingFile> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut place = Place::start();
    while let Some(notes) = run.read(|| sealed.files_of_notes(&mut place))? {
        for named in notes {
            // Those of the other side come with encrypted names. A name is only for show
            let theirs = named.theirs.into_iter().map(|file| {
                let filename = filename_from_sync(&run.crypto, &file.filename, run.key).unwrap_or_default();
                Attachment { filename, ..file }
            });
            for file in named.attachments.into_iter().chain(theirs) {
                if held.contains(&file.id) {
                    continue;
                }
                let at = *by_id.entry(file.id.clone()).or_insert_with(|| {
                    lacking.push(LackingFile { file, note_ids: Vec::new() });
                    lacking.len() - 1
                });
                if lacking[at].note_ids.last() != Some(&named.note_id) {
                    lacking[at].note_ids.push(named.note_id.clone());
                }
            }
        }
    }
    Ok(lacking)
}

/// Fetch the files that notes name and this device lacks. What no one has is only told. One
/// that can't be fetched for now doesn't keep the others from coming, but two in a row are taken
/// for the server or the connection. Either is named in the outcome, and the sync goes on.
pub fn fetch_files(run: &mut Run<'_>) -> Result<()> {
    let mut lacking = lacking_files(run)?;
    {
        let mut refusals = run.link.refused_uploads();
        let memory = refusals.sealed_files.of(&run.joining);
        lacking.sort_by_key(|lacking| memory.failed_last.contains(&lacking.file.id));
    }
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut has_just_failed = false;
    for LackingFile { file, note_ids } in lacking {
        let is_absent = run.link.refused_uploads().sealed_files.of(&run.joining).absent.contains(&file.id);
        if !is_absent {
            let name = (ItemKind::File, file.id.clone());
            if run.has_ended_fetching || run.given_up.contains(&name) {
                continue;
            }
            match fetch_file(run, &file, &note_ids) {
                Ok(is_there) => {
                    has_just_failed = false;
                    run.link.refused_uploads().sealed_files.of(&run.joining).failed_last.remove(&file.id);
                    if is_there {
                        continue;
                    }
                }
                Err(error) => {
                    let stop = stop_for(&error);
                    if !stop.is_passing() {
                        return Err(error);
                    }
                    run.go_on_without(stop);
                    run.link.refused_uploads().sealed_files.of(&run.joining).failed_last.insert(file.id.clone());
                    run.given_up.insert(name);
                    run.has_ended_fetching |= has_just_failed || stop.reason == StopReason::Busy;
                    has_just_failed = true;
                    continue;
                }
            }
        }
        for note_id in note_ids {
            missing.entry(note_id).or_default().push(file.id.clone());
        }
    }
    run.outcome.lacking_files = Some(missing);
    Ok(())
}

/// Whether the file is here now, or nobody wants it any more.
fn fetch_file(run: &mut Run<'_>, file: &Attachment, note_ids: &[String]) -> Result<bool> {
    let not_there = |run: &Run<'_>| {
        run.link.refused_uploads().sealed_files.of(&run.joining).absent.insert(file.id.clone());
    };
    let refuse = |run: &mut Run<'_>, reason: &str| {
        not_there(run); // Or it would be fetched again and again
        run.report_unverified(ItemKind::File, &file.id, None, reason)?;
        Ok(false)
    };
    let sealed = match run.client.blob(&run.vault, &file.id) {
        Ok(Some(sealed)) => sealed,
        Ok(None) => {
            not_there(run);
            return Ok(false);
        }
        // Too short to be a file, or more than this client reads
        Err(SealedSyncError::UnreadableReply) => return refuse(run, "unreadable_reply"),
        Err(SealedSyncError::ReplyTooLarge) => return refuse(run, "reply_too_large"),
        // No server can have a file under such a name
        Err(SealedSyncError::CannotAsk) => return refuse(run, "id"),
        Err(error) => return Err(error.into()),
    };
    let Ok(data) = SealedItems::new(run.key, &run.keys).open_file(&file.id, &sealed) else {
        return refuse(run, "sealed");
    };
    drop(sealed);
    let size = data.len() as i64;
    let encrypted = run.files().encrypted(&file.id, &file.filename, &file.mime_type, size, &data, run.key)?;
    drop(data);
    run.store(|run| {
        // The user may have removed it meanwhile. If another note has it now, the next sync sees that
        if !run.sealed().do_name_file(note_ids, &file.id)? {
            return Ok(());
        }
        if !run.files().is_held(&file.id)? {
            run.files().insert(&encrypted)?;
            run.outcome.pulled += 1;
        }
        run.files().mark_pushed(&file.id)?;
        run.clear_records(ItemKind::File, &file.id)
    })?;
    Ok(true)
}

// ---------------------------------------------------------------- Files of notes that are gone

/// Files that nothing names, as long as the vault doesn't change
pub struct Unnamed {
    files: HashSet<String>,
    vault: (i64, u64),
}

impl Unnamed {
    /// Those of `files` that nothing names. That takes reading every note and version, so it's
    /// done once for all of them, outside of any transaction that writes, and holds nobody up.
    pub fn of(run: &Run<'_>, files: impl FnOnce() -> Result<HashSet<String>>) -> Result<Self> {
        let sealed = run.sealed();
        let (mut files, vault) = run.read(|| Ok((files()?, sealed.state_of_vault()?)))?;
        if !files.is_empty() {
            for of in [NamedBy::Notes, NamedBy::Versions] {
                let mut place = Place::start();
                while run.read(|| sealed.drop_named(&mut files, of, &mut place))? {}
            }
        }
        Ok(Self { files, vault })
    }

    /// The same in the transaction that goes by it. None if the vault has changed since, as the
    /// change may name one: they wait for the next sync.
    pub fn still(&self, run: &Run<'_>) -> Result<Option<&HashSet<String>>> {
        Ok((run.sealed().state_of_vault()? == self.vault).then_some(&self.files))
    }
}

/// Remove the files that only what is gone had: notes, states of them, sides of conflicts. While
/// a note is open, in this copy of the program or another, they all stay until the next sync, as a
/// new note for its text would have them.
pub fn remove_freed(run: &mut Run<'_>) -> Result<()> {
    let sealed = run.sealed();
    if run.read(|| sealed.freed_files())?.is_empty() {
        return Ok(());
    }
    let unnamed = Unnamed::of(run, || sealed.freed_files())?;
    let Some(_nobody_reads) = while_no_note_is_open(run.conn) else {
        return Ok(());
    };
    run.store(|run| match unnamed.still(run)? {
        Some(unnamed) if !run.link.gate.has_open_note() => run.sealed().remove_freed_files(unnamed),
        _ => Ok(()),
    })
}
