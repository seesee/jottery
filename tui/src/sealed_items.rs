//! Between what this client stores and the sealed items of version 2 of the sync protocol:
//! notes, versions, searches, deletions and files.
//!
//! A body is made from a row as it is, because anything in it that can't be read has to stop
//! the item: sending the rest under a new token would take that away on every device. What
//! is made from a body is left to the caller to store.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::chain::{repair_chain, ChainItem};
use crate::crypto::sealed::{ItemName, RevisionKind, SealedDataError, SyncKeys};
use crate::crypto::{CryptoService, EncryptedData};
use crate::models::validation::is_uuid;
use crate::models::{Attachment, Note, SyntaxLanguage, UnknownFields};
use crate::repository::sealed::{encrypt_extra, read_extra, ItemKind, StoredDeletion};
use crate::repository::{StoredNote, StoredSearch, StoredVersion};
use crate::sealed_body::{
    date_for_token, is_token, nearest_order, nearest_size, read_body, stored_date, token_date, write_body, AttachmentBody, Body,
    BodyItem, BodyKind, BodyRefusal, DeletionBody, NoteBody, SearchBody, VersionBody,
};

/// The longest id that a server takes, in bytes
const MAX_ID_BYTES: usize = 200;

/// Whether a server takes this as an id
pub fn is_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES && !id.chars().any(char::is_control)
}

/// Anything synced, as the server has it (docs/sync-protocol.md, "Items"). Of a pulled one,
/// everything but `data` is the server's word: act on what `open` gives.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedItem {
    /// `note`, `version`, `search`, or one from a later version
    pub kind: String,
    pub id: String,
    pub note_id: Option<String>,
    pub rev: String,
    /// Earlier revisions, newest first
    pub ancestors: Vec<String>,
    /// Ids of the files it refers to
    pub blobs: Vec<String>,
    pub gone: bool,
    /// The envelope, not its base64
    pub data: Vec<u8>,
}

impl std::fmt::Debug for SealedItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SealedItem({} {}, {} bytes)", self.kind, self.id, self.data.len())
    }
}

/// An item to push, with the token of the state it holds: by the time the server has
/// answered, the item may have a newer one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingItem {
    pub item: SealedItem,
    pub token: String,
}

/// Something stored that no other client could read, so it can't be sent. It names the field,
/// and never says what is in it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the {field} of a {} can't be sent", .kind.as_str())]
pub struct UnsendableItem {
    pub kind: ItemKind,
    pub id: String,
    pub field: &'static str,
}

/// Why a note isn't sealed. It isn't an `UnsendableItem`, as something has to be done about the
/// first, and then the note can go.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoteRefusal {
    /// This device can't vouch for the note's list of files (`Note::attachments_complete`). A
    /// sealed body replaces the whole list, so a file that is missing from it would leave the
    /// note on every device, and then be deleted. Before this note can go, the server's copy has
    /// to say what is missing: see `NoteRepository::complete_files`.
    #[error("the list of files of a note may lack some")]
    FilesIncomplete { id: String },
    #[error(transparent)]
    Unsendable(#[from] UnsendableItem),
}

/// Why nothing in an item from a server is used
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpeningRefusal {
    #[error("it doesn't open under this key, as that revision of that item")]
    Sealed,
    #[error(transparent)]
    Body(#[from] BodyRefusal),
}

/// Reads the fields of one item, so that one that can't be read is known by its name. The
/// cause isn't told: what a parser says can quote what it was given.
struct Reading<'a> {
    kind: ItemKind,
    id: &'a str,
}

type Sendable<T> = Result<T, UnsendableItem>;

impl Reading<'_> {
    fn refuse(&self, field: &'static str) -> UnsendableItem {
        UnsendableItem { kind: self.kind, id: self.id.to_string(), field }
    }

    fn field<T, E>(&self, field: &'static str, read: Result<T, E>) -> Sendable<T> {
        read.map_err(|_| self.refuse(field))
    }

    fn date(&self, field: &'static str, stored: &str) -> Sendable<DateTime<Utc>> {
        stored_date(stored).ok_or_else(|| self.refuse(field))
    }

    fn optional_date(&self, field: &'static str, stored: Option<&str>) -> Sendable<Option<DateTime<Utc>>> {
        stored.map(|stored| self.date(field, stored)).transpose()
    }
}

/// What a row has of what a note and a version both have
struct StoredContents<'a> {
    content: &'a str,
    tags: &'a str,
    attachments: &'a str,
    extra: Option<&'a str>,
}

struct Contents {
    content: String,
    tags: Vec<String>,
    attachments: Vec<AttachmentBody>,
    extra: crate::sealed_body::Extra,
}

/// An empty name or hash is none.
fn if_any(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.is_empty()).map(str::to_string)
}

/// The names of a chain that the readers of a body keep, repaired as a change would do it, so
/// that what the server accepted last is in it.
fn body_chain(item: &ChainItem<'_>) -> Vec<String> {
    repair_chain(item).into_iter().filter(|token| is_token(token)).collect()
}

/// Another client may keep a longer one.
pub fn stored_chain(content_hash: &str, hash_chain: &[String]) -> Vec<String> {
    repair_chain(&ChainItem { content_hash: Some(content_hash), hash_chain: Some(hash_chain), ..Default::default() })
}

fn read_chain(stored: &Option<String>) -> Option<Vec<String>> {
    serde_json::from_str(stored.as_deref()?).ok()
}

fn unknown_fields(fields: &crate::sealed_body::Extra, attachments: &[AttachmentBody]) -> UnknownFields {
    let of_files: BTreeMap<_, _> = attachments.iter()
        .filter(|attachment| !attachment.extra.is_empty())
        .map(|attachment| (attachment.id.clone(), attachment.extra.clone()))
        .collect();
    UnknownFields { fields: fields.clone(), attachments: of_files }
}

/// A file and its thumbnail stay where this device keeps them.
fn stored_attachments(attachments: &[AttachmentBody], held: &[Attachment]) -> Vec<Attachment> {
    attachments.iter()
        .map(|attachment| {
            let own = held.iter().find(|own| own.id == attachment.id);
            Attachment {
                id: attachment.id.clone(),
                filename: attachment.filename.clone(),
                mime_type: attachment.mime_type.clone(),
                size: attachment.size,
                data: own.map_or_else(|| attachment.id.clone(), |own| own.data.clone()),
                thumbnail_data: own.and_then(|own| own.thumbnail_data.clone()),
            }
        })
        .collect()
}

/// Add to a note the files that the server's copy of it has and its own list lacks, after its
/// own, and with what a later version says of them. Of a file in both, the note's own entry
/// stays. Says whether there were any.
pub fn join_files(note: &mut Note, servers: &[AttachmentBody]) -> bool {
    let before = note.attachments.len();
    for file in servers {
        if note.attachments.iter().any(|own| own.id == file.id) {
            continue;
        }
        note.attachments.extend(stored_attachments(std::slice::from_ref(file), &[]));
        // Any that are there are left from a file that the note once had
        note.extra.attachments.remove(&file.id);
        if !file.extra.is_empty() {
            note.extra.attachments.insert(file.id.clone(), file.extra.clone());
        }
    }
    note.attachments.len() > before
}

/// A server's note as this device stores it when it takes it at `now`, with nothing unsent.
/// `held` is the note it replaces, for what only this device knows. What the server's copy
/// lacks is this client's default, as a pull of today has it, and never what `held` has.
///
/// `store_as_given` leaves out when a note was made, and `remote_deleted_at` isn't a field of
/// a note: both are for the caller.
pub fn note_from(body: &NoteBody, held: Option<&Note>, now: DateTime<Utc>) -> Note {
    let (syntax_language, syntax_unknown) = SyntaxLanguage::from_stored(body.syntax_language.as_deref().unwrap_or("markdown"));
    Note {
        id: body.id.clone(),
        created_at: body.created_at,
        modified_at: body.modified_at,
        synced_at: Some(now),
        content: body.content.clone(),
        tags: body.tags.clone(),
        attachments: stored_attachments(&body.attachments, held.map_or(&[], |held| &held.attachments)),
        pinned: body.pinned,
        archived: body.archived,
        archived_at: body.archived_at,
        locked: body.locked,
        locked_at: body.locked_at,
        deleted: body.deleted,
        deleted_at: body.deleted_at,
        sync_hash: held.and_then(|held| held.sync_hash.clone()),
        version: body.version,
        word_wrap: body.word_wrap.unwrap_or(true),
        syntax_language,
        syntax_unknown,
        color: body.color.clone(),
        content_hash: Some(body.content_hash.clone()),
        parent_hash: body.parent_hash.clone(),
        hash_chain: Some(stored_chain(&body.content_hash, &body.hash_chain)),
        show_preview: held.and_then(|held| held.show_preview),
        needs_sync: false,
        attachments_complete: true,
        only_binned: false,
        deleted_elsewhere: false,
        accepted_token: Some(body.content_hash.clone()),
        extra: unknown_fields(&body.extra, &body.attachments),
    }
}

