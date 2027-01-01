//! Sync operations for bidirectional sync with server
//!
//! `docs/sync-protocol.md` is the reference. The server stores ciphertext and isn't
//! trusted: `SyncPullResponse::parse` checks what it sends, and everything here acts on
//! what's left.

use anyhow::{Context, Result};
use base64::{engine::general_purpose, Engine as _};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use rusqlite::Connection;
use rust_i18n::t;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

use crate::{
    crypto::{update_hash_chain, CryptoService, EncryptedData},
    db::Database,
    models::{
        char_prefix, Attachment, Note,
        sync::{
            AttachmentRef, AttachmentWarning, ConflictData, InboxItem, SyncAttachment, SyncDeletion, SyncMetadata,
            SyncNote, SyncNoteVersion, SyncPullRequest, SyncPullResponse, SyncPushRequest,
            SyncPushResponse, SyncSavedSearch,
        },
    },
    repository::{
        atomically, attachment::AttachmentRepository, note::date_to_outlast, sealed::SealedSyncRepository,
        sync::{AccountConnection, SyncRepository}, NoteRepository,
        NoteVersionRepository, SavedSearchRepository, ServersSide, Settled, VersionReason,
    },
};

use super::super::account::{self, LookFirst};
use super::super::app::App;
use super::sealed::{look_and_sync, SyncHeld, Synced, Syncing};
use crate::sealed_account::OnPage;
use crate::sealed_sync::lock::{beside_others, SyncLock};
use crate::sealed_sync::run::StopReason;

/// Changes to ask for per pull request.
const PULL_PAGE_SIZE: i64 = 100;

/// Notes per push. The server holds its write lock for the whole of one.
const PUSH_NOTES_PER_BATCH: usize = 100;

/// Roughly how much note text and blob data goes in one push. The server doesn't say what
/// its limit is, and its default is 5 MB. A single larger note or blob still goes alone.
const PUSH_BYTES_PER_BATCH: usize = 4 * 1024 * 1024;

/// How long the server may take to accept a connection, and to answer a request. Long
/// enough for a push of blobs on a slow line, and short enough to give up on a dead one.
use crate::http::{CappedBody, CONNECT_TIMEOUT, SYNC_BODY_LIMIT};
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// More pages than any real vault needs, so a server that always says there's more
/// can't keep a sync going for ever.
const MAX_PULL_PAGES: usize = 100_000;

/// The longest a server can ask this device to wait.
pub(super) const MAX_RETRY_AFTER_SECONDS: u64 = 3600;

/// A sync that would remove this many notes asks first.
const MASS_DELETION_THRESHOLD: usize = 10;

/// How far back notes that reached the bin from elsewhere count towards that.
const MASS_DELETION_WINDOW_HOURS: i64 = 24;

/// How long a note deleted elsewhere stays restorable in the bin here.
const REMOTE_DELETION_RETENTION_DAYS: i64 = 30;

/// How far ahead of its own clock the server accepts a date.
const SERVER_CLOCK_TOLERANCE_HOURS: i64 = 24;

/// How often the list on screen catches up with a sync that's still running.
const SYNC_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// How many missing files one sync goes looking for, so that files the server has lost
/// don't cost a request each on every sync.
const MAX_BLOB_FETCHES_PER_SYNC: usize = 50;

/// What a sync achieved.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    /// Notes pushed, or changed by the pull
    pub synced: usize,
    /// Notes in conflict with the server, whether refused by a push or found by a pull
    pub rejected: usize,
    /// Notes or attachments from the server that couldn't be read, and were skipped
    pub skipped: usize,
    /// The account is at its storage quota, so local changes are still waiting to go
    pub quota_exceeded: bool,
    /// Notes the server says to delete, waiting for the user to confirm
    pub deletions_held: usize,
    /// Something is still to go up that a sync right after this one takes
    pub has_work_left: bool,
    /// Changes dated too far ahead of the server's clock for it to take. They stay here,
    /// and go once this device's clock is right.
    pub clock_ahead: bool,
    /// Notes over the account's upload limit even without their files. They stay pending.
    pub refused_notes: usize,
    /// Files over the account's upload limit by themselves, by name. Their notes went,
    /// and the files are still owed.
    pub refused_attachments: Vec<String>,
    /// Why the files sent by themselves didn't all arrive, unless they were too large. The
    /// rest of the sync went ahead, but it failed. The files are still owed.
    pub blob_failure: Option<String>,
    /// How many seconds the server wants to be left alone, though the sync got through
    pub(crate) wait: Option<u64>,
    /// The ids of those files
    pub(crate) refused_ids: BTreeSet<String>,
    /// Whether to tell the user about those notes and files, or they've heard lately
    pub(crate) refusals_due: bool,
    /// The latest date on any note the server said nothing about. A server skips what's
    /// dated too far ahead without saying so, and only a pull says what time it is there.
    pub(crate) unanswered_until: Option<DateTime<Utc>>,
    /// Notes with nothing unsent that a first sync sends anyway, and that the server hasn't
    /// accounted for yet
    pub(crate) undelivered: BTreeSet<String>,
    /// What ended a sealed sync although it got through
    pub(crate) stopped: Option<StopReason>,
    /// Notes that the server had and lost, and files that neither side has, by note. Only a sealed
    /// sync knows, and only the first is known just once
    pub(crate) lost_notes: BTreeSet<String>,
    pub(crate) lacking_files: Option<BTreeMap<String, Vec<String>>>,
}

impl SyncOutcome {
    /// What to tell the user about anything over the account's upload limit, if there's
    /// anything they haven't heard lately.
    pub fn too_large_message(&self) -> Option<String> {
        if !self.refusals_due {
            return None;
        }
        let mut messages = Vec::new();
        if !self.refused_attachments.is_empty() {
            messages.push(t!("sync.refused_attachments", names = self.refused_attachments.join(", ")).to_string());
        }
        if self.refused_notes > 0 {
            messages.push(t!("sync.refused_notes", count = self.refused_notes).to_string());
        }
        (!messages.is_empty()).then(|| messages.join(" "))
    }

    pub(super) fn refused_ids(&self) -> &BTreeSet<String> {
        &self.refused_ids
    }

    pub(super) fn set_refusals_due(&mut self, is_due: bool) {
        self.refusals_due = is_due;
    }

    pub(super) fn refuse_file(&mut self, id: String, filename: String) {
        self.refused_ids.insert(id);
        self.refused_attachments.push(filename);
    }
}

/// How long a file refused as too large waits before it's sent again, and how often the
/// user hears of the same refusals. The limit rarely changes, and each try uploads the
/// whole file.
const REFUSAL_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// What the server refused as too large, for as long as the program runs. It holds ids
/// rather than names, because it outlives a lock.
#[derive(Default)]
pub struct Refusals {
    /// Files refused by themselves, and when. They stay owed.
    files: HashMap<String, Instant>,
    /// What a sealed sync knows of files that didn't come
    pub(crate) sealed_files: crate::sealed_sync::files::FileMemory,
    /// What the user last heard about, and when: the files, and how many notes
    told: Option<(Instant, BTreeSet<String>, usize)>,
}

impl Refusals {
    pub(crate) fn hold_back(&mut self, id: &str, now: Instant) {
        self.files.insert(id.to_string(), now);
    }

    pub(crate) fn is_held_back(&self, id: &str, now: Instant) -> bool {
        self.files.get(id).is_some_and(|refused_at| now.saturating_duration_since(*refused_at) < REFUSAL_INTERVAL)
    }

    /// Whether to tell the user what was refused: when it isn't what they last heard, or
    /// that was a while ago. If so, this counts as telling them.
    pub(super) fn due(&mut self, files: &BTreeSet<String>, notes: usize, now: Instant) -> bool {
        if files.is_empty() && notes == 0 {
            return false;
        }
        let known = self.told.as_ref().is_some_and(|(told_at, told_files, told_notes)| {
            told_files == files && *told_notes == notes && now.saturating_duration_since(*told_at) < REFUSAL_INTERVAL
        });
        if !known {
            self.told = Some((now, files.clone(), notes));
        }
        !known
    }

    /// Mention everything again next time, because a lock has cleared the screen. What's
    /// held back stays held back.
    pub(crate) fn forget_told(&mut self) {
        self.told = None;
    }
}

/// Shared by the app and its syncs.
pub type RefusedUploads = Arc<Mutex<Refusals>>;

/// The server turned this device away, and retrying at once won't help.
#[derive(Debug, thiserror::Error)]
pub enum SyncRefused {
    /// The account is deactivated or not approved. The credentials stay, because
    /// reactivating the account brings the key back.
    #[error("{0}")]
    AccountDisabled(String),
    /// Too many requests, or a busy server: wait this long
    #[error("{message}")]
    Wait { seconds: u64, message: String },
    /// Nothing was written. Pushes that only delete still work.
    #[error("{0}")]
    QuotaExceeded(String),
    /// The push is over the account's upload limit. Nothing was written, and a smaller one
    /// may still go.
    #[error("{0}")]
    TooLarge(String),
}

/// A background sync was told to stop, because the vault locked or the account changed.
#[derive(Debug, thiserror::Error)]
#[error("Sync was cancelled")]
pub struct SyncCancelled;

/// How a background sync and the UI thread stay out of each other's way.
///
/// Each has its own database connection, and only the holder of the gate may change the
/// vault. The UI thread holds it for the whole of a key press, so what a handler reads
/// from memory is still true when it writes. A sync holds it to apply a page, and never
/// across a request to the server, so the wait is short.
#[derive(Clone, Default)]
pub struct VaultGate {
    gate: Arc<Gate>,
    /// A sync has changed the vault since the UI last looked
    changed: Arc<AtomicBool>,
    open_note: Arc<Mutex<Option<NoteAsOpened>>>,
}

/// A lock that whoever has it can let go of in the middle of what they do with it.
#[derive(Default)]
struct Gate {
    holder: Mutex<Option<ThreadId>>,
    let_go: Condvar,
    #[cfg(test)]
    is_waited_for: AtomicBool,
}

impl Gate {
    fn holder(&self) -> MutexGuard<'_, Option<ThreadId>> {
        self.holder.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn take(&self) {
        let holder = self.holder();
        #[cfg(test)]
        self.is_waited_for.fetch_or(holder.is_some(), Ordering::SeqCst);
        let mut holder = self.let_go.wait_while(holder, |holder| holder.is_some())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        #[cfg(test)]
        self.is_waited_for.store(false, Ordering::SeqCst);
        *holder = Some(thread::current().id());
    }

    /// Whether this thread had it to let go of
    fn give(&self) -> bool {
        let mut holder = self.holder();
        let is_ours = *holder == Some(thread::current().id());
        if is_ours {
            *holder = None;
            self.let_go.notify_one();
        }
        is_ours
    }
}

/// The gate is held while this is kept, on the thread that took it.
pub struct HeldGate<'a> {
    gate: &'a Gate,
    /// Not to be sent to another thread
    _of_this_thread: PhantomData<*const ()>,
}

impl Drop for HeldGate<'_> {
    fn drop(&mut self) {
        self.gate.give();
    }
}

/// The note the user has open. Its text is in an input buffer, so a pull that replaced the note
/// would be overwritten by the next save.
#[derive(Debug, Clone)]
pub struct NoteAsOpened {
    id: String,
    is_locked: bool,
    is_archived: bool,
}

impl NoteAsOpened {
    /// `shown` is the note as it was when the user opened it.
    pub fn new(id: &str, shown: Option<&Note>) -> Self {
        Self { id: id.to_string(), is_locked: shown.is_some_and(|note| note.locked), is_archived: shown.is_some_and(|note| note.archived) }
    }

    /// Whether a state of it is locked or archived when it wasn't as the user saw it. What they
    /// type isn't for it any more, though they had no way to know. One that was archived when they
    /// opened it takes what they type.
    pub fn is_closed_by(&self, is_locked: bool, is_archived: bool) -> bool {
        (is_locked && !self.is_locked) || (is_archived && !self.is_archived)
    }
}

impl VaultGate {
    /// Wait for the gate. A panic while it was held can't have left anything to protect
    /// but the database, whose transactions look after themselves.
    pub fn hold(&self) -> HeldGate<'_> {
        self.gate.take();
        HeldGate { gate: &self.gate, _of_this_thread: PhantomData }
    }

    /// Whether anybody has come to wait for it since it was taken
    #[cfg(test)]
    pub fn is_waited_for(&self) -> bool {
        self.gate.is_waited_for.load(Ordering::SeqCst)
    }

    /// Take the gate if it's free.
    pub fn try_hold(&self) -> Option<HeldGate<'_>> {
        let mut holder = self.gate.holder();
        if holder.is_some() {
            return None;
        }
        *holder = Some(thread::current().id());
        Some(HeldGate { gate: &self.gate, _of_this_thread: PhantomData })
    }

    /// Let go of the gate, if this thread has it, for as long as `task` takes. What was read before
    /// can be out of date after it.
    pub fn let_go_during<T>(&self, task: impl FnOnce() -> T) -> T {
        let had_it = self.gate.give();
        let done = task();
        if had_it {
            self.gate.take();
        }
        done
    }

    /// Say which note is open. Only call this holding the gate.
    pub fn set_open_note(&self, note: Option<NoteAsOpened>) {
        *self.open_note.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = note;
    }

    /// Whether a state from elsewhere is of the open note, and saving what is typed would quietly
    /// undo it. If the state closes the note, saving puts the text in a new one instead.
    pub(crate) fn would_be_overwritten(&self, note_id: &str, is_locked: bool, is_archived: bool) -> bool {
        self.open_note.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref()
            .is_some_and(|open| open.id == note_id && !open.is_closed_by(is_locked, is_archived))
    }

    /// Whether any note is. Its text may need the files that it had, also if it goes into a new note
    pub(crate) fn has_open_note(&self) -> bool {
        self.open_note.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_some()
    }

    fn mark_changed(&self) {
        self.changed.store(true, Ordering::SeqCst);
    }

    /// Whether a sync has changed the vault since this was last asked.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::SeqCst)
    }
}

/// One sync's link to the UI thread.
#[derive(Clone, Default)]
pub(crate) struct SyncLink {
    pub(crate) gate: VaultGate,
    pub(crate) cancelled: Arc<AtomicBool>,
    refused_uploads: RefusedUploads,
    /// Kept by a sync of version 1 for as long as it runs, but for when it waits for the person
    beside_others: Arc<Mutex<Option<SyncLock>>>,
}

/// The lock that keeps a device from joining is held while this is kept, by the link, which lets
/// go of it in between.
pub(super) struct BesideOthers<'a>(&'a SyncLink);

impl Drop for BesideOthers<'_> {
    fn drop(&mut self) {
        self.0.lock_beside_others().take();
    }
}

impl SyncLink {
    /// For a thread of the app's that isn't a sync of its own. `is_apart`: it takes turns at the vault
    /// with the keys, which whoever runs it at once has already
    pub(crate) fn of(app: &App, is_apart: bool) -> Self {
        let gate = if is_apart { app.sync_gate.clone() } else { VaultGate::default() };
        Self { gate, refused_uploads: app.refused_uploads.clone(), ..Self::default() }
    }

    fn lock_beside_others(&self) -> MutexGuard<'_, Option<SyncLock>> {
        self.beside_others.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keep this device from joining while the answers of version 1 are stored. None if it's
    /// joining, or a sealed sync runs.
    pub(super) fn beside_others(&self, conn: &Connection) -> Option<BesideOthers<'_>> {
        *self.lock_beside_others() = Some(beside_others(conn)?);
        Some(BesideOthers(self))
    }

    /// Wait for the gate. Whoever has it may keep it all day, with a note open in `$EDITOR`, and
    /// nothing of this sync is under way meanwhile, so the device can join. What this sync then has
    /// to store is for the account that was left, which `write_for` sees.
    fn hold_gate(&self, conn: &Connection) -> Result<HeldGate<'_>> {
        if let Some(held) = self.gate.try_hold() {
            return Ok(held);
        }
        let had_lock = self.lock_beside_others().take().is_some();
        let held = self.gate.hold();
        if had_lock {
            let lock = beside_others(conn).ok_or_else(super::sealed::another_is_syncing)?;
            *self.lock_beside_others() = Some(lock);
        }
        Ok(held)
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// The same, which the user's stop doesn't end: for a request of which it has to be known whether
    /// it went through
    pub(crate) fn that_is_not_stopped(&self) -> Self {
        Self { gate: self.gate.clone(), refused_uploads: self.refused_uploads.clone(), ..Default::default() }
    }

    pub(crate) fn refused_uploads(&self) -> MutexGuard<'_, Refusals> {
        self.refused_uploads.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Change the vault, unless this sync has been cancelled.
    ///
    /// Cancelling happens with the gate held, so after it this runs nothing. That's what
    /// lets the UI thread lock the vault, or change the account, without waiting for a
    /// sync that may be stuck on a slow server.
    pub(crate) fn write<T>(&self, change: impl FnOnce() -> Result<T>) -> Result<T> {
        self.write_holding(self.gate.hold(), change)
    }

    fn write_holding<T>(&self, _held: HeldGate<'_>, change: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.is_cancelled() {
            return Err(SyncCancelled.into());
        }

        let result = change();
        self.gate.mark_changed();
        result
    }
}

/// A filename as it goes to the server: encrypted, like everything else in a note.
///
/// This device stores filenames in plaintext, but a version pulled by an older
/// build can hold one that's still encrypted, which goes back as it is.
fn filename_for_sync(crypto: &CryptoService, filename: &str, key: &[u8; 32]) -> Result<String> {
    if serde_json::from_str::<EncryptedData>(filename).is_ok() {
        return Ok(filename.to_string());
    }
    Ok(serde_json::to_string(&crypto.encrypt_text(filename, key)?)?)
}

/// Read a filename from the server.
///
/// Clients encrypt filenames, but older TUI builds pushed them in plaintext, and
/// those stay on the server. Text that isn't ciphertext is taken as one of those.
/// Ciphertext that won't decrypt is an error, not a name.
pub fn filename_from_sync(crypto: &CryptoService, filename: &str, key: &[u8; 32]) -> Result<String> {
    let Ok(encrypted) = serde_json::from_str::<EncryptedData>(filename) else {
        return Ok(filename.to_string());
    };

    let decrypted = crypto.decrypt_text(&encrypted, key)?;

    // Try JSON first (some clients encode it), and fall back to the text itself
    Ok(serde_json::from_str(&decrypted).unwrap_or(decrypted))
}

/// Attachment references for a push.
fn attachment_refs(crypto: &CryptoService, attachments: &[Attachment], key: &[u8; 32]) -> Result<Vec<AttachmentRef>> {
    attachments.iter()
        .map(|attachment| Ok(AttachmentRef {
            id: attachment.id.clone(),
            filename: filename_for_sync(crypto, &attachment.filename, key)?,
            mime_type: attachment.mime_type.clone(),
            size: attachment.size,
            data: attachment.data.clone(),
        }))
        .collect()
}

/// Tags as sent by the server: each one encrypted on its own, holding a JSON string, or
/// all of them in one JSON array. Writers differ, and old rows of both kinds exist on
/// the server, so every reader takes both.
fn decrypt_tags(crypto: &CryptoService, key: &[u8; 32], tags: &[String]) -> Vec<String> {
    tags.iter()
        .filter_map(|tag| read_tags(crypto, key, tag).ok())
        .flatten()
        .collect()
}

/// The same, or an error if one of them can't be read: without it, a note would lose it everywhere.
fn read_all_tags(crypto: &CryptoService, key: &[u8; 32], tags: &[String]) -> Result<Vec<String>> {
    let read: Result<Vec<_>> = tags.iter().map(|entry| read_tags(crypto, key, entry)).collect();
    Ok(read.context("Some of the server's tags can't be read")?.concat())
}

/// The tags in one entry. Blank ones say nothing and are left out.
fn read_tags(crypto: &CryptoService, key: &[u8; 32], entry: &str) -> Result<Vec<String>> {
    let encrypted: EncryptedData = serde_json::from_str(entry)?;
    let json = crypto.decrypt_text(&encrypted, key)?;
    let tags = match serde_json::from_str::<String>(&json) {
        Ok(tag) => vec![tag],
        Err(_) => serde_json::from_str::<Vec<String>>(&json)?,
    };
    Ok(tags.into_iter().filter(|tag| !tag.trim().is_empty()).collect())
}

/// Tags as they go to the server: one ciphertext each, the form notes use.
pub(crate) fn encrypt_tags(crypto: &CryptoService, key: &[u8; 32], tags: &[String]) -> Result<Vec<String>> {
    tags.iter()
        .map(|tag| {
            let tag_json = serde_json::to_string(tag)?;
            let encrypted_tag = crypto.encrypt_text(&tag_json, key)?;
            Ok(serde_json::to_string(&encrypted_tag)?)
        })
        .collect()
}

/// Store what a server answered, if this device still has the account that was asked. It may have
/// left it meanwhile, or joined another, also in another copy of the program: then what was
/// answered is about notes that the account of now hasn't got.
pub(super) fn write_for<T>(
    conn: &Connection,
    link: &SyncLink,
    account: &AccountConnection,
    change: impl FnOnce() -> Result<T>,
) -> Result<T> {
    link.write_holding(link.hold_gate(conn)?, || {
        atomically(conn, || {
            if SyncRepository::new(conn).connection()? != *account {
                return Err(SyncCancelled.into());
            }
            change()
        })
    })
}

/// What a sync run works with. Nothing here belongs to the terminal.
struct Run<'a> {
    conn: &'a Connection,
    crypto: &'a CryptoService,
    key: &'a [u8; 32],
    client: Client,
    endpoint: String,
    api_key: String,
    /// What this sync's answers are about
    account: AccountConnection,
    log: &'a dyn Fn(&str),
    link: &'a SyncLink,
    /// When this sync began, for what was refused before it
    now: Instant,
}

impl Run<'_> {
    /// Store something, all of it or nothing, unless this sync was cancelled or its account left.
    fn write<T>(&self, change: impl FnOnce() -> Result<T>) -> Result<T> {
        write_for(self.conn, self.link, &self.account, change)
    }

    fn note_repo(&self) -> NoteRepository<'_> {
        NoteRepository::new(self.conn)
    }

    fn version_repo(&self) -> NoteVersionRepository<'_> {
        NoteVersionRepository::new(self.conn)
    }

    fn attachment_repo(&self) -> AttachmentRepository<'_> {
        AttachmentRepository::new(self.conn)
    }

    fn sync_repo(&self) -> SyncRepository<'_> {
        SyncRepository::new(self.conn)
    }

    fn saved_search_repo(&self) -> SavedSearchRepository<'_> {
        SavedSearchRepository::new(self.conn)
    }

    /// POST to a device endpoint and return the body, turning a refusal into an error
    /// that says what to do about it.
    fn post<T: Serialize>(&self, path: &str, body: &T) -> Result<String> {
        let send = || {
            self.client
                .post(format!("{}{path}", self.endpoint))
                .header("Authorization", format!("Bearer {}", self.api_key))
                .json(body)
                .send()
                .with_context(|| format!("Failed to reach {path}"))
        };

        // A timed-out request is safe to send again, because a push that fails writes
        // nothing, and one more try usually saves waiting for the next sync
        let mut response = send()?;
        if response.status() == reqwest::StatusCode::REQUEST_TIMEOUT {
            response = send()?;
        }

        let status = response.status();
        if status.is_success() {
            return response.text_capped(SYNC_BODY_LIMIT).context("Failed to read the server's response");
        }

        let retry_after = response.headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let body = response.text_capped(crate::http::ACCOUNT_BODY_LIMIT).unwrap_or_default();
        let wait = retry_after.unwrap_or(60).min(MAX_RETRY_AFTER_SECONDS);

        Err(match status.as_u16() {
            403 => SyncRefused::AccountDisabled(t!("sync.account_deactivated").to_string()).into(),
            429 => SyncRefused::Wait { seconds: wait, message: t!("sync.rate_limited", seconds = wait).to_string() }.into(),
            503 => SyncRefused::Wait { seconds: wait, message: t!("sync.server_busy", seconds = wait).to_string() }.into(),
            413 => SyncRefused::TooLarge(format!("{} {}: {}", path, status, char_prefix(&body, 200))).into(),
            507 => SyncRefused::QuotaExceeded(t!("sync.quota_exceeded").to_string()).into(),
            401 => anyhow::anyhow!("{}", t!("sync.key_refused")),
            // Another device has upgraded the account, or this version is too old for the server
            426 => super::sealed::refused_old_sync(),
            _ => anyhow::anyhow!("{} {}: {}", path, status, char_prefix(&body, 200)),
        })
    }
}

fn read_api_key(crypto: &CryptoService, key: &[u8; 32], metadata: &SyncMetadata) -> Result<String> {
    let encrypted_api_key = metadata.api_key.as_ref()
        .ok_or_else(|| anyhow::anyhow!("No API key configured"))?;
    let api_key_encrypted: EncryptedData = serde_json::from_str(encrypted_api_key)
        .map_err(|e| anyhow::anyhow!("Invalid API key format: {}", e))?;
    crypto.decrypt_text(&api_key_encrypted, key)
}

/// The server this vault is set up for, and this device's key there
pub(crate) fn credentials(conn: &Connection, crypto: &CryptoService, key: &[u8; 32]) -> Result<(String, String)> {
    let metadata = SyncRepository::new(conn).get_metadata()?.unwrap_or_default();
    let api_key = read_api_key(crypto, key, &metadata)?;
    Ok((metadata.sync_endpoint, api_key))
}

/// Connect to the server this vault is set up for.
fn open_run<'a>(
    conn: &'a Connection,
    crypto: &'a CryptoService,
    key: &'a [u8; 32],
    metadata: &SyncMetadata,
    log: &'a dyn Fn(&str),
    link: &'a SyncLink,
    now: Instant,
) -> Result<Run<'a>> {
    let api_key = read_api_key(crypto, key, metadata)?;
    let client = crate::http::client(&metadata.sync_endpoint, CONNECT_TIMEOUT, REQUEST_TIMEOUT)?;
    let account = AccountConnection::of(metadata);

    Ok(Run { conn, crypto, key, client, endpoint: metadata.sync_endpoint.clone(), api_key, account, log, link, now })
}

/// A blob as it goes to the server: encrypted, wrapped in JSON, in base64.
fn blob_for_sync(run: &Run<'_>, id: &str, data: &[u8]) -> Result<SyncAttachment> {
    let encrypted_blob = run.crypto.encrypt_binary(data, run.key)?;
    let payload = serde_json::to_vec(&encrypted_blob)?;
    Ok(SyncAttachment { id: id.to_string(), data: general_purpose::STANDARD.encode(payload) })
}

/// A note as it goes to the server.
fn note_for_sync(run: &Run<'_>, note: &Note) -> Result<SyncNote> {
    let encrypted_content = run.crypto.encrypt_text(&note.content, run.key)?;

    Ok(SyncNote {
        id: note.id.clone(),
        created_at: note.created_at,
        modified_at: note.modified_at.into(),
        content: serde_json::to_string(&encrypted_content)?,
        tags: encrypt_tags(run.crypto, run.key, &note.tags)?,
        attachments: attachment_refs(run.crypto, &note.attachments, run.key)?,
        pinned: note.pinned,
        archived: note.archived,
        archived_at: note.archived_at,
        locked: note.locked,
        locked_at: note.locked_at,
        deleted: note.deleted,
        deleted_at: note.deleted_at,
        version: note.version,
        word_wrap: Some(note.word_wrap),
        show_preview: note.show_preview,
        syntax_language: Some(note.syntax_name()),
        color: note.color.clone(),
        // Hash chain fields for git-like conflict detection
        content_hash: note.content_hash.clone(),
        parent_hash: note.parent_hash.clone(),
        hash_chain: note.hash_chain.clone(),
    })
}

/// A version as it goes to the server.
fn version_for_sync(run: &Run<'_>, version: &crate::repository::NoteVersion) -> Result<SyncNoteVersion> {
    let encrypted_content = run.crypto.encrypt_text(&version.content, run.key)?;

    Ok(SyncNoteVersion {
        version_key: version.version_key.clone(),
        note_id: version.note_id.clone(),
        version: version.version,
        created_at: version.created_at,
        synced_at: version.synced_at,
        content: serde_json::to_string(&encrypted_content)?,
        tags: encrypt_tags(run.crypto, run.key, &version.tags)?,
        attachments: attachment_refs(run.crypto, &version.attachments, run.key)?,
        syntax_language: version.syntax_language.as_ref().map(|s| s.to_string()),
        word_wrap: version.word_wrap,
        show_preview: version.show_preview,
        color: version.color.clone(),
        reason: version.reason.to_string(),
        // This client has never told a server of today what these are, and one it does have
        // is a sealed account's token
        content_hash: None,
        parent_hash: None,
    })
}

/// A note written by an older build has no hash yet. It gets one before it goes, so the
/// server can tell this version from the next.
fn with_hash(run: &Run<'_>, mut note: Note) -> Result<Note> {
    if note.content_hash.is_none() {
        let hash = run.crypto.compute_content_hash(&note, run.key);
        let chain = update_hash_chain(&hash, note.hash_chain.as_deref());
        run.write(|| run.note_repo().set_first_hash(&note.id, &hash, &chain))?;
        note.hash_chain = Some(chain);
        note.content_hash = Some(hash);
    }
    Ok(note)
}

/// One push: a batch of notes, with the versions and blobs the server hasn't got.
#[derive(Default)]
struct PushBatch {
    notes: Vec<Note>,
    request: SyncPushRequest,
    /// Blobs the notes need that go later, in pushes of their own
    deferred: HashSet<String>,
    bytes: usize,
}

impl PushBatch {
    fn is_full(&self) -> bool {
        self.notes.len() >= PUSH_NOTES_PER_BATCH || self.bytes >= PUSH_BYTES_PER_BATCH
    }

    /// Add a note and whatever of it the server still needs. A blob that would take the
    /// push past its size is deferred, and so is every blob if `with_blobs` is false.
    fn add(&mut self, run: &Run<'_>, note: Note, with_blobs: bool) -> Result<()> {
        let note = with_hash(run, note)?;
        let sync_note = note_for_sync(run, &note)?;
        self.bytes += sync_note.content.len();
        self.request.notes.push(sync_note);

        // A server of today knows a version only by its number, and keeps the first it gets
        // under one. A version from a sealed account needn't be named by its number, so it
        // stays here, unsent, until it can go by its own id
        for version in run.version_repo().get_unpushed_versions(&note.id, run.key)? {
            if version.is_named_by_number() {
                self.request.versions.push(version_for_sync(run, &version)?);
            }
        }

        // A missing blob doesn't stop the push: the note syncs without it, the server
        // answers with attachmentWarnings, and any device holding the blob heals the gap
        let attachment_repo = run.attachment_repo();
        for Attachment { id, .. } in &note.attachments {
            if attachment_repo.is_pushed(id)?
                || self.deferred.contains(id)
                || self.request.attachments.iter().any(|blob| blob.id == *id)
            {
                continue;
            }

            // What `list_owed` holds back for a note in the bin doesn't go with it either
            let held_back = run.link.refused_uploads().is_held_back(id, run.now)
                || (note.deleted && attachment_repo.is_owed(id)?);
            if !with_blobs || held_back {
                self.deferred.insert(id.clone());
                continue;
            }

            match attachment_repo.get(id, run.key) {
                Ok(Some((_, _, _, data))) => {
                    let blob = blob_for_sync(run, id, &data)?;
                    if self.bytes + blob.data.len() > PUSH_BYTES_PER_BATCH {
                        self.deferred.insert(id.clone());
                    } else {
                        self.bytes += blob.data.len();
                        self.request.attachments.push(blob);
                    }
                }
                Ok(None) => tracing::warn!("Attachment {id} has no local blob, so the note goes without it"),
                Err(e) => tracing::warn!("Attachment {id} could not be read ({e}), so the note goes without it"),
            }
        }

        self.notes.push(note);
        Ok(())
    }
}

/// What the server said about a refused note, in the form the conflict screen reads.
fn conflict_from_rejection(rejected: crate::models::sync::SyncRejected) -> ConflictData {
    ConflictData {
        note_id: rejected.id,
        server_content: rejected.server_content,
        server_tags: rejected.server_tags,
        server_modified_at: rejected.server_modified_at,
        server_version: rejected.server_version,
        server_attachments: rejected.server_attachments,
        server_pinned: rejected.server_pinned,
        server_archived: rejected.server_archived,
        server_archived_at: rejected.server_archived_at,
        server_locked: rejected.server_locked,
        server_locked_at: rejected.server_locked_at,
        server_syntax_language: rejected.server_syntax_language,
        server_word_wrap: rejected.server_word_wrap,
        server_show_preview: rejected.server_show_preview,
        server_color: rejected.server_color,
        detected_at: Utc::now(),
        server_deleted_at: None,
        server_created_at: None,
        server_in_bin: None,
        server_binned_at: None,
        server_extra: None,
        server_key_id: None,
        server_generation: None,
        // Hash chain fields for git-like conflict detection
        server_content_hash: rejected.server_content_hash,
        server_parent_hash: rejected.server_parent_hash,
        server_hash_chain: rejected.server_hash_chain,
        // Ancestor data for 3-way merge
        ancestor_hash: rejected.ancestor_hash,
        ancestor_content: rejected.ancestor_content,
        ancestor_tags: rejected.ancestor_tags,
    }
}

/// A pulled note in the same form, for a conflict the pull found.
fn conflict_from_pull(local: &Note, remote: &SyncNote) -> ConflictData {
    let ancestor_hash = match (&local.hash_chain, &remote.hash_chain) {
        (Some(local_chain), Some(remote_chain)) => crate::crypto::find_common_ancestor(local_chain, remote_chain),
        _ => None,
    };

    ConflictData {
        note_id: remote.id.clone(),
        server_content: remote.content.clone(),
        server_tags: remote.tags.clone(),
        server_modified_at: *remote.modified_at,
        server_version: remote.version,
        server_attachments: remote.attachments.clone(),
        server_pinned: remote.pinned,
        server_archived: remote.archived,
        server_archived_at: remote.archived_at,
        server_locked: remote.locked,
        server_locked_at: remote.locked_at,
        server_syntax_language: remote.syntax_language.clone(),
        server_word_wrap: remote.word_wrap,
        server_show_preview: remote.show_preview,
        server_color: remote.color.clone(),
        detected_at: Utc::now(),
        server_deleted_at: None,
        server_created_at: None,
        server_in_bin: None,
        server_binned_at: None,
        server_extra: None,
        server_key_id: None,
        server_generation: None,
        server_content_hash: remote.content_hash.clone(),
        server_parent_hash: remote.parent_hash.clone(),
        server_hash_chain: remote.hash_chain.clone(),
        ancestor_hash,
        ancestor_content: None,
        ancestor_tags: None,
    }
}

/// Send one batch and record what the server made of it.
fn push_batch(run: &Run<'_>, batch: &mut PushBatch, deletions: Vec<SyncDeletion>, authoritative: bool, outcome: &mut SyncOutcome) -> Result<()> {
    batch.request.deletions = deletions;
    batch.request.attachments_authoritative = authoritative;

    let body = run.post("/api/v1/sync/push", &batch.request)?;
    let mut response = SyncPushResponse::parse(&body).context("Failed to parse push response")?;

    let attachment_warnings = std::mem::take(&mut response.attachment_warnings);
    run.write(|| record_push(run, batch, response, outcome))?;
    repair_missing_blobs(run, batch, &attachment_warnings)
}

/// Record what the server made of a batch, all of it or none.
fn record_push(run: &Run<'_>, batch: &PushBatch, response: SyncPushResponse, outcome: &mut SyncOutcome) -> Result<()> {
    let note_repo = run.note_repo();
    let version_repo = run.version_repo();
    let attachment_repo = run.attachment_repo();
    let sync_repo = run.sync_repo();

    // Only what this batch sent counts. The server doesn't get to name anything else.
    let pushed: HashMap<&str, &Note> = batch.notes.iter().map(|note| (note.id.as_str(), note)).collect();
    let sent_blobs: HashSet<&str> = batch.request.attachments.iter().map(|blob| blob.id.as_str()).collect();

    let accepted_ids: Vec<String> = response.accepted.iter().map(|note| note.id.clone()).collect();
    let rejected_ids: Vec<String> = response.rejected.iter().map(|note| note.id.clone()).collect();

    for accepted in &response.accepted {
        let Some(note) = pushed.get(accepted.id.as_str()) else {
            continue;
        };
        outcome.synced += 1;
        note_repo.mark_pushed(note, accepted.synced_at)?;

        for attachment in note.attachments.iter().filter(|a| sent_blobs.contains(a.id.as_str())) {
            attachment_repo.mark_pushed(&attachment.id)?;
        }
        for attachment in note.attachments.iter().filter(|a| batch.deferred.contains(&a.id)) {
            attachment_repo.mark_owed(&attachment.id)?;
        }

        // The server drops the versions of a note it didn't accept, so those go again
        let sent_versions: Vec<String> = batch.request.versions.iter()
            .filter(|version| version.note_id == note.id)
            .map(|version| version.version_key.clone())
            .collect();
        version_repo.mark_pushed(&sent_versions)?;

        if let Ok(Some(stored)) = note_repo.get(&accepted.id, run.key) {
            let _ = version_repo.create_version(&stored, accepted.synced_at, VersionReason::Sync, run.key);
        }
    }

    for rejected in response.rejected {
        if !pushed.contains_key(rejected.id.as_str()) {
            continue;
        }
        (run.log)(&format!("Sync conflict for note {}: {}", rejected.id, rejected.reason));
        outcome.rejected += 1;
        let note_id = rejected.id.clone();
        sync_repo.set_conflict(&note_id, &conflict_from_rejection(rejected))?;
    }

    // Deleted for good after this edit. The ids only count for what this batch sent. When
    // it was deleted isn't given, but what was sent wasn't later.
    for note in response.skipped_deleted.iter().filter_map(|id| pushed.get(id.as_str())) {
        if note_repo.has_unsent_change(&note.id)? {
            (run.log)(&format!("Sync - Keeping note {}, deleted elsewhere: it has an unsent change", note.id));
            note_repo.outlast_deletion(&note.id, note.modified_at)?;
        } else {
            (run.log)(&format!("Sync - Note {} was deleted for good, so it stops being sent", note.id));
            note_repo.hold_skipped_note(note)?;
        }
    }

    let answered: HashSet<&str> = accepted_ids.iter().chain(&rejected_ids).chain(&response.skipped_deleted)
        .map(String::as_str)
        .collect();
    outcome.undelivered.retain(|id| !answered.contains(id.as_str()));
    for note in batch.notes.iter().filter(|note| !answered.contains(note.id.as_str())) {
        outcome.unanswered_until = outcome.unanswered_until.max(Some(latest_date(note)));
    }

    // A deletion the server refused stops being sent, or the note would be announced
    // to every device on each push. The note itself comes back through the pull.
    let refused: HashSet<&String> = response.rejected_deletions.iter().collect();
    let (forgotten, delivered): (Vec<String>, Vec<String>) = batch.request.deletions.iter()
        .map(|deletion| deletion.id.clone())
        .partition(|id| refused.contains(id));
    note_repo.forget_deletions(&forgotten)?;
    note_repo.mark_deletions_synced(&delivered)?;
    Ok(())
}

