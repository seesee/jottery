//! What a move reads: the account as its server has it now, each item and file of it sealed under the
//! new key. One way for an account from before sealed sync, whose items the shared rules convert
//! (`sealed_convert`), and one for a sealed account that gets another key, whose bodies stay as they
//! are.
//!
//! Nothing is asked for or stored here, and nothing is taken from this device's own copy of anything.

use std::collections::HashMap;
use std::rc::Rc;

use anyhow::Result;
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::crypto::sealed::{id_from, SyncKeys};
use crate::crypto::{CryptoService, EncryptedData};
use crate::models::note_title;
use crate::models::validation::is_uuid;
use crate::repository::sealed::ItemKind;
use crate::repository::sealed_move::{About, LeftReason};
use crate::sealed_body::{is_token, Body, NoteBody, VersionBody};
use crate::sealed_client::{SealedSyncError, VaultRef};
use crate::sealed_convert::{
    convert_deletion, convert_note, convert_search, convert_version, CannotConvert, OpenedAttachment, OpenedDeletion, OpenedNote, OpenedSearch, OpenedVersion,
};
use crate::sealed_items::{SealedItem, SealedItems, UnsendableItem};
use crate::sealed_join_rules::read_old_date;
use crate::sealed_replies::{object, text, ItemRef, OldPage, SealedPage, UnreadableItem};

/// The account has something that only a later version of the app knows how to seal again
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the account holds a kind of item that isn't known")]
pub struct UnknownKind;

/// Why something can't be moved as it is, and what of it is to blame
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub reason: LeftReason,
    pub field: Option<String>,
}

impl Trouble {
    pub fn of(reason: LeftReason) -> Self {
        Self { reason, field: None }
    }

    fn with(field: &str) -> Self {
        let reason = match field {
            "id" | "noteId" | "versionKey" | "attachments" => LeftReason::BadId,
            "createdAt" | "modifiedAt" | "syncedAt" | "deletedAt" | "archivedAt" | "lockedAt" => LeftReason::BadDate,
            _ => LeftReason::Unreadable,
        };
        Self { reason, field: Some(field.to_string()) }
    }
}

/// An item that no copy can have as it is
#[derive(Debug, PartialEq, Eq)]
pub struct Unmovable {
    pub trouble: Trouble,
    /// `Source::copy` makes a note of it that one can have
    pub can_copy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OldKind {
    Note,
    Version,
    Search,
    Deletion,
}

enum What {
    Sealed(SealedItem),
    /// An entry of a page that is no item, but has a name
    Named { rev: Option<String> },
    Old(OldKind, Box<RawValue>),
}

/// Something that the account has
pub struct SourceItem {
    pub name: ItemRef,
    /// Of a version
    pub note_id: Option<String>,
    pub is_gone: bool,
    /// Every file that it names
    pub files: Vec<String>,
    what: What,
}

impl SourceItem {
    pub fn is_version(&self) -> bool {
        self.name.kind == ItemKind::Version.as_str()
    }

    /// A hash of it as the server sent it, which says whether it's still what the user was shown
    pub fn entry(&self) -> String {
        match &self.what {
            What::Sealed(item) => hash_of(&[item.rev.as_bytes(), b"\n", &item.data]),
            What::Named { rev } => hash_of(&[rev.as_deref().unwrap_or("").as_bytes()]),
            What::Old(_, entry) => hash_of(&[entry.get().as_bytes()]),
        }
    }
}

pub struct SourcePage {
    pub items: Vec<SourceItem>,
    pub next_cursor: String,
    pub has_more: bool,
    /// How many of what the server counts are on this page: items, or only the notes of an old account
    pub counted: u64,
    /// And how many come after it, where it says so
    pub remaining: Option<u64>,
}

/// A note, or a version of one, under ids that a sealed account can have
pub struct ItemCopy<T> {
    pub body: T,
    /// Where its files are, and what they are called in the copy
    pub files: Vec<(String, String)>,
    /// For a version: a name that says nothing of its number, in case that is taken
    pub other_key: String,
    /// For a version: whether it had a token before, and not only one that was made for it
    pub has_token: bool,
}

pub fn hash_of(parts: &[&[u8]]) -> String {
    CryptoService::new().hash_bytes(parts)
}

/// The account as it is encrypted now
pub enum Present {
    Ready { vault: VaultRef, keys: SyncKeys },
    /// From before sealed sync. The key that its wrapped key holds, and this vault's own if that is another:
    /// what one of them opens is readable
    Old { keys: Vec<Zeroizing<[u8; 32]>>, own_files: Vec<String> },
}

pub struct Source<'a> {
    pub present: Present,
    local_key: &'a [u8; 32],
    to: Rc<SyncKeys>,
    crypto: CryptoService,
}

