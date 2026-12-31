//! Moving an account to sealed sync: from an item of version 1, once it is decrypted, to the
//! body that is sealed. docs/sealed-convert-fixture.json is the contract with the other
//! clients, and says what a decrypted item is: all as the server sent it, so before any check
//! of today's pull.
//!
//! What version 1 let through is put right here, and only here. Then the item is stored as any
//! other, in memory, and sealed_items.rs makes its body, so that there is one way of making them.

use chrono::{DateTime, Utc};

use crate::models::validation::is_uuid;
use crate::models::Attachment;
use crate::repository::sealed::{ItemKind, StoredDeletion};
use crate::repository::{StoredNote, StoredSearch, StoredVersion};
use crate::sealed_body::{is_token, DeletionBody, NoteBody, SearchBody, VersionBody};
use crate::sealed_items::{is_item_id, NoteRefusal, SealedItems, UnsendableItem};
use crate::sealed_join_rules::{read_old_date, token_before_joining, OldItem};

// ---------------------------------------------------------------- Decrypted items of version 1

// What the server may leave out is an Option, null included. Text that was encrypted is plain

#[derive(Debug, Clone)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct OpenedAttachment {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
}

#[derive(Debug, Clone)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct OpenedNote {
    pub id: String,
    pub created_at: String,
    pub modified_at: String,
    pub content: String,
    /// In one list
    pub tags: Vec<String>,
    pub attachments: Vec<OpenedAttachment>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    pub archived_at: Option<String>,
    pub locked: Option<bool>,
    pub locked_at: Option<String>,
    pub deleted: Option<bool>,
    pub deleted_at: Option<String>,
    pub version: i64,
    pub word_wrap: Option<bool>,
    pub syntax_language: Option<String>,
    pub color: Option<String>,
    pub content_hash: Option<String>,
    pub parent_hash: Option<String>,
    pub hash_chain: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct OpenedVersion {
    pub version_key: String,
    pub note_id: String,
    pub version: i64,
    pub created_at: String,
    pub synced_at: Option<String>,
    pub content: String,
    pub tags: Vec<String>,
    pub attachments: Vec<OpenedAttachment>,
    pub syntax_language: Option<String>,
    pub word_wrap: Option<bool>,
    pub color: Option<String>,
    pub reason: Option<String>,
    pub content_hash: Option<String>,
    pub parent_hash: Option<String>,
}

#[derive(Debug, Clone)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct OpenedSearch {
    pub id: String,
    pub name: String,
    pub query: String,
    pub order: Option<i64>,
    pub created_at: String,
    pub modified_at: String,
    pub deleted: Option<bool>,
    pub deleted_at: Option<String>,
    pub version: i64,
}

/// Of a note that was deleted for good
#[derive(Debug, Clone)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct OpenedDeletion {
    pub id: String,
    pub deleted_at: String,
}