/// The furthest date a note carries, any of which the server checks.
fn latest_date(note: &Note) -> DateTime<Utc> {
    [Some(note.created_at), Some(note.modified_at), note.deleted_at, note.archived_at, note.locked_at]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(note.modified_at)
}

/// Whether a server whose clock says `server_now` will have refused this date.
fn beyond_server_clock(date: DateTime<Utc>, server_now: DateTime<Utc>) -> bool {
    date > server_now + chrono::Duration::hours(SERVER_CLOCK_TOLERANCE_HOURS)
}

/// Owe the server the blobs it says it's missing, so `push_owed_blobs` sends them. Only
/// what this batch sent counts, as in `record_push`.
fn repair_missing_blobs(run: &Run<'_>, batch: &PushBatch, warnings: &[AttachmentWarning]) -> Result<()> {
    let attachment_repo = run.attachment_repo();
    let mut held = Vec::new();

    for warning in warnings {
        let Some(note) = batch.notes.iter().find(|note| note.id == warning.note_id) else {
            continue;
        };
        for Attachment { id, .. } in note.attachments.iter().filter(|a| warning.attachment_ids.contains(&a.id)) {
            if attachment_repo.get_size(id)?.is_some() {
                held.push(id);
            } else {
                tracing::warn!("Neither the server nor this device has attachment {id} (note {})", note.id);
            }
        }
    }

    if held.is_empty() {
        return Ok(());
    }
    run.write(|| held.into_iter().try_for_each(|id| attachment_repo.mark_owed(id)))
}

/// An owed blob, ready to go, and its filename.
fn owed_blob(run: &Run<'_>, id: &str) -> Result<Option<(String, SyncAttachment)>> {
    let Some((filename, _, _, data)) = run.attachment_repo().get(id, run.key)? else {
        return Ok(None);
    };
    Ok(Some((filename, blob_for_sync(run, id, &data)?)))
}

/// Name the owed files that are held back because the server refused them earlier. One
/// that only history holds isn't named, as the user has already taken it off its note.
fn name_held_back_blobs(run: &Run<'_>, outcome: &mut SyncOutcome) -> Result<()> {
    for id in run.attachment_repo().list_owed()? {
        if !run.link.refused_uploads().is_held_back(&id, run.now) || !run.attachment_repo().is_on_a_live_note(&id)? {
            continue;
        }
        if let Ok(Some((filename, _, _, _))) = run.attachment_repo().get(&id, run.key) {
            outcome.refuse_file(id, filename);
        }
    }
    Ok(())
}

/// Send the blobs that didn't fit with their notes, or that the server has lost, in pushes
/// of their own.
///
/// A push refused as too large is tried again at half its size. A blob refused by itself
/// is named in the outcome if a note still has it. It stays owed, in case the limit is
/// raised, but it's held back for a while. A push that fails some other way ends this, and the outcome says why.
fn push_owed_blobs(run: &Run<'_>, outcome: &mut SyncOutcome) -> Result<()> {
    let mut queue: VecDeque<String> = run.attachment_repo().list_owed()?.into();
    queue.retain(|id| !run.link.refused_uploads().is_held_back(id, run.now));

    let mut budget = PUSH_BYTES_PER_BATCH;
    loop {
        let mut request = SyncPushRequest::default();
        let mut filenames = Vec::new();
        let mut bytes = 0;

        while let Some(id) = queue.front() {
            match owed_blob(run, id) {
                Ok(Some((_, blob))) if bytes > 0 && bytes + blob.data.len() > budget => break,
                Ok(Some((filename, blob))) => {
                    bytes += blob.data.len();
                    filenames.push(filename);
                    request.attachments.push(blob);
                }
                // Gone since the queue was read, so there's nothing to send
                Ok(None) => {}
                Err(e) => tracing::warn!("Attachment {id} could not be read ({e}), so it isn't sent"),
            }
            queue.pop_front();
        }

        if request.attachments.is_empty() {
            return Ok(());
        }
        if run.link.is_cancelled() {
            return Err(SyncCancelled.into());
        }

        match run.post("/api/v1/sync/push", &request) {
            Ok(_) => {
                (run.log)(&format!("[Sync] Sent {} attachments by themselves", request.attachments.len()));
                run.write(|| {
                    request.attachments.iter().try_for_each(|blob| run.attachment_repo().mark_pushed(&blob.id))
                })?;
            }
            Err(e) => match e.downcast_ref::<SyncRefused>() {
                Some(SyncRefused::TooLarge(_)) if request.attachments.len() > 1 => {
                    budget = bytes / 2;
                    for blob in request.attachments.into_iter().rev() {
                        queue.push_front(blob.id);
                    }
                }
                Some(SyncRefused::TooLarge(_)) => {
                    for (blob, filename) in request.attachments.into_iter().zip(filenames) {
                        run.link.refused_uploads().hold_back(&blob.id, run.now);
                        if run.attachment_repo().is_on_a_live_note(&blob.id)? {
                            outcome.refuse_file(blob.id, filename);
                        }
                    }
                }
                Some(_) => return Err(e),
                // The rest of the sync can still go ahead, and these are owed at the next one
                None => {
                    tracing::warn!("Could not send attachments by themselves: {e}");
                    outcome.blob_failure = Some(e.to_string());
                    return Ok(());
                }
            },
        }
    }
}

/// Send everything the server hasn't got: changed notes, in batches, and deletions.
///
/// A push may only claim to hold each note's whole attachment list if this device can
/// vouch for it, and the claim covers the whole request, so notes it can't vouch for
/// go in their own pushes.
fn push_changes(run: &Run<'_>, metadata: &mut SyncMetadata, outcome: &mut SyncOutcome) -> Result<()> {
    let note_repo = run.note_repo();

    // The first sync with an account pushes the whole vault. The device may have been linked
    // again or restored from a backup, though, so notes aren't marked for it: a mark says
    // there's a change that outlasts a deletion made elsewhere. A new note has one already.
    let first_sync = metadata.last_sync_at.is_none();
    if first_sync {
        run.write(|| run.saved_search_repo().mark_all_pending())?;
    }

    let mut notes = note_repo.get_pending(run.key)?.notes;
    if first_sync {
        let settled = note_repo.get_settled(run.key)?.notes;
        outcome.undelivered = settled.iter().map(|note| note.id.clone()).collect();
        notes.extend(settled);
    }
    let (vouched, unproven): (Vec<Note>, Vec<Note>) = notes
        .into_iter()
        .partition(|note| note.attachments_complete);

    // Pending deletions (from emptying the bin) go whether or not any note changed,
    // or an emptied bin would wait for the next edit to reach the server.
    let mut deletions: Vec<SyncDeletion> = note_repo.get_pending_deletions()?
        .into_iter()
        .map(|(id, deleted_at)| SyncDeletion {
            id,
            deleted_at: deleted_at.parse().unwrap_or_else(|_| Utc::now()),
        })
        .collect();

    let anything_to_push = !vouched.is_empty() || !unproven.is_empty() || !deletions.is_empty();

    // These go first and on their own, because a push that only deletes still works at
    // the storage quota, and it's how the user makes room.
    if !deletions.is_empty() {
        push_batch(run, &mut PushBatch::default(), std::mem::take(&mut deletions), false, outcome)?;
    }

    // Blobs go last, once the notes that have them are there. Those refused earlier are
    // named even if the notes don't go.
    let sent_notes = push_notes(run, vouched, unproven, outcome);
    let named = name_held_back_blobs(run, outcome);
    match sent_notes.and(named).and_then(|()| push_owed_blobs(run, outcome)) {
        Err(e) if matches!(e.downcast_ref::<SyncRefused>(), Some(SyncRefused::QuotaExceeded(_))) => {
            // The notes stay pending and the blobs owed, and there's still everything to pull
            outcome.quota_exceeded = true;
        }
        result => result?,
    }

    if anything_to_push {
        metadata.last_push_at = Some(Utc::now());
    }
    Ok(())
}

/// Send changed notes in batches, those this device can vouch for apart from the rest.
fn push_notes(run: &Run<'_>, vouched: Vec<Note>, unproven: Vec<Note>, outcome: &mut SyncOutcome) -> Result<()> {
    for (notes, authoritative) in [(vouched, true), (unproven, false)] {
        let mut batch = PushBatch::default();
        for note in notes {
            batch.add(run, note, true)?;
            if batch.is_full() {
                push_or_split(run, std::mem::take(&mut batch), authoritative, outcome)?;
            }
        }
        if !batch.notes.is_empty() {
            push_or_split(run, batch, authoritative, outcome)?;
        }
    }

    Ok(())
}

/// Send a batch of notes. One refused as too large goes again without its blobs, which
/// follow later, and then in halves. A note refused by itself stays pending, and the
/// others still go.
fn push_or_split(run: &Run<'_>, mut batch: PushBatch, authoritative: bool, outcome: &mut SyncOutcome) -> Result<()> {
    match push_batch(run, &mut batch, Vec::new(), authoritative, outcome) {
        Err(e) if matches!(e.downcast_ref::<SyncRefused>(), Some(SyncRefused::TooLarge(_))) => {}
        result => return result,
    }
    if run.link.is_cancelled() {
        return Err(SyncCancelled.into());
    }

    let mut notes = batch.notes;
    let mut halves = Vec::new();
    // Without any blobs in it, the same notes would make the same request
    if batch.request.attachments.is_empty() {
        if let [note] = notes.as_slice() {
            (run.log)(&format!("Sync - Note {} is over the account's upload limit, so it stays here", note.id));
            outcome.refused_notes += 1;
            return Ok(());
        }
        halves.push(notes.split_off(notes.len() / 2));
    }
    halves.push(notes);

    for notes in halves.into_iter().rev() {
        let mut smaller = PushBatch::default();
        for note in notes {
            smaller.add(run, note, false)?;
        }
        push_or_split(run, smaller, authoritative, outcome)?;
    }
    Ok(())
}

/// What applying a page of pulled notes needs.
struct PullPage<'a> {
    run: &'a Run<'a>,
    attachment_data: &'a HashMap<String, Vec<u8>>,
    synced_at: DateTime<Utc>,
    force: bool,
}

/// Read a pulled note's attachment list, storing any blobs that came with it. Returns
/// the list and how many references couldn't be read.
///
/// The list keeps a reference even when no blob came, because the server leaves out
/// blobs this device already has, and a shorter list here would later tell the server
/// the attachment is gone.
fn read_note_attachments(page: &PullPage<'_>, remote_note: &SyncNote) -> Result<(Vec<Attachment>, usize)> {
    let mut note_attachments: Vec<Attachment> = Vec::new();
    let mut unreadable = 0;

    for attachment_ref in &remote_note.attachments {
        let filename = match filename_from_sync(page.run.crypto, &attachment_ref.filename, page.run.key) {
            Ok(filename) => filename,
            Err(e) => {
                (page.run.log)(&format!("Pull - Failed to read filename for {}: {}", attachment_ref.id, e));
                unreadable += 1;
                continue;
            }
        };

        if let Some(decrypted_data) = page.attachment_data.get(&attachment_ref.id) {
            let attachment_repo = page.run.attachment_repo();
            attachment_repo.store(
                &attachment_ref.id,
                &filename,
                &attachment_ref.mime_type,
                attachment_ref.size,
                decrypted_data,
                page.run.key,
            )?;
            attachment_repo.mark_pushed(&attachment_ref.id)?;
        }

        note_attachments.push(Attachment {
            id: attachment_ref.id.clone(),
            filename,
            mime_type: attachment_ref.mime_type.clone(),
            size: attachment_ref.size,
            data: attachment_ref.data.clone(),
            thumbnail_data: None,
        });
    }

    Ok((note_attachments, unreadable))
}

/// What to do with a pulled note this device already has. For a sealed account
/// `crate::pull_rules` says that.
#[derive(Debug, PartialEq, Eq)]
enum LegacyPullAction {
    /// It's the note this device has
    Ignore,
    /// It's older than the local edit, which stays and gets pushed
    KeepLocal,
    /// It's newer, or there's nothing local to protect
    Take,
    /// The two have diverged
    Conflict,
}

/// Whether two notes with the same hash differ anyway. Not every client's hash covers
/// every field: `deleted` is in nobody's, and some don't recompute it for a pin or an
/// attachment. showPreview stays out, because each device keeps its own.
fn differs_despite_equal_hash(local: &Note, remote: &SyncNote) -> bool {
    let local_attachments: HashSet<&str> = local.attachments.iter().map(|a| a.id.as_str()).collect();
    let remote_attachments: HashSet<&str> = remote.attachments.iter().map(|a| a.id.as_str()).collect();

    local.deleted != remote.deleted
        || local.pinned != remote.pinned
        || local.archived != remote.archived
        || local.locked != remote.locked
        || local.color != remote.color
        || local_attachments != remote_attachments
}

/// Decide what a pulled note means, following "Applying a pulled note" in the protocol.
///
/// Any pull can deliver a note this device already has, so this has to be idempotent,
/// and it must never overwrite a local edit that hasn't been pushed.
fn legacy_decide_pull(local: &Note, remote: &SyncNote, force: bool) -> LegacyPullAction {
    let pending = local.needs_sync;

    if let (Some(local_hash), Some(remote_hash)) = (&local.content_hash, &remote.content_hash) {
        if local_hash == remote_hash {
            return if !pending && differs_despite_equal_hash(local, remote) {
                LegacyPullAction::Take
            } else {
                LegacyPullAction::Ignore
            };
        }

        if !pending {
            return LegacyPullAction::Take;
        }

        let local_has_seen_it = local.parent_hash.as_ref() == Some(remote_hash)
            || local.hash_chain.as_ref().is_some_and(|chain| chain.contains(remote_hash));
        if local_has_seen_it {
            return LegacyPullAction::KeepLocal;
        }

        let includes_local_edit = remote.hash_chain.as_ref().is_some_and(|chain| chain.contains(local_hash));
        return if includes_local_edit { LegacyPullAction::Take } else { LegacyPullAction::Conflict };
    }

    // Without hashes on both sides, the times are all there is to go on
    let remote_is_newer = *remote.modified_at > local.modified_at;

    if pending {
        return if remote_is_newer { LegacyPullAction::Conflict } else { LegacyPullAction::KeepLocal };
    }

    let lists_differ = local.attachments.len() != remote.attachments.len();
    let gains_a_hash = local.content_hash.is_none() && remote.content_hash.is_some();

    if force || remote_is_newer || lists_differ || gains_a_hash {
        LegacyPullAction::Take
    } else {
        LegacyPullAction::Ignore
    }
}

/// What applying a note did.
#[derive(Debug, Default, PartialEq, Eq)]
struct Applied {
    changed: bool,
    conflict: bool,
    unreadable_parts: usize,
}

/// Replace a local note with what the server sent.
fn take_remote_note(
    page: &PullPage<'_>,
    mut local_note: Note,
    remote_note: &SyncNote,
    mut attachments: Vec<Attachment>,
    unreadable: usize,
) -> Result<()> {
    let run = page.run;

    // Decrypt first: a note that can't be read, or its tags, leaves this device's copy alone
    let encrypted_content: EncryptedData = serde_json::from_str(&remote_note.content)?;
    let decrypted_content = run.crypto.decrypt_text(&encrypted_content, run.key)?;
    let tags = read_all_tags(run.crypto, run.key, &remote_note.tags)?;

    // A reference that couldn't be read keeps what this device knew about it
    if unreadable > 0 {
        for attachment_ref in &remote_note.attachments {
            if !attachments.iter().any(|a| a.id == attachment_ref.id) {
                if let Some(known) = local_note.attachments.iter().find(|a| a.id == attachment_ref.id) {
                    attachments.push(known.clone());
                }
            }
        }
    }
    let complete = attachments.len() == remote_note.attachments.len();

    // Capture local version BEFORE overwriting with remote. A text that a server has is only
    // kept if its number is free: the web app sends a note many times under one
    // number while it's being written, and those drafts would fill the history.
    let version_repo = run.version_repo();
    if run.note_repo().is_unsent(&local_note.id)? {
        version_repo.create_version(&local_note, page.synced_at, VersionReason::Sync, run.key)?;
    } else if !version_repo.is_number_taken(&local_note)? {
        let _ = version_repo.create_version(&local_note, page.synced_at, VersionReason::Sync, run.key);
    }

    local_note.content = decrypted_content;
    local_note.tags = tags;
    local_note.attachments = attachments;
    local_note.attachments_complete = complete;
    local_note.modified_at = *remote_note.modified_at;
    local_note.synced_at = Some(page.synced_at); // Mark as synced
    local_note.pinned = remote_note.pinned;
    local_note.archived = remote_note.archived;
    local_note.archived_at = remote_note.archived_at;
    local_note.locked = remote_note.locked;
    local_note.locked_at = remote_note.locked_at;
    local_note.deleted = remote_note.deleted;
    local_note.deleted_at = remote_note.deleted_at;
    local_note.version = remote_note.version;
    local_note.word_wrap = remote_note.word_wrap.unwrap_or(true);
    local_note.show_preview = remote_note.show_preview;
    if let Some(lang_str) = &remote_note.syntax_language {
        local_note.set_syntax_name(lang_str);
    }
    local_note.color = remote_note.color.clone();
    local_note.content_hash = remote_note.content_hash.clone();
    local_note.parent_hash = remote_note.parent_hash.clone();
    local_note.hash_chain = remote_note.hash_chain.clone();
    local_note.needs_sync = false;
    local_note.only_binned = false;
    local_note.deleted_elsewhere = false;
    local_note.accepted_token = remote_note.content_hash.clone();

    run.note_repo().store_as_given(&local_note, run.key)?;
    run.note_repo().keep_sent_date(&remote_note.id, &remote_note.modified_at)?;
    if remote_note.deleted {
        run.note_repo().mark_arrived_in_bin(&remote_note.id)?;
    }
    Ok(())
}

/// Add a note this device hasn't seen.
fn create_remote_note(page: &PullPage<'_>, remote_note: &SyncNote, attachments: Vec<Attachment>) -> Result<()> {
    let run = page.run;

    let encrypted_content: EncryptedData = serde_json::from_str(&remote_note.content)?;
    let decrypted_content = run.crypto.decrypt_text(&encrypted_content, run.key)?;

    let mut new_note = Note::new(decrypted_content);
    new_note.id = remote_note.id.clone();
    new_note.created_at = remote_note.created_at;
    new_note.modified_at = *remote_note.modified_at;
    new_note.synced_at = Some(page.synced_at); // Mark as synced
    new_note.tags = decrypt_tags(run.crypto, run.key, &remote_note.tags);
    new_note.attachments_complete = attachments.len() == remote_note.attachments.len();
    new_note.attachments = attachments;
    new_note.pinned = remote_note.pinned;
    new_note.archived = remote_note.archived;
    new_note.archived_at = remote_note.archived_at;
    new_note.locked = remote_note.locked;
    new_note.locked_at = remote_note.locked_at;
    new_note.deleted = remote_note.deleted;
    new_note.deleted_at = remote_note.deleted_at;
    new_note.version = remote_note.version;
    new_note.word_wrap = remote_note.word_wrap.unwrap_or(true);
    new_note.show_preview = remote_note.show_preview;
    if let Some(lang_str) = &remote_note.syntax_language {
        new_note.set_syntax_name(lang_str);
    }
    new_note.color = remote_note.color.clone();
    new_note.content_hash = remote_note.content_hash.clone();
    new_note.parent_hash = remote_note.parent_hash.clone();
    new_note.hash_chain = remote_note.hash_chain.clone();
    new_note.needs_sync = false;
    new_note.accepted_token = remote_note.content_hash.clone();

    run.note_repo().create_as_given(&new_note, run.key)?;
    run.note_repo().keep_sent_date(&remote_note.id, &remote_note.modified_at)?;
    if remote_note.deleted {
        run.note_repo().mark_arrived_in_bin(&remote_note.id)?;
    }
    Ok(())
}

/// Apply one pulled note.
fn apply_remote_note(page: &PullPage<'_>, remote_note: SyncNote) -> Result<Applied> {
    let run = page.run;
    let (attachments, unreadable) = read_note_attachments(page, &remote_note)?;
    if !remote_note.deleted {
        run.note_repo().forget_held_deletion(&remote_note.id)?;
    }
    let mut applied = Applied { unreadable_parts: unreadable, ..Default::default() };

    let Some(local_note) = run.note_repo().get(&remote_note.id, run.key)? else {
        create_remote_note(page, &remote_note, attachments)?;
        applied.changed = true;
        applied.unreadable_parts += remote_note.tags.iter().filter(|entry| read_tags(run.crypto, run.key, entry).is_err()).count();
        return Ok(applied);
    };

    // A note waiting for the user stays as it is, whatever arrives. The pull in the
    // same sync as a refused push lands here too, so it can't replace the local edit.
    // If the server has moved on, the conflict screen should show where it is now.
    let sync_repo = run.sync_repo();
    if let Some(conflict) = sync_repo.get_note_sync(&remote_note.id)?.and_then(|sync| sync.conflict_data) {
        if conflict.server_modified_at < *remote_note.modified_at {
            let mut newer = conflict_from_pull(&local_note, &remote_note);

            // A pull has no ancestor's text to offer, and the one a refused push brought
            // is still a common ancestor, which is what a three-way merge needs
            if newer.ancestor_hash.is_none() || newer.ancestor_hash == conflict.ancestor_hash {
                newer.ancestor_hash = conflict.ancestor_hash;
                newer.ancestor_content = conflict.ancestor_content;
                newer.ancestor_tags = conflict.ancestor_tags;
            }

            sync_repo.set_conflict(&remote_note.id, &newer)?;
        } else if conflict.server_deleted_at.is_some() {
            // The server has the note again, so keeping its side needn't bring it back
            sync_repo.set_conflict(&remote_note.id, &ConflictData { server_deleted_at: None, ..conflict })?;
        }
        return Ok(applied);
    }

    match legacy_decide_pull(&local_note, &remote_note, page.force) {
        LegacyPullAction::Ignore => {
            run.note_repo().keep_sent_date(&remote_note.id, &remote_note.modified_at)?;
            // A full pull that agrees with this device proves its list
            let same_list = !differs_despite_equal_hash(&local_note, &remote_note);
            if same_list && !local_note.attachments_complete && !local_note.needs_sync && unreadable == 0 {
                let mut proven = local_note;
                proven.attachments_complete = true;
                run.note_repo().store_as_given(&proven, run.key)?;
            }
        }
        LegacyPullAction::KeepLocal => {}
        LegacyPullAction::Conflict => {
            sync_repo.set_conflict(&remote_note.id, &conflict_from_pull(&local_note, &remote_note))?;
            applied.conflict = true;
        }
        // It's a conflict the moment the user types, so it's one now
        LegacyPullAction::Take if run.link.gate.would_be_overwritten(&remote_note.id, remote_note.locked, remote_note.archived) => {
            sync_repo.set_conflict(&remote_note.id, &conflict_from_pull(&local_note, &remote_note))?;
            applied.conflict = true;
        }
        LegacyPullAction::Take => {
            take_remote_note(page, local_note, &remote_note, attachments, unreadable)?;
            applied.changed = true;
        }
    }

    Ok(applied)
}

/// Store a version from the server, if it's new here and can be read.
fn apply_remote_version(run: &Run<'_>, server_version: &SyncNoteVersion) -> Result<()> {
    let version_repo = run.version_repo();

    if version_repo.get_version_by_key(&server_version.version_key)?.is_some() {
        return Ok(());
    }

    let encrypted_content: EncryptedData = serde_json::from_str(&server_version.content)
        .context("Version content isn't ciphertext")?;
    let content = run.crypto.decrypt_text(&encrypted_content, run.key)?;

    let attachments = server_version.attachments.iter()
        .filter_map(|att_ref| Some(Attachment {
            id: att_ref.id.clone(),
            filename: filename_from_sync(run.crypto, &att_ref.filename, run.key).ok()?,
            mime_type: att_ref.mime_type.clone(),
            size: att_ref.size,
            data: att_ref.data.clone(),
            thumbnail_data: None,
        }))
        .collect();

    let reason = if server_version.reason == "manual-sync" {
        VersionReason::ManualSync
    } else {
        VersionReason::Sync
    };

    version_repo.insert_version_from_sync(&crate::repository::NoteVersion {
        version_key: server_version.version_key.clone(),
        note_id: server_version.note_id.clone(),
        version: server_version.version,
        created_at: server_version.created_at,
        synced_at: server_version.synced_at,
        content,
        tags: decrypt_tags(run.crypto, run.key, &server_version.tags),
        attachments,
        syntax_language: server_version.syntax_language.as_ref().and_then(|s| s.parse().ok()),
        word_wrap: Some(server_version.word_wrap.unwrap_or(true)),
        show_preview: server_version.show_preview,
        color: server_version.color.clone(),
        reason,
        content_hash: None,
        parent_hash: None,
        extra: Default::default(),
    }, run.key)
}

/// Store the versions whose notes are here, returning the rest.
///
/// A page holds a range of changes, so a version can arrive before its note, whose own
/// change is further on. It waits for that page. If the note never comes, because it
/// couldn't be read, the version is dropped with it when the pull ends.
fn apply_remote_versions(run: &Run<'_>, versions: Vec<SyncNoteVersion>) -> Result<Vec<SyncNoteVersion>> {
    let note_repo = run.note_repo();
    let mut waiting = Vec::new();

    for version in versions {
        if !note_repo.exists(&version.note_id)? {
            waiting.push(version);
            continue;
        }

        if let Err(e) = apply_remote_version(run, &version) {
            (run.log)(&format!("Pull - Skipping version {}: {e}", version.version_key));
        }
    }

    Ok(waiting)
}

/// Queue notes the server says were permanently deleted. An unsent edit wins, whichever
/// came first, so that note stays, and the next push brings it back. Nothing is removed
/// until the whole pull is in: see `settle_remote_deletions`.
fn hold_remote_deletions(run: &Run<'_>, deletions: Vec<SyncDeletion>, server_now: DateTime<Utc>) -> Result<()> {
    let note_repo = run.note_repo();
    let sync_repo = run.sync_repo();

    for deletion in deletions {
        if !note_repo.exists(&deletion.id)? {
            continue;
        }
        if note_repo.has_unsent_change(&deletion.id)? {
            (run.log)(&format!("Pull - Keeping note {}, deleted elsewhere: it has an unsent change", deletion.id));
            // The server lets any edit beat a deletion it doesn't believe, and refuses a
            // note dated after one, so its own time stands in for that
            let unbelievable = beyond_server_clock(deletion.deleted_at, server_now);
            let deleted_at = if unbelievable { server_now } else { deletion.deleted_at };
            note_repo.outlast_deletion(&deletion.id, deleted_at)?;

            // Whichever side of a conflict the user keeps has to come back
            if let Some(mut conflict) = sync_repo.get_note_sync(&deletion.id)?.and_then(|sync| sync.conflict_data) {
                conflict.server_deleted_at = Some(deleted_at);
                sync_repo.set_conflict(&deletion.id, &conflict)?;
            }
            continue;
        }
        note_repo.hold_deletion(&deletion.id)?;
    }

    Ok(())
}

/// Act on the deletions a pull found.
///
/// Nothing authenticates these, so a compromised server could list every note. What it
/// gets is bounded: notes only ever go to the bin, and a pull that would take away a lot
/// waits for the user to say whether that's expected.
fn settle_remote_deletions(run: &Run<'_>, outcome: &mut SyncOutcome) -> Result<()> {
    let settled = settle_held_deletions(&run.note_repo(), Utc::now(), run.key)?;
    outcome.synced += settled.applied;
    outcome.deletions_held = settled.waiting;
    Ok(())
}

/// What became of the deletions that a pull held
#[derive(Default)]
pub(crate) struct SettledDeletions {
    /// Notes that went to the bin
    pub applied: usize,
    /// Notes that the user is asked about
    pub waiting: usize,
}

/// The same for either kind of sync, in the caller's transaction.
pub(crate) fn settle_held_deletions(note_repo: &NoteRepository<'_>, now: DateTime<Utc>, key: &[u8; 32]) -> Result<SettledDeletions> {
    let mut settled = SettledDeletions::default();

    // What's gone lately counts, or a server could stay under the limit on every sync.
    // What's been asked about stays asked, or taking some of it away would free the rest.
    let held = note_repo.count_held_deletions()?;
    let window_start = now - chrono::Duration::hours(MASS_DELETION_WINDOW_HOURS);
    let lately = note_repo.count_arrived_in_bin_since(window_start)?;

    if held > 0 && (note_repo.has_unanswered_deletions()? || held + lately >= MASS_DELETION_THRESHOLD) {
        note_repo.mark_held_deletions_asked()?;
        settled.waiting = held;
    } else {
        settled.applied = note_repo.apply_held_deletions(now)?;
    }

    note_repo.purge_remote_deletions(now - chrono::Duration::days(REMOTE_DELETION_RETENTION_DAYS), key)?;
    Ok(settled)
}

/// Store the saved searches of a pull. A live row has to open with this vault's key, as
/// one that doesn't came from something without it. A deleted row is never shown, and
/// older clients pushed some as plaintext, so a deletion applies whatever the row holds.
fn apply_remote_saved_searches(
    run: &Run<'_>,
    searches: Vec<SyncSavedSearch>,
    synced_at: DateTime<Utc>,
    outcome: &mut SyncOutcome,
) -> Result<()> {
    let repo = run.saved_search_repo();

    for search in searches {
        if !search.deleted && !repo.is_readable(&search, run.key) {
            (run.log)(&format!("Pull - Skipping saved search {}: it won't open", search.id));
            outcome.skipped += 1;
            continue;
        }

        repo.apply_stored(&search, false, Some(synced_at))?;
    }

    Ok(())
}

/// Send the saved searches the server hasn't got. These go after the pull, so a newer
/// copy from another device has already won, and the server's clock is known.
fn push_saved_searches(run: &Run<'_>, server_now: Option<DateTime<Utc>>, outcome: &mut SyncOutcome) -> Result<()> {
    // The server skips these without saying so, and they'd look pushed
    let (ahead, searches): (Vec<_>, Vec<_>) = run.saved_search_repo().pending()?
        .into_iter()
        .partition(|search| server_now.is_some_and(|now| beyond_server_clock(*search.modified_at, now)));
    outcome.clock_ahead |= !ahead.is_empty();

    if searches.is_empty() {
        return Ok(());
    }

    let request = SyncPushRequest { saved_searches: searches, ..Default::default() };

    match run.post("/api/v1/sync/push", &request) {
        Ok(_) => {}
        Err(e) if matches!(e.downcast_ref::<SyncRefused>(), Some(SyncRefused::QuotaExceeded(_))) => {
            outcome.quota_exceeded = true;
            return Ok(());
        }
        Err(e) => return Err(e),
    }

    let now = Utc::now();
    run.write(|| {
        let repo = run.saved_search_repo();
        request.saved_searches.iter().try_for_each(|search| repo.mark_pushed(search, now))
    })
}

/// Decrypt the blobs of a pull. One that fails is left out.
fn read_blobs(run: &Run<'_>, attachments: &[SyncAttachment]) -> HashMap<String, Vec<u8>> {
    attachments.iter()
        .filter_map(|attachment| {
            let decoded = general_purpose::STANDARD.decode(&attachment.data).ok()?;
            let encrypted: EncryptedData = serde_json::from_slice(&decoded).ok()?;
            let data = run.crypto.decrypt_binary(&encrypted, run.key).ok()?;
            Some((attachment.id.clone(), data))
        })
        .collect()
}

/// Fetch the files of attachments this device has only heard of.
///
/// A pull only sends the blobs of the notes in that page, so a page cut off part-way, an
/// older pull or a conflict's server copy can leave a note naming a file that isn't here.
/// Each sync fetches a few. One that can't be fetched stays listed, viewing it says so,
/// and the next sync tries again. Only a device that is joining a sealed account meanwhile ends
/// the sync.
fn fetch_missing_blobs(run: &Run<'_>, limit: usize) -> Result<()> {
    let missing = match run.attachment_repo().list_missing_blobs() {
        Ok(missing) => missing,
        Err(e) => {
            tracing::warn!("Could not list missing attachments: {e}");
            return Ok(());
        }
    };

    for attachment in missing.iter().take(limit) {
        // Nothing else stops this loop, and the key is in memory until the thread ends
        if run.link.is_cancelled() {
            return Ok(());
        }

        match fetch_blob(run, &attachment.id) {
            Ok(Some(data)) => {
                let stored = run.write(|| {
                    let attachment_repo = run.attachment_repo();
                    attachment_repo.store(&attachment.id, &attachment.filename, &attachment.mime_type, attachment.size, &data, run.key)?;
                    attachment_repo.mark_pushed(&attachment.id)
                });
                match stored {
                    Err(e) if e.is::<SyncCancelled>() => return Ok(()),
                    Err(e) if super::sealed::is_another_syncing(&e) => return Err(e),
                    Err(e) => tracing::warn!("Could not store attachment {}: {e}", attachment.id),
                    Ok(()) => {}
                }
            }
            Ok(None) => tracing::warn!("The server has no usable file for attachment {}", attachment.id),
            // A server that isn't answering won't answer the next one either, and each
            // try could take as long as a request is allowed
            Err(e) => {
                tracing::warn!("Could not fetch attachment {}: {e}", attachment.id);
                break;
            }
        }
    }
    Ok(())
}

/// One attachment's file from the server, if it has one that opens.
fn fetch_blob(run: &Run<'_>, id: &str) -> Result<Option<Vec<u8>>> {
    let response = run.client
        .get(format!("{}/api/v1/sync/attachments/{id}", run.endpoint))
        .header("Authorization", format!("Bearer {}", run.api_key))
        .send()?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }

    let blob: SyncAttachment = response.error_for_status()?.json_capped(SYNC_BODY_LIMIT)?;
    if blob.id != id {
        return Ok(None);
    }

    Ok(read_blobs(run, std::slice::from_ref(&blob)).remove(id))
}

/// What a pull found that belongs to the running app, rather than the database.
struct Pulled {
    inbox_items: Vec<InboxItem>,
}