/// A field that isn't what it has to be. Never what is in it
struct Unopened(&'static str);

impl From<Unopened> for Trouble {
    fn from(Unopened(field): Unopened) -> Self {
        Self { reason: LeftReason::Unreadable, field: Some(field.to_string()) }
    }
}

impl From<CannotConvert> for Trouble {
    fn from(CannotConvert(field): CannotConvert) -> Self {
        Self::with(field)
    }
}

impl From<UnsendableItem> for Trouble {
    fn from(item: UnsendableItem) -> Self {
        Self::with(item.field)
    }
}

type Opened<T> = Result<T, Unopened>;

/// One of the server's entries, field by field: what is wrong with one says which that is
struct Fields<'e>(HashMap<String, &'e RawValue>);

impl<'e> Fields<'e> {
    fn of(entry: &'e RawValue) -> Self {
        Self(object(entry).unwrap_or_default())
    }

    /// Null is as good as missing
    fn raw(&self, field: &str) -> Option<&'e RawValue> {
        self.0.get(field).copied().filter(|value| value.get() != "null")
    }

    fn given<T: serde::de::DeserializeOwned>(&self, field: &'static str) -> Opened<Option<T>> {
        self.raw(field).map(|value| serde_json::from_str(value.get()).map_err(|_| Unopened(field))).transpose()
    }

    fn text(&self, field: &'static str) -> Opened<Option<String>> {
        self.raw(field).map(|value| text(value).ok_or(Unopened(field))).transpose()
    }

    fn list(&self, field: &'static str) -> Opened<Vec<Box<RawValue>>> {
        Ok(self.given(field)?.unwrap_or_default())
    }
}

fn encrypted_in(text: &str) -> Option<EncryptedData> {
    serde_json::from_str(text).ok()
}

/// What a note and a version both have
struct Contents {
    content: String,
    tags: Vec<String>,
    attachments: Vec<OpenedAttachment>,
}

/// What a copy's id follows from: the contents, without what a server counts or what is made under the
/// new key. Web hashes the same text, so the order of the fields matters
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Copied<'n> {
    created_at: &'n str,
    content: &'n str,
    tags: &'n [String],
    attachments: Vec<CopiedFile<'n>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    syntax_language: Option<&'n str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    word_wrap: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<&'n str>,
    id: &'n str,
    modified_at: &'n str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived_at: Option<&'n str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    locked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    locked_at: Option<&'n str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<&'n str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CopiedFile<'n> {
    id: &'n str,
    filename: &'n str,
    mime_type: &'n str,
    size: i64,
}

impl<'a> Source<'a> {
    pub fn new(present: Present, local_key: &'a [u8; 32], to: Rc<SyncKeys>) -> Self {
        Self { present, local_key, to, crypto: CryptoService::new() }
    }