/// The record of a deletion that a server has. It's never sent again, so fields not known
/// here aren't kept.
pub fn deletion_from(body: &DeletionBody, kind: ItemKind, id: &str) -> StoredDeletion {
    StoredDeletion {
        kind,
        id: id.to_string(),
        deleted_at: body.deleted_at,
        token: Some(body.content_hash.clone()),
        hash_chain: Some(stored_chain(&body.content_hash, &body.hash_chain)),
        accepted_token: Some(body.content_hash.clone()),
        sent: true,
    }
}

/// The keys on both sides: the vault's own, which rows are encrypted under, and the account's.
pub struct SealedItems<'a> {
    key: &'a [u8; 32],
    keys: &'a SyncKeys,
    crypto: CryptoService,
}

impl<'a> SealedItems<'a> {
    pub fn new(key: &'a [u8; 32], keys: &'a SyncKeys) -> Self {
        Self { key, keys, crypto: CryptoService::new() }
    }

    pub fn sync_keys(&self) -> &'a SyncKeys {
        self.keys
    }

    // ------------------------------------------------------------ From a row to a body

    fn text(&self, stored: &str) -> Result<String> {
        let encrypted: EncryptedData = serde_json::from_str(stored)?;
        self.crypto.decrypt_text(&encrypted, self.key)
    }

    /// Older builds left some names encrypted. Today's sync also takes the quotes off a name that
    /// is a JSON string (`filename_from_sync`), but no other client does.
    fn filename(&self, stored: String) -> Result<String> {
        if serde_json::from_str::<EncryptedData>(&stored).is_ok() { self.text(&stored) } else { Ok(stored) }
    }

    /// An entry that is no text is left out, as no client could show it.
    fn tags(&self, stored: &str) -> Result<Vec<String>> {
        let entries: Vec<Value> = serde_json::from_str(&self.text(stored)?)?;
        Ok(entries.into_iter()
            .filter_map(|entry| match entry {
                Value::String(tag) => Some(tag),
                _ => None,
            })
            .collect())
    }

    fn contents(&self, reading: &Reading<'_>, stored: &StoredContents<'_>) -> Sendable<Contents> {
        let content = reading.field("content", self.text(stored.content))?;
        let tags = reading.field("tags", self.tags(stored.tags))?;
        let files: Vec<Attachment> = reading.field("attachments", serde_json::from_str(stored.attachments))?;
        let extra = reading.field("extra", read_extra(&self.crypto, stored.extra, self.key))?;
        let attachments = files.into_iter()
            .map(|file| Ok(AttachmentBody {
                filename: self.filename(file.filename)?,
                mime_type: file.mime_type,
                size: nearest_size(file.size),
                extra: extra.attachments.get(&file.id).cloned().unwrap_or_default(),
                id: file.id,
            }))
            .collect::<Result<_>>();
        Ok(Contents { content, tags, attachments: reading.field("attachments", attachments)?, extra: extra.fields })
    }

    /// The item's own token, or the one that every device makes for it from its date. A name
    /// goes into tokens and revs, so it is checked before either is made. For a deletion this
    /// is the only check: its body has no id to show that no client would read it.
    fn token(
        &self,
        reading: &Reading<'_>,
        content_hash: &Option<String>,
        date_field: &'static str,
        date: &str,
    ) -> Sendable<String> {
        if reading.kind == ItemKind::Version {
            if !is_item_id(reading.id) {
                return Err(reading.refuse("versionKey"));
            }
        } else if !is_uuid(reading.id) {
            return Err(reading.refuse("id"));
        }
        if let Some(token) = if_any(content_hash.as_deref()) {
            return Ok(token);
        }
        reading.field(date_field, self.keys.legacy_token(reading.kind.as_str(), reading.id, &token_date(date)))
    }

    pub fn body_of_note(&self, note: &StoredNote) -> Result<NoteBody, NoteRefusal> {
        if !note.attachments_complete {
            return Err(NoteRefusal::FilesIncomplete { id: note.id.clone() });
        }
        let reading = Reading { kind: ItemKind::Note, id: &note.id };
        let content_hash = self.token(&reading, &note.content_hash, "modifiedAt", date_for_token(&note.modified_at, note.sent_date.as_deref()))?;
        let modified_at = reading.date("modifiedAt", &note.modified_at)?;
        let contents = self.contents(&reading, &StoredContents {
            content: &note.content, tags: &note.tags, attachments: &note.attachments, extra: note.extra.as_deref(),
        })?;
        let hash_chain = body_chain(&ChainItem {
            content_hash: Some(&content_hash),
            parent_hash: note.parent_hash.as_deref(),
            hash_chain: read_chain(&note.hash_chain).as_deref(),
            accepted_token: note.accepted_token.as_deref(),
        });
        Ok(NoteBody {
            id: note.id.clone(),
            // Unlike its other dates, no edit mends this one
            created_at: stored_date(&note.created_at).unwrap_or(modified_at),
            modified_at,
            content: contents.content,
            tags: contents.tags,
            attachments: contents.attachments,
            pinned: note.pinned,
            archived: note.archived,
            archived_at: reading.optional_date("archivedAt", note.archived_at.as_deref())?,
            locked: note.locked,
            locked_at: reading.optional_date("lockedAt", note.locked_at.as_deref())?,
            deleted: note.deleted,
            deleted_at: reading.optional_date("deletedAt", note.deleted_at.as_deref())?,
            version: note.version.max(0),
            word_wrap: Some(note.word_wrap),
            syntax_language: if_any(Some(&note.syntax_language)),
            color: if_any(note.color.as_deref()),
            content_hash,
            parent_hash: if_any(note.parent_hash.as_deref()),
            hash_chain,
            extra: contents.extra,
        })
    }

    pub fn body_of_version(&self, version: &StoredVersion) -> Sendable<VersionBody> {
        let reading = Reading { kind: ItemKind::Version, id: &version.version_key };
        let content_hash = self.token(&reading, &version.content_hash, "createdAt", &version.created_at)?;
        let contents = self.contents(&reading, &StoredContents {
            content: &version.content, tags: &version.tags, attachments: &version.attachments, extra: version.extra.as_deref(),
        })?;
        Ok(VersionBody {
            version_key: version.version_key.clone(),
            note_id: version.note_id.clone(),
            version: version.version.max(0),
            created_at: reading.date("createdAt", &version.created_at)?,
            synced_at: reading.date("syncedAt", &version.synced_at)?,
            content: contents.content,
            tags: contents.tags,
            attachments: contents.attachments,
            syntax_language: if_any(version.syntax_language.as_deref()),
            word_wrap: version.word_wrap,
            color: if_any(version.color.as_deref()),
            reason: version.reason.clone(),
            content_hash,
            parent_hash: if_any(version.parent_hash.as_deref()),
            extra: contents.extra,
        })
    }

    pub fn body_of_search(&self, search: &StoredSearch) -> Sendable<SearchBody> {
        let reading = Reading { kind: ItemKind::Search, id: &search.id };
        let content_hash = self.token(&reading, &search.content_hash, "modifiedAt", date_for_token(&search.modified_at, search.sent_date.as_deref()))?;
        let hash_chain = body_chain(&ChainItem {
            content_hash: Some(&content_hash),
            parent_hash: search.parent_hash.as_deref(),
            hash_chain: read_chain(&search.hash_chain).as_deref(),
            accepted_token: search.sync_hash.as_deref(),
        });
        Ok(SearchBody {
            id: search.id.clone(),
            name: reading.field("name", self.text(&search.name))?,
            query: reading.field("query", self.text(&search.query))?,
            order: nearest_order(search.sort_order),
            created_at: reading.date("createdAt", &search.created_at)?,
            modified_at: reading.date("modifiedAt", &search.modified_at)?,
            deleted: search.deleted,
            deleted_at: reading.optional_date("deletedAt", search.deleted_at.as_deref())?,
            version: search.version.max(0),
            content_hash,
            hash_chain,
            extra: reading.field("extra", read_extra(&self.crypto, search.extra.as_deref(), self.key))?.fields,
        })
    }

    pub fn body_of_deletion(&self, deletion: &StoredDeletion) -> Sendable<DeletionBody> {
        let reading = Reading { kind: deletion.kind, id: &deletion.id };
        if !matches!(deletion.kind, ItemKind::Note | ItemKind::Search) {
            return Err(reading.refuse("kind"));
        }
        let content_hash = self.token(&reading, &deletion.token, "deletedAt", &deletion.deleted_at.to_rfc3339())?;
        let hash_chain = body_chain(&ChainItem {
            content_hash: Some(&content_hash),
            hash_chain: deletion.hash_chain.as_deref(),
            accepted_token: deletion.accepted_token.as_deref(),
            ..Default::default()
        });
        Ok(DeletionBody { deleted_at: deletion.deleted_at, content_hash, hash_chain, extra: Default::default() })
    }

    // ------------------------------------------------------------ From a body to a row

    pub fn encrypted(&self, text: &str) -> Result<String> {
        Ok(serde_json::to_string(&self.crypto.encrypt_text(text, self.key)?)?)
    }

    /// `held` is the row it replaces, as for `note_from`.
    pub fn version_from(&self, body: &VersionBody, held: Option<&StoredVersion>) -> Result<StoredVersion> {
        let own: Vec<Attachment> = held.and_then(|held| serde_json::from_str(&held.attachments).ok()).unwrap_or_default();
        let attachments = stored_attachments(&body.attachments, &own);
        Ok(StoredVersion {
            version_key: body.version_key.clone(),
            note_id: body.note_id.clone(),
            version: body.version,
            created_at: body.created_at.to_rfc3339(),
            synced_at: body.synced_at.to_rfc3339(),
            content: self.encrypted(&body.content)?,
            tags: self.encrypted(&serde_json::to_string(&body.tags)?)?,
            syntax_language: body.syntax_language.clone(),
            word_wrap: body.word_wrap,
            show_preview: held.and_then(|held| held.show_preview),
            color: body.color.clone(),
            reason: body.reason.clone(),
            content_hash: Some(body.content_hash.clone()),
            parent_hash: body.parent_hash.clone(),
            extra: encrypt_extra(&self.crypto, &unknown_fields(&body.extra, &body.attachments), &attachments, self.key)?,
            attachments: serde_json::to_string(&attachments)?,
        })
    }

    /// A server's search as this device stores it when it takes it at `now`. It has nothing that
    /// is only this device's.
    pub fn search_from(&self, body: &SearchBody, now: DateTime<Utc>) -> Result<StoredSearch> {
        let hash_chain = stored_chain(&body.content_hash, &body.hash_chain);
        Ok(StoredSearch {
            id: body.id.clone(),
            name: self.encrypted(&body.name)?,
            query: self.encrypted(&body.query)?,
            sort_order: body.order,
            created_at: body.created_at.to_rfc3339(),
            modified_at: body.modified_at.to_rfc3339(),
            synced_at: Some(now.to_rfc3339()),
            deleted: body.deleted,
            deleted_at: body.deleted_at.map(|at| at.to_rfc3339()),
            version: body.version,
            needs_sync: false,
            content_hash: Some(body.content_hash.clone()),
            parent_hash: hash_chain.get(1).cloned(), // the body has no field for it
            hash_chain: Some(serde_json::to_string(&hash_chain)?),
            sync_hash: Some(body.content_hash.clone()),
            extra: encrypt_extra(&self.crypto, &unknown_fields(&body.extra, &[]), &[], self.key)?,
            sent_date: None,
        })
    }

    // ------------------------------------------------------------ Sealing and opening

    pub fn seal_note(&self, note: &StoredNote) -> Result<OutgoingItem, NoteRefusal> {
        Ok(self.seal(ItemKind::Note, &note.id, Body::Note(self.body_of_note(note)?))?)
    }

    pub fn seal_version(&self, version: &StoredVersion) -> Sendable<OutgoingItem> {
        self.seal(ItemKind::Version, &version.version_key, Body::Version(self.body_of_version(version)?))
    }

    pub fn seal_search(&self, search: &StoredSearch) -> Sendable<OutgoingItem> {
        self.seal(ItemKind::Search, &search.id, Body::Search(self.body_of_search(search)?))
    }

    pub fn seal_deletion(&self, deletion: &StoredDeletion) -> Sendable<OutgoingItem> {
        self.seal(deletion.kind, &deletion.id, Body::Deletion(self.body_of_deletion(deletion)?))
    }

    /// The one place that works out what the server is told about an item, all of it from the
    /// body.
    fn seal(&self, kind: ItemKind, id: &str, body: Body) -> Sendable<OutgoingItem> {
        let reading = Reading { kind, id };
        // First, as it refuses what the rest relies on
        let written = write_body(&body).map_err(|refusal| reading.refuse(match refusal {
            BodyRefusal::Field(field) => field,
            // As a whole it's refused only for what a later version put into it
            _ => "extra",
        }))?;

        let (token, chain, files, note_id): (String, &[String], &[AttachmentBody], Option<&str>) = match &body {
            Body::Note(note) => (note.content_hash.clone(), &note.hash_chain, &note.attachments, None),
            Body::Version(version) => (version.content_hash.clone(), &[], &version.attachments, Some(&version.note_id)),
            Body::Search(search) => (search.content_hash.clone(), &search.hash_chain, &[], None),
            Body::Deletion(deletion) => (deletion.content_hash.clone(), &deletion.hash_chain, &[], None),
        };
        // A version is known by the state of the note that it holds
        let (rev_kind, rev_id) = match (kind, note_id) {
            (ItemKind::Search, _) => (RevisionKind::Search, id),
            (_, note_id) => (RevisionKind::Note, note_id.unwrap_or(id)),
        };
        let rev_of = |token: &str| self.keys.revision_id(rev_kind, rev_id, token);
        let rev = reading.field("contentHash", rev_of(&token))?;
        let ancestors = chain.iter().skip(1).filter(|token| is_token(token)).map(|token| rev_of(token)).collect::<Result<_, _>>();

        let name = ItemName { kind: kind.as_str(), id, rev: &rev };
        let data = String::from_utf8(written).map_err(|_| SealedDataError::Unreadable)
            .and_then(|text| self.keys.seal_item(&name, &text));
        Ok(OutgoingItem {
            item: SealedItem {
                kind: kind.as_str().to_string(),
                id: id.to_string(),
                note_id: note_id.map(str::to_string),
                ancestors: reading.field("hashChain", ancestors)?,
                blobs: files.iter().map(|file| file.id.clone()).collect(),
                gone: matches!(body, Body::Deletion(_)),
                data: reading.field("id", data)?,
                rev,
            },
            token,
        })
    }

    /// A body as another client may have written it, which no row here could give
    #[cfg(test)]
    pub fn seal_body(&self, kind: ItemKind, id: &str, body: Body) -> Sendable<OutgoingItem> {
        self.seal(kind, id, body)
    }

    /// What is sealed in an item from a server, once it's sure that it is what it says. None if
    /// it's of a kind this client doesn't know, which a pull passes over.
    pub fn open(&self, item: &SealedItem) -> Result<Option<Body>, OpeningRefusal> {
        let kind = match item.kind.as_str() {
            "note" => BodyKind::Note,
            "version" => BodyKind::Version,
            "search" => BodyKind::Search,
            _ => return Ok(None),
        };
        let text = self.keys.open_item(&ItemName { kind: &item.kind, id: &item.id, rev: &item.rev }, &item.data)
            .map_err(|_| OpeningRefusal::Sealed)?;
        Ok(Some(read_body(&BodyItem { kind, id: &item.id, rev: &item.rev }, text.as_bytes(), self.keys)?))
    }

    /// A file's bytes, as `AttachmentRepository::get` has them, to be sent.
    pub fn seal_file(&self, id: &str, bytes: &[u8]) -> Sendable<Vec<u8>> {
        let reading = Reading { kind: ItemKind::File, id };
        if !is_uuid(id) {
            return Err(reading.refuse("id"));
        }
        reading.field("data", self.keys.seal_blob(id, bytes))
    }

    /// A fetched file's bytes. One that doesn't open is an error: that isn't the same as the
    /// server having none.
    pub fn open_file(&self, id: &str, sealed: &[u8]) -> Result<Vec<u8>, SealedDataError> {
        self.keys.open_blob(id, sealed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::repository::sealed::SealedSyncRepository;
    use crate::repository::{NoteRepository, NoteVersionRepository, SavedSearchRepository};
    use rusqlite::types::Value as Cell;
    use rusqlite::{params, Connection};
    use serde_json::json;

    const ID: &str = "3F2B8C1A-9D4E-4F6A-8B2C-1A5E7D9F0B34"; // as iOS writes them
    const FILE: &str = "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d";
    const OTHER_FILE: &str = "c56a4180-65aa-42ec-a945-5fd21dec0538";
    const SEARCH: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    /// A hash from before tokens
    const HASH: &str = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    const TOKEN: &str = "EREREREREREREREREREREQ";
    const OLD_TOKEN: &str = "EhISEhISEhISEhISEhISEg";
    const OLDER_TOKEN: &str = "ExMTExMTExMTExMTExMTEw";
    const SECRET: &str = "a secret";

    struct Fixture {
        db: Database,
        key: [u8; 32],
        keys: SyncKeys,
    }

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn some(text: &str) -> Option<String> {
        Some(text.to_string())
    }

    fn fields(value: Value) -> crate::sealed_body::Extra {
        value.as_object().unwrap().clone()
    }

    fn file(id: &str, name: &str) -> Attachment {
        Attachment {
            id: id.to_string(), filename: name.to_string(), mime_type: "text/plain".to_string(), size: 256,
            data: format!("where {id} is"), thumbnail_data: some("a thumbnail"),
        }
    }

    /// A value in every field, no two the same where they could be mistaken for each other
    fn note() -> Note {
        Note {
            id: ID.to_string(),
            created_at: at("2025-01-01T14:30:00Z"),
            modified_at: at("2025-01-02T09:15:00.123456Z"),
            synced_at: Some(at("2025-01-03T00:00:00Z")),
            tags: vec!["Work".to_string(), " ".to_string(), "caf\u{e9}".to_string()],
            attachments: vec![file(FILE, "r\u{e9}sum\u{e9}.txt"), file(OTHER_FILE, "b.txt")],
            pinned: true,
            archived: true,
            archived_at: Some(at("2025-01-02T09:00:00Z")),
            locked: true,
            locked_at: Some(at("2025-01-02T09:05:00Z")),
            deleted: true,
            deleted_at: Some(at("2025-01-02T09:10:00Z")),
            version: 6,
            word_wrap: false,
            syntax_language: SyntaxLanguage::Plain,
            syntax_unknown: some("c++"),
            color: some("red"),
            content_hash: some(TOKEN),
            parent_hash: some(OLD_TOKEN),
            hash_chain: Some(vec![TOKEN.to_string(), OLD_TOKEN.to_string(), HASH.to_string()]),
            accepted_token: some(OLD_TOKEN),
            show_preview: Some(true),
            extra: UnknownFields {
                fields: fields(json!({ "mood": "good", "deep": { "a": [1, null] } })),
                attachments: [(FILE.to_string(), fields(json!({ "alt": "text" })))].into(),
            },
            ..Note::new("\u{feff}# Title\nSome text".to_string())
        }
    }

    impl Fixture {
        fn new() -> Self {
            let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
            // The key of docs/sealed-item-fixture.json
            let sync_key: [u8; 32] = std::array::from_fn(|n| n as u8);
            Self { db, key: CryptoService::new().generate_master_key(), keys: SyncKeys::derive(&sync_key) }
        }

        fn conn(&self) -> &Connection {
            self.db.connection()
        }

        fn items(&self) -> SealedItems<'_> {
            SealedItems::new(&self.key, &self.keys)
        }

        fn encrypted(&self, text: &str) -> String {
            self.items().encrypted(text).unwrap()
        }

        fn store(&self, note: &Note) -> StoredNote {
            let repo = NoteRepository::new(self.conn());
            self.conn().execute("DELETE FROM notes", []).unwrap();
            repo.create_as_given(&Note { needs_sync: false, ..note.clone() }, &self.key).unwrap();
            repo.stored(&note.id).unwrap().unwrap()
        }

        /// The full note's row with one column as no change here would leave it
        fn note_with(&self, column: &str, value: impl Into<Cell>) -> StoredNote {
            self.store(&note());
            self.conn().execute(&format!("UPDATE notes SET {column} = ?1"), params![value.into()]).unwrap();
            NoteRepository::new(self.conn()).stored(ID).unwrap().unwrap()
        }

        /// A value in every field
        fn version(&self) -> StoredVersion {
            StoredVersion {
                version_key: format!("{ID}:5"),
                note_id: ID.to_string(),
                version: 5,
                created_at: "2025-01-01T18:00:00+00:00".to_string(),
                synced_at: "2025-01-01T19:00:00.25+00:00".to_string(),
                content: self.encrypted("An earlier text"),
                tags: self.encrypted("[\"Earlier\"]"),
                attachments: serde_json::to_string(&[file(FILE, "old.txt")]).unwrap(),
                syntax_language: some("rust"),
                word_wrap: Some(false),
                show_preview: Some(true),
                color: some("blue"),
                reason: "restore".to_string(),
                content_hash: some(TOKEN),
                parent_hash: some(OLD_TOKEN),
                extra: Some(self.encrypted(&json!({
                    "fields": { "mood": "good" }, "attachments": { FILE: { "alt": "text" } },
                }).to_string())),
            }
        }

        fn search(&self) -> StoredSearch {
            StoredSearch {
                id: SEARCH.to_string(),
                name: self.encrypted("Name"),
                query: self.encrypted("#query"),
                sort_order: -3,
                created_at: "2025-01-04T10:00:00+00:00".to_string(),
                modified_at: "2025-01-04T11:00:00+00:00".to_string(),
                synced_at: None,
                deleted: true,
                deleted_at: some("2025-01-04T12:00:00+00:00"),
                version: 2,
                needs_sync: true,
                content_hash: some(TOKEN),
                parent_hash: some(OLD_TOKEN),
                hash_chain: Some(json!([TOKEN, OLD_TOKEN]).to_string()),
                sync_hash: some(OLD_TOKEN),
                extra: Some(self.encrypted(&json!({ "fields": { "icon": "star" }, "attachments": {} }).to_string())),
                sent_date: None,
            }
        }

        /// What another device reads of an item that is sent
        fn sent(&self, outgoing: &OutgoingItem) -> Body {
            self.items().open(&outgoing.item).unwrap().unwrap()
        }

        fn legacy(&self, kind: &str, id: &str, date: &str) -> String {
            self.keys.legacy_token(kind, id, date).unwrap()
        }

        fn rev(&self, id: &str, token: &str) -> String {
            self.keys.revision_id(RevisionKind::Note, id, token).unwrap()
        }
    }

    fn deletion() -> StoredDeletion {
        StoredDeletion {
            kind: ItemKind::Note,
            id: ID.to_string(),
            deleted_at: at("2025-02-01T00:00:00Z"),
            token: some(TOKEN),
            hash_chain: Some(vec![TOKEN.to_string(), OLD_TOKEN.to_string()]),
            accepted_token: some(OLD_TOKEN),
            sent: false,
        }
    }

    // -------------------------------------------------------- Bodies

    #[test]
    fn a_note_is_written_with_all_that_is_known_of_it() {
        let fixture = Fixture::new();
        let stored = fixture.store(&note());

        assert_eq!(fixture.items().body_of_note(&stored).unwrap(), NoteBody {
            id: ID.to_string(),
            created_at: at("2025-01-01T14:30:00Z"),
            modified_at: at("2025-01-02T09:15:00.123456Z"),
            content: "\u{feff}# Title\nSome text".to_string(),
            tags: vec!["Work".to_string(), " ".to_string(), "caf\u{e9}".to_string()],
            attachments: vec![
                AttachmentBody {
                    id: FILE.to_string(), filename: "r\u{e9}sum\u{e9}.txt".to_string(), mime_type: "text/plain".to_string(),
                    size: 256, extra: fields(json!({ "alt": "text" })),
                },
                AttachmentBody {
                    id: OTHER_FILE.to_string(), filename: "b.txt".to_string(), mime_type: "text/plain".to_string(),
                    size: 256, extra: Default::default(),
                },
            ],
            pinned: true,
            archived: true,
            archived_at: Some(at("2025-01-02T09:00:00Z")),
            locked: true,
            locked_at: Some(at("2025-01-02T09:05:00Z")),
            deleted: true,
            deleted_at: Some(at("2025-01-02T09:10:00Z")),
            version: 6,
            word_wrap: Some(false),
            syntax_language: some("c++"),
            color: some("red"),
            content_hash: TOKEN.to_string(),
            parent_hash: some(OLD_TOKEN),
            hash_chain: vec![TOKEN.to_string(), OLD_TOKEN.to_string(), HASH.to_string()],
            extra: fields(json!({ "mood": "good", "deep": { "a": [1, null] } })),
        });
    }

    /// Each by itself, or two that were swapped would go unseen where they are all on.
    #[test]
    fn each_flag_goes_out_and_comes_back_as_itself() {
        let fixture = Fixture::new();
        type Set = fn(&mut Note);
        let flags: [(&str, Set); 5] = [
            ("pinned", |note| note.pinned = true),
            ("archived", |note| note.archived = true),
            ("locked", |note| note.locked = true),
            ("deleted", |note| note.deleted = true),
            ("wordWrap", |note| note.word_wrap = true),
        ];
        for (name, set) in flags {
            let mut one = Note { word_wrap: false, ..Note::new("Text".to_string()) };
            set(&mut one);
            let outgoing = fixture.items().seal_note(&fixture.store(&one)).unwrap();
            let text = fixture.keys.open_item(
                &ItemName { kind: "note", id: &one.id, rev: &outgoing.item.rev }, &outgoing.item.data,
            ).unwrap();
            let written: Value = serde_json::from_str(&text).unwrap();
            for (other, _) in flags {
                assert_eq!(written[other], json!(other == name), "{other} of a note that is {name}");
            }

            let Body::Note(body) = fixture.sent(&outgoing) else { panic!() };
            let back = note_from(&body, None, Utc::now());
            let all = |note: &Note| (note.pinned, note.archived, note.locked, note.deleted, note.word_wrap);
            assert_eq!(all(&back), all(&one), "{name}");
        }
    }

    /// Stored, sent, taken on the same device and stored again, nothing is different.
    #[test]
    fn a_note_survives_the_round_trip() {
        let fixture = Fixture::new();
        let plain = || Note { content_hash: some(HASH), ..Note::new("Text".to_string()) };
        let long: Vec<String> = (0..50).map(|n| format!("{n:->22}")).collect();
        let notes = [
            note(),
            plain(),
            Note { content: String::new(), show_preview: Some(false), color: some("teal"), ..plain() },
            Note { syntax_language: SyntaxLanguage::Javascript, syntax_unknown: some("js"), ..plain() },
            Note { syntax_language: SyntaxLanguage::Json, ..plain() },
            Note { syntax_language: SyntaxLanguage::Plain, syntax_unknown: some("objective-c"), ..plain() },
            Note { content_hash: long.first().cloned(), parent_hash: long.get(1).cloned(), hash_chain: Some(long), ..plain() },
            Note { created_at: at("0001-01-01T00:00:00Z"), modified_at: at("9999-12-31T23:59:59.999999999Z"), ..plain() },
            Note { attachments: vec![Attachment { mime_type: String::new(), thumbnail_data: None, ..file(FILE, "") }], ..plain() },
        ];
        for one in notes {
            let stored = fixture.store(&one);
            let held = NoteRepository::new(fixture.conn()).get(&one.id, &fixture.key).unwrap().unwrap();
            let before = fixture.items().body_of_note(&stored).unwrap();

            // Whether this device's own list was, says nothing of the server's
            let held = Note { attachments_complete: false, ..held };
            let taken = note_from(&before, Some(&held), at("2025-06-01T00:00:00Z"));
            let again = fixture.store(&taken);

            assert_eq!(fixture.items().body_of_note(&again).unwrap(), before);
            assert_eq!((taken.show_preview, &taken.syntax_unknown), (held.show_preview, &one.syntax_unknown));
            assert_eq!(serde_json::to_value(&taken.attachments).unwrap(), serde_json::to_value(&held.attachments).unwrap());
            assert_eq!(taken.synced_at, Some(at("2025-06-01T00:00:00Z")));
            assert!(!taken.needs_sync && taken.attachments_complete && !taken.only_binned && !taken.deleted_elsewhere);
            assert_eq!(taken.accepted_token, one.content_hash);
        }
    }

    /// What this device had is no part of the server's note, but for what is only its own.
    #[test]
    fn a_taken_note_has_nothing_of_the_one_it_replaces() {
        let fixture = Fixture::new();
        let body = NoteBody {
            archived: false, archived_at: None, locked_at: None, deleted_at: None, word_wrap: None, syntax_language: None,
            color: None, parent_hash: None, hash_chain: vec![TOKEN.to_string()], extra: Default::default(),
            attachments: vec![AttachmentBody {
                id: OTHER_FILE.to_string(), filename: "new".to_string(), mime_type: "image/png".to_string(), size: 1,
                extra: Default::default(),
            }],
            ..fixture.items().body_of_note(&fixture.store(&note())).unwrap()
        };

        let taken = note_from(&body, Some(&note()), Utc::now());

        assert_eq!((taken.archived_at, taken.locked_at, taken.deleted_at), (None, None, None));
        assert!(taken.word_wrap && taken.syntax_name() == "markdown" && taken.color.is_none());
        assert_eq!((taken.parent_hash, taken.extra), (None, UnknownFields::default()));
        assert_eq!(taken.attachments[0].filename, "new");
        assert_eq!(taken.attachments[0].data, format!("where {OTHER_FILE} is"));
        assert_eq!(taken.show_preview, Some(true));

        let new = note_from(&body, None, Utc::now());
        assert_eq!((new.show_preview, new.attachments[0].data.as_str()), (None, OTHER_FILE));
        assert!(new.attachments[0].thumbnail_data.is_none());
    }

    #[test]
    fn a_version_survives_the_round_trip() {
        let fixture = Fixture::new();
        let items = fixture.items();
        type Alter = fn(&mut StoredVersion);
        let alterations: [Alter; 5] = [
            |_| {},
            |version| {
                (version.syntax_language, version.word_wrap, version.show_preview) = (None, None, None);
                (version.color, version.parent_hash, version.extra) = (None, None, None);
                version.attachments = "[]".to_string();
            },
            |version| version.version_key = format!("{ID}:local:7c9e6679-7425-40de-944b-e07fc1f90ae7"),
            |version| version.version_key = "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_string(),
            |version| (version.reason, version.word_wrap) = ("manual-sync".to_string(), Some(true)),
        ];
        for alter in alterations {
            let mut version = fixture.version();
            alter(&mut version);
            let before = items.body_of_version(&version).unwrap();
            assert_eq!((&before.syntax_language, before.word_wrap), (&version.syntax_language, version.word_wrap));
            assert_eq!((&before.reason, before.version, &before.color), (&version.reason, 5, &version.color));
            assert_eq!((before.created_at, before.synced_at), (at("2025-01-01T18:00:00Z"), at("2025-01-01T19:00:00.25Z")));
            assert_eq!((before.content.as_str(), &before.tags), ("An earlier text", &vec!["Earlier".to_string()]));

            let taken = items.version_from(&before, Some(&version)).unwrap();

            assert_eq!(items.body_of_version(&taken).unwrap(), before);
            assert_eq!((taken.show_preview, &taken.attachments), (version.show_preview, &version.attachments));
            assert_eq!(items.version_from(&before, None).unwrap().show_preview, None);
        }
    }

    /// A version pulled into a row has to be readable as one.
    #[test]
    fn a_version_with_nothing_optional_is_readable_in_the_history() {
        let fixture = Fixture::new();
        fixture.store(&note());
        fixture.conn().execute(
            "INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason)
             VALUES ('a', ?1, 1, '2025-01-01T18:00:00Z', '2025-01-01T18:00:00Z', ?2, ?3, '[]', 'sync')",
            params![ID, fixture.encrypted("Text"), fixture.encrypted("[]")],
        ).unwrap();
        let versions = NoteVersionRepository::new(fixture.conn());
        let read = versions.get_versions_for_note(ID, &fixture.key).unwrap();
        assert_eq!((read.len(), read[0].word_wrap, read[0].syntax_language), (1, None, None));
        let stored = versions.stored("a").unwrap().unwrap();
        assert_eq!((stored.word_wrap, stored.syntax_language), (None, None));
    }

    #[test]
    fn a_search_survives_the_round_trip() {
        let fixture = Fixture::new();
        let items = fixture.items();
        for search in [fixture.search(), StoredSearch { deleted: false, deleted_at: None, extra: None, ..fixture.search() }] {
            let before = items.body_of_search(&search).unwrap();
            assert_eq!((before.name.as_str(), before.query.as_str(), before.order), ("Name", "#query", -3));
            assert_eq!((before.created_at, before.modified_at), (at("2025-01-04T10:00:00Z"), at("2025-01-04T11:00:00Z")));
            assert_eq!((before.deleted, before.version), (search.deleted, 2));

            let taken = items.search_from(&before, at("2025-06-01T00:00:00Z")).unwrap();

            assert_eq!(items.body_of_search(&taken).unwrap(), before);
            assert_eq!((taken.parent_hash, taken.needs_sync), (some(OLD_TOKEN), false));
            assert_eq!((taken.sync_hash, taken.synced_at), (some(TOKEN), some("2025-06-01T00:00:00+00:00")));
        }
    }

    #[test]
    fn a_search_is_read_from_its_row() {
        let fixture = Fixture::new();
        let repo = SavedSearchRepository::new(fixture.conn());
        let made = repo.create("Name", "#query", &fixture.key).unwrap();
        fixture.conn().execute(
            "UPDATE saved_searches SET sort_order = 9, version = 4, deleted_at = 'never', synced_at = 'then', parent_hash = 'p',
                content_hash = 'c', hash_chain = 'h', sync_hash = 's', extra = 'e'", [],
        ).unwrap();
        let stored = repo.stored(&made.id).unwrap().unwrap();
        assert_eq!((stored.sort_order, stored.version, stored.deleted, stored.needs_sync), (9, 4, false, true));
        assert_eq!((stored.deleted_at, stored.synced_at), (some("never"), some("then")));
        assert_eq!((stored.content_hash, stored.parent_hash), (some("c"), some("p")));
        assert_eq!((stored.hash_chain, stored.sync_hash, stored.extra), (some("h"), some("s"), some("e")));
        assert_eq!(fixture.items().text(&stored.name).unwrap(), "Name");
        assert_eq!(fixture.items().text(&stored.query).unwrap(), "#query");
        assert!(repo.stored("none").unwrap().is_none());
    }

    #[test]
    fn a_deletion_is_recorded_as_sent() {
        let fixture = Fixture::new();
        for kind in [ItemKind::Note, ItemKind::Search] {
            let deletion = StoredDeletion { kind, ..deletion() };
            let Body::Deletion(body) = fixture.sent(&fixture.items().seal_deletion(&deletion).unwrap()) else { panic!() };
            assert_eq!(deletion_from(&body, kind, ID), StoredDeletion {
                sent: true, accepted_token: some(TOKEN), ..deletion
            });
        }
    }

    #[test]
    fn a_long_chain_is_stored_cut() {
        let fixture = Fixture::new();
        let hash_chain: Vec<String> = (0..200).map(|n| format!("{n:->22}")).collect();
        let body = NoteBody {
            content_hash: hash_chain[0].clone(), hash_chain: hash_chain.clone(),
            ..fixture.items().body_of_note(&fixture.store(&note())).unwrap()
        };
        assert_eq!(note_from(&body, None, Utc::now()).hash_chain.unwrap(), hash_chain[..50]);
    }

    // -------------------------------------------------------- What rows can hold

    #[test]
    fn a_date_is_written_as_every_client_reads_it() {
        for (stored, read) in [
            ("2025-01-02T09:15:00+00:00", Some("2025-01-02T09:15:00Z")),
            // As it is
            ("2025-01-02T09:15:00.123456789Z", Some("2025-01-02T09:15:00.123456789Z")),
            ("2025-01-02T09:15:00.5+05:30", Some("2025-01-02T03:45:00.5Z")),
            // Not a body's, but a date: cut to milliseconds, and in UTC if it doesn't say
            ("2025-01-02 09:15:00.1239+01:00", Some("2025-01-02T08:15:00.123Z")),
            ("2025-01-02T09:15:00.1234567891Z", Some("2025-01-02T09:15:00.123Z")),
            ("2025-01-02T09:15:00.9999", Some("2025-01-02T09:15:00.999Z")),
            ("2025-01-02 09:15:00", Some("2025-01-02T09:15:00Z")),
            ("2025-01-02T09:15", Some("2025-01-02T09:15:00Z")),
            ("2025-01-02", Some("2025-01-02T00:00:00Z")),
            ("1600-01-02 09:15:00.1239Z", Some("1600-01-02T09:15:00.123Z")),
            // No date, or none that there is
            ("2025-02-30T09:15:00Z", None),
            ("2025-02-30", None),
            ("2025-01-02T24:00:00Z", None),
            ("2025-01-02T24:00:00", None),
            ("2016-12-31T23:59:60Z", None),
            ("2016-12-31T23:59:60", None),
            ("+12025-01-02T09:15:00Z", None),
            ("0000-01-02T09:15:00Z", None),
            ("0001-01-01T00:00:00+01:00", None),
            ("never", None),
            ("", None),
        ] {
            assert_eq!(stored_date(stored), read.map(at), "{stored}");
        }
    }

    /// Every device makes the token by itself, so each has to write the date the same.
    #[test]
    fn the_date_in_a_token_is_the_same_whatever_a_device_stored() {
        for (stored, written) in [
            ("2025-01-02T09:15:00+00:00", "2025-01-02T09:15:00.000Z"),
            ("2025-01-02T09:15:00Z", "2025-01-02T09:15:00.000Z"),
            ("2025-01-02T14:45:00.5+05:30", "2025-01-02T09:15:00.500Z"),
            ("2025-01-02T09:15:00.123999999+00:00", "2025-01-02T09:15:00.123Z"),
            ("0001-01-01T00:00:00Z", "0001-01-01T00:00:00.000Z"),
            // No body can hold these, whatever a client makes of them
            ("2025-01-02T09:15:00.1234567891Z", "2025-01-02T09:15:00.1234567891Z"),
            ("2025-01-02T09:15:00", "2025-01-02T09:15:00"),
            ("2025-01-02 09:15:00Z", "2025-01-02 09:15:00Z"),
            ("2025-02-30T09:15:00Z", "2025-02-30T09:15:00Z"),
            ("2016-12-31T23:59:60Z", "2016-12-31T23:59:60Z"),
            ("never", "never"),
        ] {
            assert_eq!(token_date(stored), written, "{stored}");
        }
    }

    #[test]
    fn an_item_without_a_hash_gets_the_token_that_every_device_makes() {
        let fixture = Fixture::new();
        let items = fixture.items();
        for none in [None, some("")] {
            let mut note = fixture.note_with("modified_at", "2025-01-02T09:15:00+00:00".to_string());
            (note.content_hash, note.hash_chain, note.accepted_token, note.parent_hash) = (none.clone(), None, None, none.clone());
            let own = fixture.legacy("note", ID, "2025-01-02T09:15:00.000Z");
            let body = items.body_of_note(&note).unwrap();
            assert_eq!((&body.content_hash, &body.hash_chain, &body.parent_hash), (&own, &vec![own.clone()], &None));

            let version = StoredVersion { content_hash: none.clone(), ..fixture.version() };
            let own = fixture.legacy("version", &version.version_key, "2025-01-01T18:00:00.000Z");
            assert_eq!(items.body_of_version(&version).unwrap().content_hash, own);

            let search = StoredSearch { content_hash: none.clone(), ..fixture.search() };
            let own = fixture.legacy("search", SEARCH, "2025-01-04T11:00:00.000Z");
            assert_eq!(items.body_of_search(&search).unwrap().content_hash, own);

            let own = fixture.legacy("note", ID, "2025-02-01T00:00:00.000Z");
            assert_eq!(items.body_of_deletion(&StoredDeletion { token: none, ..deletion() }).unwrap().content_hash, own);
        }
    }

    /// The change that a later token is put on goes by the same rule.
    #[test]
    fn a_change_builds_on_the_same_token() {
        let fixture = Fixture::new();
        let sync_key: [u8; 32] = std::array::from_fn(|n| n as u8);
        let sealed = SealedSyncRepository::new(fixture.conn());
        sealed.join(&sync_key, 1, fixture.keys.key_id(), None, &fixture.key).unwrap();
        for (stored, written) in [
            ("2025-01-02T09:15:00+00:00", "2025-01-02T09:15:00.000Z"),
            ("2025-01-02T09:15:00.123456+00:00", "2025-01-02T09:15:00.123Z"),
            ("2025-01-02 09:15:00Z", "2025-01-02 09:15:00Z"),
        ] {
            assert_eq!(
                sealed.legacy_token(ItemKind::Note, ID, stored, &fixture.key).unwrap(), fixture.legacy("note", ID, written), "{stored}",
            );
        }
    }

    #[test]
    fn when_a_note_was_made_falls_back_to_when_it_was_changed() {
        let fixture = Fixture::new();
        let body = fixture.items().body_of_note(&fixture.note_with("created_at", "2025-02-30T00:00:00Z".to_string())).unwrap();
        assert_eq!(body.created_at, at("2025-01-02T09:15:00.123456Z"));
        let body = fixture.items().body_of_note(&fixture.note_with("created_at", "2025-01-01 10:00:00".to_string())).unwrap();
        assert_eq!(body.created_at, at("2025-01-01T10:00:00Z"));
    }

    #[test]
    fn a_number_out_of_range_is_the_nearest_in_it() {
        let fixture = Fixture::new();
        let items = fixture.items();
        assert_eq!(items.body_of_note(&fixture.note_with("version", -2i64)).unwrap().version, 0);
        assert_eq!(items.body_of_version(&StoredVersion { version: -1, ..fixture.version() }).unwrap().version, 0);
        assert_eq!(items.body_of_search(&StoredSearch { version: -1, ..fixture.search() }).unwrap().version, 0);
        const MOST: i64 = (1 << 53) - 1;
        for (stored, size, order) in [(-1, 0, -1), (MOST, MOST, MOST), (MOST + 1, MOST, 0), (-MOST - 1, 0, 0), (i64::MIN, 0, 0)] {
            let files = serde_json::to_string(&[Attachment { size: stored, ..file(FILE, "a") }]).unwrap();
            let body = items.body_of_note(&fixture.note_with("attachments", files)).unwrap();
            assert_eq!(body.attachments[0].size, size, "{stored}");
            assert_eq!(items.body_of_search(&StoredSearch { sort_order: stored, ..fixture.search() }).unwrap().order, order);
        }
    }

    #[test]
    fn an_empty_name_is_none_and_an_entry_that_is_no_tag_is_left_out() {
        let fixture = Fixture::new();
        let items = fixture.items();
        assert_eq!(items.body_of_note(&fixture.note_with("color", String::new())).unwrap().color, None);
        assert_eq!(items.body_of_note(&fixture.note_with("syntax_language", String::new())).unwrap().syntax_language, None);
        let version = StoredVersion { color: some(""), syntax_language: some(""), parent_hash: some(""), ..fixture.version() };
        let body = items.body_of_version(&version).unwrap();
        assert_eq!((body.color, body.syntax_language, body.parent_hash), (None, None, None));
        let tags = fixture.encrypted(r#"["One", 2, null, ["Three"], ""]"#);
        assert_eq!(items.body_of_note(&fixture.note_with("tags", tags)).unwrap().tags, ["One", ""]);
    }

    /// Older builds stored some names of files as they came.
    #[test]
    fn a_files_name_that_is_still_encrypted_is_opened() {
        let fixture = Fixture::new();
        let files = serde_json::to_string(&[file(FILE, &fixture.encrypted("a.txt"))]).unwrap();
        let body = fixture.items().body_of_version(&StoredVersion { attachments: files, ..fixture.version() }).unwrap();
        assert_eq!(body.attachments[0].filename, "a.txt");
        // A name is a name, also if it's JSON itself
        for name in ["\"a.txt\"", "\"\"", "\"a\\\"b\""] {
            for stored in [name.to_string(), fixture.encrypted(name)] {
                let files = serde_json::to_string(&[file(FILE, &stored)]).unwrap();
                let body = fixture.items().body_of_version(&StoredVersion { attachments: files, ..fixture.version() }).unwrap();
                assert_eq!(body.attachments[0].filename, name);
            }
        }
    }

    /// Without what the server accepted last in it, every push would be a conflict.
    #[test]
    fn a_chain_is_repaired_and_holds_only_tokens() {
        let fixture = Fixture::new();
        let mut note = fixture.note_with("hash_chain", json!(["too short", HASH]).to_string());
        note.accepted_token = some(OLDER_TOKEN);
        let expected = vec![TOKEN.to_string(), OLDER_TOKEN.to_string(), OLD_TOKEN.to_string(), HASH.to_string()];
        assert_eq!(fixture.items().body_of_note(&note).unwrap().hash_chain, expected);
        note.hash_chain = some("damaged");
        assert_eq!(fixture.items().body_of_note(&note).unwrap().hash_chain, expected[..3]);

        let search = StoredSearch { hash_chain: None, sync_hash: some(OLDER_TOKEN), ..fixture.search() };
        assert_eq!(fixture.items().body_of_search(&search).unwrap().hash_chain, expected[..3]);
        let deletion = StoredDeletion { hash_chain: None, ..deletion() };
        assert_eq!(fixture.items().body_of_deletion(&deletion).unwrap().hash_chain, [TOKEN, OLD_TOKEN]);
    }

    // -------------------------------------------------------- What can't be sent

    #[test]
    fn what_no_client_could_read_is_not_sent_and_named_by_its_field() {
        let fixture = Fixture::new();
        let items = fixture.items();
        let other_key = CryptoService::new().generate_master_key();
        let foreign = SealedItems::new(&other_key, &fixture.keys).encrypted(SECRET).unwrap();
        let broken_name = serde_json::to_string(&[file(FILE, &foreign)]).unwrap();
        let bad_id = serde_json::to_string(&[file("1", SECRET)]).unwrap();
        let no_tags = fixture.encrypted(&format!("{{\"{SECRET}\":1}}"));
        let deep = format!("{{\"fields\":{{\"deep\":{}{}}}}}", "[".repeat(126), "]".repeat(126));
        let secret = SECRET.to_string();

        let mut refused: Vec<(UnsendableItem, ItemKind, &str, &str)> = Vec::new();
        for (column, value, field) in [
            ("content", foreign.clone(), "content"), ("content", secret.clone(), "content"),
            ("tags", foreign.clone(), "tags"), ("tags", no_tags, "tags"),
            ("attachments", secret.clone(), "attachments"), ("attachments", broken_name, "attachments"),
            ("attachments", bad_id, "attachments"),
            ("extra", foreign.clone(), "extra"), ("extra", secret.clone(), "extra"), ("extra", fixture.encrypted(&deep), "extra"),
            ("modified_at", secret.clone(), "modifiedAt"), ("archived_at", secret.clone(), "archivedAt"),
            ("locked_at", secret.clone(), "lockedAt"), ("deleted_at", secret.clone(), "deletedAt"),
            ("content_hash", secret.clone(), "contentHash"),
        ] {
            let NoteRefusal::Unsendable(refusal) = items.seal_note(&fixture.note_with(column, value)).unwrap_err() else { panic!("{field}") };
            refused.push((refusal, ItemKind::Note, ID, field));
        }
        let own_key = format!("{ID}:5");
        type Alter<'a> = Box<dyn Fn(&mut StoredVersion) + 'a>;
        let versions: [(Alter<'_>, &str); 9] = [
            (Box::new(|version| version.content = foreign.clone()), "content"),
            (Box::new(|version| version.tags = foreign.clone()), "tags"),
            (Box::new(|version| version.attachments = secret.clone()), "attachments"),
            (Box::new(|version| version.extra = some(&foreign)), "extra"),
            (Box::new(|version| version.created_at = secret.clone()), "createdAt"),
            (Box::new(|version| version.synced_at = secret.clone()), "syncedAt"),
            (Box::new(|version| version.content_hash = some(SECRET)), "contentHash"),
            // It can only be read as the version of its own note
            (Box::new(|version| version.note_id = FILE.to_string()), "versionKey"),
            (Box::new(|version| version.note_id = "1".to_string()), "noteId"),
        ];
        for (alter, field) in &versions {
            let mut version = fixture.version();
            alter(&mut version);
            refused.push((items.seal_version(&version).unwrap_err(), ItemKind::Version, &own_key, field));
        }
        for (search, field) in [
            (StoredSearch { name: foreign.clone(), ..fixture.search() }, "name"),
            (StoredSearch { query: foreign.clone(), ..fixture.search() }, "query"),
            (StoredSearch { extra: some(&foreign), ..fixture.search() }, "extra"),
            (StoredSearch { created_at: secret.clone(), ..fixture.search() }, "createdAt"),
            (StoredSearch { modified_at: secret.clone(), ..fixture.search() }, "modifiedAt"),
            (StoredSearch { deleted_at: some(SECRET), ..fixture.search() }, "deletedAt"),
        ] {
            refused.push((items.seal_search(&search).unwrap_err(), ItemKind::Search, SEARCH, field));
        }

        for (error, kind, id, field) in refused {
            assert_eq!(error, UnsendableItem { kind, id: id.to_string(), field: error.field }, "{field}");
            assert_eq!(error.field, field, "{kind:?}");
            assert!(!format!("{error} {error:?}").contains(SECRET), "{field}");
        }
    }

    /// A name goes into the token and the rev, and for a deletion nothing else would show it.
    #[test]
    fn an_id_is_checked_before_anything_is_made_from_it() {
        let fixture = Fixture::new();
        let items = fixture.items();
        for id in ["1", "", "a\nb", "3f2b8c1a9d4e4f6a8b2c1a5e7d9f0b34"] {
            for token in [None, some(TOKEN)] {
                for kind in [ItemKind::Note, ItemKind::Search] {
                    let deletion = StoredDeletion { kind, id: id.to_string(), token: token.clone(), ..deletion() };
                    assert_eq!(items.seal_deletion(&deletion).unwrap_err(), UnsendableItem { kind, id: id.to_string(), field: "id" });
                }
                let note = StoredNote { id: id.to_string(), content_hash: token.clone(), ..fixture.store(&note()) };
                assert!(matches!(items.seal_note(&note).unwrap_err(), NoteRefusal::Unsendable(UnsendableItem { field: "id", .. })));
                let search = StoredSearch { id: id.to_string(), content_hash: token.clone(), ..fixture.search() };
                assert_eq!(items.seal_search(&search).unwrap_err().field, "id");
            }
            assert_eq!(items.seal_file(id, b"bytes").unwrap_err(), UnsendableItem { kind: ItemKind::File, id: id.to_string(), field: "id" });
        }
        for kind in [ItemKind::Version, ItemKind::File] {
            assert_eq!(items.seal_deletion(&StoredDeletion { kind, ..deletion() }).unwrap_err().field, "kind");
        }
        // Readers would take these, but the server wouldn't
        for key in [format!("{ID}:{}", "5".repeat(200)), format!("{ID}:a\nb"), format!("{ID}:a\tb"), String::new()] {
            for token in [None, some(TOKEN)] {
                let version = StoredVersion { version_key: key.clone(), content_hash: token, ..fixture.version() };
                assert_eq!(items.seal_version(&version).unwrap_err().field, "versionKey", "{key}");
            }
        }
    }

    // -------------------------------------------------------- Sealing and opening

    #[test]
    fn the_server_is_told_what_the_body_says() {
        let fixture = Fixture::new();
        let items = fixture.items();
        let sent = items.seal_note(&fixture.store(&note())).unwrap();
        assert_eq!(sent.token, TOKEN);
        let expected = SealedItem {
            kind: "note".to_string(), id: ID.to_string(), note_id: None, rev: fixture.rev(ID, TOKEN),
            ancestors: vec![fixture.rev(ID, OLD_TOKEN), fixture.rev(ID, HASH)],
            blobs: vec![FILE.to_string(), OTHER_FILE.to_string()], gone: false, data: sent.item.data.clone(),
        };
        assert!(sent.item == expected);

        // By the state of its note, and the server is told nothing of what came before
        let sent = items.seal_version(&fixture.version()).unwrap();
        let expected = SealedItem {
            kind: "version".to_string(), id: format!("{ID}:5"), note_id: some(ID), rev: fixture.rev(ID, TOKEN),
            ancestors: vec![], blobs: vec![FILE.to_string()], gone: false, data: sent.item.data.clone(),
        };
        assert!(sent.item == expected);

        let sent = items.seal_search(&fixture.search()).unwrap();
        let rev = |token| fixture.keys.revision_id(RevisionKind::Search, SEARCH, token).unwrap();
        let expected = SealedItem {
            kind: "search".to_string(), id: SEARCH.to_string(), note_id: None, rev: rev(TOKEN),
            ancestors: vec![rev(OLD_TOKEN)], blobs: vec![], gone: false, data: sent.item.data.clone(),
        };
        assert!(sent.item == expected);

        for (kind, rev_kind) in [(ItemKind::Note, RevisionKind::Note), (ItemKind::Search, RevisionKind::Search)] {
            let sent = items.seal_deletion(&StoredDeletion { kind, ..deletion() }).unwrap();
            let rev = |token| fixture.keys.revision_id(rev_kind, ID, token).unwrap();
            let expected = SealedItem {
                kind: kind.as_str().to_string(), id: ID.to_string(), note_id: None, rev: rev(TOKEN),
                ancestors: vec![rev(OLD_TOKEN)], blobs: vec![], gone: true, data: sent.item.data.clone(),
            };
            assert!(sent.item == expected);
        }
    }

    #[test]
    fn an_item_that_is_not_what_it_says_is_refused() {
        let fixture = Fixture::new();
        let items = fixture.items();
        let item = items.seal_note(&fixture.store(&note())).unwrap().item;
        let version = items.seal_version(&fixture.version()).unwrap().item;

        let mut damaged = item.clone();
        *damaged.data.last_mut().unwrap() ^= 1;
        for wrong in [
            damaged,
            SealedItem { data: vec![], ..item.clone() },
            SealedItem { id: FILE.to_string(), ..item.clone() },
            SealedItem { rev: fixture.rev(ID, OLD_TOKEN), ..item.clone() },
            SealedItem { kind: "version".to_string(), ..item.clone() },
            SealedItem { data: version.data, ..item.clone() },
        ] {
            assert!(matches!(items.open(&wrong), Err(OpeningRefusal::Sealed)));
        }
        assert!(matches!(items.open(&SealedItem { kind: "drawing".to_string(), ..item.clone() }), Ok(None)));

        // Sealed as this item by someone with the key, but not its body
        let name = ItemName { kind: "note", id: ID, rev: &item.rev };
        for (text, refusal) in [("{", BodyRefusal::Unreadable), ("{}", BodyRefusal::Field("id"))] {
            let data = fixture.keys.seal_item(&name, text).unwrap();
            assert_eq!(items.open(&SealedItem { data, ..item.clone() }).unwrap_err(), OpeningRefusal::Body(refusal));
        }
    }

    #[test]
    fn an_unknown_field_is_kept_through_an_edit_here() {
        let fixture = Fixture::new();
        let items = fixture.items();
        let Body::Note(body) = fixture.sent(&items.seal_note(&fixture.store(&note())).unwrap()) else { panic!() };
        let mut taken = note_from(&body, None, Utc::now());
        taken.content = "Edited".to_string();
        taken.attachments.pop();
        let Body::Note(again) = fixture.sent(&items.seal_note(&fixture.store(&taken)).unwrap()) else { panic!() };
        assert_eq!((again.content.as_str(), &again.extra), ("Edited", &body.extra));
        assert_eq!(again.attachments, body.attachments[..1]);
    }

    /// The body would take the missing files off the note everywhere.
    #[test]
    fn a_note_whose_files_may_be_incomplete_is_not_sealed() {
        let fixture = Fixture::new();
        let items = fixture.items();
        let refusal = NoteRefusal::FilesIncomplete { id: ID.to_string() };
        // Whatever else is the matter with it, and whether or not it lists any
        for attachments in [note().attachments, vec![]] {
            let mut stored = fixture.store(&Note { attachments, ..note() });
            assert!(items.seal_note(&stored).is_ok());
            stored.attachments_complete = false;
            assert_eq!(items.seal_note(&stored).unwrap_err(), refusal);
            assert_eq!(items.body_of_note(&stored).unwrap_err(), refusal);
            stored.modified_at = SECRET.to_string();
            assert_eq!(items.seal_note(&stored).unwrap_err(), refusal);
        }
        assert!(!format!("{refusal} {refusal:?}").contains(SECRET));
    }

    #[test]
    fn a_joined_list_has_the_notes_own_files_and_then_the_servers() {
        const NEW: &str = "0b0b1a7e-1f0e-4c55-9b0e-5a7d5d3f2c11";
        const LAST: &str = "0a0b1a7e-1f0e-4c55-9b0e-5a7d5d3f2c11";
        let server = |id: &str, name: &str, extra: Value| AttachmentBody {
            id: id.to_string(), filename: name.to_string(), mime_type: "image/png".to_string(), size: 9, extra: fields(extra),
        };
        let servers = [
            server(OTHER_FILE, "renamed.txt", json!({ "alt": "theirs" })), server(NEW, "new.png", json!({ "alt": "new" })),
            server(FILE, "renamed.txt", json!({})), server(LAST, "last.png", json!({})), server(NEW, "twice.png", json!({ "alt": "twice" })),
        ];
        let mut joined = note();
        // Left from a file that isn't in the list
        joined.extra.attachments.insert(LAST.to_string(), fields(json!({ "old": 1 })));
        assert!(join_files(&mut joined, &servers));

        let added = |id: &str, name: &str| Attachment {
            id: id.to_string(), filename: name.to_string(), mime_type: "image/png".to_string(), size: 9, data: id.to_string(), thumbnail_data: None,
        };
        let expected = [note().attachments, vec![added(NEW, "new.png"), added(LAST, "last.png")]].concat();
        assert_eq!(serde_json::to_value(&joined.attachments).unwrap(), serde_json::to_value(&expected).unwrap());
        assert_eq!(joined.extra.fields, note().extra.fields);
        assert_eq!(joined.extra.attachments, [
            (FILE.to_string(), fields(json!({ "alt": "text" }))), (NEW.to_string(), fields(json!({ "alt": "new" }))),
        ].into());

        // Nothing that it lacks: nothing changes
        let mut again = joined.clone();
        assert!(!join_files(&mut again, &servers));
        assert!(!join_files(&mut again, &[]));
        assert_eq!(serde_json::to_value(&again).unwrap(), serde_json::to_value(&joined).unwrap());
        assert_eq!(again.extra, joined.extra);
    }

    #[test]
    fn a_file_is_sealed_under_its_id() {
        let fixture = Fixture::new();
        let items = fixture.items();
        let bytes: Vec<u8> = (0..=255).collect();
        let sealed = items.seal_file(FILE, &bytes).unwrap();
        assert_eq!(items.open_file(FILE, &sealed).unwrap(), bytes);
        assert!(items.open_file(OTHER_FILE, &sealed).is_err());
        assert!(items.open_file(FILE, &sealed[1..]).is_err());
        assert!(items.open_file(FILE, b"").is_err());
    }

    /// Nor does a list of items in a log say what is in them.
    #[test]
    fn an_item_is_shown_without_its_data() {
        let fixture = Fixture::new();
        let item = fixture.items().seal_note(&fixture.store(&note())).unwrap().item;
        assert_eq!(format!("{item:?}"), format!("SealedItem(note {ID}, {} bytes)", item.data.len()));
    }
}