/// Get everything that changed on the server.
///
/// This follows "Moving a client to the cursor" in the protocol. It sends a cursor and
/// looks at every response to see which kind of server answered, because a server can
/// be rolled back, or be a different one. A newer server takes the cursor and sends one
/// range of its changes per page. An older one ignores it and pages by offset.
fn pull_changes(run: &Run<'_>, metadata: &mut SyncMetadata, force: bool, outcome: &mut SyncOutcome) -> Result<Pulled> {
    let stored_cursor = if force { None } else { metadata.pull_cursor.clone() };
    let last_sync_at = if force { None } else { metadata.last_pull_at.or(metadata.last_sync_at) };

    // Timestamp pulls can have skipped changes without anyone noticing, so the first
    // time a server turns out to have cursors, this device starts again from the top.
    let mut full_pull_owed = stored_cursor.is_none() && last_sync_at.is_some();

    let mut request = SyncPullRequest {
        cursor: Some(stored_cursor.unwrap_or_default()),
        last_sync_at,
        // The server ignores these, but older ones require them to be there
        known_note_ids: Vec::new(),
        known_attachment_ids: if force { Vec::new() } else { run.attachment_repo().list_ids()? },
        limit: Some(PULL_PAGE_SIZE),
        offset: Some(0),
    };

    let mut first_page_at = None;
    let mut inbox_items = Vec::new();
    let mut versions_waiting: Vec<SyncNoteVersion> = Vec::new();

    for _ in 0..MAX_PULL_PAGES {
        let body = run.post("/api/v1/sync/pull", &request)?;
        let response = SyncPullResponse::parse(&body).context("Failed to parse pull response")?;
        outcome.skipped += response.dropped;
        first_page_at.get_or_insert(response.synced_at);

        let cursor_mode = response.next_cursor.is_some();
        let page_note_count = response.notes.len() as i64;
        let moved = response.next_cursor != request.cursor;
        let is_last_page = !response.has_more
            || if cursor_mode { !moved } else { page_note_count == 0 };

        let attachment_data = read_blobs(run, &response.attachments);
        let page = PullPage { run, attachment_data: &attachment_data, synced_at: response.synced_at, force };

        let restarting = run.write(|| {
            // A page applies whole or not at all, along with the position it moves to.
            // A note that can't be read costs that note, not the sync. Stopping here
            // would hold the cursor back and block every later change for good.
            for remote_note in response.notes {
                let note_id = remote_note.id.clone();
                outcome.undelivered.remove(&note_id);
                match apply_remote_note(&page, remote_note) {
                    Ok(applied) => {
                        outcome.synced += applied.changed as usize;
                        outcome.rejected += applied.conflict as usize;
                        outcome.skipped += applied.unreadable_parts;
                    }
                    Err(e) => {
                        tracing::warn!("Skipping note {note_id} from the server: {e}");
                        (run.log)(&format!("Pull - Skipping note {note_id}: {e}"));
                        outcome.skipped += 1;
                    }
                }
            }

            // In cursor mode each page has its own share of these. An older server sends
            // them whole with every page, so they're applied once, when every note is in.
            if cursor_mode || is_last_page {
                versions_waiting.extend(response.versions);
                versions_waiting = apply_remote_versions(run, std::mem::take(&mut versions_waiting))?;
                hold_remote_deletions(run, response.deletions, response.synced_at)?;
                apply_remote_saved_searches(run, response.saved_searches, response.synced_at, outcome)?;
            }

            if is_last_page {
                inbox_items = response.inbox_items.unwrap_or_default();
            }

            let restarting = cursor_mode && std::mem::take(&mut full_pull_owed);

            if restarting {
                return Ok(true);
            }

            if cursor_mode {
                // Versions still waiting for their note only exist in memory, so the saved
                // position stays behind them until they've gone in
                if versions_waiting.is_empty() {
                    run.sync_repo().set_pull_cursor(response.next_cursor.as_deref())?;
                }
                metadata.pull_cursor = response.next_cursor.clone();
                request.cursor = response.next_cursor;
            } else {
                metadata.pull_cursor = None;
                request.offset = Some(request.offset.unwrap_or(0) + page_note_count);
            }

            Ok(false)
        })?;

        if restarting {
            request.cursor = Some(String::new());
            request.last_sync_at = None;
            continue;
        }

        if is_last_page {
            break;
        }
    }

    // The server's time at the first page, so whatever changes during a long pull is
    // fetched next time. It's only used if the cursor ever can't be.
    metadata.last_pull_at = first_page_at;

    Ok(Pulled { inbox_items })
}

/// What a finished sync leaves for the running app.
pub struct SyncReport {
    pub outcome: SyncOutcome,
    /// None if that isn't known
    pub inbox_items: Option<Vec<InboxItem>>,
    /// A password change still owes the server a new wrapping of the key
    pub server_key_stale: bool,
    /// What the user needs to hear about the server's copy of the key, if anything
    pub server_key_notice: Option<String>,
}

/// Push and pull everything, working only with the database. Every sync comes through here, and
/// this is the one place that chooses which: a device that has joined a sealed account never runs
/// what is below, nor any other device what `sealed_sync` does.
///
/// An error says what was too large as well, because the outcome that would is lost.
pub(crate) fn sync_vault(
    conn: &Connection,
    crypto: &CryptoService,
    key: &[u8; 32],
    force: bool,
    log: &dyn Fn(&str),
    link: &SyncLink,
    now: Instant,
) -> Result<SyncReport> {
    // Held until this ends, so that the device can't join meanwhile. A sealed sync has its own.
    let lock = link.beside_others(conn);
    if SealedSyncRepository::new(conn).is_joined()? {
        drop(lock);
        return super::sealed::sync_sealed_vault(conn, crypto, key, force, log, link, now);
    }
    let Some(_lock) = lock else {
        return Err(super::sealed::another_is_syncing());
    };

    let metadata = SyncRepository::new(conn).get_metadata()?.unwrap_or_default();
    let run = open_run(conn, crypto, key, &metadata, log, link, now)?;
    if force {
        *link.refused_uploads() = Refusals::default();
    }

    let mut outcome = SyncOutcome::default();
    let result = push_and_pull(&run, metadata, force, &mut outcome);
    {
        // Taken before asking, so that a lock can't come between the two and be undone
        let mut refusals = link.refused_uploads();
        if !link.is_cancelled() {
            outcome.refusals_due = refusals.due(&outcome.refused_ids, outcome.refused_notes, now);
        }
    }

    match result {
        Ok((inbox_items, server_key_stale)) => {
            Ok(SyncReport { outcome, inbox_items: Some(inbox_items), server_key_stale, server_key_notice: None })
        }
        Err(e) => Err(match outcome.too_large_message() {
            // As context, so that callers can still tell which error it is
            Some(too_large) => {
                let message = format!("{e} {too_large}");
                e.context(message)
            }
            None => e,
        }),
    }
}

/// The whole of a sync. Returns the inbox, and whether the server's copy of the key is stale.
fn push_and_pull(
    run: &Run<'_>,
    mut metadata: SyncMetadata,
    force: bool,
    outcome: &mut SyncOutcome,
) -> Result<(Vec<InboxItem>, bool)> {
    push_changes(run, &mut metadata, outcome)?;
    let pulled = pull_changes(run, &mut metadata, force, outcome)?;
    run.write(|| settle_remote_deletions(run, outcome))?;

    // The server's time at the start of the pull
    let server_now = metadata.last_pull_at;
    outcome.clock_ahead = outcome.unanswered_until.zip(server_now)
        .is_some_and(|(date, now)| beyond_server_clock(date, now));

    push_saved_searches(run, server_now, outcome)?;
    fetch_missing_blobs(run, MAX_BLOB_FETCHES_PER_SYNC)?;

    // last_sync_at stays on this device's clock. The pull position in last_pull_at
    // is the server's.
    metadata.last_sync_at = Some(Utc::now());
    run.write(|| {
        // The next sync isn't a first one, and only sends what's marked
        run.note_repo().mark_undelivered_pending(&outcome.undelivered)?;
        run.sync_repo().record_finished_sync(&metadata)
    })?;

    Ok((pulled.inbox_items, metadata.server_key_stale))
}

/// A sync for a background thread to run.
struct SyncJob {
    db_path: std::path::PathBuf,
    password: Zeroizing<String>,
    key: Zeroizing<[u8; 32]>,
    force: bool,
    /// Look at the server's copy of the key once the sync is done
    check_server_key: bool,
    /// Find out first what the account is to this device
    look_first: Option<LookFirst>,
    link: SyncLink,
    debug_log: Option<Arc<Mutex<std::fs::File>>>,
}

impl SyncJob {
    /// Do the work, on a database connection of this thread's own.
    fn run(self, on_page: OnPage<'_>) -> Result<Synced> {
        let db = Database::open_another(&self.db_path, &self.password)?;
        let crypto = CryptoService::new();
        let log = |message: &str| crate::ui::app::write_debug_log(&self.debug_log, message);

        let conn = db.connection();
        let syncing = Syncing { conn, crypto: &crypto, key: &self.key, force: self.force, log: &log, link: &self.link, now: Instant::now() };
        let mut synced = look_and_sync(&syncing, self.look_first.as_ref(), on_page);
        let Some(Ok(report)) = &mut synced.report else { return Ok(synced) };

        if self.check_server_key || report.server_key_stale {
            match super::envelope::check_server_key(db.connection(), &crypto, &self.key, &self.password, &self.link, &log) {
                Ok(notice) => report.server_key_notice = notice,
                Err(e) if e.is::<SyncCancelled>() => return Err(e),
                Err(e) => log(&format!("[Sync] Could not check the server's wrapped key: {e}")),
            }
        }

        Ok(synced)
    }
}

/// What a sync's thread tells
enum SyncNews {
    /// It joins the account, and has stored a page of it: so many items, and so many are left
    Page(usize, u64),
    Ended(Box<Result<Synced>>),
}

/// A sync running on its own thread.
pub struct BackgroundSync {
    receiver: Receiver<SyncNews>,
    cancelled: Arc<AtomicBool>,
    force: bool,
    #[cfg(test)]
    pub(crate) is_server_key_checked: bool,
    #[cfg(test)]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BackgroundSync {
    /// Its thread, for a test that waits for its end.
    #[cfg(test)]
    pub(crate) fn thread(&mut self) -> std::thread::JoinHandle<()> {
        self.thread.take().unwrap()
    }

    /// Wait up to `patience` for it to finish, dropping the result.
    pub fn wait(&self, patience: Duration) {
        while let Ok(SyncNews::Page(..)) = self.receiver.recv_timeout(patience) {}
    }
}

/// Start a sync on its own thread, so a slow server can't hold up the screen.
fn start_background_sync(
    app: &mut App,
    force: bool,
    key: [u8; 32],
    password: Zeroizing<String>,
) -> Result<()> {
    let link = SyncLink {
        gate: app.sync_gate.clone(),
        cancelled: Arc::default(),
        refused_uploads: app.refused_uploads.clone(),
        beside_others: Arc::default(),
    };
    let cancelled = link.cancelled.clone();
    let (sender, receiver) = mpsc::channel();

    let job = SyncJob {
        db_path: app.db_path.clone(),
        password,
        key: Zeroizing::new(key),
        force,
        check_server_key: app.server_key_check_owed,
        look_first: account::look_first(app),
        link,
        debug_log: app.debug_log.clone(),
    };

    let thread = std::thread::Builder::new()
        .name("sync".to_string())
        .spawn(move || {
            let result = job.run(&mut |stored, left| {
                let _ = sender.send(SyncNews::Page(stored, left));
            });
            let _ = sender.send(SyncNews::Ended(Box::new(result)));
        })
        .context("Failed to start the sync thread")?;
    #[cfg(not(test))]
    drop(thread);

    app.sync_job = Some(BackgroundSync {
        receiver,
        cancelled,
        force,
        #[cfg(test)]
        is_server_key_checked: app.server_key_check_owed,
        #[cfg(test)]
        thread: Some(thread),
    });
    Ok(())
}

/// Stop a running sync from touching the vault again, without waiting for it.
///
/// Call this with the gate held, so that it can't be part-way through a page. A request
/// it has in flight may still arrive, which is harmless: sending a push twice is safe.
pub fn cancel_background_sync(app: &mut App) {
    app.sync_requested = None;
    if let Some(job) = app.sync_job.take() {
        job.cancelled.store(true, Ordering::SeqCst);
    }
}

/// Bring what a background sync has done so far onto the screen. A key press works on
/// the list in memory, and holding the gate keeps this true until it's finished with it.
pub fn absorb_sync_changes(app: &mut App) {
    if app.sync_gate.take_changed() {
        reload_current_view(app);
        app.last_sync_absorb = Some(Instant::now());
    }
}

/// Deal with a background sync that's finished. Until then the list is refreshed every
/// now and then: reloading decrypts the vault, and a long sync has plenty of pages.
pub fn poll_background_sync(app: &mut App) {
    let refreshed_lately = app.last_sync_absorb.is_some_and(|at| at.elapsed() < SYNC_REFRESH_INTERVAL);
    if !refreshed_lately {
        absorb_sync_changes(app);
    }

    let (force, result) = loop {
        let Some(job) = app.sync_job.as_ref() else {
            return;
        };
        match job.receiver.try_recv() {
            Ok(SyncNews::Page(stored, left)) => account::see_page(app, stored, left),
            Ok(SyncNews::Ended(result)) => break (job.force, *result),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => break (job.force, Err(anyhow::anyhow!("{}", t!("sync.stopped_unexpectedly")))),
        }
    };

    app.sync_job = None;
    let result = result.and_then(|synced| account::take_synced(app, synced));
    finish_background_sync(app, result, force);
}

/// Show what a background sync did, as a sync on this thread would have.
fn finish_background_sync(app: &mut App, result: Result<SyncReport>, force: bool) {
    match result {
        Ok(report) => {
            if let Some(items) = report.inbox_items {
                app.inbox_items = items;
            }
            app.server_key_check_owed = false;
            report_finished_sync(app, &report.outcome, force, report.server_key_notice);
        }
        Err(e) if e.is::<SyncCancelled>() => {}
        Err(e) => report_failed_sync(app, &e, force),
    }
}

/// Start the sync that's been asked for, if nothing stands in its way.
pub fn start_requested_sync(app: &mut App) {
    if app.sync_job.is_some() || app.is_editing() || account::holds_syncs(app) {
        return;
    }
    if let Some(force) = app.sync_requested.take() {
        run_sync_from_ui(app, force);
    }
}

/// Trigger manual sync
pub fn trigger_sync(app: &mut App) {
    run_sync_from_ui(app, false);
}

/// Force full resync from server
pub fn force_full_sync(app: &mut App) {
    run_sync_from_ui(app, true);
}

/// Sync on the user's behalf and show the result.
fn run_sync_from_ui(app: &mut App, force: bool) {
    // Check if sync is configured
    if !app.settings.sync_enabled {
        app.notify(t!("sync.not_enabled").to_string());
        return;
    }

    if app.settings.sync_endpoint.is_none() {
        app.notify(t!("sync.endpoint_not_configured").to_string());
        return;
    }

    // That is a sync of its own, and what was asked for goes once it's over
    if account::holds_syncs(app) {
        app.sync_requested = Some(force || app.sync_requested.unwrap_or(false));
        if let Some(why) = account::cards::why_held(app) {
            app.notify(why);
        }
        return;
    }

    // One at a time. What this was asked to send goes when the running one finishes.
    if app.sync_job.is_some() {
        app.sync_requested = Some(force || app.sync_requested.unwrap_or(false));
        return;
    }

    app.notify(if force { t!("sync.force_syncing") } else { t!("status.syncing") }.to_string());

    if let (true, Some(key), Some(password)) = (app.sync_in_background, app.key, app.unlock_password.clone()) {
        if let Err(e) = start_background_sync(app, force, key, password) {
            report_failed_sync(app, &e, force);
        }
        return;
    }

    match perform_sync(app, force) {
        Ok(outcome) => report_finished_sync(app, &outcome, force, None),
        Err(e) => report_failed_sync(app, &e, force),
    }
}

/// Show what a finished sync did.
pub(crate) fn report_finished_sync(
    app: &mut App,
    outcome: &SyncOutcome,
    force: bool,
    server_key_notice: Option<String>,
) {
    // Reload notes from database to pick up sync changes
    let reload_failure = super::notes::load_current_view(app).err()
        .map(|e| format!("Sync succeeded but failed to reload notes: {}", e));
    // Refresh conflict cache after sync
    app.refresh_conflict_cache();
    let conflict_count = app.conflict_note_ids.len();

    let result = outcome.synced;
    let unit = if result == 1 { t!("sync.note").to_string() } else { t!("sync.notes").to_string() };
    let summary = if force {
        t!("sync.force_complete", count = result, unit = unit).to_string()
    } else {
        t!("sync.complete", count = result, unit = unit).to_string()
    };

    let status_msg = if conflict_count > 0 {
        let conflict_word = if conflict_count == 1 {
            t!("conflict.count_singular").to_string()
        } else {
            t!("conflict.count_plural").to_string()
        };
        format!("{} ({} {})", summary, conflict_count, conflict_word)
    } else {
        summary
    };
    let failure = outcome.blob_failure.as_ref().map(|error| failure_message(error, force));
    app.notify(failure.clone().unwrap_or(status_msg));
    let server_key_notice = server_key_notice.or_else(|| super::sealed::take_password_notice(app));
    report_problems(app, outcome, server_key_notice, failure, reload_failure);
    if let Some(seconds) = outcome.wait {
        app.sync_paused_until = Some(Instant::now() + Duration::from_secs(seconds));
    }

    // Only once, or a server that always leaves something would be asked without end. After that
    // it waits for the next change or timer
    app.sync_follows_up = outcome.has_work_left && !app.sync_follows_up;
    if app.sync_follows_up {
        app.sync_requested = Some(app.sync_requested.unwrap_or(false));
    }

    // A disabled account gets its stream back when it's turned on again
    if app.sse_gave_up {
        app.start_sse_if_enabled();
    }
}

fn failure_message(error: impl std::fmt::Display, force: bool) -> String {
    let label = if force { "Force sync failed" } else { "Sync failed" };
    format!("{label}: {error}")
}

/// Show why a sync failed, and hold off automatic syncs if the server asked for that.
fn report_failed_sync(app: &mut App, error: &anyhow::Error, force: bool) {
    if super::auth::lock_if_password_changed(app, error) {
        return;
    }
    reload_after_failed_sync(app);
    if let Some(held) = error.downcast_ref::<SyncHeld>() {
        return app.notify(held.to_string());
    }

    match error.downcast_ref::<SyncRefused>() {
        Some(SyncRefused::Wait { seconds, .. }) => {
            app.sync_paused_until = Some(Instant::now() + Duration::from_secs(*seconds));
        }
        Some(SyncRefused::AccountDisabled(_)) => {
            app.sync_paused_until = Some(Instant::now() + ACCOUNT_DISABLED_PAUSE);
        }
        Some(SyncRefused::QuotaExceeded(_) | SyncRefused::TooLarge(_)) | None => {}
    }
    if super::sealed::is_another_syncing(error) {
        app.sync_requested = Some(force || app.sync_requested.unwrap_or(false));
    }

    let message = failure_message(error, force);
    app.error = Some(message.clone());
    app.notify(message);
}

/// How long automatic syncs stop for an account that's been disabled. It can be turned
/// back on, so they don't stop for good, and a manual sync still tries.
const ACCOUNT_DISABLED_PAUSE: Duration = Duration::from_secs(15 * 60);

/// Tell the user about everything the sync had to leave behind, in one message. The status
/// bar is one line, so the notice that's only given once per unlock comes first, then what
/// stops changes from syncing, and what they may well have heard before comes last.
fn report_problems(
    app: &mut App,
    outcome: &SyncOutcome,
    server_key_notice: Option<String>,
    failure: Option<String>,
    reload_failure: Option<String>,
) {
    let mut messages: Vec<String> = server_key_notice.into_iter().chain(failure).collect();
    if outcome.clock_ahead {
        messages.push(t!("sync.clock_ahead").to_string());
    }
    if outcome.quota_exceeded {
        messages.push(t!("sync.quota_exceeded").to_string());
    }
    messages.extend(reload_failure);
    if outcome.skipped > 0 {
        messages.push(t!("sync.skipped_notes", count = outcome.skipped).to_string());
    }
    messages.extend(outcome.too_large_message());

    if !messages.is_empty() {
        app.error = Some(messages.join(" "));
    }
    app.held_deletions = outcome.deletions_held;
}

/// Accept what the server said about a large number of deletions: they go to the bin.
pub fn apply_held_deletions(app: &mut App) -> Result<()> {
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let moved = NoteRepository::new(db.connection()).apply_held_deletions(Utc::now())?;

    app.held_deletions = 0;
    super::notes::load_notes(app)?;
    app.notify(t!("sync.deletions_applied", count = moved).to_string());
    Ok(())
}

/// Refuse a large number of deletions: the notes stay, and go back to the server.
pub fn refuse_held_deletions(app: &mut App) -> Result<()> {
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;
    NoteRepository::new(db.connection()).refuse_held_deletions(key)?;

    app.held_deletions = 0;
    if app.settings.sync_enabled {
        app.trigger_sync();
    }
    Ok(())
}

/// A failed pull rolls back its database changes but not the list in memory.
fn reload_after_failed_sync(app: &mut App) {
    reload_current_view(app);
}

fn reload_current_view(app: &mut App) {
    if let Err(e) = super::notes::load_current_view(app) {
        app.debug_log(&format!("Could not reload notes after a sync: {}", e));
    }
}

/// Perform bidirectional sync with server. If files sent by themselves didn't arrive, the
/// rest still syncs and the outcome's `blob_failure` says so: the caller reports a failure.
/// If force is true, pulls all notes from server regardless of last sync time
pub fn perform_sync(app: &mut App, force: bool) -> Result<SyncOutcome> {
    perform_sync_at(app, force, Instant::now())
}

/// The same, at a given time.
fn perform_sync_at(app: &mut App, force: bool, now: Instant) -> Result<SyncOutcome> {
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;

    let debug_log = app.debug_log.clone();
    let log = move |message: &str| crate::ui::app::write_debug_log(&debug_log, message);

    let link = SyncLink { refused_uploads: app.refused_uploads.clone(), ..Default::default() };
    let look_first = account::look_first(app);
    let syncing = Syncing { conn: db.connection(), crypto: &app.crypto, key, force, log: &log, link: &link, now };
    let synced = look_and_sync(&syncing, look_first.as_ref(), &mut |_, _| {});
    let report = account::take_synced(app, synced)?;
    if let Some(items) = report.inbox_items {
        app.inbox_items = items;
    }

    // Reload notes to ensure UI is up to date
    super::notes::load_notes(app)?;

    // The server is reachable, so a re-wrap a password change couldn't deliver can go now,
    // and the device has a sync behind it, so it can repair the server's copy of the key
    if report.server_key_stale || std::mem::take(&mut app.server_key_check_owed) {
        if let Some(password) = app.unlock_password.clone() {
            if let Err(e) = super::envelope::repair_server_key(app, &password) {
                app.debug_log(&format!("[Sync] Could not update the server's wrapped key: {}", e));
            }
        }
    }

    Ok(report.outcome)
}

/// Fetch every attachment file this vault is missing, returning how many arrived.
pub fn fetch_all_missing_blobs(app: &App) -> Result<usize> {
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;

    let link = SyncLink::default();
    let files = AttachmentRepository::new(db.connection());
    let before = files.list_missing_blobs()?.len();
    let lock = beside_others(db.connection());
    if SealedSyncRepository::new(db.connection()).is_joined()? {
        drop(lock);
        super::sealed::fetch_files(db.connection(), &app.crypto, key, &link)?;
    } else {
        let _lock = lock.ok_or_else(super::sealed::another_is_syncing)?;
        let metadata = SyncRepository::new(db.connection()).get_metadata()?.unwrap_or_default();
        let log = |_: &str| {};
        let run = open_run(db.connection(), &app.crypto, key, &metadata, &log, &link, Instant::now())?;
        fetch_missing_blobs(&run, usize::MAX)?;
    }
    Ok(before.saturating_sub(files.list_missing_blobs()?.len()))
}

/// Open conflict resolution for a note
/// Decrypts and loads both local and server versions for display
pub fn open_conflict_resolution(app: &mut App, note_id: &str) -> Result<()> {
    use crate::ui::state::ViewMode;

    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;

    let note_repo = NoteRepository::new(db.connection());
    let sync_repo = SyncRepository::new(db.connection());

    // Get the local note
    let local_note = note_repo.get(note_id, key)?
        .ok_or_else(|| anyhow::anyhow!("Note not found"))?;

    // Get conflict data from sync metadata
    let conflict_data = sync_repo.get_note_sync(note_id)?
        .and_then(|note_sync| note_sync.conflict_data)
        .ok_or_else(|| anyhow::anyhow!("No conflict data available"))?;

    // Decrypt server content. If it doesn't open, the user can still keep their own
    let server_content = if conflict_data.is_deletion() {
        Some(String::new())
    } else {
        serde_json::from_str(&conflict_data.server_content).ok()
            .and_then(|encrypted| app.crypto.decrypt_text(&encrypted, key).ok())
    };

    // Decrypt server tags
    let server_tags = decrypt_tags(&app.crypto, key, &conflict_data.server_tags);

    // Decrypt ancestor content if available (for 3-way merge)
    let ancestor_content = conflict_data.ancestor_content.as_ref().and_then(|encrypted_ancestor| {
        let encrypted: crate::crypto::EncryptedData = serde_json::from_str(encrypted_ancestor).ok()?;
        app.crypto.decrypt_text(&encrypted, key).ok()
    });

    // Decrypt ancestor tags if available
    let ancestor_tags = conflict_data.ancestor_tags.as_ref()
        .map(|encrypted_tags| decrypt_tags(&app.crypto, key, encrypted_tags))
        .filter(|tags| !tags.is_empty());

    // Store data in app for display
    app.conflict_note_id = Some(note_id.to_string());
    app.conflict_data = Some(conflict_data);
    app.conflict_local_content = local_note.content;
    app.conflict_server_unreadable = server_content.is_none();
    app.conflict_server_content = server_content.unwrap_or_default();
    app.conflict_local_tags = local_note.tags;
    app.conflict_server_tags = server_tags;
    app.conflict_ancestor_content = ancestor_content;
    app.conflict_ancestor_tags = ancestor_tags;
    app.conflict_local_scroll = 0;
    app.conflict_server_scroll = 0;
    app.conflict_focus_server = false;
    app.view_mode = ViewMode::ConflictResolution;

    Ok(())
}

/// Make `note`'s local edit a new version on top of what the server has, so the next
/// push is a fast-forward rather than the same conflict again.
fn build_on_server_version(crypto: &CryptoService, key: &[u8; 32], note: &mut Note, conflict: &ConflictData) {
    let hash = crypto.compute_content_hash(note, key);

    // A chain starts with its note's own hash, but not one from an older client
    let mut server_chain = conflict.server_hash_chain.clone().unwrap_or_default();
    if let Some(server_hash) = &conflict.server_content_hash {
        if server_chain.first() != Some(server_hash) {
            server_chain.insert(0, server_hash.clone());
        }
    }

    note.hash_chain = Some(update_hash_chain(&hash, Some(&server_chain)));
    if conflict.server_content_hash.is_some() {
        note.parent_hash = conflict.server_content_hash.clone();
    }
    note.content_hash = Some(hash);
    note.modified_at = date_to_outlast(conflict.server_deleted_at);
    note.version = note.version.max(conflict.server_version) + 1;
    note.needs_sync = true;
    note.only_binned = false;
    note.accepted_token = conflict.server_content_hash.clone();
}

/// The server's attachment list from a conflict, and whether all of it could be read.
fn server_attachments(crypto: &CryptoService, key: &[u8; 32], conflict: &ConflictData) -> (Vec<Attachment>, bool) {
    let attachments: Vec<Attachment> = conflict.server_attachments.iter()
        .filter_map(|reference| Some(Attachment {
            id: reference.id.clone(),
            filename: filename_from_sync(crypto, &reference.filename, key).ok()?,
            mime_type: reference.mime_type.clone(),
            size: reference.size,
            data: reference.data.clone(),
            thumbnail_data: None,
        }))
        .collect();

    let complete = attachments.len() == conflict.server_attachments.len();
    (attachments, complete)
}

/// The server's side of a conflict, once this device has joined a sealed account, or None
/// if the note was deleted for good there. A part that can't be read is an error: a token on
/// what's left would take the rest away everywhere.
pub(crate) fn servers_side(crypto: &CryptoService, key: &[u8; 32], conflict: &ConflictData) -> Result<Option<ServersSide>> {
    if conflict.is_deletion() {
        return Ok(None);
    }
    let content = crypto.decrypt_text(&serde_json::from_str(&conflict.server_content)?, key)?;
    let tags = read_all_tags(crypto, key, &conflict.server_tags)?;
    let (attachments, complete) = server_attachments(crypto, key, conflict);
    if !complete {
        anyhow::bail!("Some of the server's attachments can't be read");
    }
    let extra = conflict.server_key_id.is_some()
        .then(|| crate::repository::sealed::read_extra(crypto, conflict.server_extra.as_deref(), key))
        .transpose()?;
    Ok(Some(ServersSide { content, tags, attachments, extra }))
}

/// Whatever can be read of it, for a history: a text whose tags or files can't be read is still worth
/// keeping. None without the text.
pub(crate) fn readable_part(crypto: &CryptoService, key: &[u8; 32], conflict: &ConflictData) -> Option<ServersSide> {
    let content = crypto.decrypt_text(&serde_json::from_str(&conflict.server_content).ok()?, key).ok()?;
    let tags = conflict.server_tags.iter().filter_map(|entry| read_tags(crypto, key, entry).ok()).flatten().collect();
    let (attachments, _) = server_attachments(crypto, key, conflict);
    Some(ServersSide { content, tags, attachments, extra: None })
}

/// For a choice that needs the server's text
fn require_readable(app: &App) -> Result<()> {
    anyhow::ensure!(!app.conflict_server_unreadable, "{}", t!("conflict.server_unreadable"));
    Ok(())
}

/// The same as it's on screen, without what can't be read of its tags. A text that can't be read
/// isn't an empty one.
fn shown_servers_side(app: &App, attachments: Vec<Attachment>) -> Result<ServersSide> {
    require_readable(app)?;
    Ok(ServersSide {
        content: app.conflict_server_content.clone(),
        tags: app.conflict_server_tags.clone(),
        attachments,
        extra: None,
    })
}

/// When the server deleted a note in conflict, if it has. A sync can hear of that while
/// the conflict is open on screen.
fn stored_server_deletion(sync_repo: &SyncRepository<'_>, note_id: &str) -> Result<Option<DateTime<Utc>>> {
    Ok(sync_repo.get_note_sync(note_id)?
        .and_then(|sync| sync.conflict_data)
        .and_then(|conflict| conflict.server_deleted_at))
}

/// Resolve conflict by keeping local version
/// Clears conflict status and marks note for sync
pub fn resolve_keep_local(app: &mut App) -> Result<Settled> {
    let note_id = app.conflict_note_id.clone()
        .ok_or_else(|| anyhow::anyhow!("No conflict being resolved"))?;

    let mut conflict_data = app.conflict_data.clone()
        .ok_or_else(|| anyhow::anyhow!("No conflict data available"))?;

    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;

    let note_repo = NoteRepository::new(db.connection());
    let sync_repo = SyncRepository::new(db.connection());

    let settled = atomically(db.connection(), || {
        if note_repo.is_joined()? {
            return note_repo.settle_conflict(&note_id, &conflict_data, key, |note, conflict| {
                // The server keeps no version of what it has, so once this side replaces it there,
                // nobody has the other. One that can't be read couldn't be read in the history either
                match servers_side(&app.crypto, key, &conflict) {
                    Ok(Some(side)) => {
                        let theirs = state_of_servers_side(&conflict, side);
                        NoteVersionRepository::new(db.connection()).keep_state(&theirs, Utc::now(), key)?;
                    }
                    Ok(None) => {} // A deletion says nothing
                    Err(e) => tracing::warn!("The other side of the conflict of note {note_id} can't be read: {e}"),
                }
                note_repo.settle_for_mine(note, &conflict, key)
            });
        }
        conflict_data.server_deleted_at = stored_server_deletion(&sync_repo, &note_id)?;
        if let Some(mut note) = note_repo.get(&note_id, key)? {
            if !conflict_data.is_deletion() {
                // As above, with what was shown
                let (attachments, _) = server_attachments(&app.crypto, key, &conflict_data);
                match shown_servers_side(app, attachments) {
                    Ok(side) => {
                        let theirs = state_of_servers_side(&conflict_data, side);
                        NoteVersionRepository::new(db.connection()).keep_servers_side(&theirs, &note, Utc::now(), key)?;
                    }
                    Err(e) => tracing::warn!("Settling the conflict of note {note_id}: {e}"),
                }
            }
            build_on_server_version(&app.crypto, key, &mut note, &conflict_data);
            note_repo.store_as_given(&note, key)?;
        }
        sync_repo.clear_conflict(&note_id)?;
        Ok(Settled::Done(()))
    })?;

    leave_conflict(app, &note_id, &settled)?;
    Ok(settled)
}

/// Resolve conflict by keeping server version
/// Replaces local content with server version and clears conflict
pub fn resolve_keep_server(app: &mut App) -> Result<Settled> {
    require_readable(app)?;
    let note_id = app.conflict_note_id.clone()
        .ok_or_else(|| anyhow::anyhow!("No conflict being resolved"))?;

    let mut conflict_data = app.conflict_data.clone()
        .ok_or_else(|| anyhow::anyhow!("No conflict data available"))?;

    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;

    let note_repo = NoteRepository::new(db.connection());
    let sync_repo = SyncRepository::new(db.connection());
    let version_repo = NoteVersionRepository::new(db.connection());

    let settled = atomically(db.connection(), || {
        if note_repo.is_joined()? {
            return note_repo.settle_conflict(&note_id, &conflict_data, key, |local_note, conflict| {
                version_repo.create_version(&local_note, Utc::now(), VersionReason::Sync, key)?;
                match servers_side(&app.crypto, key, &conflict)? {
                    Some(side) => note_repo.settle_for_servers_side(&local_note, side, &conflict, key),
                    None => note_repo.settle_for_deletion(local_note, &conflict, key),
                }
            });
        }
        if conflict_data.is_deletion() {
            // From an account this device has left. It has no text, so the one here goes into
            // history, and into the bin for its 30 days from now
            if let Some(local_note) = note_repo.get(&note_id, key)? {
                version_repo.create_version(&local_note, Utc::now(), VersionReason::Sync, key)?;
                note_repo.delete(&note_id, key)?;
                note_repo.start_days_in_bin(&note_id)?;
            }
            sync_repo.clear_conflict(&note_id)?;
            return Ok(Settled::Done(()));
        }
        conflict_data.server_deleted_at = stored_server_deletion(&sync_repo, &note_id)?;
        let (attachments, complete) = server_attachments(&app.crypto, key, &conflict_data);

        // Get the local note to save a version before overwriting
        if let Some(local_note) = note_repo.get(&note_id, key)? {
            // Create version snapshot of local before overwriting, or leave it as it is
            version_repo.create_version(&local_note, Utc::now(), VersionReason::Sync, key)?;

            // Create updated note with server content (already decrypted in conflict_server_content)
            let mut updated_note = local_note.clone();
            let side = shown_servers_side(app, attachments)?;
            updated_note.content = side.content;
            updated_note.tags = side.tags;
            updated_note.attachments = side.attachments;
            updated_note.attachments_complete = complete;
            // The server may have deleted the note since. The user chose to keep it, so it goes
            // up again, dated to come back. Not from the bin, though: another device's bin
            // needn't have it back.
            let gone_from_server = conflict_data.server_deleted_at.is_some() && !local_note.deleted;
            updated_note.modified_at = if gone_from_server {
                date_to_outlast(conflict_data.server_deleted_at)
            } else {
                conflict_data.server_modified_at
            };
            updated_note.synced_at = Some(Utc::now());
            updated_note.version = conflict_data.server_version;
            updated_note.pinned = conflict_data.server_pinned;
            updated_note.archived = conflict_data.server_archived;
            updated_note.archived_at = conflict_data.server_archived_at;
            updated_note.locked = conflict_data.server_locked;
            updated_note.locked_at = conflict_data.server_locked_at;
            if let Some(ref lang) = conflict_data.server_syntax_language {
                updated_note.set_syntax_name(lang);
            }
            if let Some(wrap) = conflict_data.server_word_wrap {
                updated_note.word_wrap = wrap;
            }
            updated_note.show_preview = conflict_data.server_show_preview;
            updated_note.color = conflict_data.server_color.clone();
            // It's the server's note now, history and all, so there's nothing else to push
            updated_note.content_hash = conflict_data.server_content_hash.clone();
            updated_note.parent_hash = conflict_data.server_parent_hash.clone();
            updated_note.hash_chain = conflict_data.server_hash_chain.clone();
            updated_note.needs_sync = gone_from_server;
            updated_note.only_binned = false;
            updated_note.accepted_token = conflict_data.server_content_hash.clone();
            updated_note.deleted_elsewhere = conflict_data.server_deleted_at.is_some() && local_note.deleted;

            note_repo.store_as_given(&updated_note, key)?;
        }

        // Clear conflict status
        sync_repo.clear_conflict(&note_id)?;
        Ok(Settled::Done(()))
    })?;

    leave_conflict(app, &note_id, &settled)?;
    Ok(settled)
}

/// Resolve conflict by keeping both versions.
///
/// The server's version becomes a new note and the local edit stays where it is, on top
/// of what the server has. Both are pending, so both reach every device. The outcome has the
/// new note's id, or None if there's nothing to copy because the server deleted the note.
pub fn resolve_keep_both(app: &mut App) -> Result<Settled<Option<String>>> {
    require_readable(app)?;
    let note_id = app.conflict_note_id.clone()
        .ok_or_else(|| anyhow::anyhow!("No conflict being resolved"))?;

    let mut conflict_data = app.conflict_data.clone()
        .ok_or_else(|| anyhow::anyhow!("No conflict data available"))?;

    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not available"))?;
    let key = app.key.as_ref().ok_or_else(|| anyhow::anyhow!("Encryption key not available"))?;

    let note_repo = NoteRepository::new(db.connection());
    let sync_repo = SyncRepository::new(db.connection());

    let settled = atomically(db.connection(), || {
        if note_repo.is_joined()? {
            return note_repo.settle_conflict(&note_id, &conflict_data, key, |local_note, conflict| {
                let copy = servers_side(&app.crypto, key, &conflict)?
                    .map(|side| copy_of_servers_side(&conflict, side));
                if let Some(copy) = &copy {
                    note_repo.create(copy, key)?;
                }
                note_repo.settle_for_mine(local_note, &conflict, key)?;
                Ok(copy.map(|copy| copy.id))
            });
        }
        conflict_data.server_deleted_at = stored_server_deletion(&sync_repo, &note_id)?;

        // Create a new note from the server version, if there is one: an account this device
        // has left can have found a deletion
        let mut copy_id = None;
        if !conflict_data.is_deletion() {
            let (attachments, complete) = server_attachments(&app.crypto, key, &conflict_data);
            let mut new_note = copy_of_servers_side(&conflict_data, shown_servers_side(app, attachments)?);
            new_note.attachments_complete = complete;
            note_repo.create(&new_note, key)?;
            copy_id = Some(new_note.id);
        }

        if let Some(mut local_note) = note_repo.get(&note_id, key)? {
            build_on_server_version(&app.crypto, key, &mut local_note, &conflict_data);
            note_repo.store_as_given(&local_note, key)?;
        }

        // Clear conflict status on the original note
        sync_repo.clear_conflict(&note_id)?;
        Ok(Settled::Done(copy_id))
    })?;

    leave_conflict(app, &note_id, &settled)?;
    Ok(settled)
}