    fn items(&self) -> SealedItems<'_> {
        SealedItems::new(self.local_key, &self.to)
    }

    /// What `counted` says of a page is then said of the notes alone
    pub fn counts_notes_only(&self) -> bool {
        matches!(self.present, Present::Old { .. })
    }

    // ------------------------------------------------------------ Pages

    pub fn sealed_item(&self, item: SealedItem) -> Result<SourceItem, UnknownKind> {
        require_known(&item.kind)?;
        Ok(SourceItem {
            name: ItemRef { kind: item.kind.clone(), id: item.id.clone() },
            note_id: item.note_id.clone(),
            is_gone: item.gone,
            files: item.blobs.clone(),
            what: What::Sealed(item),
        })
    }

    pub fn sealed_page(&self, page: SealedPage) -> Result<SourcePage> {
        let counted = (page.items.len() + page.unreadable.len()) as u64;
        let mut items = page.items.into_iter().map(|item| self.sealed_item(item)).collect::<Result<Vec<_>, _>>()?;
        for UnreadableItem { kind, id, note_id, rev } in page.unreadable {
            // What has no name can't be left behind either
            let (Some(kind), Some(id)) = (kind, id) else {
                return Err(SealedSyncError::UnreadableReply.into());
            };
            require_known(&kind)?;
            items.push(SourceItem { name: ItemRef { kind, id }, note_id, is_gone: false, files: Vec::new(), what: What::Named { rev } });
        }
        Ok(SourcePage { items, next_cursor: page.next_cursor, has_more: page.has_more, counted, remaining: Some(page.remaining.saturating_sub(counted)) })
    }

    pub fn old_page(&self, page: OldPage) -> Result<SourcePage, SealedSyncError> {
        let counted = page.notes.len() as u64;
        // A deletion first: were a server to have a note and its deletion, the note has to win
        let kinds = [(OldKind::Deletion, page.deletions), (OldKind::Note, page.notes), (OldKind::Version, page.versions), (OldKind::Search, page.searches)];
        let mut items = Vec::new();
        for (kind, entries) in kinds {
            for entry in entries {
                items.push(old_item(kind, entry).ok_or(SealedSyncError::UnreadableReply)?);
            }
        }
        let remaining = page.notes_left.map(|left| left.saturating_sub(counted));
        Ok(SourcePage { items, next_cursor: page.next_cursor, has_more: page.has_more, counted, remaining })
    }

    // ------------------------------------------------------------ One item

    /// Seal it under the new key, or say what of it no client could read.
    pub fn seal(&self, item: &SourceItem) -> Result<SealedItem, Unmovable> {
        let sealed = self.body(item).and_then(|body| {
            let kind = ItemKind::of(&item.name.kind).ok_or_else(|| Trouble::of(LeftReason::Unreadable))?;
            Ok(self.items().seal_body(kind, &item.name.id, body)?.item)
        });
        // What is wrong can be its id, or those of its files
        sealed.map_err(|trouble| Unmovable { can_copy: trouble.reason == LeftReason::BadId && self.copy_note(item, None).is_some(), trouble })
    }

    fn body(&self, item: &SourceItem) -> Result<Body, Trouble> {
        let items = self.items();
        Ok(match &item.what {
            What::Named { .. } => return Err(Trouble::of(LeftReason::Unreadable)),
            What::Sealed(sealed) => return self.open_sealed(sealed).ok_or_else(|| Trouble::of(LeftReason::Unreadable)),
            What::Old(OldKind::Note, entry) => Body::Note(convert_note(&self.open_note(entry)?, &items)?),
            What::Old(OldKind::Version, entry) => Body::Version(convert_version(&self.open_version(entry)?, &items)?),
            What::Old(OldKind::Search, entry) => Body::Search(convert_search(&self.open_search(entry)?, &items)?),
            What::Old(OldKind::Deletion, entry) => Body::Deletion(convert_deletion(&open_deletion(entry)?, &items)?),
        })
    }

    fn open_sealed(&self, item: &SealedItem) -> Option<Body> {
        let Present::Ready { keys, .. } = &self.present else {
            return None;
        };
        SealedItems::new(self.local_key, keys).open(item).ok().flatten()
    }

    /// As much as can be read of it
    pub fn about(&self, item: &SourceItem) -> About {
        match &item.what {
            What::Named { .. } => About::default(),
            What::Sealed(sealed) => self.open_sealed(sealed).map(|body| about_body(&body)).unwrap_or_default(),
            What::Old(kind, entry) => {
                let fields = Fields::of(entry);
                let (title, dates) = match kind {
                    OldKind::Note => (self.old_title(&fields), ["modifiedAt", "createdAt"]),
                    OldKind::Version => (self.old_title(&fields), ["createdAt", "syncedAt"]),
                    OldKind::Search => (self.opened(&fields, "name").ok(), ["modifiedAt", "createdAt"]),
                    OldKind::Deletion => (None, ["deletedAt", "deletedAt"]),
                };
                About { title, date: dates.into_iter().find_map(|field| read_old_date(&fields.text(field).ok()??)) }
            }
        }
    }

    fn old_title(&self, fields: &Fields<'_>) -> Option<String> {
        Some(note_title(&self.opened(fields, "content").ok()?, &self.tags(fields).unwrap_or_default()))
    }

    /// What it calls one of its files, where that can be read
    pub fn name_of_file(&self, item: &SourceItem, id: &str) -> Option<String> {
        match &item.what {
            What::Named { .. } => None,
            What::Sealed(sealed) => {
                let files = match self.open_sealed(sealed)? {
                    Body::Note(note) => note.attachments,
                    Body::Version(version) => version.attachments,
                    Body::Search(_) | Body::Deletion(_) => return None,
                };
                files.into_iter().find(|file| file.id == id).map(|file| file.filename)
            }
            What::Old(_, entry) => self.attachments(&Fields::of(entry)).ok()?.into_iter().find(|file| file.id == id).map(|file| file.filename),
        }
    }

    // ------------------------------------------------------------ Files

    /// Seal a file under the new key. It's as the server has it, whose hash is its entry.
    pub fn seal_file(&self, id: &str, stored: &[u8]) -> Result<Vec<u8>, Trouble> {
        let bytes = self.open_file(id, stored).ok_or_else(|| Trouble::of(LeftReason::Unreadable))?;
        self.to.seal_blob(id, &bytes).map_err(|_| Trouble::with("id"))
    }

    /// The file as the user added it
    pub fn open_file(&self, id: &str, stored: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let bytes = match &self.present {
            Present::Ready { keys, .. } => keys.open_blob(id, stored).ok()?,
            Present::Old { .. } => self.decrypted(&encrypted_in(std::str::from_utf8(stored).ok()?)?)?,
        };
        Some(Zeroizing::new(bytes))
    }

    // ------------------------------------------------------------ Opening what version 1 encrypted

    fn decrypted(&self, encrypted: &EncryptedData) -> Option<Vec<u8>> {
        let Present::Old { keys, .. } = &self.present else {
            return None;
        };
        keys.iter().find_map(|key| self.crypto.decrypt_binary(encrypted, key).ok())
    }

    fn opened_text(&self, text: &str) -> Option<String> {
        String::from_utf8(self.decrypted(&encrypted_in(text)?)?).ok()
    }

    /// A field that has to be there, encrypted
    fn opened(&self, fields: &Fields<'_>, field: &'static str) -> Opened<String> {
        fields.text(field)?.and_then(|stored| self.opened_text(&stored)).ok_or(Unopened(field))
    }

    /// Each entry holds a list, and no client could show what in it is no text
    fn tags(&self, fields: &Fields<'_>) -> Opened<Vec<String>> {
        const TAGS: Unopened = Unopened("tags");
        let mut tags = Vec::new();
        for entry in fields.list("tags")? {
            let list = text(&entry).and_then(|stored| self.opened_text(&stored)).ok_or(TAGS)?;
            match serde_json::from_str(&list).map_err(|_| TAGS)? {
                Value::Array(entries) => tags.extend(entries),
                tag => tags.push(tag),
            }
        }
        Ok(tags.into_iter().filter_map(|tag| if let Value::String(tag) = tag { Some(tag) } else { None }).collect())
    }

    fn attachments(&self, fields: &Fields<'_>) -> Opened<Vec<OpenedAttachment>> {
        const ATTACHMENTS: &str = "attachments";
        let of_file = |_| Unopened(ATTACHMENTS);
        fields.list(ATTACHMENTS)?.iter()
            .map(|entry| {
                let file = Fields::of(entry);
                let filename = file.text("filename").map_err(of_file)?.ok_or(Unopened(ATTACHMENTS))?;
                Ok(OpenedAttachment {
                    id: file.text("id").map_err(of_file)?.ok_or(Unopened(ATTACHMENTS))?,
                    // Old clients sent a name as it was
                    filename: if encrypted_in(&filename).is_some() { self.opened_text(&filename).ok_or(Unopened(ATTACHMENTS))? } else { filename },
                    mime_type: file.text("mimeType").map_err(of_file)?.unwrap_or_default(),
                    size: file.given("size").map_err(of_file)?.unwrap_or(0),
                })
            })
            .collect()
    }

    fn contents(&self, fields: &Fields<'_>) -> Opened<Contents> {
        Ok(Contents { content: self.opened(fields, "content")?, tags: self.tags(fields)?, attachments: self.attachments(fields)? })
    }

    fn open_note(&self, entry: &RawValue) -> Opened<OpenedNote> {
        let fields = Fields::of(entry);
        let Contents { content, tags, attachments } = self.contents(&fields)?;
        Ok(OpenedNote {
            id: fields.text("id")?.ok_or(Unopened("id"))?,
            created_at: fields.text("createdAt")?.unwrap_or_default(),
            modified_at: fields.text("modifiedAt")?.unwrap_or_default(),
            content,
            tags,
            attachments,
            pinned: fields.given("pinned")?,
            archived: fields.given("archived")?,
            archived_at: fields.text("archivedAt")?,
            locked: fields.given("locked")?,
            locked_at: fields.text("lockedAt")?,
            deleted: fields.given("deleted")?,
            deleted_at: fields.text("deletedAt")?,
            version: fields.given("version")?.unwrap_or(0),
            word_wrap: fields.given("wordWrap")?,
            syntax_language: fields.text("syntaxLanguage")?,
            color: fields.text("color")?,
            content_hash: fields.text("contentHash")?,
            parent_hash: fields.text("parentHash")?,
            hash_chain: fields.given("hashChain")?,
        })
    }

    fn open_version(&self, entry: &RawValue) -> Opened<OpenedVersion> {
        let fields = Fields::of(entry);
        let Contents { content, tags, attachments } = self.contents(&fields)?;
        Ok(OpenedVersion {
            version_key: fields.text("versionKey")?.ok_or(Unopened("versionKey"))?,
            note_id: fields.text("noteId")?.ok_or(Unopened("noteId"))?,
            version: fields.given("version")?.unwrap_or(0),
            created_at: fields.text("createdAt")?.unwrap_or_default(),
            synced_at: fields.text("syncedAt")?,
            content,
            tags,
            attachments,
            syntax_language: fields.text("syntaxLanguage")?,
            word_wrap: fields.given("wordWrap")?,
            color: fields.text("color")?,
            reason: fields.text("reason")?,
            content_hash: fields.text("contentHash")?,
            parent_hash: fields.text("parentHash")?,
        })
    }

    fn open_search(&self, entry: &RawValue) -> Opened<OpenedSearch> {
        let fields = Fields::of(entry);
        Ok(OpenedSearch {
            id: fields.text("id")?.ok_or(Unopened("id"))?,
            name: self.opened(&fields, "name")?,
            query: self.opened(&fields, "query")?,
            order: fields.given("order")?,
            created_at: fields.text("createdAt")?.unwrap_or_default(),
            modified_at: fields.text("modifiedAt")?.unwrap_or_default(),
            deleted: fields.given("deleted")?,
            deleted_at: fields.text("deletedAt")?,
            version: fields.given("version")?.unwrap_or(0),
        })
    }

    // ------------------------------------------------------------ Copies under ids that an account can have

    /// The key that the ids of copies come from, so that they are the same wherever it is known
    fn id_key(&self) -> Option<&[u8; 32]> {
        match &self.present {
            Present::Old { keys, .. } => keys.first().map(|key| &**key),
            Present::Ready { .. } => None,
        }
    }

    /// What a copy calls a file. None for an account whose notes need none
    pub fn file_in_copy(&self, id: &str) -> Option<String> {
        self.id_key().map(|key| copied_file_id(key, id))
    }

    /// Files with a bad id get another, and the text that names them follows.
    fn copy_files(&self, key: &[u8; 32], content: &mut String, attachments: &mut [OpenedAttachment]) -> Vec<(String, String)> {
        let mut files = Vec::new();
        for file in attachments {
            let to = copied_file_id(key, &file.id);
            files.push((std::mem::replace(&mut file.id, to.clone()), to));
        }
        let renamed: HashMap<String, String> = files.iter().filter(|(from, to)| from != to).cloned().collect();
        if !renamed.is_empty() {
            *content = crate::export::rewrite_attachment_references(content, &renamed);
        }
        files
    }

    /// A note as another note. `to` is that one's id. Without it, it gets one that follows from its own
    /// and what is in it: the same on every device that has the old key, however often it's asked for.
    /// None for what doesn't open, or has more wrong with it than its ids.
    pub fn copy_note(&self, item: &SourceItem, to: Option<&str>) -> Option<ItemCopy<NoteBody>> {
        let What::Old(OldKind::Note, entry) = &item.what else {
            return None;
        };
        let key = self.id_key()?;
        let mut note = self.open_note(entry).ok()?;
        let files = self.copy_files(key, &mut note.content, &mut note.attachments);
        note.id = match to {
            Some(to) => to.to_string(),
            None => id_from(key, "note", &format!("{}\n{}", item.name.id, contents_of(&note)?)),
        };
        let body = convert_note(&note, &self.items()).ok()?;
        self.items().seal_body(ItemKind::Note, &note.id, Body::Note(body.clone())).ok()?;
        Some(ItemCopy { body, files, other_key: String::new(), has_token: true })
    }

    /// A version as one of the note `to`.
    pub fn copy_version(&self, item: &SourceItem, to: &str) -> Option<ItemCopy<VersionBody>> {
        let What::Old(OldKind::Version, entry) = &item.what else {
            return None;
        };
        let key = self.id_key()?;
        let mut version = self.open_version(entry).ok()?;
        let other_key = id_from(key, "version", &format!("{to}\n{}", item.name.id));
        let number = item.name.id.strip_prefix(&format!("{}:", version.note_id))
            .filter(|number| (1..=15).contains(&number.len()) && number.chars().all(|digit| digit.is_ascii_digit()));
        version.version_key = number.map_or_else(|| other_key.clone(), |number| format!("{to}:{number}"));
        version.note_id = to.to_string();
        let files = self.copy_files(key, &mut version.content, &mut version.attachments);
        let has_token = version.content_hash.as_deref().is_some_and(is_token);
        let body = convert_version(&version, &self.items()).ok()?;
        self.items().seal_body(ItemKind::Version, &version.version_key, Body::Version(body.clone())).ok()?;
        Some(ItemCopy { body, files, other_key, has_token })
    }
}