/// Which field stands in the way. Never what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the {0} can't be converted")]
pub struct CannotConvert(pub &'static str);

impl From<UnsendableItem> for CannotConvert {
    fn from(item: UnsendableItem) -> Self {
        Self(item.field)
    }
}

impl From<NoteRefusal> for CannotConvert {
    fn from(refusal: NoteRefusal) -> Self {
        match refusal {
            NoteRefusal::FilesIncomplete { .. } => Self("attachments"),
            NoteRefusal::Unsendable(item) => item.into(),
        }
    }
}

// ---------------------------------------------------------------- Putting right

type Converted<T> = Result<T, CannotConvert>;

fn require(is_right: bool, field: &'static str) -> Converted<()> {
    if is_right { Ok(()) } else { Err(CannotConvert(field)) }
}

/// The first date that can be read. A wrong date loses less than leaving out the item.
fn first_readable(field: &'static str, dates: [Option<&str>; 2]) -> Converted<DateTime<Utc>> {
    dates.into_iter().flatten().find_map(read_old_date).ok_or(CannotConvert(field))
}

/// A date that the body can do without
fn if_readable(date: Option<&str>) -> Option<String> {
    date.and_then(read_old_date).map(|date| date.to_rfc3339())
}

fn token_in(value: Option<&str>) -> Option<String> {
    value.filter(|token| is_token(token)).map(str::to_string)
}

/// The token that every device makes for an item without a hash. If its date can't be in one,
/// `body_of_…` makes it from the date that is written.
fn made_token(kind: ItemKind, id: &str, date: &str, items: &SealedItems<'_>) -> Option<String> {
    token_before_joining(&OldItem { kind, id, date, content_hash: None }, items.sync_keys())
}

/// The count that a row can hold, from 0
fn count(value: i64) -> i32 {
    value.clamp(0, i64::from(i32::MAX)) as i32
}

/// Text as a row has it, which is encrypted
fn stored(items: &SealedItems<'_>, field: &'static str, text: &str) -> Converted<String> {
    items.encrypted(text).map_err(|_| CannotConvert(field))
}

fn stored_tags(items: &SealedItems<'_>, tags: &[String]) -> Converted<String> {
    let json = serde_json::to_string(tags).map_err(|_| CannotConvert("tags"))?;
    stored(items, "tags", &json)
}

fn stored_files(items: &SealedItems<'_>, files: &[OpenedAttachment]) -> Converted<String> {
    // Left out, a file would be gone from its note without a word
    require(files.iter().all(|file| is_uuid(&file.id)), "attachments")?;
    let files = files.iter()
        .map(|file| Ok(Attachment {
            id: file.id.clone(),
            // A plain name that looks encrypted would be opened, and refused
            filename: stored(items, "attachments", &file.filename)?,
            mime_type: file.mime_type.clone(),
            size: file.size,
            data: file.id.clone(),
            thumbnail_data: None,
        }))
        .collect::<Converted<Vec<_>>>()?;
    serde_json::to_string(&files).map_err(|_| CannotConvert("attachments"))
}

// ---------------------------------------------------------------- Converting

pub fn convert_note(note: &OpenedNote, items: &SealedItems<'_>) -> Converted<NoteBody> {
    require(is_uuid(&note.id), "id")?;
    let attachments = stored_files(items, &note.attachments)?;
    let modified_at = first_readable("modifiedAt", [Some(&note.modified_at), Some(&note.created_at)])?;
    let created_at = first_readable("createdAt", [Some(&note.created_at), Some(&note.modified_at)])?;
    let hash = token_in(note.content_hash.as_deref());
    // The chain of a made token holds just that
    let (parent_hash, hash_chain) = if hash.is_some() {
        let chain: Vec<&String> = note.hash_chain.iter().flatten().filter(|entry| is_token(entry)).collect();
        let chain = serde_json::to_string(&chain).map_err(|_| CannotConvert("hashChain"))?;
        (token_in(note.parent_hash.as_deref()), Some(chain))
    } else {
        (None, None)
    };
    let body = items.body_of_note(&StoredNote {
        id: note.id.clone(),
        created_at: created_at.to_rfc3339(),
        modified_at: modified_at.to_rfc3339(),
        synced_at: None,
        content: stored(items, "content", &note.content)?,
        tags: stored_tags(items, &note.tags)?,
        attachments,
        pinned: note.pinned.unwrap_or(false),
        archived: note.archived.unwrap_or(false),
        archived_at: if_readable(note.archived_at.as_deref()),
        locked: note.locked.unwrap_or(false),
        locked_at: if_readable(note.locked_at.as_deref()),
        deleted: note.deleted.unwrap_or(false),
        deleted_at: if_readable(note.deleted_at.as_deref()),
        sync_hash: None,
        version: count(note.version),
        word_wrap: note.word_wrap.unwrap_or(true),
        syntax_language: note.syntax_language.clone().unwrap_or_default(),
        color: note.color.clone(),
        content_hash: hash
            .or_else(|| made_token(ItemKind::Note, &note.id, &note.modified_at, items)),
        parent_hash,
        hash_chain,
        show_preview: None,
        needs_sync: true,
        attachments_complete: true,
        only_binned: false,
        deleted_elsewhere: false,
        accepted_token: None,
        extra: None,
        sent_date: None,
    })?;
    // A row always says whether it wraps, and the note may not
    Ok(NoteBody { word_wrap: note.word_wrap, ..body })
}

pub fn convert_version(version: &OpenedVersion, items: &SealedItems<'_>) -> Converted<VersionBody> {
    let OpenedVersion { version_key: key, note_id, .. } = version;
    require(is_uuid(note_id), "noteId")?;
    let is_of_note = key.strip_prefix(note_id.as_str()).is_some_and(|rest| rest.starts_with(':'));
    require(is_uuid(key) || is_of_note && is_item_id(key), "versionKey")?;
    let attachments = stored_files(items, &version.attachments)?;
    let created_at = first_readable("createdAt", [Some(&version.created_at), version.synced_at.as_deref()])?;
    let synced_at = first_readable("syncedAt", [version.synced_at.as_deref(), Some(&version.created_at)])?;
    Ok(items.body_of_version(&StoredVersion {
        version_key: key.clone(),
        note_id: note_id.clone(),
        version: count(version.version),
        created_at: created_at.to_rfc3339(),
        synced_at: synced_at.to_rfc3339(),
        content: stored(items, "content", &version.content)?,
        tags: stored_tags(items, &version.tags)?,
        attachments,
        syntax_language: version.syntax_language.clone(),
        word_wrap: version.word_wrap,
        show_preview: None,
        color: version.color.clone(),
        reason: version.reason.clone().filter(|reason| !reason.is_empty()).unwrap_or_else(|| "sync".to_string()),
        content_hash: token_in(version.content_hash.as_deref())
            .or_else(|| made_token(ItemKind::Version, key, &version.created_at, items)),
        parent_hash: token_in(version.parent_hash.as_deref()),
        extra: None,
    })?)
}

pub fn convert_search(search: &OpenedSearch, items: &SealedItems<'_>) -> Converted<SearchBody> {
    require(is_uuid(&search.id), "id")?;
    let modified_at = first_readable("modifiedAt", [Some(&search.modified_at), Some(&search.created_at)])?;
    let created_at = first_readable("createdAt", [Some(&search.created_at), Some(&search.modified_at)])?;
    Ok(items.body_of_search(&StoredSearch {
        id: search.id.clone(),
        name: stored(items, "name", &search.name)?,
        query: stored(items, "query", &search.query)?,
        sort_order: search.order.unwrap_or(0),
        created_at: created_at.to_rfc3339(),
        modified_at: modified_at.to_rfc3339(),
        synced_at: None,
        deleted: search.deleted.unwrap_or(false),
        deleted_at: if_readable(search.deleted_at.as_deref()),
        version: count(search.version),
        needs_sync: true,
        content_hash: made_token(ItemKind::Search, &search.id, &search.modified_at, items),
        parent_hash: None,
        hash_chain: None,
        sync_hash: None,
        extra: None,
        sent_date: None,
    })?)
}

pub fn convert_deletion(deletion: &OpenedDeletion, items: &SealedItems<'_>) -> Converted<DeletionBody> {
    require(is_uuid(&deletion.id), "id")?;
    let deleted_at = first_readable("deletedAt", [Some(&deletion.deleted_at), None])?;
    Ok(items.body_of_deletion(&StoredDeletion {
        kind: ItemKind::Note,
        id: deletion.id.clone(),
        deleted_at,
        token: made_token(ItemKind::Note, &deletion.id, &deletion.deleted_at, items),
        hash_chain: None,
        accepted_token: None,
        sent: false,
    })?)
}

/// docs/sealed-convert-fixture.json, run by web and iOS too. Any client can move an account, and
/// each of the others then reads what it wrote, so the bodies have to be the same to the byte.
#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde::Deserialize;
    use serde_json::{Map, Value};

    use super::*;
    use crate::crypto::sealed::{RevisionKind, SyncKeys};
    use crate::sealed_body::{read_body, token_date, write_body, Body, BodyItem, BodyKind};

    // `deny_unknown_fields` throughout, so that what this file doesn't handle fails it

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Fixture {
        #[serde(rename = "description")]
        _description: Vec<String>,
        sync_key: String,
        cases: Vec<Case>,
        dates: Vec<DateCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Case {
        name: String,
        kind: String,
        item: Map<String, Value>,
        body: Option<String>,
        cannot_convert: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DateCase {
        date: String,
        #[serde(deserialize_with = "Option::deserialize")]
        gives: Option<String>,
        token: String,
    }

    impl Case {
        /// Without what isn't converted, and so isn't in the types here
        fn opened<T: serde::de::DeserializeOwned>(&self) -> T {
            let mut item = self.item.clone();
            item.remove("showPreview");
            for file in item.get_mut("attachments").and_then(Value::as_array_mut).into_iter().flatten() {
                file.as_object_mut().unwrap().remove("data");
            }
            serde_json::from_value(Value::Object(item)).unwrap_or_else(|error| panic!("{}: {error}", self.name))
        }

        fn convert(&self, items: &SealedItems<'_>) -> Result<Body, CannotConvert> {
            match self.kind.as_str() {
                "note" => convert_note(&self.opened(), items).map(Body::Note),
                "version" => convert_version(&self.opened(), items).map(Body::Version),
                "search" => convert_search(&self.opened(), items).map(Body::Search),
                "deletion" => convert_deletion(&self.opened(), items).map(Body::Deletion),
                kind => panic!("{}: {kind} is no kind", self.name),
            }
        }

        fn id(&self) -> &str {
            self.item.get("versionKey").or(self.item.get("id")).unwrap().as_str().unwrap()
        }
    }

    const KEY: [u8; 32] = [7; 32];

    fn fixture() -> (Fixture, SyncKeys) {
        let fixture: Fixture = serde_json::from_str(include_str!("../../docs/sealed-convert-fixture.json")).unwrap();
        let sync_key: [u8; 32] = STANDARD.decode(&fixture.sync_key).unwrap().try_into().unwrap();
        (fixture, SyncKeys::derive(&sync_key))
    }

    /// Name every case that is wrong.
    fn none_wrong(wrong: Vec<String>) {
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn converts_as_the_fixture_does() {
        let (fixture, keys) = fixture();
        let items = SealedItems::new(&KEY, &keys);
        for kind in ["note", "version", "search", "deletion"] {
            assert!(fixture.cases.iter().any(|case| case.kind == kind && case.body.is_some()), "{kind}");
            assert!(fixture.cases.iter().any(|case| case.kind == kind && case.cannot_convert.is_some()), "{kind}");
        }
        none_wrong(fixture.cases.iter()
            .filter_map(|case| {
                assert_ne!(case.body.is_some(), case.cannot_convert.is_some(), "{}", case.name);
                let found = case.convert(&items).map(|body| String::from_utf8(write_body(&body).unwrap()).unwrap());
                let is_right = match &found {
                    Ok(body) => Some(body) == case.body.as_ref(),
                    Err(CannotConvert(field)) => Some(*field) == case.cannot_convert.as_deref(),
                };
                (!is_right).then(|| format!("{}:\n  {found:?}\n  {:?}{:?}", case.name, case.body, case.cannot_convert))
            })
            .collect());
    }

    #[test]
    fn every_body_is_read_as_the_item_it_was() {
        let (fixture, keys) = fixture();
        let items = SealedItems::new(&KEY, &keys);
        none_wrong(fixture.cases.iter()
            .filter(|case| case.body.is_some())
            .filter_map(|case| {
                let body = match case.convert(&items) {
                    Ok(body) => body,
                    Err(error) => return Some(format!("{}: {error}", case.name)),
                };
                let (kind, rev_kind, rev_id, token) = match &body {
                    Body::Note(note) => (BodyKind::Note, RevisionKind::Note, case.id(), &note.content_hash),
                    Body::Version(version) => (BodyKind::Version, RevisionKind::Note, version.note_id.as_str(), &version.content_hash),
                    Body::Search(search) => (BodyKind::Search, RevisionKind::Search, case.id(), &search.content_hash),
                    Body::Deletion(deletion) => (BodyKind::Note, RevisionKind::Note, case.id(), &deletion.content_hash),
                };
                let rev = keys.revision_id(rev_kind, rev_id, token).unwrap();
                let read = read_body(&BodyItem { kind, id: case.id(), rev: &rev }, &write_body(&body).unwrap(), &keys);
                read.err().map(|refusal| format!("{}: {refusal}", case.name))
            })
            .collect());
    }

    #[test]
    fn reads_and_writes_dates_as_the_fixture_does() {
        let (fixture, keys) = fixture();
        let items = SealedItems::new(&KEY, &keys);
        let note: OpenedNote = fixture.cases[0].opened();
        assert!(!fixture.dates.is_empty());
        none_wrong(fixture.dates.iter()
            .filter_map(|case| {
                let body = convert_note(&OpenedNote {
                    modified_at: case.date.clone(), content_hash: None, parent_hash: None, hash_chain: None, ..note.clone()
                }, &items);
                let body = match body {
                    Ok(body) => body,
                    Err(error) => return Some(format!("{:?}: {error}", case.date)),
                };
                // A device that has such a note of its own makes the same one. From a line feed it can't
                if !case.date.contains('\n') {
                    let own = keys.legacy_token("note", &note.id, &token_date(&case.date)).unwrap();
                    assert_eq!(own, case.token, "{:?}", case.date);
                }
                let written: Value = serde_json::from_slice(&write_body(&Body::Note(body)).unwrap()).unwrap();
                let expected = case.gives.as_deref().or(written["createdAt"].as_str());
                (written["modifiedAt"].as_str() != expected || written["contentHash"] != case.token.as_str())
                    .then(|| format!("{:?}: {}, not {expected:?}", case.date, written["modifiedAt"]))
            })
            .collect());
    }
}