/// Close the conflict screen, or show the conflict as it is by now if it changed.
fn leave_conflict<T>(app: &mut App, note_id: &str, settled: &Settled<T>) -> Result<()> {
    clear_conflict_state(app);
    super::notes::load_notes(app)?;
    if matches!(settled, Settled::Changed) {
        open_conflict_resolution(app, note_id)?;
    }
    Ok(())
}

/// A new note that says what the server's side of a conflict does
pub(crate) fn copy_of_servers_side(conflict: &ConflictData, side: ServersSide) -> Note {
    let mut copy = Note::new(side.content);
    copy.tags = side.tags;
    copy.attachments = side.attachments;
    copy.extra = side.extra.unwrap_or_default();
    copy.pinned = conflict.server_pinned;
    copy.archived = conflict.server_archived;
    copy.archived_at = conflict.server_archived_at;
    copy.locked = conflict.server_locked;
    copy.locked_at = conflict.server_locked_at;
    if let Some(lang) = &conflict.server_syntax_language {
        copy.set_syntax_name(lang);
    }
    if let Some(wrap) = conflict.server_word_wrap {
        copy.word_wrap = wrap;
    }
    copy.show_preview = conflict.server_show_preview;
    copy.color = conflict.server_color.clone();
    copy
}

/// The server's side of a conflict as a state of the note, for its history
pub(crate) fn state_of_servers_side(conflict: &ConflictData, side: ServersSide) -> Note {
    Note {
        id: conflict.note_id.clone(),
        version: conflict.server_version,
        content_hash: conflict.server_content_hash.clone(),
        parent_hash: conflict.server_parent_hash.clone(),
        ..copy_of_servers_side(conflict, side)
    }
}

/// The same as far as it can be read, and whether that is all of it. None if it has no text, as a deletion, or
/// none that can be read. A part of it isn't the state that the server has under its token.
pub(crate) fn state_for_history(crypto: &CryptoService, key: &[u8; 32], conflict: &ConflictData, log: &dyn Fn(&str)) -> Option<(Note, bool)> {
    match servers_side(crypto, key, conflict) {
        Ok(side) => Some((state_of_servers_side(conflict, side?), true)),
        Err(e) => {
            log(&format!("The other side of the conflict of note {} can't all be read: {e}", conflict.note_id));
            Some((state_of_servers_side(conflict, readable_part(crypto, key, conflict)?), false))
        }
    }
}

/// Whether a note says the same as the server's side of a conflict, as that is read
pub(crate) fn says_the_same_as_side(note: &Note, side: &Note) -> bool {
    let mut note = note.clone();
    note.set_syntax_name(&note.syntax_name());
    crate::repository::has_same_contents(side, &note)
}