/// Files with a good id keep it
fn copied_file_id(key: &[u8; 32], id: &str) -> String {
    if is_uuid(id) { id.to_string() } else { id_from(key, "file", id) }
}

fn contents_of(note: &OpenedNote) -> Option<String> {
    serde_json::to_string(&Copied {
        created_at: &note.created_at,
        content: &note.content,
        tags: &note.tags,
        attachments: note.attachments.iter()
            .map(|file| CopiedFile { id: &file.id, filename: &file.filename, mime_type: &file.mime_type, size: file.size })
            .collect(),
        syntax_language: note.syntax_language.as_deref(),
        word_wrap: note.word_wrap,
        color: note.color.as_deref(),
        id: &note.id,
        modified_at: &note.modified_at,
        pinned: note.pinned,
        archived: note.archived,
        archived_at: note.archived_at.as_deref(),
        locked: note.locked,
        locked_at: note.locked_at.as_deref(),
        deleted: note.deleted,
        deleted_at: note.deleted_at.as_deref(),
    }).ok()
}

fn require_known(kind: &str) -> Result<(), UnknownKind> {
    match ItemKind::of(kind) {
        Some(ItemKind::Note | ItemKind::Version | ItemKind::Search) => Ok(()),
        _ => Err(UnknownKind),
    }
}

fn about_body(body: &Body) -> About {
    let (title, date) = match body {
        Body::Note(note) => (Some(note_title(&note.content, &note.tags)), note.modified_at),
        Body::Version(version) => (Some(note_title(&version.content, &version.tags)), version.created_at),
        Body::Search(search) => (Some(search.name.clone()), search.modified_at),
        Body::Deletion(deletion) => (None, deletion.deleted_at),
    };
    About { title, date: Some(date) }
}

/// None for one without a name, as it can't be named to anybody
fn old_item(kind: OldKind, entry: Box<RawValue>) -> Option<SourceItem> {
    let fields = Fields::of(&entry);
    let id_in = |field| fields.text(field).ok().flatten();
    let (id, kind_name) = match kind {
        OldKind::Note | OldKind::Deletion => (id_in("id")?, ItemKind::Note),
        OldKind::Version => (id_in("versionKey")?, ItemKind::Version),
        OldKind::Search => (id_in("id")?, ItemKind::Search),
    };
    let note_id = if kind == OldKind::Version { Some(id_in("noteId")?) } else { None };
    // Also of an item that doesn't open
    let files = match kind {
        OldKind::Note | OldKind::Version => {
            fields.list("attachments").unwrap_or_default().iter().filter_map(|file| Fields::of(file).text("id").ok().flatten()).collect()
        }
        OldKind::Search | OldKind::Deletion => Vec::new(),
    };
    Some(SourceItem {
        name: ItemRef { kind: kind_name.as_str().to_string(), id }, note_id, is_gone: kind == OldKind::Deletion, files, what: What::Old(kind, entry),
    })
}

fn open_deletion(entry: &RawValue) -> Opened<OpenedDeletion> {
    let fields = Fields::of(entry);
    Ok(OpenedDeletion { id: fields.text("id")?.ok_or(Unopened("id"))?, deleted_at: fields.text("deletedAt")?.unwrap_or_default() })
}