/// Clear conflict resolution state in app
fn clear_conflict_state(app: &mut App) {
    use crate::ui::state::ViewMode;

    app.conflict_note_id = None;
    app.conflict_data = None;
    app.conflict_local_content.clear();
    app.conflict_server_content.clear();
    app.conflict_server_unreadable = false;
    app.conflict_local_tags.clear();
    app.conflict_server_tags.clear();
    app.conflict_ancestor_content = None;
    app.conflict_ancestor_tags = None;
    app.conflict_local_scroll = 0;
    app.conflict_server_scroll = 0;
    app.conflict_focus_server = false;
    app.view_mode = ViewMode::NoteList;
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::models::sync::SyncMetadata;
    use chrono::{DateTime, TimeZone, Utc};
    use crate::test_support::{local_server, no_server, read_request, Request};

    /// Joining a sealed account, or leaving this one, while one of these syncs runs
    mod another_account;
    use serde_json::{json, Value};
    use std::io::Write;
    use std::sync::{Arc, Mutex, OnceLock};

    /// Generated at runtime, as a key should be, and shared by the helpers below.
    fn key() -> &'static [u8; 32] {
        static KEY: OnceLock<[u8; 32]> = OnceLock::new();
        KEY.get_or_init(|| crate::crypto::CryptoService::new().generate_master_key())
    }

    /// The server's clock: deliberately nowhere near this device's.
    fn server_time(page: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2031, 1, 1, 12, 0, 0).unwrap() + chrono::Duration::minutes(page)
    }

    /// What a scripted pull gets. A failure sits in the sequence with the pages, so it
    /// lands on an exact request with nothing having to win a race to set it up.
    enum Scripted {
        Page(Value),
        Failure(&'static str),
    }

    /// A request a test wants the stub to sit on, as a slow server would.
    struct Held {
        path: &'static str,
        reached: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }

    /// The test's end of a held request.
    struct HeldRequest {
        reached: std::sync::mpsc::Receiver<()>,
        release: std::sync::mpsc::Sender<()>,
    }

    impl HeldRequest {
        /// Wait until the request is at the server.
        fn wait_until_reached(&self) {
            self.reached.recv().unwrap();
        }

        /// Let the server answer.
        fn release(&self) {
            self.release.send(()).unwrap();
        }
    }

    /// Answers pull requests the way the sync server does, one page at a time,
    /// and records what it was asked for.
    struct StubServer {
        endpoint: String,
        pulls: Arc<Mutex<Vec<Value>>>,
        pushes: Arc<Mutex<Vec<Value>>>,
        refuse: Arc<Mutex<std::collections::HashSet<String>>>,
        /// Responses to give to the next pulls, in order, instead of the usual pages
        script: Arc<Mutex<std::collections::VecDeque<Scripted>>>,
        /// Merged into every push response
        push_reply: Arc<Mutex<Value>>,
        /// The next response's status line and extra headers, instead of 200
        fail_next: Arc<Mutex<Option<String>>>,
        /// The wrapped key the server holds
        wrapped_key: Arc<Mutex<Option<String>>>,
        /// Refuse any push with notes in it, as a full account does
        quota_full: Arc<Mutex<bool>>,
        /// The next request to this path doesn't get an answer until the test says
        held: Arc<Mutex<Option<Held>>>,
        /// Note ids that are neither accepted nor rejected, as a server skips a note
        passed_over: Arc<Mutex<std::collections::HashSet<String>>>,
        /// How many attachment files it's been asked for
        blob_requests: Arc<Mutex<usize>>,
        /// Refuse a push whose blobs come to more than this
        upload_limit: Arc<Mutex<Option<usize>>>,
        /// Refuse any push holding one of these notes, as when its text is over the limit
        refuse_as_too_large: Arc<Mutex<std::collections::HashSet<String>>>,
        /// The pushes refused as too large, which aren't among `pushes`
        too_large: Arc<Mutex<Vec<Value>>>,
        /// Fail every push that has blobs and no notes
        fail_blob_pushes: Arc<Mutex<bool>>,
        /// Status lines for the next pushes with blobs and no notes, in order
        blob_push_script: Arc<Mutex<std::collections::VecDeque<&'static str>>>,
    }

    fn reply(stream: &mut std::net::TcpStream, body: &str) {
        reply_with(stream, "200 OK", body);
    }

    fn reply_with(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).unwrap();
    }

    impl StubServer {
        fn start(notes: Vec<Value>, versions: Vec<Value>) -> Self {
            Self::serve(notes, versions, vec![])
        }

        fn with_attachments(notes: Vec<Value>, attachments: Vec<Value>) -> Self {
            Self::serve(notes, vec![], attachments)
        }

        fn serve(notes: Vec<Value>, versions: Vec<Value>, attachments: Vec<Value>) -> Self {
            let (listener, endpoint) = local_server();
            let pulls = Arc::new(Mutex::new(Vec::new()));
            let recorded = pulls.clone();
            let pushes = Arc::new(Mutex::new(Vec::new()));
            let pushes_seen = pushes.clone();
            let refuse = Arc::new(Mutex::new(std::collections::HashSet::new()));
            let rejecting = refuse.clone();
            let script = Arc::new(Mutex::new(std::collections::VecDeque::new()));
            let scripted: Arc<Mutex<std::collections::VecDeque<Scripted>>> = script.clone();
            let push_reply = Arc::new(Mutex::new(json!({})));
            let push_extras = push_reply.clone();
            let fail_next: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let failing = fail_next.clone();
            let wrapped_key: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let held_key = wrapped_key.clone();
            let quota_full = Arc::new(Mutex::new(false));
            let over_quota = quota_full.clone();
            let held: Arc<Mutex<Option<Held>>> = Arc::new(Mutex::new(None));
            let holding = held.clone();
            let blobs = attachments.clone();
            let passed_over = Arc::new(Mutex::new(std::collections::HashSet::new()));
            let passing_over: Arc<Mutex<std::collections::HashSet<String>>> = passed_over.clone();
            let blob_requests = Arc::new(Mutex::new(0));
            let counting_blobs = blob_requests.clone();
            let upload_limit: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
            let limiting = upload_limit.clone();
            let refuse_as_too_large: Arc<Mutex<std::collections::HashSet<String>>> = Arc::default();
            let notes_too_large = refuse_as_too_large.clone();
            let too_large: Arc<Mutex<Vec<Value>>> = Arc::default();
            let recording_too_large = too_large.clone();
            let fail_blob_pushes = Arc::new(Mutex::new(false));
            let failing_blobs = fail_blob_pushes.clone();
            let blob_push_script: Arc<Mutex<std::collections::VecDeque<&'static str>>> = Arc::default();
            let scripted_blobs = blob_push_script.clone();

            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let Some(Request { method, path, body, .. }) = read_request(&mut stream) else {
                        continue;
                    };

                    let hold = {
                        let mut holding = holding.lock().unwrap();
                        if holding.as_ref().is_some_and(|hold| path.ends_with(hold.path)) { holding.take() } else { None }
                    };
                    if let Some(hold) = hold {
                        hold.reached.send(()).unwrap();
                        // Long enough never to matter, and a sync on the test's own
                        // thread would otherwise wait here for good
                        let _ = hold.release.recv_timeout(std::time::Duration::from_secs(120));
                    }

                    if let Some(status) = failing.lock().unwrap().take() {
                        reply_with(&mut stream, &status, r#"{"error":"refused"}"#);
                        continue;
                    }

                    if path.ends_with("/auth/wrapped-key") {
                        if method == "PUT" {
                            let request: Value = serde_json::from_slice(&body).unwrap();
                            *held_key.lock().unwrap() = request["blob"].as_str().map(String::from);
                            reply(&mut stream, "{}");
                        } else {
                            match held_key.lock().unwrap().as_ref() {
                                Some(blob) => reply(&mut stream, &json!({
                                    "blob": blob, "kdfVersion": 1, "kdfIterations": 1_000_000,
                                }).to_string()),
                                None => reply_with(&mut stream, "404 Not Found", "{}"),
                            }
                        }
                        continue;
                    }

                    if method == "GET" {
                        *counting_blobs.lock().unwrap() += 1;
                        let id = path.rsplit('/').next().unwrap_or("");
                        match blobs.iter().find(|blob| blob["id"] == id) {
                            Some(blob) => reply(&mut stream, &blob.to_string()),
                            None => reply_with(&mut stream, "404 Not Found", "{}"),
                        }
                        continue;
                    }

                    let request: Value = serde_json::from_slice(&body).unwrap();

                    // A push has notes of its own. Conflicts are the ones marked
                    // for the server to refuse.
                    if let Some(pushed) = request["notes"].as_array().cloned() {
                        if !pushed.is_empty() && *over_quota.lock().unwrap() {
                            reply_with(&mut stream, "507 Insufficient Storage", r#"{"error":"full","code":"storage_quota_exceeded"}"#);
                            continue;
                        }

                        let blob_bytes: usize = request["attachments"].as_array().unwrap().iter()
                            .map(|blob| blob["data"].as_str().unwrap().len())
                            .sum();
                        if limiting.lock().unwrap().is_some_and(|limit| blob_bytes > limit)
                            || pushed.iter().any(|note| notes_too_large.lock().unwrap().contains(note["id"].as_str().unwrap()))
                        {
                            recording_too_large.lock().unwrap().push(request);
                            reply_with(&mut stream, "413 Payload Too Large", r#"{"error":"too large"}"#);
                            continue;
                        }

                        if pushed.is_empty() && blob_bytes > 0 {
                            let status = if *failing_blobs.lock().unwrap() {
                                "500 Internal Server Error"
                            } else {
                                scripted_blobs.lock().unwrap().pop_front().unwrap_or("200 OK")
                            };
                            if status != "200 OK" {
                                reply_with(&mut stream, status, r#"{"error":"refused"}"#);
                                continue;
                            }
                        }

                        let (rejected, accepted): (Vec<Value>, Vec<Value>) = pushed.iter()
                            .filter(|note| !passing_over.lock().unwrap().contains(note["id"].as_str().unwrap_or("")))
                            .cloned()
                            .partition(|note| rejecting.lock().unwrap().contains(note["id"].as_str().unwrap_or("")));
                        let mut response = json!({
                            "accepted": accepted.iter().map(|note| json!({
                                "id": note["id"],
                                "syncedAt": server_time(0),
                                "serverVersion": 1,
                            })).collect::<Vec<_>>(),
                            "rejected": rejected.iter().map(|note| json!({
                                "id": note["id"],
                                "reason": "conflict",
                                "serverVersion": 2,
                                "serverModifiedAt": server_time(0),
                                "serverContent": encrypted("The server's text"),
                                "serverTags": [],
                                "serverAttachments": [],
                                "serverPinned": false,
                                "serverArchived": false,
                                "serverLocked": false,
                                "serverContentHash": "server-hash",
                                "serverHashChain": ["server-hash", "older-hash"],
                            })).collect::<Vec<_>>(),
                            "errors": [],
                        });
                        for (field, value) in push_extras.lock().unwrap().as_object().unwrap() {
                            response[field] = value.clone();
                        }
                        pushes_seen.lock().unwrap().push(request);
                        reply(&mut stream, &response.to_string());
                        continue;
                    }

                    let next = scripted.lock().unwrap().pop_front();
                    if let Some(next) = next {
                        recorded.lock().unwrap().push(request);
                        match next {
                            Scripted::Page(page) => reply(&mut stream, &page.to_string()),
                            Scripted::Failure(status) => reply_with(&mut stream, status, r#"{"error":"refused"}"#),
                        }
                        continue;
                    }

                    let offset = request["offset"].as_i64().unwrap_or(0);
                    let limit = request["limit"].as_i64().unwrap_or(100);
                    recorded.lock().unwrap().push(request);

                    let start = (offset as usize).min(notes.len());
                    let end = (start + limit as usize).min(notes.len());
                    let page = offset / limit;
                    let response = json!({
                        "notes": notes[start..end],
                        "deletions": [],
                        "attachments": attachments,
                        "versions": versions,
                        "syncedAt": server_time(page),
                        "hasMore": end < notes.len(),
                    })
                    .to_string();

                    reply(&mut stream, &response);
                }
            });

            Self {
                endpoint, pulls, pushes, refuse, script, push_reply, fail_next, wrapped_key, quota_full, held, passed_over,
                blob_requests, upload_limit, refuse_as_too_large, too_large, fail_blob_pushes, blob_push_script,
            }
        }

        fn blob_requests(&self) -> usize {
            *self.blob_requests.lock().unwrap()
        }

        /// Leave this note out of every push response from now on.
        fn pass_over(&self, id: &str) {
            self.passed_over.lock().unwrap().insert(id.to_string());
        }

        /// Sit on the next request to a path ending in `path`.
        fn hold_next(&self, path: &'static str) -> HeldRequest {
            let (reached_sender, reached) = std::sync::mpsc::channel();
            let (release, release_receiver) = std::sync::mpsc::channel();
            *self.held.lock().unwrap() = Some(Held { path, reached: reached_sender, release: release_receiver });
            HeldRequest { reached, release }
        }

        /// Give these pull responses next, in order.
        fn script(&self, pages: Vec<Value>) {
            self.script.lock().unwrap().extend(pages.into_iter().map(Scripted::Page));
        }

        /// Fail the pull after those already scripted, with this status line.
        fn script_failure(&self, status: &'static str) {
            self.script.lock().unwrap().push_back(Scripted::Failure(status));
        }

        /// Add these fields to every push response from now on.
        fn add_to_push_replies(&self, fields: Value) {
            *self.push_reply.lock().unwrap() = fields;
        }

        /// Answer the next request with this status line, and any headers after it.
        fn fail_next(&self, status: &str) {
            *self.fail_next.lock().unwrap() = Some(status.to_string());
        }

        fn all_pushes(&self) -> Vec<Value> {
            self.pushes.lock().unwrap().clone()
        }

        /// The pushes refused as too large.
        fn too_large(&self) -> Vec<Value> {
            self.too_large.lock().unwrap().clone()
        }

        /// Answer the next pushes that have blobs and no notes with these status lines.
        fn script_blob_pushes(&self, statuses: &[&'static str]) {
            self.blob_push_script.lock().unwrap().extend(statuses);
        }

        fn all_pulls(&self) -> Vec<Value> {
            self.pulls.lock().unwrap().clone()
        }

        /// The note ids the server will refuse from now on.
        fn refuse(&self, id: &str) {
            self.refuse.lock().unwrap().insert(id.to_string());
        }

        fn last_push(&self) -> Value {
            self.pushes.lock().unwrap().last().unwrap().clone()
        }

        fn offsets(&self) -> Vec<i64> {
            self.pulls.lock().unwrap().iter().map(|p| p["offset"].as_i64().unwrap()).collect()
        }

        fn last_sync_at_of_last_pull(&self) -> Value {
            self.pulls.lock().unwrap().last().unwrap()["lastSyncAt"].clone()
        }
    }

    /// An unlocked app whose sync settings point at `endpoint`.
    fn app_connected_to(endpoint: &str) -> App {
        let mut app = App::in_test_folder();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();

        let api_key = app.crypto.encrypt_text("device-api-key", key()).unwrap();
        let metadata = SyncMetadata {
            api_key: Some(serde_json::to_string(&api_key).unwrap()),
            sync_enabled: true,
            sync_endpoint: endpoint.to_string(),
            ..Default::default()
        };
        SyncRepository::new(db.connection()).update_metadata(&metadata).unwrap();

        app.db = Some(db);
        app.key = Some(*key());
        app
    }

    /// An unlocked app syncing in the background, as the terminal app does. A second
    /// connection needs a database on disk.
    fn app_syncing_in_background(endpoint: &str) -> App {
        let password = uuid::Uuid::new_v4().to_string();

        let mut app = App::in_test_folder();
        let db = Database::open(&app.db_path, &password).unwrap();
        let api_key = app.crypto.encrypt_text("device-api-key", key()).unwrap();
        SyncRepository::new(db.connection()).update_metadata(&SyncMetadata {
            api_key: Some(serde_json::to_string(&api_key).unwrap()),
            sync_enabled: true,
            sync_endpoint: endpoint.to_string(),
            ..Default::default()
        }).unwrap();

        app.db = Some(db);
        app.key = Some(*key());
        app.unlock_password = Some(Zeroizing::new(password));
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(endpoint.to_string());
        app.state = crate::ui::state::AppState::NoteList;
        app.enable_background_sync();
        app
    }

    /// Wait for the thread to end, and deal with its result as a tick would.
    fn finish_background_sync_now(app: &mut App) {
        let job = app.sync_job.as_mut().expect("a sync is running");
        job.thread.take().unwrap().join().unwrap();
        poll_background_sync(app);
    }

    fn encrypted(text: &str) -> String {
        let crypto = crate::crypto::CryptoService::new();
        serde_json::to_string(&crypto.encrypt_text(text, key()).unwrap()).unwrap()
    }

    /// The id of the `index`th note from `remote_notes`.
    fn note_id(index: usize) -> String {
        format!("00000000-0000-4000-8000-{index:012}")
    }

    /// The id of the attachment these tests use.
    const ATTACHMENT_ID: &str = "0b9e4d6c-7a21-4f3e-8c55-1d2e3f4a5b6c";

    fn remote_notes(count: usize) -> Vec<Value> {
        (0..count)
            .map(|i| {
                json!({
                    "id": note_id(i),
                    "createdAt": "2020-01-01T00:00:00Z",
                    "modifiedAt": "2020-01-01T00:00:00Z",
                    "content": encrypted(&format!("Note {i}")),
                    "tags": [],
                    "attachments": [],
                    "pinned": false,
                    "archived": false,
                    "locked": false,
                    "deleted": false,
                    "version": 1,
                })
            })
            .collect()
    }

    fn stored_note_count(app: &App) -> usize {
        let db = app.db.as_ref().unwrap();
        NoteRepository::new(db.connection()).list(true, key()).unwrap().len()
    }

    fn sync_metadata(app: &App) -> SyncMetadata {
        let db = app.db.as_ref().unwrap();
        SyncRepository::new(db.connection()).get_metadata().unwrap().unwrap()
    }

    #[test]
    fn pull_fetches_every_page() {
        let server = StubServer::start(remote_notes(250), vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(stored_note_count(&app), 250);
        assert_eq!(server.offsets(), vec![0, 100, 200]);
    }

    #[test]
    fn force_sync_fetches_every_page() {
        let server = StubServer::start(remote_notes(250), vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, true).unwrap();

        assert_eq!(stored_note_count(&app), 250);
    }

    #[test]
    fn an_exact_multiple_of_the_page_size_ends_cleanly() {
        let server = StubServer::start(remote_notes(200), vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(stored_note_count(&app), 200);
        assert_eq!(server.offsets(), vec![0, 100]);
    }

    #[test]
    fn the_next_pull_starts_from_the_servers_time_at_the_first_page() {
        let server = StubServer::start(remote_notes(250), vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();
        assert_eq!(sync_metadata(&app).last_pull_at, Some(server_time(0)));

        perform_sync(&mut app, false).unwrap();
        let cursor = server.last_sync_at_of_last_pull();
        let cursor: DateTime<Utc> = cursor.as_str().unwrap().parse().unwrap();
        assert_eq!(cursor, server_time(0));
    }

    #[test]
    fn choosing_local_notes_to_push_stays_on_this_devices_clock() {
        let server = StubServer::start(remote_notes(1), vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let before = Utc::now();

        perform_sync(&mut app, false).unwrap();

        // The server's clock is years ahead. A local edit made just after this
        // sync must still count as newer than last_sync_at, or it'd never be pushed.
        let last_sync_at = sync_metadata(&app).last_sync_at.unwrap();
        assert!(last_sync_at >= before && last_sync_at <= Utc::now());
    }

    fn add_note_with_attachment(app: &App, filename: &str) -> Note {
        let db = app.db.as_ref().unwrap();
        let mut note = Note::new("Has an attachment".to_string());
        note.attachments.push(Attachment {
            id: ATTACHMENT_ID.to_string(),
            filename: filename.to_string(),
            mime_type: "text/plain".to_string(),
            size: 3,
            data: ATTACHMENT_ID.to_string(),
            thumbnail_data: None,
        });
        NoteRepository::new(db.connection()).create(&note, key()).unwrap();
        AttachmentRepository::new(db.connection())
            .store(ATTACHMENT_ID, filename, "text/plain", 3, b"abc", key())
            .unwrap();
        note
    }

    /// A note with a file of each of these sizes, and the files' ids.
    fn add_note_with_blobs(app: &App, sizes: &[usize]) -> (Note, Vec<String>) {
        let db = app.db.as_ref().unwrap();
        let mut note = Note::new("Has several attachments".to_string());
        for (index, size) in sizes.iter().enumerate() {
            let id = uuid::Uuid::new_v4().to_string();
            let filename = format!("file-{index}.png");
            AttachmentRepository::new(db.connection())
                .store(&id, &filename, "image/png", *size as i64, &vec![7; *size], key())
                .unwrap();
            note.attachments.push(Attachment {
                id: id.clone(),
                filename,
                mime_type: "image/png".to_string(),
                size: *size as i64,
                data: id,
                thumbnail_data: None,
            });
        }
        NoteRepository::new(db.connection()).create(&note, key()).unwrap();
        let ids = note.attachments.iter().map(|attachment| attachment.id.clone()).collect();
        (note, ids)
    }

    /// The ids of every blob in these pushes, sorted.
    fn sent_blobs(pushes: &[Value]) -> Vec<String> {
        let mut ids: Vec<String> = pushes.iter()
            .flat_map(|push| push["attachments"].as_array().unwrap())
            .map(|blob| blob["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    }

    /// Change a stored note, as the user would.
    fn edit_note(app: &App, id: &str, change: impl FnOnce(&mut Note)) {
        let mut note = stored_note(app, id);
        change(&mut note);
        note.touch();
        NoteRepository::new(app.db.as_ref().unwrap().connection()).update(&note, key()).unwrap();
    }

    #[test]
    fn a_pushed_filename_is_encrypted() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        add_note_with_attachment(&app, "secret-plans.pdf");

        perform_sync(&mut app, false).unwrap();

        let request = server.last_push();
        let sent = request["notes"][0]["attachments"][0]["filename"].as_str().unwrap();
        assert!(!sent.contains("secret-plans"));
        let crypto = CryptoService::new();
        assert_eq!(filename_from_sync(&crypto, sent, key()).unwrap(), "secret-plans.pdf");
    }

    #[test]
    fn a_filename_in_a_version_is_encrypted_too() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = add_note_with_attachment(&app, "secret-plans.pdf");
        let db = app.db.as_ref().unwrap();
        NoteVersionRepository::new(db.connection())
            .create_version(&note, Utc::now(), VersionReason::Sync, key())
            .unwrap();

        perform_sync(&mut app, false).unwrap();

        let request = server.last_push();
        let sent = request["versions"][0]["attachments"][0]["filename"].as_str().unwrap();
        assert!(!sent.contains("secret-plans"));
    }

    #[test]
    fn a_filename_already_encrypted_is_not_encrypted_twice() {
        let crypto = CryptoService::new();
        let encrypted = filename_for_sync(&crypto, "photo.png", key()).unwrap();
        assert_eq!(filename_for_sync(&crypto, &encrypted, key()).unwrap(), encrypted);
    }

    #[test]
    fn a_plain_filename_from_an_older_client_is_kept() {
        let crypto = CryptoService::new();
        assert_eq!(filename_from_sync(&crypto, "日本語のファイル.png", key()).unwrap(), "日本語のファイル.png");
    }

    #[test]
    fn ciphertext_that_will_not_decrypt_is_not_a_filename() {
        let crypto = CryptoService::new();
        let other_key = crypto.generate_master_key();
        let encrypted = filename_for_sync(&crypto, "photo.png", &other_key).unwrap();
        assert!(filename_from_sync(&crypto, &encrypted, key()).is_err());
    }

    #[test]
    fn a_pulled_attachment_with_a_plain_filename_arrives() {
        use base64::Engine as _;
        let crypto = CryptoService::new();
        let blob = serde_json::to_vec(&crypto.encrypt_binary(b"abc", key()).unwrap()).unwrap();
        let mut notes = remote_notes(1);
        notes[0]["attachments"] = json!([{
            "id": ATTACHMENT_ID,
            "filename": "an older client's file.txt",
            "mimeType": "text/plain",
            "size": 3,
            "data": ATTACHMENT_ID,
        }]);
        let server = StubServer::with_attachments(notes, vec![json!({
            "id": ATTACHMENT_ID,
            "data": base64::engine::general_purpose::STANDARD.encode(blob),
        })]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).list(true, key()).unwrap();
        assert_eq!(stored[0].attachments[0].filename, "an older client's file.txt");
    }

    /// A note this device can't open, as a device on another key would have pushed.
    fn unreadable_note(id: &str) -> Value {
        let crypto = CryptoService::new();
        let other_key = crypto.generate_master_key();
        let content = serde_json::to_string(&crypto.encrypt_text("Elsewhere", &other_key).unwrap()).unwrap();
        let mut note = remote_notes(1).remove(0);
        note["id"] = json!(id);
        note["content"] = json!(content);
        note
    }

    #[test]
    fn one_unreadable_note_does_not_stop_the_pull() {
        let mut notes = remote_notes(3);
        notes.insert(1, unreadable_note(&note_id(99)));
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.synced, 3);
        assert_eq!(outcome.skipped, 1);
        assert_eq!(stored_note_count(&app), 3);
    }

    /// The server can have a copy under another key: it's damaged, or another device had the wrong one.
    #[test]
    fn a_copy_that_cannot_be_read_takes_nothing_from_the_note_here() {
        let crypto = CryptoService::new();
        let other_key = crypto.generate_master_key();
        let elsewhere = |text: &str| json!(serde_json::to_string(&crypto.encrypt_text(text, &other_key).unwrap()).unwrap());
        let cases = [
            ("its text", json!({ "content": elsewhere("Elsewhere") })),
            ("its only tag", json!({ "tags": [elsewhere("\"work\"")] })),
            ("one of its tags", json!({ "tags": [encrypted("\"home\""), elsewhere("\"work\"")] })),
            ("a tag that is no ciphertext", json!({ "tags": ["work"] })),
        ];
        for force in [false, true] {
            for (name, unreadable) in &cases {
                let mut note = remote_notes(1).remove(0);
                note["tags"] = json!([encrypted("\"home\"")]);
                let server = StubServer::start(vec![note.clone()], vec![]);
                let mut app = app_connected_to(&server.endpoint);
                perform_sync(&mut app, false).unwrap();
                let before = NoteRepository::new(app.db.as_ref().unwrap().connection()).get(&note_id(0), key()).unwrap().unwrap();
                assert_eq!((before.content.as_str(), before.tags.as_slice()), ("Note 0", ["home".to_string()].as_slice()));

                note["modifiedAt"] = json!("2021-01-01T00:00:00Z");
                note["version"] = json!(2);
                note["content"] = json!(encrypted("A newer text"));
                for (field, value) in unreadable.as_object().unwrap() {
                    note[field] = value.clone();
                }
                let server = StubServer::start(vec![note], vec![]);
                let db = app.db.as_ref().unwrap().connection();
                let metadata = SyncMetadata { sync_endpoint: server.endpoint.clone(), ..sync_metadata(&app) };
                SyncRepository::new(db).update_metadata(&metadata).unwrap();
                let outcome = perform_sync(&mut app, force).unwrap();

                let after = NoteRepository::new(app.db.as_ref().unwrap().connection()).get(&note_id(0), key()).unwrap().unwrap();
                assert_eq!((&after.content, &after.tags, after.modified_at), (&before.content, &before.tags, before.modified_at), "{name}, force: {force}");
                assert_eq!((outcome.skipped, outcome.synced), (1, 0), "{name}, force: {force}");
            }
        }
    }

    /// Without its tags it's still better than no note, but nobody is told that all is well.
    #[test]
    fn a_new_note_whose_tags_cannot_be_read_arrives_and_is_counted() {
        let mut notes = remote_notes(1);
        notes[0]["tags"] = json!([encrypted("\"home\""), "work"]);
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        let outcome = perform_sync(&mut app, false).unwrap();

        let stored = NoteRepository::new(app.db.as_ref().unwrap().connection()).get(&note_id(0), key()).unwrap().unwrap();
        assert_eq!((stored.content.as_str(), stored.tags), ("Note 0", vec!["home".to_string()]));
        assert_eq!((outcome.synced, outcome.skipped), (1, 1));
    }

    /// A note that fails serde used to fail the whole response, so nothing on the page
    /// arrived, and the same page failed the same way on every sync after it.
    #[test]
    fn a_note_that_will_not_parse_does_not_stop_the_pull() {
        let mut notes = remote_notes(3);
        notes[1]["modifiedAt"] = json!("not a date");
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.skipped, 1);
        assert_eq!(stored_note_count(&app), 2);
        assert_eq!(sync_metadata(&app).last_pull_at, Some(server_time(0)));
    }

    #[test]
    fn a_note_whose_id_is_not_a_uuid_never_reaches_the_database() {
        let mut notes = remote_notes(2);
        notes[0]["id"] = json!("../../not-a-note");
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.skipped, 1);
        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).list(true, key()).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, note_id(1));
    }

    #[test]
    fn the_cursor_moves_past_a_note_that_cannot_be_read() {
        let server = StubServer::start(vec![unreadable_note(&note_id(99))], vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(sync_metadata(&app).last_pull_at, Some(server_time(0)));
    }

    #[test]
    fn notes_that_cannot_be_read_are_reported() {
        let server = StubServer::start(vec![unreadable_note(&note_id(99))], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());

        trigger_sync(&mut app);

        assert_eq!(app.error, Some(t!("sync.skipped_notes", count = 1).to_string()));
    }

    #[test]
    fn a_refused_note_is_counted() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = add_note_with_attachment(&app, "plain.txt");
        server.refuse(&note.id);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.rejected, 1);
    }

    #[test]
    fn an_emptied_bin_reaches_the_server_with_nothing_else_to_push() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let note = Note::new("Gone".to_string());
        note_repo.create(&note, key()).unwrap();
        note_repo.hard_delete(&note.id).unwrap();

        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["deletions"][0]["id"], note.id);
    }

    /// The CLI runs this same sync. It used to push only, then mark everything as
    /// seen, so remote changes from before that moment were never pulled.
    #[test]
    fn a_headless_sync_pulls_as_well_as_pushes() {
        let server = StubServer::start(remote_notes(2), vec![]);
        let mut connected = app_connected_to(&server.endpoint);
        let path = connected.db_path.clone();
        let db = connected.db.take().unwrap();
        NoteRepository::new(db.connection()).create(&Note::new("Written here".to_string()), key()).unwrap();

        let mut app = App::headless(path, db, *key()).unwrap();
        super::super::notes::load_notes(&mut app).unwrap();
        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.synced, 3);
        assert_eq!(stored_note_count(&app), 3);
        assert_eq!(sync_metadata(&app).last_pull_at, Some(server_time(0)));
    }

    #[test]
    fn a_version_of_a_note_on_a_later_page_is_applied() {
        let version = json!({
            "versionKey": format!("{}:1", note_id(150)),
            "noteId": note_id(150),
            "version": 1,
            "createdAt": "2020-01-01T00:00:00Z",
            "syncedAt": "2020-01-01T00:00:00Z",
            "content": encrypted("Note 150, earlier"),
            "tags": [],
            "attachments": [],
            "reason": "sync",
        });
        let server = StubServer::start(remote_notes(250), vec![version]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let versions = NoteVersionRepository::new(db.connection());
        assert!(versions.get_version_by_key(&format!("{}:1", note_id(150))).unwrap().is_some());
    }

    /// A pull response from a server with cursors.
    fn cursor_page(notes: Vec<Value>, next_cursor: &str, has_more: bool) -> Value {
        json!({
            "notes": notes,
            "deletions": [],
            "attachments": [],
            "versions": [],
            "syncedAt": server_time(0),
            "hasMore": has_more,
            "nextCursor": next_cursor,
        })
    }

    fn cursors_sent(server: &StubServer) -> Vec<Value> {
        server.all_pulls().iter().map(|pull| pull["cursor"].clone()).collect()
    }

    #[test]
    fn a_server_with_cursors_is_followed_page_by_page() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![
            cursor_page(remote_notes(1), "c1", true),
            cursor_page(vec![], "c2", true),
            cursor_page(vec![], "c3", false),
        ]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        // hasMore alone decides: the middle page holds no notes and there was still more
        assert_eq!(cursors_sent(&server), vec![json!(""), json!("c1"), json!("c2")]);
        assert_eq!(sync_metadata(&app).pull_cursor.as_deref(), Some("c3"));
        assert_eq!(stored_note_count(&app), 1);
    }

    #[test]
    fn the_next_sync_starts_from_the_stored_cursor() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(vec![], "c1", false), cursor_page(vec![], "c1", false)]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(cursors_sent(&server), vec![json!(""), json!("c1")]);
    }

    #[test]
    fn an_older_server_is_paged_by_offset_and_no_cursor_is_kept() {
        let server = StubServer::start(remote_notes(150), vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.offsets(), vec![0, 100]);
        assert_eq!(sync_metadata(&app).pull_cursor, None);
        assert_eq!(stored_note_count(&app), 150);
    }

    /// A server can be rolled back, so the answer can't be remembered.
    #[test]
    fn a_server_that_stops_sending_cursors_goes_back_to_offsets() {
        let server = StubServer::start(remote_notes(1), vec![]);
        server.script(vec![cursor_page(vec![], "c1", false)]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();
        assert_eq!(sync_metadata(&app).pull_cursor.as_deref(), Some("c1"));

        perform_sync(&mut app, false).unwrap();

        assert_eq!(sync_metadata(&app).pull_cursor, None);
        assert_eq!(stored_note_count(&app), 1);
    }

    #[test]
    fn a_failed_page_leaves_the_cursor_on_the_last_page_applied() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(remote_notes(1), "c1", true)]);
        server.script_failure("500 Internal Server Error");
        let mut app = app_connected_to(&server.endpoint);

        let db = app.db.as_ref().unwrap();
        NoteRepository::new(db.connection()).create(&Note::new("Local".to_string()), key()).unwrap();

        let outcome = perform_sync(&mut app, false);

        assert!(outcome.is_err());
        assert_eq!(sync_metadata(&app).pull_cursor.as_deref(), Some("c1"));
        assert_eq!(stored_note_count(&app), 2);
    }

    #[test]
    fn a_slow_server_leaves_the_screen_free() {
        let server = StubServer::start(remote_notes(1), vec![]);
        let held = server.hold_next("/sync/pull");
        let mut app = app_syncing_in_background(&server.endpoint);

        trigger_sync(&mut app);
        held.wait_until_reached();

        // The server hasn't answered, and this thread is still here
        assert!(app.sync_job.is_some());
        app.on_tick();
        assert_eq!(stored_note_count(&app), 0);

        held.release();
        finish_background_sync_now(&mut app);

        assert_eq!(stored_note_count(&app), 1);
        assert_eq!(app.notes.len(), 1);
        assert!(app.sync_job.is_none());
    }

    /// The list on screen is what the next key press works on, so it can't wait for the
    /// end of a long sync.
    #[test]
    fn notes_show_as_their_pages_arrive() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(remote_notes(1), "c1", true), cursor_page(vec![], "c2", false)]);
        let mut app = app_syncing_in_background(&server.endpoint);
        let held = server.hold_next("/sync/pull");

        // The second pull only goes once the first page is in
        trigger_sync(&mut app);
        held.wait_until_reached();
        let second = server.hold_next("/sync/pull");
        held.release();
        second.wait_until_reached();

        absorb_sync_changes(&mut app);
        assert_eq!(app.notes.len(), 1);

        second.release();
        finish_background_sync_now(&mut app);
    }

    #[test]
    fn a_pin_made_during_a_background_push_still_goes() {
        let server = StubServer::start(vec![], vec![]);
        let held = server.hold_next("/sync/push");
        let mut app = app_syncing_in_background(&server.endpoint);
        let note = Note::new("Pinned while the push was out".to_string());
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        trigger_sync(&mut app);
        held.wait_until_reached();

        let repo_conn = app.db.as_ref().unwrap();
        let repo = NoteRepository::new(repo_conn.connection());
        let mut pinned = repo.get(&note.id, key()).unwrap().unwrap();
        pinned.pinned = true;
        repo.update(&pinned, key()).unwrap();

        held.release();
        finish_background_sync_now(&mut app);

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap();
        assert!(stored.pinned);
        assert!(stored.needs_sync);
    }

    /// A note from an older build gets its hash during a push, and that used to write the
    /// whole note back, undoing whatever had just been saved.
    #[test]
    fn hashing_a_note_for_a_push_leaves_the_rest_of_it_alone() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let note = Note::new("From before hashes".to_string());
        let repo = NoteRepository::new(db.connection());
        repo.create(&note, key()).unwrap();
        db.connection().execute("UPDATE notes SET content_hash = NULL, hash_chain = NULL", []).unwrap();
        let stale = repo.get(&note.id, key()).unwrap().unwrap();

        let mut edited = stale.clone();
        edited.content = "Saved after the push read it".to_string();
        repo.store_as_given(&edited, key()).unwrap();

        let link = SyncLink::default();
        let log = |_: &str| {};
        let metadata = sync_metadata(&app);
        let crypto = CryptoService::new();
        let db = app.db.as_mut().unwrap();
        let run = open_run(db.connection(), &crypto, key(), &metadata, &log, &link, Instant::now()).unwrap();
        with_hash(&run, stale).unwrap();

        let stored = NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap();
        assert_eq!(stored.content, "Saved after the push read it");
        assert!(stored.content_hash.is_some());
    }

    /// Its text is in a buffer, so saving that would take the pulled edit away.
    #[test]
    fn a_pull_leaves_an_open_note_alone_and_says_so() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);
        let mut note = Note::new("As opened".to_string());
        note.id = note_id(0);
        note.needs_sync = false;
        note.content_hash = Some("local-hash".to_string());
        let db = app.db.as_ref().unwrap();
        let repo = NoteRepository::new(db.connection());
        repo.create(&note, key()).unwrap();
        repo.store_as_given(&note, key()).unwrap();

        let mut remote = remote_notes(1).remove(0);
        remote["content"] = json!(encrypted("Changed elsewhere"));
        remote["contentHash"] = json!("remote-hash");
        remote["hashChain"] = json!(["remote-hash", "local-hash"]);
        server.script(vec![cursor_page(vec![remote], "c1", false)]);

        app.sync_gate.set_open_note(Some(NoteAsOpened::new(&note.id, None)));
        trigger_sync(&mut app);
        finish_background_sync_now(&mut app);

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap();
        assert_eq!(stored.content, "As opened");
        let sync = SyncRepository::new(db.connection()).get_note_sync(&note.id).unwrap().unwrap();
        assert!(sync.conflict_data.is_some());
    }

    /// It's as it arrived, and what was typed goes into a new note: the open one can't take it.
    #[test]
    fn a_pull_that_locks_or_archives_an_open_note_is_stored() {
        use crossterm::event::{KeyCode, KeyEvent};
        for closed in ["locked", "archived"] {
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_syncing_in_background(&server.endpoint);
            let note = Note { id: note_id(0), needs_sync: false, content_hash: Some("local-hash".to_string()), ..Note::new("As opened".to_string()) };
            NoteRepository::new(app.db.as_ref().unwrap().connection()).create_as_given(&note, key()).unwrap();
            super::super::notes::load_notes(&mut app).unwrap();
            let mut remote = remote_notes(1).remove(0);
            remote["content"] = json!(encrypted("As it arrived"));
            remote["contentHash"] = json!("remote-hash");
            remote["hashChain"] = json!(["remote-hash", "local-hash"]);
            remote[closed] = json!(true);
            // One change after another, the second of a note that is locked or archived here by then
            let mut first = remote.clone();
            first["content"] = json!(encrypted("In between"));
            first["contentHash"] = json!("first-hash");
            first["hashChain"] = json!(["first-hash", "local-hash"]);
            remote["hashChain"] = json!(["remote-hash", "first-hash", "local-hash"]);
            server.script(vec![cursor_page(vec![first], "c1", true), cursor_page(vec![remote], "c2", false)]);

            app.handle_key(KeyEvent::from(KeyCode::Char('t'))).unwrap();
            app.handle_key(KeyEvent::from(KeyCode::Esc)).unwrap();
            app.note_input = "Typed for an hour".to_string();
            trigger_sync(&mut app);
            finish_background_sync_now(&mut app);
            app.settings.sync_enabled = false;
            app.handle_key(KeyEvent::from(KeyCode::Char('q'))).unwrap();

            let conn = app.db.as_ref().unwrap().connection();
            let mut notes = NoteRepository::new(conn).list_not_deleted(key()).unwrap().notes;
            notes.sort_by_key(|other| other.id != note.id);
            let states: Vec<_> = notes.iter().map(|note| (note.content.as_str(), note.locked || note.archived, note.needs_sync)).collect();
            assert_eq!(states, [("As it arrived", true, false), ("Typed for an hour", false, true)], "{closed}");
            assert!(SyncRepository::new(conn).get_note_sync(&note.id).unwrap().is_none_or(|sync| sync.conflict_data.is_none()), "{closed}");
            assert_eq!(app.error.as_deref(), Some(t!("note.closed_saved_as_new").as_ref()), "{closed}");
        }
    }

    #[test]
    fn automatic_syncs_wait_for_an_edit_to_finish() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);
        app.settings.auto_sync_interval_minutes = 5;

        app.state = crate::ui::state::AppState::NoteView;
        app.check_auto_sync();
        assert!(app.sync_job.is_none());

        app.state = crate::ui::state::AppState::NoteList;
        app.check_auto_sync();
        assert!(app.sync_job.is_some());

        finish_background_sync_now(&mut app);
    }

    #[test]
    fn a_notification_during_an_edit_syncs_when_it_is_over() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);
        app.sse_handle = Some(crate::sse::SseHandle::holding(vec![crate::sse::SseMessage::SyncNotification]));

        app.editing_note_id = Some(note_id(0));
        app.check_auto_sync();
        assert!(app.sync_job.is_none());

        app.editing_note_id = None;
        app.check_auto_sync();
        assert!(app.sync_job.is_some());

        finish_background_sync_now(&mut app);
    }

    /// A save during a sync has to go somewhere, as the running one has read its notes.
    #[test]
    fn a_sync_asked_for_during_one_runs_after_it() {
        let server = StubServer::start(vec![], vec![]);
        let held = server.hold_next("/sync/pull");
        let mut app = app_syncing_in_background(&server.endpoint);

        trigger_sync(&mut app);
        held.wait_until_reached();
        trigger_sync(&mut app);
        assert_eq!(app.sync_requested, Some(false));

        held.release();
        finish_background_sync_now(&mut app);
        assert!(app.sync_job.is_none());

        app.check_auto_sync();
        finish_background_sync_now(&mut app);

        assert_eq!(server.all_pulls().len(), 2);
        assert_eq!(app.sync_requested, None);
    }

    /// Locking can't wait for a slow server, so the sync has to stop by itself.
    #[test]
    fn a_sync_stops_changing_the_vault_once_it_is_locked() {
        let server = StubServer::start(remote_notes(1), vec![]);
        let held = server.hold_next("/sync/pull");
        let mut app = app_syncing_in_background(&server.endpoint);
        let path = app.db_path.clone();
        let password = app.unlock_password.clone().unwrap();

        trigger_sync(&mut app);
        held.wait_until_reached();

        let thread = app.sync_job.as_mut().unwrap().thread.take().unwrap();
        app.lock();
        assert!(app.sync_job.is_none());

        held.release();
        thread.join().unwrap();

        let db = Database::open(&path, &password).unwrap();
        assert_eq!(NoteRepository::new(db.connection()).list(true, key()).unwrap().len(), 0);
        let metadata = SyncRepository::new(db.connection()).get_metadata().unwrap().unwrap();
        assert_eq!(metadata.last_sync_at, None);
    }

    /// The thread holds a copy of the key until it ends, so it can't go on fetching.
    #[test]
    fn a_locked_vault_stops_a_sync_fetching_files() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);

        let db = app.db.as_ref().unwrap();
        let mut note = Note::new("Names two files it hasn't got".to_string());
        for id in [note_id(1), note_id(2)] {
            note.attachments.push(Attachment {
                id: id.clone(),
                filename: "a.txt".to_string(),
                mime_type: "text/plain".to_string(),
                size: 1,
                data: id,
                thumbnail_data: None,
            });
        }
        NoteRepository::new(db.connection()).create(&note, key()).unwrap();

        let held = server.hold_next(Box::leak(note_id(1).into_boxed_str()));
        trigger_sync(&mut app);
        held.wait_until_reached();

        let thread = app.sync_job.as_mut().unwrap().thread.take().unwrap();
        app.lock();
        held.release();
        thread.join().unwrap();

        assert_eq!(server.blob_requests(), 1);
    }

    /// The sync read these before it started, so writing them back would undo the change.
    #[test]
    fn what_changes_during_a_sync_survives_the_end_of_it() {
        let server = StubServer::start(vec![], vec![]);
        let held = server.hold_next("/sync/pull");
        let mut app = app_syncing_in_background(&server.endpoint);

        trigger_sync(&mut app);
        held.wait_until_reached();

        let mut metadata = sync_metadata(&app);
        metadata.server_key_stale = true;
        metadata.user_email = Some("changed@example.com".to_string());
        SyncRepository::new(app.db.as_ref().unwrap().connection()).update_metadata(&metadata).unwrap();

        held.release();
        finish_background_sync_now(&mut app);

        let metadata = sync_metadata(&app);
        assert!(metadata.server_key_stale);
        assert_eq!(metadata.user_email.as_deref(), Some("changed@example.com"));
        assert!(metadata.last_sync_at.is_some());
    }

    #[test]
    fn a_sync_that_fails_in_the_background_says_why() {
        let server = StubServer::start(vec![], vec![]);
        server.fail_next("500 Internal Server Error");
        let mut app = app_syncing_in_background(&server.endpoint);
        NoteRepository::new(app.db.as_ref().unwrap().connection())
            .create(&Note::new("Stays pending".to_string()), key())
            .unwrap();

        trigger_sync(&mut app);
        finish_background_sync_now(&mut app);

        assert!(app.error.as_deref().is_some_and(|error| error.contains("500")));
        assert!(app.sync_job.is_none());
    }

    /// What was missing a blob when it arrived gets it from a later sync, without anything
    /// on the screen waiting for the download.
    #[test]
    fn a_blob_this_device_only_has_a_reference_to_is_fetched() {
        use base64::Engine as _;
        let crypto = CryptoService::new();
        let payload = serde_json::to_vec(&crypto.encrypt_binary(b"abc", key()).unwrap()).unwrap();
        let server = StubServer::with_attachments(vec![], vec![json!({
            "id": ATTACHMENT_ID,
            "data": base64::engine::general_purpose::STANDARD.encode(payload),
        })]);
        let mut app = app_connected_to(&server.endpoint);
        add_note_with_attachment(&app, "reference-only.txt");
        let db = app.db.as_ref().unwrap();
        AttachmentRepository::new(db.connection()).delete(ATTACHMENT_ID).unwrap();

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let (_, _, _, data) = AttachmentRepository::new(db.connection()).get(ATTACHMENT_ID, key()).unwrap().unwrap();
        assert_eq!(data, b"abc");
    }

    fn wire_saved_search(id: usize, name: &str, query: &str) -> Value {
        json!({
            "id": note_id(id),
            "name": encrypted(name),
            "query": encrypted(query),
            "order": id,
            "createdAt": "2026-01-01T00:00:00Z",
            "modifiedAt": "2026-01-01T00:00:00Z",
            "deleted": false,
            "version": 1,
        })
    }

    fn saved_search_names(app: &App) -> Vec<String> {
        let db = app.db.as_ref().unwrap();
        SavedSearchRepository::new(db.connection()).list(key()).unwrap()
            .into_iter().map(|search| search.name).collect()
    }

    #[test]
    fn saved_searches_arrive_from_the_server() {
        let mut page = cursor_page(vec![], "c1", false);
        page["savedSearches"] = json!([wire_saved_search(1, "Work", "#work -done")]);
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![page]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(saved_search_names(&app), ["Work"]);
    }

    /// This device writes a date back in its own form, and the token that another one makes from what
    /// the server has goes by the server's.
    #[test]
    fn an_item_without_a_hash_gets_the_token_that_the_server_s_date_gives() {
        use crate::repository::sealed::ItemKind;
        let dates = ["2026-01-02T09:15:00+0000", "2026-01-02 09:15:00Z", "2026-01-02T09:15:00.123456Z", "2026-01-02T10:15:00+01:00"];
        for date in dates {
            let mut page = cursor_page(remote_notes(1), "c1", false);
            page["notes"][0]["modifiedAt"] = json!(date);
            page["savedSearches"] = json!([wire_saved_search(1, "Work", "#work")]);
            page["savedSearches"][0]["modifiedAt"] = json!(date);
            let server = StubServer::start(vec![], vec![]);
            server.script(vec![page]);
            let mut app = app_connected_to(&server.endpoint);
            perform_sync(&mut app, false).unwrap();

            let conn = app.db.as_ref().unwrap().connection();
            let sync_key = crate::crypto::sealed::generate_sync_key();
            let keys = crate::crypto::sealed::SyncKeys::derive(&sync_key);
            crate::sealed_sync::join_account(conn, &crate::sealed_vault::AccountKey::of(sync_key, 1, None, crate::sealed_vault::OpenedWith::Another), key()).unwrap();
            let of_date = |kind, id: &str| keys.legacy_token(kind, id, &crate::sealed_body::token_date(date)).unwrap();
            let (notes, searches) = (NoteRepository::new(conn), SavedSearchRepository::new(conn));
            let items = crate::sealed_items::SealedItems::new(key(), &keys);
            assert_eq!(notes.held(&note_id(0), key()).unwrap().token, of_date("note", &note_id(0)), "{date}");
            assert_eq!(searches.held(&note_id(1), key()).unwrap().unwrap().token, of_date("search", &note_id(1)), "{date}");
            let (note, search) = (notes.stored(&note_id(0)).unwrap().unwrap(), searches.stored(&note_id(1)).unwrap().unwrap());
            assert_eq!(items.body_of_note(&note).unwrap().content_hash, of_date("note", &note_id(0)), "{date}");
            assert_eq!(items.body_of_search(&search).unwrap().content_hash, of_date("search", &note_id(1)), "{date}");

            // One that it has given another date since goes by that
            conn.execute("UPDATE notes SET modified_at = '2026-01-03T00:00:00+00:00'", []).unwrap();
            let own = crate::repository::sealed::SealedSyncRepository::new(conn)
                .legacy_token(ItemKind::Note, &note_id(0), "2026-01-03T00:00:00+00:00", key()).unwrap();
            assert_eq!(notes.held(&note_id(0), key()).unwrap().token, own, "{date}");
        }
    }

    #[test]
    fn a_saved_search_this_vault_cannot_open_is_left_out_and_counted() {
        let crypto = CryptoService::new();
        let foreign = serde_json::to_string(&crypto.encrypt_text("Planted", &crypto.generate_master_key()).unwrap()).unwrap();
        let mut planted = wire_saved_search(2, "x", "y");
        planted["name"] = json!(foreign);
        planted["query"] = json!("not even ciphertext");

        let mut page = cursor_page(vec![], "c1", false);
        page["savedSearches"] = json!([planted, wire_saved_search(1, "Work", "#work")]);
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![page]);
        let mut app = app_connected_to(&server.endpoint);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.skipped, 1);
        assert_eq!(saved_search_names(&app), ["Work"]);
    }

    #[test]
    fn a_saved_search_deleted_elsewhere_goes_here_whatever_the_row_holds() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let repo = SavedSearchRepository::new(db.connection());
        repo.apply_stored(
            &serde_json::from_value(wire_saved_search(1, "Going", "x")).unwrap(),
            false,
            None,
        ).unwrap();

        let mut gone = wire_saved_search(1, "", "");
        gone["name"] = json!("plaintext from an older client");
        gone["modifiedAt"] = json!("2026-06-01T00:00:00Z");
        gone["deleted"] = json!(true);
        let mut page = cursor_page(vec![], "c1", false);
        page["savedSearches"] = json!([gone]);
        server.script(vec![page]);

        perform_sync(&mut app, false).unwrap();

        assert!(saved_search_names(&app).is_empty());
    }

    #[test]
    fn a_saved_search_goes_up_encrypted_and_then_stops_going() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        SavedSearchRepository::new(db.connection()).create("Private name", "#private", key()).unwrap();

        perform_sync(&mut app, false).unwrap();

        let pushed = server.all_pushes().into_iter().find(|push| push.get("savedSearches").is_some()).unwrap();
        let sent = pushed["savedSearches"][0].clone();
        assert!(!sent["name"].as_str().unwrap().contains("Private"));
        assert!(!sent["query"].as_str().unwrap().contains("private"));

        let pushes = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.all_pushes().len(), pushes);
    }

    /// An older server sends them whole on every page, so they're read once.
    #[test]
    fn saved_searches_from_an_older_server_are_read_from_the_last_page() {
        let server = StubServer::start(vec![], vec![]);
        let mut first = json!({
            "notes": remote_notes(1), "deletions": [], "attachments": [], "versions": [],
            "savedSearches": [wire_saved_search(1, "Work", "#work")],
            "syncedAt": server_time(0), "hasMore": true,
        });
        let mut last = first.clone();
        last["notes"] = json!([]);
        last["hasMore"] = json!(false);
        first["savedSearches"] = json!([]);
        server.script(vec![first, last]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(saved_search_names(&app), ["Work"]);
    }

    /// A note held for a conflict can be clean: a pull raises one on a note that's open.
    /// Its local side is the only copy, so that has to count as an edit.
    fn note_with_a_pending_conflict(app: &App, needs_sync: bool) -> Note {
        let mut note = Note::new("The only copy of this side".to_string());
        note.id = note_id(0);
        note.needs_sync = needs_sync;
        note.content_hash = Some("local-hash".to_string());
        let db = app.db.as_ref().unwrap();
        let repo = NoteRepository::new(db.connection());
        repo.create(&note, key()).unwrap();
        repo.store_as_given(&note, key()).unwrap();

        let earlier = remote_notes(1).remove(0);
        let mut conflict = conflict_from_pull(&note, &serde_json::from_value(earlier).unwrap());
        conflict.ancestor_hash = Some("ancestor-hash".to_string());
        conflict.ancestor_content = Some(encrypted("The ancestor"));
        SyncRepository::new(db.connection()).set_conflict(&note.id, &conflict).unwrap();
        note
    }

    fn newer_copy_of_note_zero() -> Value {
        let mut remote = remote_notes(1).remove(0);
        remote["content"] = json!(encrypted("Moved on again"));
        remote["modifiedAt"] = json!("2026-06-01T00:00:00Z");
        remote["contentHash"] = json!("remote-hash");
        // A chain that holds the local hash would otherwise read as "includes the edit"
        remote["hashChain"] = json!(["remote-hash", "local-hash"]);
        remote
    }

    #[test]
    fn a_pending_conflict_counts_as_an_unsent_edit() {
        for needs_sync in [false, true] {
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_connected_to(&server.endpoint);
            let note = note_with_a_pending_conflict(&app, needs_sync);
            server.script(vec![cursor_page(vec![newer_copy_of_note_zero()], "c1", false)]);

            perform_sync(&mut app, false).unwrap();

            assert_eq!(stored_note(&app, &note.id).content, "The only copy of this side");
        }
    }

    /// The conflict screen should show where the server is now, and a three-way merge
    /// still needs the ancestor that the refused push brought.
    #[test]
    fn a_pending_conflict_follows_the_server_and_keeps_its_ancestor() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = note_with_a_pending_conflict(&app, true);
        server.script(vec![cursor_page(vec![newer_copy_of_note_zero()], "c1", false)]);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let conflict = SyncRepository::new(db.connection()).get_note_sync(&note.id).unwrap().unwrap().conflict_data.unwrap();
        assert_eq!(conflict.server_content_hash.as_deref(), Some("remote-hash"));
        assert_eq!(conflict.ancestor_hash.as_deref(), Some("ancestor-hash"));
        assert!(conflict.ancestor_content.is_some());
    }

    /// A compromised server could send every note deleted decades ago.
    #[test]
    fn a_note_pulled_into_the_bin_starts_its_time_there_now() {
        let mut gone = remote_notes(1).remove(0);
        gone["deleted"] = json!(true);
        gone["deletedAt"] = json!("2001-01-01T00:00:00Z");
        let server = StubServer::start(vec![gone], vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let repo = NoteRepository::new(db.connection());
        let thirty_days_ago = Utc::now() - chrono::Duration::days(30);
        repo.purge_expired_bin(thirty_days_ago, key()).unwrap();
        repo.purge_remote_deletions(thirty_days_ago, key()).unwrap();

        assert!(repo.get(&note_id(0), key()).unwrap().is_some());
    }

    /// A pending note, as the server's skip list would name it.
    fn pending_note(app: &App, text: &str) -> Note {
        let note = Note::new(text.to_string());
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();
        note
    }

    fn stored_note(app: &App, id: &str) -> Note {
        NoteRepository::new(app.db.as_ref().unwrap().connection()).get(id, key()).unwrap().unwrap()
    }

    /// A note the server agrees about, on a device that has synced before.
    fn synced_note(app: &App, text: &str) -> Note {
        let mut note = Note::new(text.to_string());
        note.needs_sync = false;
        note.content_hash = Some("as-the-server-has-it".to_string());
        let db = app.db.as_ref().unwrap();
        NoteRepository::new(db.connection()).create(&note, key()).unwrap();
        SyncRepository::new(db.connection()).update_last_sync(Utc::now()).unwrap();
        note
    }

    /// Deleted elsewhere an hour after the edit here, so the server won't take the edit.
    fn server_that_outranks(note: &Note) -> StubServer {
        let server = StubServer::start(vec![], vec![]);
        server.add_to_push_replies(json!({ "accepted": [], "skippedDeleted": [note.id] }));
        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!([{ "id": note.id, "deletedAt": (note.modified_at + chrono::Duration::hours(1)).to_rfc3339() }]);
        server.script(vec![page]);
        server
    }

    fn connect_to(app: &App, server: &StubServer) {
        let repo_db = app.db.as_ref().unwrap();
        let repo = SyncRepository::new(repo_db.connection());
        let mut metadata = repo.get_metadata().unwrap().unwrap();
        metadata.sync_endpoint = server.endpoint.clone();
        repo.update_metadata(&metadata).unwrap();
    }

    /// An edit from before the note was deleted elsewhere, which is all in the past.
    fn outranked_note(app: &App) -> Note {
        let mut note = Note::new("Edited here before it was deleted elsewhere".to_string());
        note.modified_at = "2026-01-01T00:00:00Z".parse().unwrap();
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();
        note
    }

    fn sent_date(push: &Value) -> DateTime<Utc> {
        push["notes"][0]["modifiedAt"].as_str().unwrap().parse().unwrap()
    }

    #[test]
    fn a_note_with_unsent_changes_refused_as_deleted_is_sent_again_and_comes_back() {
        let mut app = app_connected_to(no_server());
        let note = outranked_note(&app);
        let deleted_at = note.modified_at + chrono::Duration::hours(1);
        let server = server_that_outranks(&note);
        connect_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        let kept = stored_note(&app, &note.id);
        assert!(!kept.deleted, "the unsent edit wins");
        assert!(kept.needs_sync);
        assert!(kept.modified_at > deleted_at);
        assert_eq!(kept.content, note.content);
        assert_eq!(kept.version, note.version);

        server.add_to_push_replies(json!({}));
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["notes"][0]["id"], json!(note.id));
        assert!(sent_date(&server.last_push()) > deleted_at);
        let stored = stored_note(&app, &note.id);
        assert!(!stored.deleted);
        assert!(!stored.needs_sync);

        // An ordinary note from here on
        let pushes = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.all_pushes().len(), pushes);
    }

    /// A device past the deletion in the pull's order isn't sent it again.
    #[test]
    fn a_note_only_the_push_says_was_deleted_is_dated_to_come_back() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = outranked_note(&app);
        server.add_to_push_replies(json!({ "accepted": [], "skippedDeleted": [note.id] }));

        perform_sync(&mut app, false).unwrap();

        let kept = stored_note(&app, &note.id);
        assert!(!kept.deleted);
        assert!(kept.needs_sync);
        assert!(kept.modified_at > note.modified_at);
    }

    #[test]
    fn a_note_with_nothing_unsent_that_the_server_reports_deleted_is_removed() {
        let mut app = app_connected_to(no_server());
        let note = synced_note(&app, "In agreement");
        let server = server_that_outranks(&note);
        connect_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        assert!(stored_note(&app, &note.id).deleted, "the bin, as nothing the server says deletes a note outright");
    }

    /// Signing the device in again, as `register_device` leaves it: nothing says it has
    /// ever synced, and it starts from the top.
    fn relink_to(app: &App, server: &StubServer) {
        let repo_db = app.db.as_ref().unwrap();
        let repo = SyncRepository::new(repo_db.connection());
        let mut metadata = repo.get_metadata().unwrap().unwrap();
        metadata.sync_endpoint = server.endpoint.clone();
        metadata.last_sync_at = None;
        metadata.last_pull_at = None;
        metadata.pull_cursor = None;
        repo.update_metadata(&metadata).unwrap();
    }

    /// A device that has synced a note with a server, and hasn't been linked since.
    fn app_that_synced(text: &str) -> (App, Note) {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = pending_note(&app, text);
        perform_sync(&mut app, false).unwrap();
        let note = stored_note(&app, &note.id);
        assert!(!note.needs_sync);
        (app, note)
    }

    #[test]
    fn linking_again_does_not_undo_a_deletion_made_elsewhere_meanwhile() {
        let (mut app, note) = app_that_synced("In agreement");
        let server = server_that_outranks(&note);
        relink_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &note.id);
        assert!(stored.deleted, "nothing here was unsent");
        assert!(!stored.needs_sync);
        assert_eq!(stored.modified_at, note.modified_at);

        let pushes = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.all_pushes().len(), pushes);
    }

    #[test]
    fn linking_again_leaves_a_note_deleted_elsewhere_earlier_in_the_bin_and_unsent() {
        let (mut app, note) = app_that_synced("In agreement");
        let first = server_that_outranks(&note);
        connect_to(&app, &first);
        perform_sync(&mut app, false).unwrap();
        let binned = stored_note(&app, &note.id);
        assert!(binned.deleted);
        let server = StubServer::start(vec![], vec![]);
        relink_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        assert!(server.all_pushes().iter().all(|push| push["notes"].as_array().unwrap().is_empty()));
        let stored = stored_note(&app, &note.id);
        assert!(stored.deleted);
        assert!(!stored.needs_sync);
        assert_eq!(stored.modified_at, binned.modified_at);
    }

    #[test]
    fn a_note_edited_while_unlinked_outlasts_its_deletion() {
        let (mut app, note) = app_that_synced("In agreement");
        edit_note(&app, &note.id, |note| note.content = "Edited while unlinked".to_string());
        let edited = stored_note(&app, &note.id);
        let server = server_that_outranks(&edited);
        relink_to(&app, &server);

        perform_sync(&mut app, false).unwrap();
        server.add_to_push_replies(json!({ "skippedDeleted": [] }));
        perform_sync(&mut app, false).unwrap();

        assert!(sent_date(&server.last_push()) > edited.modified_at + chrono::Duration::hours(1));
        let stored = stored_note(&app, &note.id);
        assert!(!stored.deleted);
        assert!(!stored.needs_sync);
        assert_eq!(stored.content, "Edited while unlinked");
    }

    #[test]
    fn a_note_no_server_ever_took_counts_as_unsent_on_the_first_sync() {
        let mut app = app_connected_to(no_server());
        let note = pending_note(&app, "Only here");
        let server = server_that_outranks(&note);
        connect_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &note.id);
        assert!(!stored.deleted);
        assert!(stored.needs_sync);
    }

    #[test]
    fn a_note_with_nothing_unsent_that_only_the_push_says_was_deleted_goes_to_the_bin() {
        let (mut app, note) = app_that_synced("In agreement");
        let server = StubServer::start(vec![], vec![]);
        server.add_to_push_replies(json!({ "accepted": [], "skippedDeleted": [note.id] }));
        relink_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["notes"][0]["id"], json!(note.id));
        let stored = stored_note(&app, &note.id);
        assert!(stored.deleted);
        assert!(!stored.needs_sync);
        assert_eq!(stored.modified_at, note.modified_at);
    }

    /// The first sync sends the whole vault once, so what didn't arrive has to be marked.
    #[test]
    fn a_note_the_first_sync_could_not_deliver_goes_with_the_next() {
        let (mut app, note) = app_that_synced("In agreement");
        for undelivered in ["passed over", "too large", "over the quota"] {
            let server = StubServer::start(vec![], vec![]);
            match undelivered {
                "passed over" => server.pass_over(&note.id),
                "too large" => { server.refuse_as_too_large.lock().unwrap().insert(note.id.clone()); }
                _ => *server.quota_full.lock().unwrap() = true,
            }
            relink_to(&app, &server);
            perform_sync(&mut app, false).unwrap();
            assert!(stored_note(&app, &note.id).needs_sync, "{undelivered}");

            server.passed_over.lock().unwrap().clear();
            server.refuse_as_too_large.lock().unwrap().clear();
            *server.quota_full.lock().unwrap() = false;
            perform_sync(&mut app, false).unwrap();
            assert_eq!(server.last_push()["notes"][0]["id"], json!(note.id), "{undelivered}");
            assert!(!stored_note(&app, &note.id).needs_sync, "{undelivered}");
        }
    }

    #[test]
    fn a_kept_note_is_dated_after_its_deletion_if_this_devices_clock_is_behind_it() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = outranked_note(&app);
        server.add_to_push_replies(json!({ "accepted": [], "skippedDeleted": [note.id] }));
        let deleted_at = Utc::now() + chrono::Duration::hours(2);
        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!([{ "id": note.id, "deletedAt": deleted_at }]);
        server.script(vec![page]);

        perform_sync(&mut app, false).unwrap();

        let kept = stored_note(&app, &note.id);
        assert!(kept.needs_sync);
        assert_eq!(kept.modified_at, deleted_at + chrono::Duration::milliseconds(1));
    }

    /// The server's word on the time could be anything, and an honest server would refuse a
    /// note dated decades ahead.
    #[test]
    fn a_kept_note_is_never_dated_more_than_a_day_ahead_whatever_the_server_says() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = outranked_note(&app);
        server.pass_over(&note.id);
        let mut page = cursor_page(vec![], "c1", false);
        page["syncedAt"] = json!("2098-01-01T12:00:00Z");
        page["deletions"] = json!([{ "id": note.id, "deletedAt": "2098-01-01T11:00:00Z" }]);
        server.script(vec![page]);

        perform_sync(&mut app, false).unwrap();

        let kept = stored_note(&app, &note.id);
        assert!(kept.needs_sync);
        assert!(kept.modified_at <= Utc::now() + chrono::Duration::hours(24));
    }

    /// The server lets any edit beat such a deletion, and refuses a note dated after it.
    #[test]
    fn a_kept_note_is_not_dated_after_a_deletion_the_server_would_not_believe() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = outranked_note(&app);
        server.pass_over(&note.id);
        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!([{ "id": note.id, "deletedAt": server_time(0) + chrono::Duration::hours(25) }]);
        server.script(vec![page]);

        perform_sync(&mut app, false).unwrap();

        let kept = stored_note(&app, &note.id);
        assert!(kept.modified_at <= server_time(0) + chrono::Duration::milliseconds(1));
    }

    /// The server drops a note's history when it deletes the note.
    #[test]
    fn a_note_that_outlasts_its_deletion_takes_its_whole_history_back() {
        let (mut app, note) = app_that_synced("First");
        for text in ["Second", "Third"] {
            edit_note(&app, &note.id, |note| note.content = text.to_string());
            perform_sync(&mut app, false).unwrap();
        }
        edit_note(&app, &note.id, |note| note.content = "Fourth".to_string());
        let versions = NoteVersionRepository::new(app.db.as_ref().unwrap().connection())
            .get_versions_for_note(&note.id, key()).unwrap();
        assert_eq!(versions.len(), 3);
        let server = server_that_outranks(&stored_note(&app, &note.id));
        connect_to(&app, &server);
        perform_sync(&mut app, false).unwrap();

        server.add_to_push_replies(json!({ "skippedDeleted": [] }));
        perform_sync(&mut app, false).unwrap();

        let sent = sent_versions(&server.last_push(), &note.id);
        assert!(versions.iter().all(|version| sent.contains(&version.version_key)));
        let unpushed = unpushed_versions(&app, &note.id);
        assert!(versions.iter().all(|version| !unpushed.contains(&version.version_key)));
    }

    /// A conflict whose note the server then deleted for good, open for resolving.
    fn app_resolving_a_conflict_over_a_deleted_note(server: &StubServer, note: &Note, deleted_at: DateTime<Utc>) -> App {
        let mut app = app_resolving_a_conflict(server, note);
        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!([{ "id": note.id, "deletedAt": deleted_at }]);
        server.script(vec![page]);
        // The conflict is still open on screen
        perform_sync(&mut app, false).unwrap();
        app
    }

    #[test]
    fn keeping_either_side_of_a_conflict_over_a_note_deleted_elsewhere_brings_it_back() {
        type Resolve = fn(&mut App) -> Result<()>;
        let choices: [(Resolve, &str); 3] = [
            (|app| resolve_keep_server(app).map(|_| ()), "The server's text"),
            (|app| resolve_keep_local(app).map(|_| ()), "My edit"),
            (|app| resolve_keep_both(app).map(|_| ()), "My edit"),
        ];
        for (resolve, text) in choices {
            let note = Note::new("My edit".to_string());
            let server = StubServer::start(vec![], vec![]);
            let deleted_at = Utc::now() + chrono::Duration::hours(2);
            let mut app = app_resolving_a_conflict_over_a_deleted_note(&server, &note, deleted_at);

            resolve(&mut app).unwrap();

            let kept = stored_note(&app, &note.id);
            assert_eq!(kept.content, text);
            assert!(kept.needs_sync, "{text}");
            assert_eq!(kept.modified_at, deleted_at + chrono::Duration::milliseconds(1));

            perform_sync(&mut app, false).unwrap();
            assert!(server.last_push()["notes"].as_array().unwrap().iter().any(|sent| sent["id"] == json!(note.id)));
            assert!(!stored_note(&app, &note.id).needs_sync);
        }
    }

    #[test]
    fn keeping_the_servers_side_sends_nothing_once_the_server_has_the_note_again() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_resolving_a_conflict_over_a_deleted_note(&server, &note, Utc::now());
        let mut back = remote_notes(1).remove(0);
        back["id"] = json!(note.id);
        server.script(vec![cursor_page(vec![back], "c2", false)]);
        perform_sync(&mut app, false).unwrap();
        open_conflict_resolution(&mut app, &note.id).unwrap();

        resolve_keep_server(&mut app).unwrap();

        assert!(!stored_note(&app, &note.id).needs_sync);
    }

    #[test]
    fn a_binned_note_with_an_unsent_edit_stays_in_the_bin_and_goes_again() {
        let mut app = app_connected_to(no_server());
        let note = synced_note(&app, "In agreement");
        edit_note(&app, &note.id, |note| {
            note.content = "Edited, then binned".to_string();
            note.content_hash = Some("edited-here".to_string());
        });
        NoteRepository::new(app.db.as_ref().unwrap().connection()).delete(&note.id, key()).unwrap();
        let sent = stored_note(&app, &note.id);
        let server = server_that_outranks(&sent);
        connect_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        let kept = stored_note(&app, &note.id);
        assert!(kept.deleted);
        assert!(kept.needs_sync);
        assert!(kept.modified_at > sent.modified_at);
    }

    #[test]
    fn a_change_made_while_a_pull_that_deletes_the_note_was_in_flight_is_kept() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);
        let note = synced_note(&app, "In agreement");
        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!([{ "id": note.id, "deletedAt": "2031-01-01T00:00:00Z" }]);
        server.script(vec![page]);
        let held = server.hold_next("/sync/pull");

        trigger_sync(&mut app);
        held.wait_until_reached();
        edit_note(&app, &note.id, |note| note.content = "Edited while the pull was out".to_string());
        held.release();
        finish_background_sync_now(&mut app);

        let stored = stored_note(&app, &note.id);
        assert!(!stored.deleted);
        assert!(stored.needs_sync);
        assert_eq!(stored.content, "Edited while the pull was out");
    }

    #[test]
    fn a_text_whose_note_was_deleted_meanwhile_is_saved_by_closing_the_note_or_locking() {
        use crossterm::event::{KeyCode, KeyEvent};
        for locks in [false, true] {
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_syncing_in_background(&server.endpoint);
            let note = synced_note(&app, "In agreement");
            let mut page = cursor_page(vec![], "c1", false);
            page["deletions"] = json!([{ "id": note.id, "deletedAt": "2031-01-01T00:00:00Z" }]);
            server.script(vec![page]);

            super::super::notes::load_notes(&mut app).unwrap();
            app.handle_key(KeyEvent::from(KeyCode::Char('t'))).unwrap();
            app.handle_key(KeyEvent::from(KeyCode::Esc)).unwrap();
            app.note_input = "Typed for an hour".to_string();
            trigger_sync(&mut app);
            finish_background_sync_now(&mut app);
            assert!(app.notes.is_empty(), "the list doesn't have it any more");

            app.settings.sync_enabled = false;
            let (path, password) = (app.db_path.clone(), app.unlock_password.clone().unwrap());
            if locks { app.lock() } else { app.handle_key(KeyEvent::from(KeyCode::Char('q'))).unwrap() }
            let db = Database::open(&path, &password).unwrap();
            let texts: Vec<String> = NoteRepository::new(db.connection()).list(false, key()).unwrap().into_iter().map(|note| note.content).collect();
            assert_eq!(texts, ["Typed for an hour"], "locks: {locks}");
            assert_eq!(app.error.as_deref(), Some(t!("note.deleted_saved_as_new").as_ref()));
        }
    }

    /// The bin is where a deletion would put it, so it stays there and stops being sent.
    #[test]
    fn a_binned_note_deleted_for_good_elsewhere_stays_in_the_bin_and_stops_being_sent() {
        let mut app = app_connected_to(no_server());
        let note = synced_note(&app, "Binned here");
        NoteRepository::new(app.db.as_ref().unwrap().connection()).delete(&note.id, key()).unwrap();
        let server = server_that_outranks(&note);
        connect_to(&app, &server);

        perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &note.id);
        assert!(stored.deleted);
        assert!(!stored.needs_sync);
    }

    /// The local side of a conflict is only here, whether or not it's marked.
    #[test]
    fn a_permanent_deletion_elsewhere_keeps_a_note_waiting_in_conflict() {
        let mut app = app_connected_to(no_server());
        let note = synced_note(&app, "My side");
        let server = server_that_outranks(&note);
        connect_to(&app, &server);
        let theirs: SyncNote = serde_json::from_value(remote_notes(1).remove(0)).unwrap();
        SyncRepository::new(app.db.as_ref().unwrap().connection())
            .set_conflict(&note.id, &conflict_from_pull(&note, &theirs)).unwrap();

        perform_sync(&mut app, false).unwrap();

        assert!(!stored_note(&app, &note.id).deleted);
    }

    /// The user is asked about the notes as they were, so an edit since is left out of a yes.
    #[test]
    fn saying_yes_to_a_large_deletion_keeps_a_note_edited_since_it_was_asked() {
        let (mut app, _server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        trigger_sync(&mut app);
        edit_note(&app, &notes[0].id, |note| note.content = "Edited since".to_string());

        apply_held_deletions(&mut app).unwrap();

        assert_eq!(bin_count(&app), MASS_DELETION_THRESHOLD - 1);
        let stored = stored_note(&app, &notes[0].id);
        assert!(!stored.deleted);
        assert!(stored.needs_sync);
    }

    #[test]
    fn saying_yes_to_a_large_deletion_keeps_a_note_that_was_edited_and_sent_since() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        trigger_sync(&mut app);
        edit_note(&app, &notes[0].id, |note| note.content = "Edited since".to_string());
        server.script(vec![cursor_page(vec![], "c2", false)]);
        perform_sync(&mut app, false).unwrap();
        assert!(!stored_note(&app, &notes[0].id).needs_sync);

        apply_held_deletions(&mut app).unwrap();

        assert_eq!(bin_count(&app), MASS_DELETION_THRESHOLD - 1);
        assert!(!stored_note(&app, &notes[0].id).deleted);
    }

    #[test]
    fn saying_yes_to_a_large_deletion_keeps_a_note_another_device_has_brought_back() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        trigger_sync(&mut app);
        let mut back = remote_notes(1).remove(0);
        back["id"] = json!(notes[0].id);
        server.script(vec![cursor_page(vec![back], "c2", false)]);
        perform_sync(&mut app, false).unwrap();

        apply_held_deletions(&mut app).unwrap();

        assert_eq!(bin_count(&app), MASS_DELETION_THRESHOLD - 1);
        assert!(!stored_note(&app, &notes[0].id).deleted);
    }

    /// A device made from a backup of `app`, and then linked to `server`.
    fn app_restored_from(app: &App, server: &StubServer) -> App {
        let password = uuid::Uuid::new_v4().to_string();
        let source = app.db.as_ref().unwrap();
        crate::vault::store_local_envelope(source.connection(), &app.crypto, &password, key()).unwrap();
        let backup = crate::backup::create_backup(source, key(), None).unwrap();

        let mut restored = app_connected_to(&server.endpoint);
        let db = restored.db.as_ref().unwrap();
        let keys = crate::backup::restore_keys(db, &backup, &password, &password).unwrap();
        assert_eq!(keys.vault_key, *key());
        crate::backup::restore_backup(db, &backup, &keys, None).unwrap();
        // The device is linked after that, but the restore mustn't have thought it had synced
        assert_eq!(sync_metadata(&restored).last_sync_at, None);
        restored.key = Some(*key());
        restored
    }

    #[test]
    fn a_restored_note_deleted_for_good_since_the_backup_goes_to_the_bin() {
        for synced_before in [true, false] {
            let (source, note) = if synced_before {
                app_that_synced("In the backup")
            } else {
                let app = app_connected_to(no_server());
                let note = pending_note(&app, "In the backup");
                (app, note)
            };
            let server = server_that_outranks(&note);
            let mut app = app_restored_from(&source, &server);

            perform_sync(&mut app, false).unwrap();

            let stored = stored_note(&app, &note.id);
            assert!(stored.deleted, "synced before the backup: {synced_before}");
            assert!(!stored.needs_sync);
            assert_eq!(stored.modified_at, note.modified_at);
        }
    }

    #[test]
    fn restored_notes_the_server_never_had_are_uploaded_with_the_bin() {
        let source = app_connected_to(no_server());
        let live = pending_note(&source, "Live");
        let binned = pending_note(&source, "Binned");
        NoteRepository::new(source.db.as_ref().unwrap().connection()).delete(&binned.id, key()).unwrap();
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_restored_from(&source, &server);

        perform_sync(&mut app, false).unwrap();

        let sent: BTreeSet<String> = server.all_pushes().iter()
            .flat_map(|push| push["notes"].as_array().unwrap().clone())
            .map(|note| note["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(sent, BTreeSet::from([live.id.clone(), binned.id.clone()]));
        assert!(!stored_note(&app, &live.id).deleted);
        assert!(stored_note(&app, &binned.id).deleted);
        assert!(!stored_note(&app, &binned.id).needs_sync);
    }

    #[test]
    fn a_restored_binned_note_deleted_for_good_since_stays_in_the_bin() {
        let source = app_connected_to(no_server());
        let note = pending_note(&source, "Binned");
        NoteRepository::new(source.db.as_ref().unwrap().connection()).delete(&note.id, key()).unwrap();
        let note = stored_note(&source, &note.id);
        let server = server_that_outranks(&note);
        let mut app = app_restored_from(&source, &server);

        perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &note.id);
        assert!(stored.deleted);
        assert!(!stored.needs_sync);
        assert_eq!(stored.modified_at, note.modified_at);
    }

    #[test]
    fn a_note_edited_after_a_restore_outlasts_its_deletion() {
        let (source, note) = app_that_synced("In the backup");
        let server = server_that_outranks(&note);
        let mut app = app_restored_from(&source, &server);
        edit_note(&app, &note.id, |note| note.content = "Edited after the restore".to_string());

        perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &note.id);
        assert!(!stored.deleted);
        assert!(stored.needs_sync);
        assert_eq!(stored.content, "Edited after the restore");
    }

    /// An edit later than the deletion beats it, so that one has to go.
    #[test]
    fn a_skipped_note_that_changed_since_stays_and_goes_again() {
        let server = StubServer::start(vec![], vec![]);
        let held = server.hold_next("/sync/push");
        let mut app = app_syncing_in_background(&server.endpoint);
        let note = pending_note(&app, "As sent");
        server.pass_over(&note.id);
        server.add_to_push_replies(json!({ "skippedDeleted": [note.id] }));

        trigger_sync(&mut app);
        held.wait_until_reached();

        let mut edited = stored_note(&app, &note.id);
        edited.content = "Edited while the push was out".to_string();
        edited.touch();
        NoteRepository::new(app.db.as_ref().unwrap().connection()).update(&edited, key()).unwrap();

        held.release();
        finish_background_sync_now(&mut app);

        let stored = stored_note(&app, &note.id);
        assert!(!stored.deleted);
        assert!(stored.needs_sync);
    }

    /// The list comes from the server, so it can't reach a note this push didn't send.
    #[test]
    fn a_server_cannot_skip_a_note_it_was_not_sent() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let sent = pending_note(&app, "Sent");
        let mut other = Note::new("Not sent".to_string());
        other.needs_sync = false;
        let db = app.db.as_ref().unwrap();
        let repo = NoteRepository::new(db.connection());
        repo.create(&other, key()).unwrap();
        repo.store_as_given(&other, key()).unwrap();
        SyncRepository::new(db.connection()).update_last_sync(Utc::now()).unwrap();
        server.add_to_push_replies(json!({ "skippedDeleted": [other.id] }));

        perform_sync(&mut app, false).unwrap();

        assert!(!stored_note(&app, &other.id).deleted);
        assert!(!stored_note(&app, &sent.id).deleted);
    }

    /// An older server sends no such list, so a note it passes over stays pending.
    #[test]
    fn a_note_an_older_server_says_nothing_about_stays_pending() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = pending_note(&app, "Passed over");
        server.pass_over(&note.id);

        let outcome = perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &note.id);
        assert!(stored.needs_sync);
        assert!(!stored.deleted);
        assert!(!outcome.clock_ahead);
    }

    /// The stub's clock is `server_time`, so a device a few years behind it isn't ahead.
    fn note_dated(app: &App, date: DateTime<Utc>) -> Note {
        let mut note = Note::new("Dated".to_string());
        note.modified_at = date;
        note.created_at = date;
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();
        note
    }

    #[test]
    fn a_note_dated_past_the_servers_clock_says_the_clock_may_be_wrong() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());
        let note = note_dated(&app, server_time(0) + chrono::Duration::hours(25));
        server.pass_over(&note.id);

        trigger_sync(&mut app);

        assert_eq!(app.error, Some(t!("sync.clock_ahead").to_string()));
        assert!(stored_note(&app, &note.id).needs_sync);
    }

    #[test]
    fn a_note_within_a_day_of_the_servers_clock_is_not_the_clocks_fault() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = note_dated(&app, server_time(0) + chrono::Duration::hours(23));
        server.pass_over(&note.id);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert!(!outcome.clock_ahead);
    }

    /// Dates on a note the server took don't matter, whatever they say.
    #[test]
    fn an_accepted_note_says_nothing_about_the_clock() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        note_dated(&app, server_time(0) + chrono::Duration::days(30));

        let outcome = perform_sync(&mut app, false).unwrap();

        assert!(!outcome.clock_ahead);
    }

    #[test]
    fn a_saved_search_dated_past_the_servers_clock_stays_pending() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let repo = SavedSearchRepository::new(db.connection());
        let mut row: SyncSavedSearch = serde_json::from_value(wire_saved_search(1, "Ahead", "x")).unwrap();
        row.modified_at = (server_time(0) + chrono::Duration::hours(25)).into();
        repo.apply_stored(&row, true, None).unwrap();

        let outcome = perform_sync(&mut app, false).unwrap();

        assert!(outcome.clock_ahead);
        let db = app.db.as_ref().unwrap();
        assert_eq!(SavedSearchRepository::new(db.connection()).pending().unwrap().len(), 1);
    }

    #[test]
    fn a_repair_fetches_what_the_server_has_and_counts_it() {
        use base64::Engine as _;
        let crypto = CryptoService::new();
        let payload = serde_json::to_vec(&crypto.encrypt_binary(b"abc", key()).unwrap()).unwrap();
        let server = StubServer::with_attachments(vec![], vec![json!({
            "id": ATTACHMENT_ID,
            "data": base64::engine::general_purpose::STANDARD.encode(payload),
        })]);
        let app = app_connected_to(&server.endpoint);
        add_note_with_attachment(&app, "reference-only.txt");
        let db = app.db.as_ref().unwrap();
        AttachmentRepository::new(db.connection()).delete(ATTACHMENT_ID).unwrap();

        assert_eq!(fetch_all_missing_blobs(&app).unwrap(), 1);
        assert_eq!(fetch_all_missing_blobs(&app).unwrap(), 0);
    }

    /// Without this, a server that always says there's more would keep a sync running.
    #[test]
    fn a_page_that_goes_nowhere_ends_the_pull() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(vec![], "c1", true), cursor_page(vec![], "c1", true)]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(cursors_sent(&server), vec![json!(""), json!("c1")]);
    }

    #[test]
    fn versions_and_deletions_are_applied_from_every_cursor_page() {
        let doomed = Note::new("Doomed".to_string());
        let version = json!({
            "versionKey": format!("{}:1", note_id(0)),
            "noteId": note_id(0),
            "version": 1,
            "createdAt": "2020-01-01T00:00:00Z",
            "syncedAt": "2020-01-01T00:00:00Z",
            "content": encrypted("Earlier"),
            "tags": [],
            "attachments": [],
            "reason": "sync",
        });
        let mut first = cursor_page(vec![], "c1", true);
        first["versions"] = json!([version]);
        first["deletions"] = json!([{ "id": doomed.id, "deletedAt": "2031-01-01T00:00:00Z" }]);

        let server = StubServer::start(vec![], vec![]);
        server.script(vec![first, cursor_page(remote_notes(1), "c2", false)]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let mut synced = doomed.clone();
        synced.needs_sync = false;
        NoteRepository::new(db.connection()).create(&synced, key()).unwrap();
        SyncRepository::new(db.connection()).update_last_sync(Utc::now()).unwrap();

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        assert!(NoteRepository::new(db.connection()).get(&doomed.id, key()).unwrap().unwrap().deleted);
        let versions = NoteVersionRepository::new(db.connection());
        assert!(versions.get_version_by_key(&format!("{}:1", note_id(0))).unwrap().is_some());
    }

    /// The cursor can't pass a version that's only held in memory, or a crash here
    /// would lose it for good.
    #[test]
    fn the_cursor_waits_for_a_version_whose_note_is_on_a_later_page() {
        let version = json!({
            "versionKey": format!("{}:1", note_id(0)),
            "noteId": note_id(0),
            "version": 1,
            "createdAt": "2020-01-01T00:00:00Z",
            "syncedAt": "2020-01-01T00:00:00Z",
            "content": encrypted("Earlier"),
            "tags": [],
            "attachments": [],
            "reason": "sync",
        });
        let mut first = cursor_page(vec![], "c1", true);
        first["versions"] = json!([version]);

        let server = StubServer::start(vec![], vec![]);
        server.script(vec![first]);
        // The note's page never arrives
        server.script_failure("500 Internal Server Error");
        let mut app = app_connected_to(&server.endpoint);

        assert!(perform_sync(&mut app, false).is_err());

        assert_eq!(sync_metadata(&app).pull_cursor, None);
    }

    #[test]
    fn a_version_whose_note_never_arrives_does_not_stop_the_pull() {
        let version = json!({
            "versionKey": format!("{}:1", note_id(7)),
            "noteId": note_id(7),
            "version": 1,
            "createdAt": "2020-01-01T00:00:00Z",
            "syncedAt": "2020-01-01T00:00:00Z",
            "content": encrypted("Earlier"),
            "tags": [],
            "attachments": [],
            "reason": "sync",
        });
        let mut only = cursor_page(vec![], "c1", false);
        only["versions"] = json!([version]);

        let server = StubServer::start(vec![], vec![]);
        server.script(vec![only]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(sync_metadata(&app).pull_cursor.as_deref(), Some("c1"));
    }

    /// Timestamp pulls can have skipped changes, and nothing can detect that afterwards.
    #[test]
    fn the_first_cursor_after_timestamps_starts_again_from_the_top() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(vec![], "c1", false), cursor_page(remote_notes(1), "c9", false)]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let repo = SyncRepository::new(db.connection());
        let mut metadata = repo.get_metadata().unwrap().unwrap();
        metadata.last_sync_at = Some(Utc::now());
        metadata.last_pull_at = Some(server_time(-5));
        repo.update_metadata(&metadata).unwrap();

        perform_sync(&mut app, false).unwrap();

        let pulls = server.all_pulls();
        assert_eq!(pulls.len(), 2);
        assert_eq!(pulls[0]["cursor"], json!(""));
        assert!(pulls[0]["lastSyncAt"].is_string());
        assert_eq!(pulls[1]["cursor"], json!(""));
        assert!(pulls[1]["lastSyncAt"].is_null());
        assert_eq!(sync_metadata(&app).pull_cursor.as_deref(), Some("c9"));
        assert_eq!(stored_note_count(&app), 1);
    }

    #[test]
    fn force_sync_starts_from_nothing_whatever_is_stored() {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(vec![], "c5", false)]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let repo = SyncRepository::new(db.connection());
        let mut metadata = repo.get_metadata().unwrap().unwrap();
        metadata.pull_cursor = Some("c4".to_string());
        metadata.last_pull_at = Some(server_time(-5));
        metadata.last_sync_at = Some(Utc::now());
        repo.update_metadata(&metadata).unwrap();

        perform_sync(&mut app, true).unwrap();

        let pulls = server.all_pulls();
        assert_eq!(pulls[0]["cursor"], json!(""));
        assert!(pulls[0]["lastSyncAt"].is_null());
    }

    #[test]
    fn known_attachments_come_from_the_blobs_this_device_holds() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        add_note_with_attachment(&app, "plain.txt");

        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.all_pulls()[0]["knownAttachmentIds"], json!([ATTACHMENT_ID]));
    }

    #[test]
    fn a_refused_deletion_stops_being_sent() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let note = Note::new("Edited elsewhere".to_string());
        note_repo.create(&note, key()).unwrap();
        note_repo.hard_delete(&note.id).unwrap();
        server.add_to_push_replies(json!({ "rejectedDeletions": [note.id] }));

        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.last_push()["deletions"][0]["id"], note.id);

        let db = app.db.as_ref().unwrap();
        assert!(NoteRepository::new(db.connection()).get_pending_deletions().unwrap().is_empty());

        let pushes_so_far = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.all_pushes().len(), pushes_so_far);
    }

    #[test]
    fn a_response_without_rejected_deletions_means_none_were() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let note = Note::new("Gone".to_string());
        note_repo.create(&note, key()).unwrap();
        note_repo.hard_delete(&note.id).unwrap();

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        assert!(NoteRepository::new(db.connection()).get_pending_deletions().unwrap().is_empty());
    }

    #[test]
    fn a_push_only_claims_lists_this_device_can_vouch_for() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());

        let written_here = Note::new("Written here".to_string());
        note_repo.create(&written_here, key()).unwrap();

        // What the migration leaves an existing note as
        let mut from_before = Note::new("From an older build".to_string());
        from_before.attachments_complete = false;
        note_repo.create(&from_before, key()).unwrap();

        perform_sync(&mut app, false).unwrap();

        let pushes = server.all_pushes();
        assert_eq!(pushes.len(), 2);
        assert_eq!(pushes[0]["attachmentsAuthoritative"], json!(true));
        assert_eq!(pushes[0]["notes"][0]["id"], json!(written_here.id));
        assert!(pushes[1]["attachmentsAuthoritative"].is_null());
        assert_eq!(pushes[1]["notes"][0]["id"], json!(from_before.id));
    }

    #[test]
    fn a_list_taken_from_the_server_can_be_vouched_for() {
        let mut notes = remote_notes(1);
        notes[0]["contentHash"] = json!("server-hash");
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let mut stale = Note::new("Stale".to_string());
        stale.id = note_id(0);
        stale.needs_sync = false;
        stale.attachments_complete = false;
        NoteRepository::new(db.connection()).create(&stale, key()).unwrap();
        SyncRepository::new(db.connection()).update_last_sync(Utc::now()).unwrap();

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note = NoteRepository::new(db.connection()).get(&note_id(0), key()).unwrap().unwrap();
        assert!(note.attachments_complete);
    }

    /// The server leaves out blobs this device has, and a reference with no blob here
    /// still has to stay on the list, or a later push would tell the server it's gone.
    #[test]
    fn a_reference_with_no_blob_stays_on_the_list() {
        let mut notes = remote_notes(1);
        notes[0]["attachments"] = json!([{
            "id": ATTACHMENT_ID, "filename": encrypted("kept.txt"), "mimeType": "text/plain", "size": 3, "data": ATTACHMENT_ID,
        }]);
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).get(&note_id(0), key()).unwrap().unwrap();
        assert_eq!(stored.attachments.len(), 1);
        assert!(stored.attachments_complete);
    }

    #[test]
    fn a_list_with_a_reference_that_cannot_be_read_is_not_vouched_for() {
        let crypto = CryptoService::new();
        let other_key = crypto.generate_master_key();
        let unreadable = serde_json::to_string(&crypto.encrypt_text("secret.txt", &other_key).unwrap()).unwrap();
        let mut notes = remote_notes(1);
        notes[0]["attachments"] = json!([{
            "id": ATTACHMENT_ID, "filename": unreadable, "mimeType": "text/plain", "size": 3, "data": ATTACHMENT_ID,
        }]);
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).get(&note_id(0), key()).unwrap().unwrap();
        assert!(stored.attachments.is_empty());
        assert!(!stored.attachments_complete);
    }

    /// A local note and a pulled note with these hashes.
    fn pair(local: (&str, Option<&str>, &[&str], bool), remote: (&str, &[&str])) -> (Note, SyncNote) {
        let (hash, parent, chain, pending) = local;
        let mut note = Note::new("Local".to_string());
        note.content_hash = Some(hash.to_string());
        note.parent_hash = parent.map(String::from);
        note.hash_chain = Some(chain.iter().map(|h| h.to_string()).collect());
        note.needs_sync = pending;

        let (remote_hash, remote_chain) = remote;
        let mut pulled: SyncNote = serde_json::from_value(remote_notes(1).remove(0)).unwrap();
        pulled.content_hash = Some(remote_hash.to_string());
        pulled.hash_chain = Some(remote_chain.iter().map(|h| h.to_string()).collect());
        (note, pulled)
    }

    #[test]
    fn the_same_note_is_left_alone_whether_or_not_an_edit_is_pending() {
        let (local, remote) = pair(("a", None, &["a"], true), ("a", &["a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Ignore);

        let (local, remote) = pair(("a", None, &["a"], false), ("a", &["a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Ignore);
    }

    #[test]
    fn a_copy_older_than_the_local_edit_keeps_the_edit() {
        // The local parent
        let (local, remote) = pair(("b", Some("a"), &["b", "a"], true), ("a", &["a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::KeepLocal);

        // Further back along the local chain
        let (local, remote) = pair(("c", Some("b"), &["c", "b", "a"], true), ("a", &["a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::KeepLocal);
    }

    #[test]
    fn a_copy_that_includes_the_local_edit_is_taken() {
        let (local, remote) = pair(("b", Some("a"), &["b", "a"], true), ("c", &["c", "b", "a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Take);
    }

    /// Sharing an ancestor doesn't make the pulled note newer. Every note's chain starts
    /// with its own hash, so this is what two edits from one parent look like.
    #[test]
    fn two_edits_from_one_parent_are_a_conflict() {
        let (local, remote) = pair(("b", Some("a"), &["b", "a"], true), ("c", &["c", "a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Conflict);
    }

    #[test]
    fn with_no_edit_pending_a_different_note_is_taken() {
        let (local, remote) = pair(("a", None, &["a"], false), ("b", &["b"]));
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Take);
    }

    /// Not every client's hash covers these, so an equal hash doesn't settle it.
    #[test]
    fn a_state_change_with_an_equal_hash_still_arrives() {
        let (local, mut remote) = pair(("a", None, &["a"], false), ("a", &["a"]));
        remote.deleted = true;
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Take);

        let (local, mut remote) = pair(("a", None, &["a"], false), ("a", &["a"]));
        remote.pinned = true;
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Take);

        // A pending edit pushes its own state instead
        let (local, mut remote) = pair(("a", None, &["a"], true), ("a", &["a"]));
        remote.deleted = true;
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Ignore);
    }

    #[test]
    fn without_hashes_the_times_protect_a_pending_edit() {
        let (mut local, mut remote) = pair(("a", None, &[], true), ("b", &[]));
        local.content_hash = None;
        remote.content_hash = None;
        remote.modified_at = (local.modified_at - chrono::Duration::days(1)).into();
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::KeepLocal);

        remote.modified_at = (local.modified_at + chrono::Duration::days(1)).into();
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Conflict);

        local.needs_sync = false;
        assert_eq!(legacy_decide_pull(&local, &remote, false), LegacyPullAction::Take);
    }

    #[test]
    fn force_sync_does_not_overwrite_a_pending_edit() {
        let (local, remote) = pair(("b", Some("a"), &["b", "a"], true), ("a", &["a"]));
        assert_eq!(legacy_decide_pull(&local, &remote, true), LegacyPullAction::KeepLocal);
    }

    /// A note this device has already seen, as a server would resend it.
    fn resent(note: &Note, text: &str) -> Value {
        let mut value = remote_notes(1).remove(0);
        value["id"] = json!(note.id);
        value["content"] = json!(encrypted(text));
        value["modifiedAt"] = json!((note.modified_at + chrono::Duration::days(1)).to_rfc3339());
        value["contentHash"] = json!("server-hash");
        value["hashChain"] = json!(["server-hash"]);
        value
    }

    /// The push is refused and the pull in the same sync delivers the server's copy.
    /// That used to replace the local edit, so the conflict screen compared two identical
    /// notes and the edit was gone.
    #[test]
    fn a_refused_note_is_not_overwritten_by_the_pull_after_it() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![resent(&note, "The server's text")], vec![]);
        server.refuse(&note.id);
        let mut app = app_connected_to(&server.endpoint);
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.rejected, 1);
        let db = app.db.as_ref().unwrap();
        let kept = NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap();
        assert_eq!(kept.content, "My edit");
        assert!(kept.needs_sync);

        open_conflict_resolution(&mut app, &note.id).unwrap();
        assert_eq!(app.conflict_local_content, "My edit");
        assert_eq!(app.conflict_server_content, "The server's text");
    }

    #[test]
    fn a_note_in_conflict_is_not_pushed_until_it_is_resolved() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        server.refuse(&note.id);
        let mut app = app_connected_to(&server.endpoint);
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        perform_sync(&mut app, false).unwrap();
        let pushes = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.all_pushes().len(), pushes);
    }

    #[test]
    fn a_pull_finds_a_conflict_a_push_never_tried() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![resent(&note, "The server's text")], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let mut local = note.clone();
        local.content_hash = Some("local-hash".to_string());
        local.hash_chain = Some(vec!["local-hash".to_string()]);
        NoteRepository::new(db.connection()).create(&local, key()).unwrap();

        // The note goes up after the pull has started, in the sense that it's still
        // pending when the server's copy lands: this server accepts nothing
        server.add_to_push_replies(json!({ "accepted": [] }));
        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.rejected, 1);
        let db = app.db.as_ref().unwrap();
        assert_eq!(NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap().content, "My edit");
        assert_eq!(SyncRepository::new(db.connection()).get_conflict_note_ids().unwrap(), vec![note.id.clone()]);
    }

    #[test]
    fn pulling_the_same_note_twice_changes_nothing_the_second_time() {
        let server = StubServer::start(vec![], vec![]);
        let mut notes = remote_notes(1);
        notes[0]["contentHash"] = json!("server-hash");
        notes[0]["hashChain"] = json!(["server-hash"]);
        server.script(vec![cursor_page(notes.clone(), "c1", false), cursor_page(notes, "c1", false)]);
        let mut app = app_connected_to(&server.endpoint);

        let first = perform_sync(&mut app, false).unwrap();
        let second = perform_sync(&mut app, false).unwrap();

        assert_eq!(first.synced, 1);
        assert_eq!(second.synced, 0);
        let db = app.db.as_ref().unwrap();
        assert_eq!(NoteVersionRepository::new(db.connection()).count_versions_for_note(&note_id(0)).unwrap(), 0);
    }

    #[test]
    fn a_pulled_note_keeps_its_hashes_and_show_preview_through_an_edit() {
        let mut notes = remote_notes(1);
        notes[0]["contentHash"] = json!("server-hash");
        notes[0]["parentHash"] = json!("older-hash");
        notes[0]["hashChain"] = json!(["server-hash", "older-hash"]);
        notes[0]["showPreview"] = json!(true);
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let mut note = note_repo.get(&note_id(0), key()).unwrap().unwrap();
        assert_eq!(note.content_hash.as_deref(), Some("server-hash"));
        assert_eq!(note.show_preview, Some(true));

        note.content = "Edited here".to_string();
        note.touch();
        note_repo.update(&note, key()).unwrap();
        perform_sync(&mut app, false).unwrap();

        let pushed = &server.last_push()["notes"][0];
        assert_eq!(pushed["showPreview"], json!(true));
        assert_eq!(pushed["parentHash"], json!("server-hash"));
        assert_eq!(pushed["hashChain"][1], json!("server-hash"));
        assert_eq!(pushed["hashChain"][2], json!("older-hash"));
        assert_ne!(pushed["contentHash"], json!("server-hash"));
    }

    #[test]
    fn a_pushed_hash_gives_the_server_nothing_to_guess_at() {
        use sha2::{Digest, Sha256};
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = Note::new("My PIN is 1234".to_string());
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        perform_sync(&mut app, false).unwrap();

        let pushed = server.last_push()["notes"][0]["contentHash"].as_str().unwrap().to_string();
        let unkeyed = {
            let mut hasher = Sha256::new();
            hasher.update(note.content.as_bytes());
            general_purpose::STANDARD.encode(hasher.finalize())
        };
        assert_ne!(pushed, unkeyed);
        assert_ne!(pushed, CryptoService::new().compute_content_hash(&note, &[0u8; 32]));
    }

    #[test]
    fn a_note_without_a_change_is_not_pushed_again() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = Note::new("Once".to_string());
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        perform_sync(&mut app, false).unwrap();
        let pushes = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.all_pushes().len(), pushes);
        let db = app.db.as_ref().unwrap();
        assert!(!NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap().needs_sync);
    }

    /// Modified_at used to pick what to push, so a change saved with an older timestamp
    /// never went. Keep Both was one such change.
    #[test]
    fn a_change_with_an_old_timestamp_is_still_pushed() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        perform_sync(&mut app, false).unwrap();

        let mut note = Note::new("Old date".to_string());
        note.modified_at = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["notes"][0]["id"], json!(note.id));
    }

    #[test]
    fn a_blob_goes_up_once() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = add_note_with_attachment(&app, "plain.txt");

        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.last_push()["attachments"].as_array().unwrap().len(), 1);

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let mut edited = note_repo.get(&note.id, key()).unwrap().unwrap();
        edited.content = "Edited".to_string();
        edited.touch();
        note_repo.update(&edited, key()).unwrap();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["attachments"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn a_missing_blob_the_server_warns_about_goes_again() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = add_note_with_attachment(&app, "plain.txt");
        server.add_to_push_replies(json!({
            "attachmentWarnings": [{ "noteId": note.id, "attachmentIds": [ATTACHMENT_ID] }],
        }));

        perform_sync(&mut app, false).unwrap();

        let repair = server.last_push();
        assert_eq!(repair["notes"], json!([]));
        assert_eq!(repair["attachments"][0]["id"], json!(ATTACHMENT_ID));
    }

    #[test]
    fn a_note_whose_blobs_exceed_the_limit_together_syncs() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(5 * 1024 * 1024);
        let mut app = app_connected_to(&server.endpoint);
        let (note, mut ids) = add_note_with_blobs(&app, &[1_300_000; 3]);
        perform_sync(&mut app, false).unwrap();
        let pushes = server.all_pushes();
        let notes: Vec<usize> = pushes.iter().map(|p| p["notes"].as_array().unwrap().len()).collect();
        assert_eq!(notes, vec![1, 0, 0]);
        assert_eq!(pushes[0]["notes"][0]["attachments"].as_array().unwrap().len(), 3);
        assert_eq!(pushes[0]["attachmentsAuthoritative"], json!(true));
        assert_ne!(pushes[1]["attachmentsAuthoritative"], json!(true));
        ids.sort();
        assert_eq!(sent_blobs(&pushes), ids);
        assert!(!stored_note(&app, &note.id).needs_sync);
    }

    #[test]
    fn a_failure_part_way_sends_only_the_blobs_still_to_go() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        add_note_with_blobs(&app, &[1_300_000; 3]);
        *server.fail_blob_pushes.lock().unwrap() = true;
        let failure = perform_sync(&mut app, false).unwrap().blob_failure.expect("the sync failed");
        assert!(failure.contains("500"), "{failure}");
        assert_eq!(server.all_pushes().len(), 1);
        *server.fail_blob_pushes.lock().unwrap() = false;
        assert_eq!(perform_sync(&mut app, false).unwrap().blob_failure, None);
        let later = &server.all_pushes()[1..];
        assert!(later.iter().all(|p| p["notes"] == json!([])));
        assert_eq!(sent_blobs(later).len(), 2);
    }

    /// On either thread, and whether the note is new or the server lost its file.
    #[test]
    fn a_file_that_does_not_arrive_fails_the_sync_but_not_the_pull() {
        for (in_background, is_repair) in [(true, false), (false, false), (true, true), (false, true)] {
            let server = StubServer::start(remote_notes(1), vec![]);
            let mut app = app_syncing_in_background(&server.endpoint);
            app.sync_in_background = in_background;
            let (note, ids) = add_note_with_blobs(&app, &[if is_repair { 16 } else { 3_000_000 }]);
            if is_repair {
                server.add_to_push_replies(json!({
                    "attachmentWarnings": [{ "noteId": note.id, "attachmentIds": [ids[0]] }],
                }));
            }
            *server.fail_blob_pushes.lock().unwrap() = true;

            trigger_sync(&mut app);
            if in_background {
                finish_background_sync_now(&mut app);
            }

            let error = app.error.clone().expect("the user is told");
            assert!(error.starts_with("Sync failed: ") && error.contains("500"));
            assert_eq!(app.sync_status, Some(error));
            assert_eq!(app.notes.len(), 2, "what was pulled is on screen");
            let connection = app.db.as_ref().unwrap().connection();
            assert_eq!(AttachmentRepository::new(connection).list_owed().unwrap(), ids);
        }
    }

    #[test]
    fn a_file_too_large_on_its_own_is_named_and_the_rest_syncs() {
        let server = StubServer::start(remote_notes(1), vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024 * 1024);
        let mut app = app_connected_to(&server.endpoint);
        let (note, _) = add_note_with_blobs(&app, &[1_300_000, 16]);
        let outcome = perform_sync(&mut app, false).unwrap();
        assert_eq!(outcome.refused_attachments, vec!["file-0.png".to_string()]);
        assert_eq!(outcome.refused_notes, 0);
        assert!(!stored_note(&app, &note.id).needs_sync);
        assert_eq!(stored_note_count(&app), 2);
    }

    #[test]
    fn a_note_too_large_without_its_files_does_not_stop_the_others() {
        let server = StubServer::start(remote_notes(1), vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let large = pending_note(&app, "Too large");
        let other = pending_note(&app, "Small");
        server.refuse_as_too_large.lock().unwrap().insert(large.id.clone());

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.refused_notes, 1);
        assert!(outcome.refused_attachments.is_empty());
        assert!(stored_note(&app, &large.id).needs_sync);
        assert!(!stored_note(&app, &other.id).needs_sync);
        assert_eq!(stored_note_count(&app), 3);
    }

    /// Going without its files only helps a note that was sent with some.
    #[test]
    fn a_refused_note_is_only_tried_again_if_that_makes_it_smaller() {
        for (sizes, tries) in [(&[][..], 1), (&[16][..], 2)] {
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_connected_to(&server.endpoint);
            let (note, _) = add_note_with_blobs(&app, sizes);
            server.refuse_as_too_large.lock().unwrap().insert(note.id);

            assert_eq!(perform_sync(&mut app, false).unwrap().refused_notes, 1);

            assert_eq!(server.too_large().len(), tries);
            assert!(server.all_pushes().is_empty());
        }
    }

    /// Every blob in a vault older than the column says 0, sent or not.
    #[test]
    fn a_blob_from_before_uploads_were_tracked_is_not_owed() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let (note, ids) = add_note_with_blobs(&app, &[16]);
        perform_sync(&mut app, false).unwrap();
        let connection = app.db.as_ref().unwrap().connection();
        connection.execute("UPDATE attachments SET pushed = 0 WHERE id = ?1", [&ids[0]]).unwrap();

        perform_sync(&mut app, false).unwrap();

        assert!(!stored_note(&app, &note.id).needs_sync);
        assert_eq!(server.all_pushes().len(), 1);
    }

    /// Two files are still to go when one of them is purged, while the other is on its way.
    #[test]
    fn an_owed_blob_that_is_gone_when_its_turn_comes_is_dropped() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);
        let (_, ids) = add_note_with_blobs(&app, &[1_300_000; 3]);
        *server.fail_blob_pushes.lock().unwrap() = true;
        trigger_sync(&mut app);
        finish_background_sync_now(&mut app);
        *server.fail_blob_pushes.lock().unwrap() = false;

        let owed = AttachmentRepository::new(app.db.as_ref().unwrap().connection()).list_owed().unwrap();
        assert_eq!(owed, ids[1..]);
        assert!(app.error.take().is_some());

        let held = server.hold_next("/sync/push");
        trigger_sync(&mut app);
        held.wait_until_reached();
        AttachmentRepository::new(app.db.as_ref().unwrap().connection()).delete(&ids[2]).unwrap();
        held.release();
        finish_background_sync_now(&mut app);

        let later = &server.all_pushes()[1..];
        assert_eq!(later.len(), 1);
        assert_eq!(sent_blobs(later), vec![ids[1].clone()]);
        assert_eq!(app.error, None);
    }

    /// A vault with a synced note that still owes the server its only file.
    fn app_owing_a_blob(server: &StubServer) -> (App, Note, String) {
        let mut app = app_connected_to(&server.endpoint);
        let (note, ids) = add_note_with_blobs(&app, &[3_000_000]);
        *server.fail_blob_pushes.lock().unwrap() = true;
        perform_sync(&mut app, false).unwrap();
        *server.fail_blob_pushes.lock().unwrap() = false;
        assert!(!stored_note(&app, &note.id).needs_sync);
        assert!(sent_blobs(&server.all_pushes()).is_empty());
        (app, note, ids[0].clone())
    }

    #[test]
    fn a_binned_note_keeps_its_owed_blob_until_it_is_restored() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, id) = app_owing_a_blob(&server);

        edit_note(&app, &note.id, |note| {
            note.deleted = true;
            note.deleted_at = Some(Utc::now());
        });
        perform_sync(&mut app, false).unwrap();
        perform_sync(&mut app, false).unwrap();
        assert!(!stored_note(&app, &note.id).needs_sync);
        assert!(sent_blobs(&server.all_pushes()).is_empty());

        edit_note(&app, &note.id, |note| {
            note.deleted = false;
            note.deleted_at = None;
        });
        perform_sync(&mut app, false).unwrap();
        assert_eq!(sent_blobs(&server.all_pushes()), vec![id]);
    }

    /// Small enough to go with the note, were the note not in the bin.
    #[test]
    fn a_binned_note_does_not_take_a_small_owed_blob_with_it() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let (note, ids) = add_note_with_blobs(&app, &[16]);
        perform_sync(&mut app, false).unwrap();
        AttachmentRepository::new(app.db.as_ref().unwrap().connection()).mark_owed(&ids[0]).unwrap();

        edit_note(&app, &note.id, |note| {
            note.deleted = true;
            note.deleted_at = Some(Utc::now());
        });
        perform_sync(&mut app, false).unwrap();

        assert!(sent_blobs(&server.all_pushes()[1..]).is_empty());
    }

    /// The version made when the note was accepted lists it, and goes with the edit.
    #[test]
    fn an_owed_blob_history_still_holds_is_sent() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, id) = app_owing_a_blob(&server);

        edit_note(&app, &note.id, |note| note.attachments.clear());
        perform_sync(&mut app, false).unwrap();

        assert_eq!(sent_blobs(&server.all_pushes()), vec![id.clone()]);
        assert!(AttachmentRepository::new(app.db.as_ref().unwrap().connection()).is_pushed(&id).unwrap());
    }

    #[test]
    fn an_owed_blob_nothing_holds_is_not_sent() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, id) = app_owing_a_blob(&server);

        edit_note(&app, &note.id, |note| note.attachments.clear());
        app.db.as_ref().unwrap().connection()
            .execute("DELETE FROM note_versions WHERE note_id = ?1", [&note.id])
            .unwrap();
        perform_sync(&mut app, false).unwrap();

        assert!(!stored_note(&app, &note.id).needs_sync);
        assert!(sent_blobs(&server.all_pushes()).is_empty());
        assert!(AttachmentRepository::new(app.db.as_ref().unwrap().connection()).is_owed(&id).unwrap());
    }

    /// The server only has a version once it has accepted its note.
    #[test]
    fn an_owed_blob_waits_until_the_server_has_the_version_that_holds_it() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, id) = app_owing_a_blob(&server);

        edit_note(&app, &note.id, |note| note.attachments.clear());
        server.refuse(&note.id);
        assert_eq!(perform_sync(&mut app, false).unwrap().rejected, 1);
        assert!(sent_blobs(&server.all_pushes()).is_empty());
        assert!(AttachmentRepository::new(app.db.as_ref().unwrap().connection()).is_owed(&id).unwrap());

        server.refuse.lock().unwrap().clear();
        open_conflict_resolution(&mut app, &note.id).unwrap();
        resolve_keep_local(&mut app).unwrap();
        perform_sync(&mut app, false).unwrap();
        assert_eq!(sent_blobs(&server.all_pushes()), vec![id]);
    }

    #[test]
    fn a_binned_notes_version_held_blob_waits() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, id) = app_owing_a_blob(&server);

        edit_note(&app, &note.id, |note| {
            note.attachments.clear();
            note.deleted = true;
            note.deleted_at = Some(Utc::now());
        });
        perform_sync(&mut app, false).unwrap();
        perform_sync(&mut app, false).unwrap();
        assert!(!stored_note(&app, &note.id).needs_sync);
        assert!(sent_blobs(&server.all_pushes()).is_empty());

        edit_note(&app, &note.id, |note| {
            note.deleted = false;
            note.deleted_at = None;
        });
        perform_sync(&mut app, false).unwrap();
        assert_eq!(sent_blobs(&server.all_pushes()), vec![id]);
    }

    #[test]
    fn a_quota_reached_among_owed_blobs_leaves_the_rest_owed() {
        let server = StubServer::start(remote_notes(1), vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let (_, ids) = add_note_with_blobs(&app, &[1_300_000; 4]);
        server.script_blob_pushes(&["200 OK", "507 Insufficient Storage"]);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert!(outcome.quota_exceeded);
        assert!(outcome.refused_attachments.is_empty());
        assert_eq!(stored_note_count(&app), 2);
        let owed = AttachmentRepository::new(app.db.as_ref().unwrap().connection()).list_owed().unwrap();
        assert_eq!(owed, ids[2..]);
    }

    #[test]
    fn a_refused_blob_stays_in_the_outcome_but_is_not_uploaded_every_time() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_connected_to(&server.endpoint);
        let (note, _) = add_note_with_blobs(&app, &[2048]);
        let names = vec!["file-0.png".to_string()];
        assert_eq!(perform_sync(&mut app, false).unwrap().refused_attachments, names);
        let uploads = server.too_large().len();

        assert_eq!(perform_sync(&mut app, false).unwrap().refused_attachments, names);
        edit_note(&app, &note.id, |note| note.content = "Edited".to_string());
        assert_eq!(perform_sync(&mut app, false).unwrap().refused_attachments, names);
        assert!(!stored_note(&app, &note.id).needs_sync);
        assert_eq!(server.too_large().len(), uploads);

        assert_eq!(perform_sync(&mut app, true).unwrap().refused_attachments, names);
        assert_eq!(server.too_large().len(), uploads + 1);

        *server.upload_limit.lock().unwrap() = None;
        assert!(perform_sync(&mut app, true).unwrap().refused_attachments.is_empty());
        assert_eq!(sent_blobs(&server.all_pushes()).len(), 1);
    }

    #[test]
    fn a_refused_blob_only_history_holds_is_retried_without_a_message() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_connected_to(&server.endpoint);
        let (note, ids) = add_note_with_blobs(&app, &[2048]);
        assert_eq!(perform_sync(&mut app, false).unwrap().refused_attachments.len(), 1);
        let is_owed = |app: &App| {
            AttachmentRepository::new(app.db.as_ref().unwrap().connection()).is_owed(&ids[0]).unwrap()
        };

        edit_note(&app, &note.id, |note| note.attachments.clear());
        let uploads = server.too_large().len();
        assert!(perform_sync(&mut app, false).unwrap().refused_attachments.is_empty());
        assert_eq!(server.too_large().len(), uploads, "still held back");
        assert!(is_owed(&app));

        // Tried again, and refused again
        assert!(perform_sync(&mut app, true).unwrap().refused_attachments.is_empty());
        assert_eq!(server.too_large().len(), uploads + 1);
        assert!(is_owed(&app));

        *server.upload_limit.lock().unwrap() = None;
        assert!(perform_sync(&mut app, true).unwrap().refused_attachments.is_empty());
        assert_eq!(sent_blobs(&server.all_pushes()), ids);
    }

    #[test]
    fn a_refused_blob_is_named_even_if_a_later_one_fails() {
        for (status, stops_the_sync) in [("500 Internal Server Error", false), ("503 Service Unavailable", true)] {
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_connected_to(&server.endpoint);
            app.settings.sync_enabled = true;
            app.settings.sync_endpoint = Some(server.endpoint.clone());
            add_note_with_blobs(&app, &[3_000_000, 3_000_000]);
            server.script_blob_pushes(&["413 Payload Too Large", status]);

            trigger_sync(&mut app);

            let error = app.error.clone().unwrap();
            assert!(error.contains(t!("sync.refused_attachments", names = "file-0.png").as_ref()));
            assert!(!error.contains("file-1.png"));
            // Still the error it was, so automatic syncs wait as the server asked
            assert_eq!(app.sync_paused_until.is_some(), stops_the_sync);
        }
    }

    #[test]
    fn everything_too_large_is_shown() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());
        add_note_with_blobs(&app, &[2048, 2048]);
        let large = pending_note(&app, "Too large");
        server.refuse_as_too_large.lock().unwrap().insert(large.id);

        trigger_sync(&mut app);

        assert_eq!(app.error, Some(format!(
            "{} {}",
            t!("sync.refused_attachments", names = "file-0.png, file-1.png"),
            t!("sync.refused_notes", count = 1),
        )));
    }

    /// The status bar is one line, so what comes first is what's sure to be read.
    #[test]
    fn everything_a_sync_has_to_say_is_said_worst_first() {
        let refused = t!("sync.refused_attachments", names = "big.png").to_string();
        let clock = t!("sync.clock_ahead").to_string();
        let quota = t!("sync.quota_exceeded").to_string();
        let skipped = t!("sync.skipped_notes", count = 2).to_string();
        let failed = "Sync failed: no answer".to_string();
        let too_large = SyncOutcome {
            refused_attachments: vec!["big.png".to_string()],
            refusals_due: true,
            ..Default::default()
        };

        for (outcome, expected) in [
            (SyncOutcome { clock_ahead: true, ..too_large.clone() }, vec![&clock, &refused]),
            (SyncOutcome { quota_exceeded: true, ..too_large.clone() }, vec![&quota, &refused]),
            (SyncOutcome { skipped: 2, ..too_large.clone() }, vec![&skipped, &refused]),
            (
                SyncOutcome {
                    blob_failure: Some("no answer".to_string()),
                    clock_ahead: true,
                    quota_exceeded: true,
                    skipped: 2,
                    ..too_large
                },
                vec![&failed, &clock, &quota, &skipped, &refused],
            ),
        ] {
            let mut app = app_connected_to("http://127.0.0.1");
            let expected = expected.into_iter().map(String::as_str).collect::<Vec<_>>().join(" ");
            report_finished_sync(&mut app, &outcome, false, None);
            assert_eq!(app.error, Some(expected.clone()));

            // Said once per unlock, so it can't be what's cut off
            report_finished_sync(&mut app, &outcome, false, Some("The key differs.".to_string()));
            assert_eq!(app.error, Some(format!("The key differs. {expected}")));
        }
    }

    #[test]
    fn a_failure_to_reload_notes_is_not_hidden_by_a_refusal() {
        let mut app = app_connected_to("http://127.0.0.1");
        app.db.as_ref().unwrap().connection().execute_batch("DROP TABLE notes").unwrap();
        let outcome = SyncOutcome { refused_notes: 1, refusals_due: true, ..Default::default() };

        report_finished_sync(&mut app, &outcome, false, None);

        let error = app.error.clone().unwrap();
        assert!(error.starts_with("Sync succeeded but failed to reload notes"), "{error}");
        assert!(error.ends_with(t!("sync.refused_notes", count = 1).as_ref()), "{error}");
    }

    #[test]
    fn a_refused_blob_is_tried_and_mentioned_again_after_an_hour() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_connected_to(&server.endpoint);
        add_note_with_blobs(&app, &[2048]);
        let start = Instant::now();
        let minutes = |count: u64| start + Duration::from_secs(count * 60);

        assert!(perform_sync_at(&mut app, false, start).unwrap().too_large_message().is_some());
        let uploads = server.too_large().len();

        let quiet = perform_sync_at(&mut app, false, minutes(59)).unwrap();
        assert_eq!(quiet.refused_attachments, vec!["file-0.png".to_string()]);
        assert_eq!(quiet.too_large_message(), None);
        assert_eq!(server.too_large().len(), uploads);

        assert!(perform_sync_at(&mut app, false, minutes(60)).unwrap().too_large_message().is_some());
        assert_eq!(server.too_large().len(), uploads + 1);
        assert_eq!(perform_sync_at(&mut app, false, minutes(61)).unwrap().too_large_message(), None);

        // Asked for by the user, so it's tried and answered at once
        assert!(perform_sync_at(&mut app, true, minutes(62)).unwrap().too_large_message().is_some());
        assert_eq!(server.too_large().len(), uploads + 2);
    }

    /// The lock takes the message off the screen, perhaps before anyone saw it.
    #[test]
    fn a_refused_blob_is_mentioned_again_after_a_lock_but_not_uploaded() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_syncing_in_background(&server.endpoint);
        add_note_with_blobs(&app, &[2048]);
        trigger_sync(&mut app);
        finish_background_sync_now(&mut app);
        let refusal = t!("sync.refused_attachments", names = "file-0.png").to_string();
        assert_eq!(app.error, Some(refusal.clone()));
        let uploads = server.too_large().len();

        let password = app.unlock_password.clone().unwrap();
        app.lock();
        assert_eq!(app.error, None);
        app.db = Some(Database::open(&app.db_path, &password).unwrap());
        app.key = Some(*key());

        assert_eq!(perform_sync(&mut app, false).unwrap().too_large_message(), Some(refusal));
        assert_eq!(server.too_large().len(), uploads);
    }

    #[test]
    fn another_refused_blob_is_mentioned_at_once_with_the_first() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_connected_to(&server.endpoint);
        let start = Instant::now();
        add_note_with_blobs(&app, &[2048]);
        perform_sync_at(&mut app, false, start).unwrap();

        add_note_with_blobs(&app, &[16, 2048]);
        let outcome = perform_sync_at(&mut app, false, start).unwrap();

        assert_eq!(
            outcome.too_large_message(),
            Some(t!("sync.refused_attachments", names = "file-0.png, file-1.png").to_string()),
        );
    }

    /// Blobs aren't sent once the quota stops a note, but one refused earlier is known.
    #[test]
    fn a_quota_reached_among_notes_does_not_drop_the_names_already_known() {
        let server = StubServer::start(vec![], vec![]);
        *server.upload_limit.lock().unwrap() = Some(1024);
        let mut app = app_connected_to(&server.endpoint);
        add_note_with_blobs(&app, &[2048]);
        let start = Instant::now();
        perform_sync_at(&mut app, false, start).unwrap();

        *server.quota_full.lock().unwrap() = true;
        pending_note(&app, "Waiting for room");
        let outcome = perform_sync_at(&mut app, false, start).unwrap();

        assert!(outcome.quota_exceeded);
        assert_eq!(outcome.refused_attachments, vec!["file-0.png".to_string()]);
    }

    #[test]
    fn a_version_goes_up_once() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = add_note_with_attachment(&app, "plain.txt");
        let db = app.db.as_ref().unwrap();
        NoteVersionRepository::new(db.connection())
            .create_version(&note, Utc::now(), VersionReason::Sync, key())
            .unwrap();

        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.last_push()["versions"].as_array().unwrap().len(), 1);

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let mut edited = note_repo.get(&note.id, key()).unwrap().unwrap();
        edited.content = "Edited".to_string();
        edited.touch();
        note_repo.update(&edited, key()).unwrap();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["versions"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn a_large_vault_is_pushed_in_batches() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        for i in 0..250 {
            note_repo.create(&Note::new(format!("Note {i}")), key()).unwrap();
        }

        perform_sync(&mut app, false).unwrap();

        let sizes: Vec<usize> = server.all_pushes().iter()
            .map(|push| push["notes"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, vec![100, 100, 50]);
    }

    #[test]
    fn a_failed_batch_leaves_later_notes_pending() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        for i in 0..101 {
            note_repo.create(&Note::new(format!("Note {i}")), key()).unwrap();
        }
        server.fail_next("500 Internal Server Error");

        assert!(perform_sync(&mut app, false).is_err());

        let db = app.db.as_ref().unwrap();
        assert_eq!(NoteRepository::new(db.connection()).get_pending(key()).unwrap().notes.len(), 101);
    }

    /// Writers differ: web and Android push all of a version's tags in one ciphertext.
    #[test]
    fn a_version_keeps_its_tags_in_either_wire_format() {
        let as_one = encrypted(r#"["alpha","beta"]"#);
        let each_alone = [encrypted(r#""gamma""#), encrypted(r#""delta""#)];
        let version = |number: i32, tags: Value| json!({
            "versionKey": format!("{}:{number}", note_id(0)),
            "noteId": note_id(0),
            "version": number,
            "createdAt": "2020-01-01T00:00:00Z",
            "syncedAt": "2020-01-01T00:00:00Z",
            "content": encrypted("Earlier"),
            "tags": tags,
            "attachments": [],
            "reason": "sync",
        });
        let server = StubServer::start(remote_notes(1), vec![version(1, json!([as_one])), version(2, json!(each_alone))]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let versions = NoteVersionRepository::new(db.connection());
        assert_eq!(versions.get_version(&note_id(0), 1, key()).unwrap().unwrap().tags, vec!["alpha", "beta"]);
        assert_eq!(versions.get_version(&note_id(0), 2, key()).unwrap().unwrap().tags, vec!["gamma", "delta"]);
    }

    /// A deletion that lost: the local edit is newer, so it stays and comes back.
    #[test]
    fn an_edit_after_a_deletion_survives_it() {
        let note = Note::new("Edited after".to_string());
        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!([{
            "id": note.id,
            "deletedAt": (note.modified_at - chrono::Duration::days(1)).to_rfc3339(),
        }]);
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![page]);
        server.add_to_push_replies(json!({ "accepted": [] }));
        let mut app = app_connected_to(&server.endpoint);
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        assert!(NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().is_some());
    }

    #[test]
    fn being_told_to_wait_holds_off_automatic_syncs() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());
        app.settings.auto_sync_interval_minutes = 1;
        server.fail_next("429 Too Many Requests\r\nRetry-After: 900");

        // Nothing to push, so the pull meets the 429
        trigger_sync(&mut app);

        let until = app.sync_paused_until.expect("should be told to wait");
        let wait = until.saturating_duration_since(Instant::now());
        assert!(wait > Duration::from_secs(800) && wait <= Duration::from_secs(900), "{wait:?}");

        app.last_auto_sync = None;
        let requests_before = server.all_pulls().len();
        app.check_auto_sync();
        assert_eq!(server.all_pulls().len(), requests_before);
    }

    #[test]
    fn a_server_cannot_hold_this_device_off_for_ever() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());
        server.fail_next("429 Too Many Requests\r\nRetry-After: 999999999");

        trigger_sync(&mut app);

        let wait = app.sync_paused_until.unwrap().saturating_duration_since(Instant::now());
        assert!(wait <= Duration::from_secs(MAX_RETRY_AFTER_SECONDS));
    }

    /// 403 means the account is disabled, not that the device is gone. Reactivating the
    /// account brings the key back, so it has to survive.
    #[test]
    fn a_disabled_account_keeps_its_credentials_and_stops_syncing() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());
        server.fail_next("403 Forbidden");

        trigger_sync(&mut app);

        assert!(app.error.as_ref().unwrap().contains(t!("sync.account_deactivated").as_ref()));
        assert!(sync_metadata(&app).api_key.is_some());
        assert!(app.sync_paused_until.is_some());
    }

    #[test]
    fn a_sync_delivers_a_rewrap_it_still_owes() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let user_id = "b3c1f5a2-8f0e-4c55-9d52-2f6a1c0e7a11";
        let wrapping_key = crypto.derive_wrapping_key(&old_password, user_id).unwrap();
        let old_blob = serde_json::to_string(&crypto.wrap_master_key(&wrapping_key, key()).unwrap()).unwrap();

        let server = StubServer::start(vec![], vec![]);
        *server.wrapped_key.lock().unwrap() = Some(old_blob.clone());
        let mut app = app_connected_to(&server.endpoint);
        let db = app.db.as_ref().unwrap();
        let repo = SyncRepository::new(db.connection());
        let mut metadata = repo.get_metadata().unwrap().unwrap();
        metadata.user_id = Some(user_id.to_string());
        metadata.last_sync_at = Some(Utc::now());
        metadata.server_key_seen = Some(crypto.hash(&old_blob));
        metadata.server_key_stale = true;
        repo.update_metadata(&metadata).unwrap();
        app.unlock_password = Some(zeroize::Zeroizing::new(new_password.clone()));

        perform_sync(&mut app, false).unwrap();

        let metadata = sync_metadata(&app);
        assert!(!metadata.server_key_stale);
        let blob = server.wrapped_key.lock().unwrap().clone().unwrap();
        assert_ne!(blob, old_blob);
        let wrapped: EncryptedData = serde_json::from_str(&blob).unwrap();
        let wrapping_key = crypto.derive_wrapping_key(&new_password, user_id).unwrap();
        assert_eq!(&crypto.unwrap_master_key(&wrapping_key, &wrapped).unwrap(), key());
    }

    /// The keys of the versions of a note the server is still to be sent.
    fn unpushed_versions(app: &App, note_id: &str) -> Vec<String> {
        NoteVersionRepository::new(app.db.as_ref().unwrap().connection())
            .get_unpushed_versions(note_id, key())
            .unwrap()
            .into_iter()
            .map(|version| version.version_key)
            .collect()
    }

    /// The keys of a note's versions in a push.
    fn sent_versions(push: &Value, note_id: &str) -> Vec<String> {
        push["versions"].as_array().unwrap().iter()
            .filter(|version| version["noteId"] == json!(note_id))
            .map(|version| version["versionKey"].as_str().unwrap().to_string())
            .collect()
    }

    /// A synced note, edited since, with a version the server hasn't got.
    fn edited_note_with_a_version(app: &mut App, text: &str) -> (Note, Vec<String>) {
        let note = pending_note(app, text);
        perform_sync(app, false).unwrap();
        edit_note(app, &note.id, |note| note.content.push_str(", edited"));
        let versions = unpushed_versions(app, &note.id);
        assert_eq!(versions.len(), 1);
        (note, versions)
    }

    fn accepted_token(app: &App, id: &str) -> Option<String> {
        NoteRepository::new(app.db.as_ref().unwrap().connection()).accepted_token(id).unwrap()
    }

    #[test]
    fn a_refused_hash_is_never_the_accepted_token() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = pending_note(&app, "First");
        perform_sync(&mut app, false).unwrap();
        let first = accepted_token(&app, &note.id);
        assert!(first.is_some());
        assert_eq!(first, stored_note(&app, &note.id).content_hash);

        edit_note(&app, &note.id, |note| note.content = "Refused".to_string());
        server.refuse(&note.id);
        perform_sync(&mut app, false).unwrap();

        assert_eq!(accepted_token(&app, &note.id), first);
    }

    #[test]
    fn a_note_taken_from_the_server_brings_its_accepted_token() {
        let mut remote = remote_notes(1);
        remote[0]["contentHash"] = json!("one");
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        server.script(vec![cursor_page(remote.clone(), "c1", false)]);
        perform_sync(&mut app, false).unwrap();
        assert_eq!(accepted_token(&app, &note_id(0)).as_deref(), Some("one"));

        remote[0]["contentHash"] = json!("two");
        remote[0]["modifiedAt"] = json!("2020-01-02T00:00:00Z");
        server.script(vec![cursor_page(remote, "c2", false)]);
        perform_sync(&mut app, false).unwrap();
        assert_eq!(accepted_token(&app, &note_id(0)).as_deref(), Some("two"));

        edit_note(&app, &note_id(0), |note| note.content = "Edited here".to_string());
        assert_eq!(accepted_token(&app, &note_id(0)).as_deref(), Some("two"));
    }

    /// The bin is no longer all there is to send: the text differs from the server's.
    #[test]
    fn settling_a_conflict_takes_the_servers_token_and_ends_being_only_binned() {
        type Resolve = fn(&mut App) -> Result<()>;
        let choices: [Resolve; 3] = [
            |app| resolve_keep_local(app).map(|_| ()),
            |app| resolve_keep_server(app).map(|_| ()),
            |app| resolve_keep_both(app).map(|_| ()),
        ];
        for resolve in choices {
            let mut note = Note::new("My edit".to_string());
            note.only_binned = true;
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_resolving_a_conflict(&server, &note);
            assert_eq!(accepted_token(&app, &note.id), None);

            resolve(&mut app).unwrap();

            assert_eq!(accepted_token(&app, &note.id).as_deref(), Some("server-hash"));
            assert!(!stored_note(&app, &note.id).only_binned);
        }
    }

    /// Give a note a version from a sealed account, as a restored backup does.
    fn add_version(app: &App, note: &Note, key_in_vault: &str, number: i32, text: &str) {
        let made: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
        let versions = NoteVersionRepository::new(app.db.as_ref().unwrap().connection());
        versions.insert_version_from_sync(&crate::repository::NoteVersion {
            version_key: key_in_vault.to_string(),
            note_id: note.id.clone(),
            version: number,
            created_at: made + chrono::Duration::seconds(text.len() as i64),
            synced_at: made,
            content: text.to_string(),
            tags: vec![],
            attachments: vec![],
            syntax_language: None,
            word_wrap: None,
            show_preview: None,
            color: None,
            reason: VersionReason::Sync,
            content_hash: None,
            parent_hash: None,
            extra: Default::default(),
        }, key()).unwrap();
        versions.mark_all_unpushed().unwrap();
    }

    /// The texts of a note's history, in a stable order.
    fn history(app: &App, note_id: &str) -> Vec<String> {
        let mut texts: Vec<String> = NoteVersionRepository::new(app.db.as_ref().unwrap().connection())
            .get_versions_for_note(note_id, key()).unwrap()
            .into_iter().map(|version| version.content).collect();
        texts.sort();
        texts
    }

    /// A note at version 5 and five versions of it: one named by its number, 3, and four that
    /// only a sealed account can have made. Two of those have that number as well, one has 2
    /// to itself, and one is named by a number it doesn't have. Returns those four's keys.
    fn app_with_versions_from_a_sealed_account(server: &StubServer) -> (App, Note, Vec<String>) {
        let app = app_connected_to(&server.endpoint);
        let note = Note { version: 5, ..Note::new("Now".to_string()) };
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, key()).unwrap();
        add_version(&app, &note, &format!("{}:3", note.id), 3, "Named by its number");

        let mut sealed = vec![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            format!("{}:local:{}", note.id, uuid::Uuid::new_v4()),
            format!("{}:90", note.id),
        ];
        for (version_key, number) in sealed.iter().zip([2, 3, 3, 4]) {
            add_version(&app, &note, version_key, number, &format!("Sealed {version_key}"));
        }
        sealed.sort();
        (app, note, sealed)
    }

    /// The server knows one version by that number, and another device can have sent it.
    #[test]
    fn a_restored_version_whose_id_was_taken_never_goes_to_a_server_of_today() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = pending_note(&app, "Now");
        let own = format!("{}:3", note.id);
        add_version(&app, &note, &own, 3, "The backup's");
        let backup = {
            let db = app.db.as_ref().unwrap();
            crate::vault::store_local_envelope(db.connection(), &app.crypto, "notes password", key()).unwrap();
            let backup = crate::backup::create_backup(db, key(), None).unwrap();
            db.connection().execute("DELETE FROM note_versions", []).unwrap();
            backup
        };
        add_version(&app, &note, &own, 3, "From here");
        crate::backup::restore_backup(app.db.as_ref().unwrap(), &backup, &crate::backup::RestoreKeys::within(*key()), None).unwrap();
        let mut renamed = unpushed_versions(&app, &note.id);
        renamed.retain(|version_key| *version_key != own);
        assert_eq!(renamed.len(), 1);
        assert!(uuid::Uuid::parse_str(&renamed[0]).is_ok(), "{}", renamed[0]);

        for text in ["Later", "Later still"] {
            edit_note(&app, &note.id, |note| note.content = text.to_string());
            perform_sync(&mut app, false).unwrap();
            let push = server.last_push();
            assert!(!sent_versions(&push, &note.id).contains(&renamed[0]));
            assert!(!push.to_string().contains(&renamed[0]));
            assert!(unpushed_versions(&app, &note.id).contains(&renamed[0]), "it waits for sealed sync");
        }
        assert!(history(&app, &note.id).contains(&"The backup's".to_string()));
    }

    /// Under a number made up for it, it would take that number from the version another
    /// device makes later, whose text would then be in no history.
    #[test]
    fn a_version_not_named_by_its_number_never_goes_to_a_server_of_today() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, sealed) = app_with_versions_from_a_sealed_account(&server);
        let still_unsent = |app: &App| {
            let mut unsent = unpushed_versions(app, &note.id);
            unsent.retain(|version_key| sealed.contains(version_key));
            unsent.sort();
            unsent
        };

        perform_sync(&mut app, false).unwrap();

        // The note goes, and the version that can
        assert_eq!(sent_versions(&server.last_push(), &note.id), [format!("{}:3", note.id)]);
        assert!(!stored_note(&app, &note.id).needs_sync);
        assert!(!unpushed_versions(&app, &note.id).contains(&format!("{}:3", note.id)));
        assert_eq!(still_unsent(&app), sealed);

        // Nor later, when only what's new does
        edit_note(&app, &note.id, |note| note.content = "Later".to_string());
        perform_sync(&mut app, false).unwrap();
        assert_eq!(sent_versions(&server.last_push(), &note.id), [format!("{}:5", note.id)]);
        assert_eq!(still_unsent(&app), sealed);

        let everything = json!(server.all_pushes()).to_string();
        assert!(sealed.iter().all(|version_key| !everything.contains(version_key.as_str())));

        // They're in the history and can be restored
        app.notes = vec![stored_note(&app, &note.id)];
        app.versions_note_id = Some(note.id.clone());
        for version_key in &sealed {
            crate::ui::operations::notes::restore_version(&mut app, version_key).unwrap();
            assert_eq!(stored_note(&app, &note.id).content, format!("Sealed {version_key}"));
        }
    }

    #[test]
    fn a_pulled_version_is_stored_by_its_key_whatever_numbers_are_held() {
        let server = StubServer::start(vec![], vec![]);
        let (mut app, note, _) = app_with_versions_from_a_sealed_account(&server);
        perform_sync(&mut app, false).unwrap();
        let before = history(&app, &note.id);

        // One under a number that a sealed one has, and one this device has already
        let mut theirs = server.last_push()["versions"][0].clone();
        let known = theirs.clone();
        theirs["versionKey"] = json!(format!("{}:2", note.id));
        theirs["version"] = json!(2);
        theirs["content"] = json!(encrypted("Theirs"));
        let mut page = cursor_page(vec![], "c9", false);
        page["versions"] = json!([theirs, known]);
        server.script(vec![page]);
        perform_sync(&mut app, true).unwrap();

        let mut expected = before;
        expected.push("Theirs".to_string());
        expected.sort();
        assert_eq!(history(&app, &note.id), expected);
    }

    #[test]
    fn an_accepted_note_is_in_the_history_though_its_number_is_taken() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = pending_note(&app, "Mine");
        add_version(&app, &note, &format!("{}:{}", note.id, note.version), note.version, "Theirs");

        perform_sync(&mut app, false).unwrap();

        assert_eq!(history(&app, &note.id), ["Mine", "Theirs"]);
    }

    /// Note 0 as the web app sends it, with a hash made from its text.
    fn web_note(text: &str, version: i32, minute: usize) -> Value {
        let mut note = remote_notes(1).remove(0);
        note["content"] = json!(encrypted(text));
        note["version"] = json!(version);
        note["contentHash"] = json!(text);
        note["hashChain"] = json!([text]);
        note["modifiedAt"] = json!(format!("2020-01-01T00:{minute:02}:00Z"));
        note
    }

    /// A version of note 0 as the web app sends it.
    fn web_version(text: &str, version: i32) -> Value {
        json!({
            "versionKey": format!("{}:{version}", note_id(0)), "noteId": note_id(0), "version": version,
            "createdAt": "2020-01-01T00:30:00Z", "syncedAt": "2020-01-01T00:30:00Z", "content": encrypted(text),
            "tags": [], "attachments": [], "syntaxLanguage": "plain", "wordWrap": true, "reason": "manual-sync",
        })
    }

    /// Note 0 at version 1, with nothing unsent, whose key another state has.
    fn app_with_a_taken_number(server: &StubServer) -> App {
        let mut app = app_connected_to(&server.endpoint);
        let mut page = cursor_page(vec![web_note("Here", 1, 1)], "c1", false);
        page["versions"] = json!([web_version("Theirs", 1)]);
        server.script(vec![page]);
        perform_sync(&mut app, false).unwrap();
        app
    }

    /// Fail every version stored from now on.
    fn fail_snapshots(app: &App) {
        app.db.as_ref().unwrap().connection().execute_batch(
            "CREATE TRIGGER no_snapshots BEFORE INSERT ON note_versions
             BEGIN SELECT RAISE(ABORT, 'No room'); END",
        ).unwrap();
    }

    /// A restored note isn't marked as unsent, though no server may have its text.
    #[test]
    fn a_text_no_server_accepted_is_kept_when_a_pull_replaces_it() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_with_a_taken_number(&server);
        app.db.as_ref().unwrap().connection().execute("UPDATE notes SET synced_at = NULL", []).unwrap();
        assert!(!stored_note(&app, &note_id(0)).needs_sync);

        server.script(vec![cursor_page(vec![web_note("Elsewhere", 1, 5)], "c2", false)]);
        perform_sync(&mut app, false).unwrap();

        assert_eq!(stored_note(&app, &note_id(0)).content, "Elsewhere");
        assert_eq!(history(&app, &note_id(0)), ["Here", "Theirs"]);
    }

    /// The web app sends a note after each pause in the typing, always with one number. When
    /// the editor is left, that text becomes the next number's version.
    #[test]
    fn pulling_a_note_as_it_is_written_takes_no_number_from_its_real_versions() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let id = note_id(0);
        for (index, text) in ["Draft 1", "Draft 2", "Draft 3", "Draft 4"].into_iter().enumerate() {
            server.script(vec![cursor_page(vec![web_note(text, 1, index + 1)], &format!("c{index}"), false)]);
            perform_sync(&mut app, false).unwrap();
        }
        let mut page = cursor_page(vec![web_note("Closed B", 3, 10)], "c8", false);
        page["versions"] = json!([web_version("Closed A", 2), web_version("Closed B", 3)]);
        server.script(vec![page]);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(history(&app, &id), ["Closed A", "Closed B", "Draft 1"]);
        edit_note(&app, &id, |note| note.content = "Edited here".to_string());
        perform_sync(&mut app, false).unwrap();
        assert_eq!(sent_versions(&server.last_push(), &id), [format!("{id}:1")]);
    }

    /// Another device's history can hold a number this one reaches later.
    #[test]
    fn edits_that_meet_a_taken_number_are_all_in_the_history() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let id = note_id(0);
        let mut page = cursor_page(vec![web_note("Five", 5, 1)], "c1", false);
        page["versions"] = json!([web_version("Taken", 6)]);
        server.script(vec![page]);
        perform_sync(&mut app, false).unwrap();

        for text in ["Six", "Seven", "Eight"] {
            edit_note(&app, &id, |note| note.content = text.to_string());
            perform_sync(&mut app, false).unwrap();
        }

        assert_eq!(history(&app, &id), ["Eight", "Seven", "Six", "Taken"]);
        // The one that can't have its number stays here
        assert_eq!(sent_versions(&server.last_push(), &id), [format!("{id}:7")]);
    }

    #[test]
    fn a_version_only_this_device_has_is_never_sent_and_can_be_restored() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_with_a_taken_number(&server);
        let id = note_id(0);
        app.notes = vec![stored_note(&app, &id)];
        app.versions_note_id = Some(id.clone());
        let made = NoteVersionRepository::new(app.db.as_ref().unwrap().connection())
            .create_version(&app.notes[0], Utc::now(), VersionReason::Sync, key()).unwrap().unwrap();
        assert!(made.starts_with(&format!("{id}:local:")));

        for text in ["Later", "Later still"] {
            edit_note(&app, &id, |note| note.content = text.to_string());
            perform_sync(&mut app, true).unwrap();
        }
        assert!(!json!(server.all_pushes()).to_string().contains(":local:"));
        assert!(unpushed_versions(&app, &id).contains(&made));

        app.notes = vec![stored_note(&app, &id)];
        crate::ui::operations::notes::restore_version(&mut app, &made).unwrap();
        assert_eq!(stored_note(&app, &id).content, "Here");
    }

    /// The server's copy is built on an edit it accepted but whose reply never came.
    #[test]
    fn a_pull_keeps_the_unsent_text_it_replaces_or_does_not_replace_it() {
        for fails in [false, true] {
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_with_a_taken_number(&server);
            let id = note_id(0);
            let mut unsent = stored_note(&app, &id);
            unsent.content = "Unsent".to_string();
            unsent.content_hash = Some("Unsent".to_string());
            unsent.needs_sync = true;
            NoteRepository::new(app.db.as_ref().unwrap().connection()).store_as_given(&unsent, key()).unwrap();
            if fails {
                fail_snapshots(&app);
            }
            let mut newer = web_note("Newer", 3, 9);
            newer["hashChain"] = json!(["Newer", "Unsent"]);
            server.pass_over(&id);
            server.script(vec![cursor_page(vec![newer], "c2", false)]);

            perform_sync(&mut app, false).unwrap();

            let stored = stored_note(&app, &id);
            if fails {
                assert_eq!((stored.content.as_str(), stored.needs_sync), ("Unsent", true));
            } else {
                assert_eq!(stored.content, "Newer");
                assert_eq!(history(&app, &id), ["Theirs", "Unsent"]);
            }
        }
    }

    #[test]
    fn keeping_the_servers_side_keeps_the_text_it_replaces_though_its_number_is_taken() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_resolving_a_conflict(&server, &note);
        add_version(&app, &note, &format!("{}:{}", note.id, note.version), note.version, "Theirs");

        resolve_keep_server(&mut app).unwrap();

        assert_eq!(stored_note(&app, &note.id).content, "The server's text");
        assert_eq!(history(&app, &note.id), ["My edit", "Theirs"]);
    }

    #[test]
    fn a_snapshot_that_fails_leaves_the_conflict_and_the_text() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_resolving_a_conflict(&server, &note);
        fail_snapshots(&app);

        assert!(resolve_keep_server(&mut app).is_err());

        let stored = stored_note(&app, &note.id);
        assert_eq!((stored.content.as_str(), stored.needs_sync), ("My edit", true));
        let conflicts = SyncRepository::new(app.db.as_ref().unwrap().connection()).get_conflict_note_ids().unwrap();
        assert_eq!(conflicts, std::slice::from_ref(&note.id));
        assert!(app.conflict_note_id.is_some());
    }

    /// For a vault without versions like that, what goes to the server is what always went.
    #[test]
    fn a_version_named_by_its_number_goes_as_it_always_has() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let note = pending_note(&app, "Now");
        add_version(&app, &note, &format!("{}:1", note.id), 1, "1");
        add_version(&app, &note, &format!("{}:4", note.id), 4, "4");

        perform_sync(&mut app, false).unwrap();

        let push = server.last_push();
        let mut sent = push["versions"].as_array().unwrap().clone();
        for version in &mut sent {
            assert!(version["content"].is_string() && version["tags"].is_array());
            version["content"] = Value::Null;
        }
        let expected = |number: i32| json!({
            "versionKey": format!("{}:{number}", note.id), "noteId": note.id, "version": number,
            "createdAt": "2026-01-01T00:00:01Z", "syncedAt": "2026-01-01T00:00:00Z", "content": null,
            "tags": [], "attachments": [], "syntaxLanguage": "plain", "wordWrap": true, "showPreview": null,
            "color": null, "reason": "sync",
        });
        assert_eq!(sent, [expected(4), expected(1)]);
    }

    /// The server only stores the versions of a note it accepts.
    #[test]
    fn a_rejected_notes_versions_are_sent_again_once_it_is_accepted() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let (rejected, rejected_versions) = edited_note_with_a_version(&mut app, "Rejected");
        server.refuse(&rejected.id);
        let accepted = pending_note(&app, "Accepted");
        let db = app.db.as_ref().unwrap();
        NoteVersionRepository::new(db.connection())
            .create_version(&accepted, Utc::now(), VersionReason::Sync, key())
            .unwrap();
        let accepted_versions = unpushed_versions(&app, &accepted.id);
        assert_eq!(accepted_versions.len(), 1);

        assert_eq!(perform_sync(&mut app, false).unwrap().rejected, 1);

        let push = server.last_push();
        assert_eq!(sent_versions(&push, &rejected.id), rejected_versions);
        assert_eq!(sent_versions(&push, &accepted.id), accepted_versions);
        assert_eq!(unpushed_versions(&app, &rejected.id), rejected_versions);
        assert!(unpushed_versions(&app, &accepted.id).is_empty());

        server.refuse.lock().unwrap().clear();
        open_conflict_resolution(&mut app, &rejected.id).unwrap();
        resolve_keep_local(&mut app).unwrap();
        perform_sync(&mut app, false).unwrap();

        let push = server.last_push();
        assert_eq!(push["notes"].as_array().unwrap().len(), 1);
        let sent = sent_versions(&push, &rejected.id);
        assert!(rejected_versions.iter().all(|version| sent.contains(version)));
        let unpushed = unpushed_versions(&app, &rejected.id);
        assert!(rejected_versions.iter().all(|version| !unpushed.contains(version)));
    }

    #[test]
    fn an_unanswered_notes_versions_are_sent_again() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let (note, versions) = edited_note_with_a_version(&mut app, "Passed over");
        server.pass_over(&note.id);
        perform_sync(&mut app, false).unwrap();
        assert_eq!(unpushed_versions(&app, &note.id), versions);

        server.passed_over.lock().unwrap().clear();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(sent_versions(&server.last_push(), &note.id), versions);
    }

    #[test]
    fn an_accepted_notes_versions_are_not_sent_twice() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let (note, versions) = edited_note_with_a_version(&mut app, "Accepted");
        perform_sync(&mut app, false).unwrap();
        assert_eq!(sent_versions(&server.last_push(), &note.id), versions);

        edit_note(&app, &note.id, |note| note.content.push_str(" again"));
        perform_sync(&mut app, false).unwrap();

        assert!(!stored_note(&app, &note.id).needs_sync);
        let sent = sent_versions(&server.last_push(), &note.id);
        assert!(versions.iter().all(|version| !sent.contains(version)));
    }

    /// A conflict set up the way a refused push leaves one, and opened for resolving.
    fn app_resolving_a_conflict(server: &StubServer, note: &Note) -> App {
        server.refuse(&note.id);
        let mut app = app_connected_to(&server.endpoint);
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(note, key()).unwrap();
        perform_sync(&mut app, false).unwrap();
        server.refuse.lock().unwrap().clear();
        open_conflict_resolution(&mut app, &note.id).unwrap();
        app
    }

    #[test]
    fn keeping_mine_pushes_the_edit_on_top_of_the_server_version() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_resolving_a_conflict(&server, &note);

        resolve_keep_local(&mut app).unwrap();
        perform_sync(&mut app, false).unwrap();

        let pushed = &server.last_push()["notes"][0];
        assert_eq!(pushed["id"], json!(note.id));
        assert_eq!(pushed["parentHash"], json!("server-hash"));
        assert_eq!(pushed["hashChain"][1], json!("server-hash"));
        assert_eq!(pushed["hashChain"][2], json!("older-hash"));
    }

    /// The server keeps no version of what it has, and the other device may not have made one. A tag
    /// that can't be read is no reason to lose the text.
    #[test]
    fn keeping_mine_keeps_the_servers_side_in_the_history_of_every_device() {
        for is_tag_readable in [true, false] {
            let note = Note::new("My edit".to_string());
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_resolving_a_conflict(&server, &note);
            let sync = SyncRepository::new(app.db.as_ref().unwrap().connection());
            let mut conflict = sync.get_note_sync(&note.id).unwrap().unwrap().conflict_data.unwrap();
            let tags = ["theirs".to_string(), "too".to_string()];
            conflict.server_tags = encrypt_tags(&crate::crypto::CryptoService::new(), key(), &tags).unwrap();
            if !is_tag_readable {
                conflict.server_tags[1] = "damaged".to_string();
            }
            conflict.server_attachments = vec![AttachmentRef {
                id: ATTACHMENT_ID.to_string(),
                filename: encrypted("server.txt"),
                mime_type: "text/plain".to_string(),
                size: 3,
                data: ATTACHMENT_ID.to_string(),
            }];
            sync.set_conflict(&note.id, &conflict).unwrap();
            open_conflict_resolution(&mut app, &note.id).unwrap();

            resolve_keep_local(&mut app).unwrap();

            let history = NoteVersionRepository::new(app.db.as_ref().unwrap().connection())
                .get_versions_for_note(&note.id, key()).unwrap();
            assert_eq!(history.len(), 1);
            let theirs = &history[0];
            assert_eq!(theirs.content, "The server's text");
            assert_eq!(theirs.tags.join(" "), if is_tag_readable { "theirs too" } else { "theirs" });
            assert_eq!(theirs.attachments[0].filename, "server.txt");
            assert_eq!(theirs.version, conflict.server_version);
            assert_eq!(stored_note(&app, &note.id).content, "My edit");

            perform_sync(&mut app, false).unwrap();
            assert!(sent_versions(&server.last_push(), &note.id).contains(&theirs.version_key));
        }
    }

    /// The text that both sides started from is in the history, as this device's edit put it there.
    /// If that is still the server's, its side can differ in all else that a history shows.
    #[test]
    fn keeping_mine_keeps_a_servers_side_that_has_the_text_that_the_history_has() {
        type Change = fn(&mut ConflictData);
        let changes: [(&str, Change); 6] = [
            ("nothing", |_| {}),
            ("a file", |conflict| conflict.server_attachments = vec![AttachmentRef {
                id: ATTACHMENT_ID.to_string(),
                filename: encrypted("server.txt"),
                mime_type: "text/plain".to_string(),
                size: 3,
                data: ATTACHMENT_ID.to_string(),
            }]),
            ("the tags", |conflict| {
                conflict.server_tags = encrypt_tags(&CryptoService::new(), key(), &["theirs".to_string()]).unwrap();
            }),
            ("the colour", |conflict| conflict.server_color = Some("green".to_string())),
            ("the type", |conflict| conflict.server_syntax_language = Some("python".to_string())),
            ("the word wrap", |conflict| conflict.server_word_wrap = Some(false)),
        ];
        for (what, change) in changes {
            use base64::Engine as _;
            let file = serde_json::to_vec(&CryptoService::new().encrypt_binary(b"abc", key()).unwrap()).unwrap();
            let server = StubServer::with_attachments(vec![], vec![json!({
                "id": ATTACHMENT_ID,
                "data": base64::engine::general_purpose::STANDARD.encode(file),
            })]);
            let note = Note::new("My edit".to_string());
            let mut app = app_resolving_a_conflict(&server, &note);
            let mut conflict = app.conflict_data.clone().unwrap();
            let common = state_of_servers_side(&conflict, shown_servers_side(&app, vec![]).unwrap());
            let versions = |app: &App| {
                NoteVersionRepository::new(app.db.as_ref().unwrap().connection()).get_versions_for_note(&note.id, key()).unwrap()
            };
            {
                let connection = app.db.as_ref().unwrap().connection();
                NoteVersionRepository::new(connection)
                    .create_version(&common, Utc::now(), VersionReason::ManualSync, key()).unwrap().unwrap();
                conflict.server_version += 1;
                change(&mut conflict);
                SyncRepository::new(connection).set_conflict(&note.id, &conflict).unwrap();
            }
            let before: Vec<String> = versions(&app).into_iter().map(|version| version.version_key).collect();

            open_conflict_resolution(&mut app, &note.id).unwrap();
            resolve_keep_local(&mut app).unwrap();

            let kept: Vec<_> = versions(&app).into_iter().filter(|version| !before.contains(&version.version_key)).collect();
            assert_eq!(kept.len(), usize::from(what != "nothing"), "{what}");
            assert_eq!(stored_note(&app, &note.id).content, "My edit");
            let Some(theirs) = kept.first() else { continue };
            assert_eq!((theirs.content.as_str(), theirs.version, theirs.reason.to_string()), ("The server's text", conflict.server_version, "sync".to_string()), "{what}");
            assert_eq!(theirs.tags, if what == "the tags" { vec!["theirs"] } else { vec![] }, "{what}");
            assert_eq!(theirs.color, conflict.server_color, "{what}");
            assert_eq!(theirs.syntax_language == Some(crate::models::SyntaxLanguage::Python), what == "the type", "{what}");
            assert_eq!(theirs.word_wrap, Some(what != "the word wrap"), "{what}");
            assert_eq!(theirs.attachments.len(), usize::from(what == "a file"), "{what}");
            perform_sync(&mut app, false).unwrap();
            assert!(sent_versions(&server.last_push(), &note.id).contains(&theirs.version_key), "{what}");

            // Whoever restores it gets its file, as with any version
            if what == "a file" {
                app.versions_note_id = Some(note.id.clone());
                crate::ui::operations::notes::load_notes(&mut app).unwrap();
                crate::ui::operations::notes::restore_version(&mut app, &theirs.version_key).unwrap();
                perform_sync(&mut app, false).unwrap();
                let files = AttachmentRepository::new(app.db.as_ref().unwrap().connection());
                assert_eq!(files.get(ATTACHMENT_ID, key()).unwrap().unwrap().3, b"abc");
            }
        }
    }

    /// The version has the server's number and is sent, so that every device gets it, unless
    /// another state has that number here.
    #[test]
    fn keeping_mine_makes_a_version_only_where_one_is_needed() {
        const THEIRS: &str = "The server's text";
        // The text of mine and of a version with the server's number, whether only this device has
        // that version, and whether the one that is made is sent, if any is
        for (mine, in_history, is_only_here, made) in [
            (THEIRS, None, false, None),
            ("My edit", None, false, Some(true)),
            ("My edit", Some(THEIRS), false, None),
            ("My edit", Some(THEIRS), true, Some(true)),
            ("My edit", Some("Another"), false, Some(false)),
        ] {
            let note = Note::new(mine.to_string());
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_resolving_a_conflict(&server, &note);
            let connection = app.db.as_ref().unwrap().connection();
            let versions = NoteVersionRepository::new(connection);
            if let Some(text) = in_history {
                let side = ServersSide { content: text.to_string(), ..shown_servers_side(&app, vec![]).unwrap() };
                let state = state_of_servers_side(app.conflict_data.as_ref().unwrap(), side);
                versions.create_version(&state, Utc::now(), VersionReason::Sync, key()).unwrap().unwrap();
                if is_only_here {
                    connection.execute("UPDATE note_versions SET version_key = note_id || ':local:x'", []).unwrap();
                }
            }
            // From a sealed account that this device has left. Today's sync brings none of these
            let mut stored = stored_note(&app, &note.id);
            stored.extra.fields.insert("later".to_string(), json!(1));
            NoteRepository::new(connection).store_as_given(&stored, key()).unwrap();
            let before = versions.get_versions_for_note(&note.id, key()).unwrap();

            resolve_keep_local(&mut app).unwrap();

            let versions = NoteVersionRepository::new(app.db.as_ref().unwrap().connection());
            let sent: Vec<bool> = versions.get_versions_for_note(&note.id, key()).unwrap().iter()
                .filter(|version| !before.iter().any(|old| old.version_key == version.version_key))
                .map(|version| !version.is_device_only())
                .collect();
            assert_eq!(sent, made.into_iter().collect::<Vec<_>>(), "{mine}, {in_history:?}, {is_only_here}");
        }
    }

    #[test]
    fn keeping_mine_against_a_deletion_or_a_text_that_the_history_has_adds_nothing_to_it() {
        for is_deletion in [false, true] {
            let note = Note::new("My edit".to_string());
            let server = StubServer::start(vec![], vec![]);
            let mut app = app_resolving_a_conflict(&server, &note);
            let mut conflict = app.conflict_data.clone().unwrap();
            let versions = |app: &App| {
                NoteVersionRepository::new(app.db.as_ref().unwrap().connection()).get_versions_for_note(&note.id, key()).unwrap().len()
            };
            if is_deletion {
                // From a sealed account that this device has left
                conflict.server_content.clear();
                conflict.server_deleted_at = Some(Utc::now());
                conflict.server_key_id = Some("key".to_string());
                assert!(conflict.is_deletion());
            } else {
                resolve_keep_local(&mut app).unwrap();
                assert_eq!(versions(&app), 1);
            }
            SyncRepository::new(app.db.as_ref().unwrap().connection()).set_conflict(&note.id, &conflict).unwrap();
            open_conflict_resolution(&mut app, &note.id).unwrap();
            resolve_keep_local(&mut app).unwrap();
            assert_eq!(versions(&app), !is_deletion as usize);
        }
    }

    #[test]
    fn keeping_the_servers_copy_takes_its_attachments_and_hashes_and_pushes_nothing() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_resolving_a_conflict(&server, &note);
        let conflict = app.conflict_data.as_mut().unwrap();
        conflict.server_attachments = vec![AttachmentRef {
            id: ATTACHMENT_ID.to_string(),
            filename: encrypted("server.txt"),
            mime_type: "text/plain".to_string(),
            size: 3,
            data: ATTACHMENT_ID.to_string(),
        }];

        resolve_keep_server(&mut app).unwrap();

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).get(&note.id, key()).unwrap().unwrap();
        assert_eq!(stored.content, "The server's text");
        assert_eq!(stored.attachments[0].filename, "server.txt");
        assert_eq!(stored.content_hash.as_deref(), Some("server-hash"));
        assert!(!stored.needs_sync);
        assert!(SyncRepository::new(db.connection()).get_conflict_note_ids().unwrap().is_empty());

        let pushes = server.all_pushes().len();
        perform_sync(&mut app, false).unwrap();
        assert_eq!(server.all_pushes().len(), pushes);
    }

    /// Keep Both is for both versions to reach every device. The copy used to take the
    /// server's timestamp, so it never went, and the local edit stayed behind too.
    #[test]
    fn keeping_both_sends_both_versions_to_the_server() {
        let note = Note::new("My edit".to_string());
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_resolving_a_conflict(&server, &note);
        app.conflict_data.as_mut().unwrap().server_attachments = vec![AttachmentRef {
            id: ATTACHMENT_ID.to_string(),
            filename: encrypted("server.txt"),
            mime_type: "text/plain".to_string(),
            size: 3,
            data: ATTACHMENT_ID.to_string(),
        }];

        let Settled::Done(Some(copy_id)) = resolve_keep_both(&mut app).unwrap() else {
            panic!("There's a copy");
        };
        perform_sync(&mut app, false).unwrap();

        let pushed = server.last_push();
        let pushed_ids: Vec<&str> = pushed["notes"].as_array().unwrap().iter()
            .map(|note| note["id"].as_str().unwrap())
            .collect();
        assert!(pushed_ids.contains(&note.id.as_str()));
        assert!(pushed_ids.contains(&copy_id.as_str()));

        let copy = pushed["notes"].as_array().unwrap().iter().find(|note| note["id"] == json!(copy_id)).unwrap();
        assert_eq!(copy["attachments"][0]["id"], json!(ATTACHMENT_ID));

        let original = pushed["notes"].as_array().unwrap().iter().find(|n| n["id"] == json!(note.id)).unwrap();
        assert_eq!(original["parentHash"], json!("server-hash"));

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        assert_eq!(note_repo.get(&copy_id, key()).unwrap().unwrap().content, "The server's text");
        assert_eq!(note_repo.get(&note.id, key()).unwrap().unwrap().content, "My edit");
    }

    #[test]
    fn a_timed_out_request_is_tried_again() {
        let server = StubServer::start(remote_notes(1), vec![]);
        server.fail_next("408 Request Timeout");
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(stored_note_count(&app), 1);
    }

    #[test]
    fn a_busy_server_holds_off_automatic_syncs_for_as_long_as_it_asks() {
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());
        server.fail_next("503 Service Unavailable\r\nRetry-After: 300");

        trigger_sync(&mut app);

        let wait = app.sync_paused_until.expect("should be told to wait").saturating_duration_since(Instant::now());
        assert!(wait > Duration::from_secs(250) && wait <= Duration::from_secs(300), "{wait:?}");
        assert!(app.error.as_ref().unwrap().contains(t!("sync.server_busy", seconds = 300).as_ref()));
    }

    /// A full account can still delete, which is how the user makes room, and it can
    /// still hear about everything other devices did.
    #[test]
    fn a_full_account_still_deletes_and_pulls_and_says_so() {
        let server = StubServer::start(remote_notes(1), vec![]);
        *server.quota_full.lock().unwrap() = true;
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let binned = Note::new("Binned".to_string());
        note_repo.create(&binned, key()).unwrap();
        note_repo.hard_delete(&binned.id).unwrap();
        let waiting = Note::new("Waiting for room".to_string());
        note_repo.create(&waiting, key()).unwrap();

        trigger_sync(&mut app);

        assert_eq!(server.all_pushes()[0]["deletions"][0]["id"], json!(binned.id));
        assert_eq!(stored_note_count(&app), 2);
        assert_eq!(app.error, Some(t!("sync.quota_exceeded").to_string()));

        let db = app.db.as_ref().unwrap();
        assert!(NoteRepository::new(db.connection()).get(&waiting.id, key()).unwrap().unwrap().needs_sync);
        assert!(NoteRepository::new(db.connection()).get_pending_deletions().unwrap().is_empty());
    }

    /// `count` notes this device has, all synced, and a server listing them as deleted.
    fn app_with_deletions_from_the_server(count: usize) -> (App, StubServer, Vec<Note>) {
        let notes: Vec<Note> = (0..count).map(|i| {
            let mut note = Note::new(format!("Note {i}"));
            note.needs_sync = false;
            note
        }).collect();

        let mut page = cursor_page(vec![], "c1", false);
        page["deletions"] = json!(notes.iter()
            .map(|note| json!({ "id": note.id, "deletedAt": "2031-01-01T00:00:00Z" }))
            .collect::<Vec<_>>());

        let server = StubServer::start(vec![], vec![]);
        server.script(vec![page]);
        let mut app = app_connected_to(&server.endpoint);
        app.settings.sync_enabled = true;
        app.settings.sync_endpoint = Some(server.endpoint.clone());

        let db = app.db.as_ref().unwrap();
        for note in &notes {
            NoteRepository::new(db.connection()).create(note, key()).unwrap();
        }
        SyncRepository::new(db.connection()).update_last_sync(Utc::now()).unwrap();

        (app, server, notes)
    }

    fn bin_count(app: &App) -> usize {
        let db = app.db.as_ref().unwrap();
        NoteRepository::new(db.connection()).get_deleted(key()).unwrap().len()
    }

    /// Nothing proves a deletion came from one of the user's devices, so a compromised
    /// server must not be able to destroy this device's copy.
    #[test]
    fn a_deletion_from_the_server_only_reaches_the_bin() {
        let (mut app, _server, notes) = app_with_deletions_from_the_server(2);

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.deletions_held, 0);
        assert_eq!(bin_count(&app), 2);

        let db = app.db.as_ref().unwrap();
        let stored = NoteRepository::new(db.connection()).get(&notes[0].id, key()).unwrap().unwrap();
        assert_eq!(stored.content, "Note 0");
        assert!(!stored.needs_sync);
    }

    #[test]
    fn a_note_deleted_elsewhere_can_be_restored_and_goes_back_to_the_server() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(1);
        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let mut note = note_repo.get(&notes[0].id, key()).unwrap().unwrap();
        note.restore();
        note_repo.update(&note, key()).unwrap();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["notes"][0]["id"], json!(notes[0].id));
        assert_eq!(server.last_push()["notes"][0]["deleted"], json!(false));
    }

    #[test]
    fn a_pull_that_deletes_a_lot_waits_to_be_asked() {
        let (mut app, _server, _notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);

        trigger_sync(&mut app);

        assert_eq!(app.held_deletions, MASS_DELETION_THRESHOLD);
        assert_eq!(bin_count(&app), 0);
        assert_eq!(stored_note_count(&app), MASS_DELETION_THRESHOLD);
    }

    #[test]
    fn saying_yes_to_a_large_deletion_moves_the_notes_to_the_bin() {
        let (mut app, _server, _notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        trigger_sync(&mut app);

        apply_held_deletions(&mut app).unwrap();

        assert_eq!(app.held_deletions, 0);
        assert_eq!(bin_count(&app), MASS_DELETION_THRESHOLD);
    }

    #[test]
    fn saying_no_to_a_large_deletion_keeps_the_notes_and_pushes_them_back() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        trigger_sync(&mut app);

        refuse_held_deletions(&mut app).unwrap();

        assert_eq!(app.held_deletions, 0);
        assert_eq!(bin_count(&app), 0);
        assert_eq!(server.last_push()["notes"].as_array().unwrap().len(), notes.len());
    }

    /// The question doesn't go away by being ignored.
    #[test]
    fn an_unanswered_deletion_is_asked_again_after_the_next_sync() {
        let (mut app, server, _notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        trigger_sync(&mut app);

        server.script(vec![cursor_page(vec![], "c1", false)]);
        app.held_deletions = 0;
        trigger_sync(&mut app);

        assert_eq!(app.held_deletions, MASS_DELETION_THRESHOLD);
    }

    #[test]
    fn a_note_deleted_elsewhere_leaves_the_bin_after_the_retention_period() {
        let (mut app, _server, notes) = app_with_deletions_from_the_server(1);
        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        assert_eq!(note_repo.purge_remote_deletions(Utc::now() - chrono::Duration::days(1), key()).unwrap(), 0);

        assert_eq!(note_repo.purge_remote_deletions(Utc::now() + chrono::Duration::days(1), key()).unwrap(), 1);
        assert!(note_repo.get(&notes[0].id, key()).unwrap().is_none());
    }

    /// A page naming these notes as deleted, as a server can send as often as it likes.
    fn deletions_page(notes: &[Note], cursor: &str) -> Value {
        let mut page = cursor_page(vec![], cursor, false);
        page["deletions"] = json!(notes.iter()
            .map(|note| json!({ "id": note.id, "deletedAt": "2031-01-01T00:00:00Z" }))
            .collect::<Vec<_>>());
        page
    }

    /// A pulled copy of `note`, newer than the one here, in the bin since long ago.
    fn binned_long_ago(note: &Note) -> Value {
        let mut pulled = remote_notes(1).remove(0);
        pulled["id"] = json!(note.id);
        pulled["modifiedAt"] = json!("2040-01-01T00:00:00Z");
        pulled["deleted"] = json!(true);
        pulled["deletedAt"] = json!("2001-01-01T00:00:00Z");
        pulled
    }

    /// When this device says a note reached the bin from elsewhere.
    fn bin_clock(app: &App, id: &str) -> Option<String> {
        app.db.as_ref().unwrap().connection()
            .query_row("SELECT remote_deleted_at FROM notes WHERE id = ?1", [id], |row| row.get(0))
            .unwrap()
    }

    /// Synced notes on an app whose server has nothing queued for it.
    fn app_with_synced_notes(count: usize) -> (App, StubServer, Vec<Note>) {
        let (mut app, server, _) = app_with_deletions_from_the_server(0);
        perform_sync(&mut app, false).unwrap();

        let notes: Vec<Note> = (0..count).map(|i| {
            let mut note = Note::new(format!("Note {i}"));
            note.needs_sync = false;
            note
        }).collect();
        let db = app.db.as_ref().unwrap();
        for note in &notes {
            NoteRepository::new(db.connection()).create(note, key()).unwrap();
        }

        (app, server, notes)
    }

    /// Web lost notes this way: the first pull could only reach the bin, and a second
    /// naming the same notes found them there and took them out of it.
    #[test]
    fn a_server_repeating_a_deletion_cannot_take_a_note_out_of_the_bin() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(3);
        perform_sync(&mut app, false).unwrap();
        assert_eq!(bin_count(&app), 3);
        let clock = bin_clock(&app, &notes[0].id);
        assert!(clock.is_some());

        for cursor in ["c2", "c3"] {
            server.script(vec![deletions_page(&notes, cursor)]);
            perform_sync(&mut app, false).unwrap();
        }

        assert_eq!(bin_count(&app), 3);
        assert_eq!(bin_clock(&app, &notes[0].id), clock);

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let thirty_days_ago = Utc::now() - chrono::Duration::days(30);
        assert_eq!(note_repo.purge_remote_deletions(thirty_days_ago, key()).unwrap(), 0);
        assert_eq!(note_repo.purge_expired_bin(thirty_days_ago, key()).unwrap(), 0);
    }

    #[test]
    fn a_held_deletion_stays_held_however_often_the_server_repeats_it() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        assert_eq!(perform_sync(&mut app, false).unwrap().deletions_held, MASS_DELETION_THRESHOLD);

        for cursor in ["c2", "c3"] {
            server.script(vec![deletions_page(&notes, cursor)]);
            let outcome = perform_sync(&mut app, false).unwrap();
            assert_eq!(outcome.deletions_held, MASS_DELETION_THRESHOLD);
        }

        assert_eq!(bin_count(&app), 0);
        assert_eq!(stored_note_count(&app), MASS_DELETION_THRESHOLD);
    }

    /// The limit would mean nothing if a server could stay under it on each sync.
    #[test]
    fn a_few_deletions_at_a_time_do_not_get_past_the_limit() {
        let batch = MASS_DELETION_THRESHOLD - 1;
        let (mut app, server, notes) = app_with_synced_notes(batch * 2);

        server.script(vec![deletions_page(&notes[..batch], "c2")]);
        assert_eq!(perform_sync(&mut app, false).unwrap().deletions_held, 0);
        assert_eq!(bin_count(&app), batch);

        server.script(vec![deletions_page(&notes[batch..], "c3")]);
        assert_eq!(perform_sync(&mut app, false).unwrap().deletions_held, batch);
        assert_eq!(bin_count(&app), batch);
    }

    /// Taking some of a held batch away another way mustn't drop what's left under the
    /// limit, or the rest would go without the question ever being answered.
    #[test]
    fn a_held_deletion_stays_held_when_some_of_it_goes_another_way() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        perform_sync(&mut app, false).unwrap();

        let pulled: Vec<Value> = notes[..2].iter().map(binned_long_ago).collect();
        server.script(vec![cursor_page(pulled, "c2", false)]);
        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.deletions_held, MASS_DELETION_THRESHOLD - 2);
        assert_eq!(bin_count(&app), 2);
    }

    /// Deleting a few here doesn't answer the question about the rest. Nothing has reached
    /// the bin from elsewhere, so only having been asked keeps these held.
    #[test]
    fn a_held_deletion_stays_held_when_the_user_deletes_some_of_it() {
        let (mut app, _server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        note_repo.delete(&notes[0].id, key()).unwrap();
        note_repo.delete(&notes[1].id, key()).unwrap();

        let outcome = perform_sync(&mut app, false).unwrap();

        assert_eq!(outcome.deletions_held, MASS_DELETION_THRESHOLD - 2);
        assert_eq!(bin_count(&app), 2);
    }

    /// Once it's been answered, it's over.
    #[test]
    fn an_answered_deletion_does_not_hold_up_the_next_one() {
        let (mut app, server, notes) = app_with_deletions_from_the_server(MASS_DELETION_THRESHOLD);
        perform_sync(&mut app, false).unwrap();
        refuse_held_deletions(&mut app).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        assert_eq!(note_repo.count_held_deletions().unwrap(), 0);
        assert!(!note_repo.has_unanswered_deletions().unwrap());

        // One note on its own is under the limit, so it goes to the bin as usual
        server.script(vec![deletions_page(&notes[..1], "c2")]);
        let outcome = perform_sync(&mut app, false).unwrap();
        assert_eq!(outcome.deletions_held, 0);
    }

    /// The first pull of a note can't be the only way in: one already here goes the same.
    #[test]
    fn a_note_here_that_a_pull_puts_in_the_bin_starts_its_time_now() {
        let (mut app, server, notes) = app_with_synced_notes(1);
        server.script(vec![cursor_page(vec![binned_long_ago(&notes[0])], "c2", false)]);

        perform_sync(&mut app, false).unwrap();

        assert_eq!(bin_count(&app), 1);
        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let thirty_days_ago = Utc::now() - chrono::Duration::days(30);
        assert_eq!(note_repo.purge_expired_bin(thirty_days_ago, key()).unwrap(), 0);
        assert_eq!(note_repo.purge_remote_deletions(thirty_days_ago, key()).unwrap(), 0);
        assert!(note_repo.get_pending_deletions().unwrap().is_empty());
    }

    /// A live note can carry a date from a pull. It says nothing about when it was deleted.
    #[test]
    fn a_date_left_on_a_live_note_does_not_date_its_deletion() {
        let (mut app, server, notes) = app_with_synced_notes(1);
        let mut pulled = binned_long_ago(&notes[0]);
        pulled["deleted"] = json!(false);
        server.script(vec![cursor_page(vec![pulled], "c2", false)]);
        perform_sync(&mut app, false).unwrap();

        server.script(vec![deletions_page(&notes, "c3")]);
        perform_sync(&mut app, false).unwrap();

        let stored = stored_note(&app, &notes[0].id);
        assert!(stored.deleted);
        assert!(stored.deleted_at.unwrap() > Utc::now() - chrono::Duration::days(1));
    }

    /// A note restored from the bin isn't deleted any more, whatever the old mark said.
    #[test]
    fn a_restored_note_is_not_purged() {
        let (mut app, _server, notes) = app_with_deletions_from_the_server(1);
        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let mut note = note_repo.get(&notes[0].id, key()).unwrap().unwrap();
        note.restore();
        note_repo.update(&note, key()).unwrap();

        assert_eq!(note_repo.purge_remote_deletions(Utc::now() + chrono::Duration::days(1), key()).unwrap(), 0);
    }

    /// A TypeScript note from the web used to come back from an edit here as Markdown.
    #[test]
    fn a_note_type_this_client_does_not_know_survives_an_edit() {
        let mut notes = remote_notes(1);
        notes[0]["syntaxLanguage"] = json!("rust");
        let server = StubServer::start(notes, vec![]);
        let mut app = app_connected_to(&server.endpoint);

        perform_sync(&mut app, false).unwrap();

        let db = app.db.as_ref().unwrap();
        let note_repo = NoteRepository::new(db.connection());
        let mut note = note_repo.get(&note_id(0), key()).unwrap().unwrap();
        assert_eq!(note.syntax_language, crate::models::SyntaxLanguage::Plain);

        note.content = "Edited here".to_string();
        note.touch();
        note_repo.update(&note, key()).unwrap();
        perform_sync(&mut app, false).unwrap();

        assert_eq!(server.last_push()["notes"][0]["syntaxLanguage"], json!("rust"));
    }

    /// What only sealed sync keeps is for its own bodies. Today's server would refuse some of
    /// it, and the rest would tell it what the ciphertext doesn't.
    #[test]
    fn todays_push_carries_nothing_of_sealed_sync() {
        use crate::models::UnknownFields;
        use crate::repository::saved_search::SearchSyncState;

        let extra = || UnknownFields {
            fields: json!({ "laterField": 1 }).as_object().unwrap().clone(),
            attachments: [(ATTACHMENT_ID.to_string(), json!({ "laterField": 2 }).as_object().unwrap().clone())].into(),
        };
        let server = StubServer::start(vec![], vec![]);
        let mut app = app_connected_to(&server.endpoint);
        let mut note = Note::new("Text".to_string());
        note.attachments.push(Attachment {
            id: ATTACHMENT_ID.to_string(), filename: "f".to_string(), mime_type: "image/png".to_string(), size: 1,
            data: ATTACHMENT_ID.to_string(), thumbnail_data: None,
        });
        note.only_binned = true;
        note.deleted_elsewhere = true;
        note.extra = extra();
        {
            let conn = app.db.as_ref().unwrap().connection();
            NoteRepository::new(conn).create(&note, key()).unwrap();
            let versions = NoteVersionRepository::new(conn);
            versions.create_version(&note, Utc::now(), VersionReason::Sync, key()).unwrap();
            let mut version = versions.get_versions_for_note(&note.id, key()).unwrap().remove(0);
            conn.execute("DELETE FROM note_versions", []).unwrap();
            version.content_hash = Some("token".to_string());
            version.parent_hash = Some("before".to_string());
            version.extra = extra();
            versions.insert_version_from_sync(&version, key()).unwrap();
            versions.mark_all_unpushed().unwrap();
            let searches = SavedSearchRepository::new(conn);
            let search = searches.create("Work", "#work", key()).unwrap();
            searches.set_sync_state(&search.id, &SearchSyncState {
                content_hash: Some("token".to_string()), needs_sync: true, extra: extra(), ..Default::default()
            }, key()).unwrap();
        }

        perform_sync(&mut app, false).unwrap();

        let pushes = server.pushes.lock().unwrap().clone();
        let versions: Vec<&Value> = pushes.iter().flat_map(|push| push["versions"].as_array().unwrap()).collect();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].get("contentHash").is_none() && versions[0].get("parentHash").is_none());
        let searches: Vec<&Value> = pushes.iter().filter_map(|push| push["savedSearches"].as_array()).flatten().collect();
        assert_eq!(searches.len(), 1);
        assert!(searches[0].get("contentHash").is_none());
        let text = serde_json::to_string(&pushes).unwrap();
        for field in ["laterField", "extra", "onlyBinned", "deletedElsewhere", "deletionHeld"] {
            assert!(!text.contains(field), "{field}");
        }
    }
}
