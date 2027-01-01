//! The JSON inside a sealed item: reading and writing the body of a note, a version, a
//! search or a deletion. docs/sealed-body-fixture.json is the contract with the other
//! clients: every field, its default, and what is refused. src/sealed_fixtures.rs runs it.
//!
//! A refused body is never stored, so refusing locks the item out of sync. Only what
//! would be unsafe or meaningless to store is refused. What only affects how a note looks,
//! or where a search stands, is dropped instead.
//!
//! Fields this client doesn't know are kept in `extra` and written back, so that a later
//! version can add one without losing it here.

use std::borrow::Cow;
use std::sync::LazyLock;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, SecondsFormat, Timelike, Utc};
use regex::Regex;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Map, Value};

use crate::crypto::sealed::{RevisionKind, SyncKeys};
use crate::models::validation::is_uuid;

/// Fields this client doesn't know, as they came.
pub type Extra = Map<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    Note,
    Version,
    Search,
}

/// The item a body came from, by what the server calls it. The server also gives a
/// version's noteId, which is for its own use: clients go by the one in the body.
#[derive(Debug, Clone, Copy)]
pub struct BodyItem<'a> {
    pub kind: BodyKind,
    pub id: &'a str,
    pub rev: &'a str,
}

/// Why a body isn't read or written. It never says what the value was, only the field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BodyRefusal {
    #[error("not a JSON object in UTF-8")]
    Unreadable,
    #[error("{0} is missing or not allowed")]
    Field(&'static str),
    #[error("the body of another item")]
    WrongItem,
    #[error("not the body of this revision")]
    WrongRevision,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Note(NoteBody),
    Version(VersionBody),
    Search(SearchBody),
    /// Of a note or a search that was deleted for good
    Deletion(DeletionBody),
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoteBody {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub modified_at: DateTime<Utc>,
    pub content: String,
    pub tags: Vec<String>,
    pub attachments: Vec<AttachmentBody>,
    pub pinned: bool,
    pub archived: bool,
    pub archived_at: Option<DateTime<Utc>>,
    pub locked: bool,
    pub locked_at: Option<DateTime<Utc>>,
    pub deleted: bool,
    pub deleted_at: Option<DateTime<Utc>>,
    pub version: i32,
    pub word_wrap: Option<bool>,
    pub syntax_language: Option<String>,
    pub color: Option<String>,
    pub content_hash: String,
    pub parent_hash: Option<String>,
    pub hash_chain: Vec<String>,
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VersionBody {
    pub version_key: String,
    pub note_id: String,
    pub version: i32,
    pub created_at: DateTime<Utc>,
    pub synced_at: DateTime<Utc>,
    pub content: String,
    pub tags: Vec<String>,
    pub attachments: Vec<AttachmentBody>,
    pub syntax_language: Option<String>,
    pub word_wrap: Option<bool>,
    pub color: Option<String>,
    pub reason: String,
    pub content_hash: String,
    pub parent_hash: Option<String>,
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchBody {
    pub id: String,
    pub name: String,
    pub query: String,
    pub order: i64,
    pub created_at: DateTime<Utc>,
    pub modified_at: DateTime<Utc>,
    pub deleted: bool,
    pub deleted_at: Option<DateTime<Utc>>,
    pub version: i32,
    pub content_hash: String,
    pub hash_chain: Vec<String>,
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeletionBody {
    pub deleted_at: DateTime<Utc>,
    pub content_hash: String,
    pub hash_chain: Vec<String>,
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttachmentBody {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub extra: Extra,
}

// ---------------------------------------------------------------- Types of field

const MAX_CHAIN_ENTRIES: usize = 1_000;
/// The largest whole number the web client holds exactly
const MAX_WHOLE: i64 = (1 << 53) - 1;
const MAX_MIME_LENGTH: usize = 255;
const FALLBACK_MIME_TYPE: &str = "application/octet-stream";

/// The names every JavaScript object has. The web client uses languages and colours as
/// lookup keys, so it drops these, and all clients have to drop the same.
const INHERITED_NAMES: [&str; 7] = [
    "constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable",
    "toLocaleString", "toString", "valueOf",
];

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a pattern written here")
}

static DATE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](\.[0-9]{1,9})?",
        r"(Z|[+-]([01][0-9]|2[0-3]):[0-5][0-9])$",
    ))
});
static NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9][A-Za-z0-9+#._-]{0,63}$"));
static MIME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"^[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*/[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*",
        r#"(;[A-Za-z0-9!#$&^_.+ =",;/:-]*)?$"#,
    ))
});

pub fn is_token(text: &str) -> bool {
    (16..=128).contains(&text.len())
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c))
}

fn is_name(text: &str) -> bool {
    NAME.is_match(text) && !INHERITED_NAMES.contains(&text)
}

fn is_mime_type(text: &str) -> bool {
    text.len() <= MAX_MIME_LENGTH && MIME.is_match(text)
}

/// chrono alone would take other spellings, and years that are written with a sign
fn date(text: &str) -> Option<DateTime<Utc>> {
    let read: DateTime<Utc> = DATE.is_match(text).then(|| text.parse().ok())??;
    (1..=9999).contains(&read.year()).then_some(read)
}

/// The date in a row, as every client reads it: one that a body can't hold as it is written
/// can still be understood. That one is cut to milliseconds, as the web client keeps no more,
/// and read in UTC if it names no timezone, or two devices that import a file would get two
/// times. None for one that is no date, or of a day or an hour that doesn't exist.
pub fn stored_date(text: &str) -> Option<DateTime<Utc>> {
    if let Some(read) = date(text) {
        return Some(read);
    }
    let read = text.parse::<DateTime<Utc>>().ok()
        .or_else(|| ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"].iter()
            .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
            .or_else(|| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0))
            .map(|read| read.and_utc()))?;
    // chrono puts a leap second past the last nanosecond of the one before
    if !(1..=9999).contains(&read.year()) || read.nanosecond() >= 1_000_000_000 {
        return None;
    }
    read.with_nanosecond(read.nanosecond() / 1_000_000 * 1_000_000)
}

/// The date that goes into the token of an item without one. Every device has to write the
/// same, whatever its row says, so it is in UTC and cut to milliseconds. One that no body can
/// hold goes in as its text: how much more a client understands differs.
pub fn token_date(text: &str) -> String {
    date(text).map_or_else(|| text.to_string(), |date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Which text of an item's date `token_date` is to be asked about: the server's, if it's known and
/// still says the date that the row has, or else the row's own.
pub fn date_for_token<'a>(stored: &'a str, sent: Option<&'a str>) -> &'a str {
    let at = |text: &str| text.parse::<DateTime<Utc>>().ok();
    sent.filter(|sent| at(sent).is_some_and(|date| at(stored) == Some(date))).unwrap_or(stored)
}

/// The nearest that every client takes for the size of a file
pub fn nearest_size(stored: i64) -> i64 {
    stored.clamp(0, MAX_WHOLE)
}

/// The place of a search. One that no client would take is none
pub fn nearest_order(stored: i64) -> i64 {
    if (-MAX_WHOLE..=MAX_WHOLE).contains(&stored) { stored } else { 0 }
}

/// 3.0 is 3, as it is for the other clients.
pub fn whole(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value.as_f64()
            .filter(|number| number.fract() == 0.0 && number.abs() <= MAX_WHOLE as f64)
            .map(|number| number as i64)
    })
}

// ---------------------------------------------------------------- Reading

type Read<T> = Result<T, BodyRefusal>;

/// A JSON object whose fields are taken out by name. What is left is what this client
/// doesn't know.
struct Fields(Map<String, Value>);

impl Fields {
    /// Take a field out. Null is as good as absent.
    fn take(&mut self, name: &str) -> Option<Value> {
        self.0.remove(name).filter(|value| !value.is_null())
    }

    fn optional<T>(&mut self, name: &'static str, read: impl FnOnce(Value) -> Option<T>) -> Read<Option<T>> {
        self.take(name).map(|value| read(value).ok_or(BodyRefusal::Field(name))).transpose()
    }

    fn required<T>(&mut self, name: &'static str, read: impl FnOnce(Value) -> Option<T>) -> Read<T> {
        self.optional(name, read)?.ok_or(BodyRefusal::Field(name))
    }

    fn text(&mut self, name: &'static str) -> Read<String> {
        self.required(name, text)
    }

    fn uuid(&mut self, name: &'static str) -> Read<String> {
        self.required(name, |value| text(value).filter(|id| is_uuid(id)))
    }

    /// Text that is dropped, not refused, if it isn't what it should be.
    fn if_fit(&mut self, name: &'static str, fits: impl Fn(&str) -> bool) -> Read<Option<String>> {
        Ok(self.optional(name, text)?.filter(|read| fits(read)))
    }

    fn date(&mut self, name: &'static str) -> Read<DateTime<Utc>> {
        self.optional_date(name)?.ok_or(BodyRefusal::Field(name))
    }

    fn optional_date(&mut self, name: &'static str) -> Read<Option<DateTime<Utc>>> {
        self.optional(name, |value| date(value.as_str()?))
    }

    fn flag(&mut self, name: &'static str) -> Read<Option<bool>> {
        self.optional(name, |value| value.as_bool())
    }

    fn version(&mut self) -> Read<i32> {
        self.required("version", |value| {
            whole(&value).and_then(|number| i32::try_from(number).ok()).filter(|number| *number >= 0)
        })
    }

    fn token(&mut self) -> Read<String> {
        self.required("contentHash", |value| text(value).filter(|token| is_token(token)))
    }

    /// The chain, which starts with `token`, without the entries that are no tokens.
    fn chain(&mut self, token: &str) -> Read<Vec<String>> {
        self.required("hashChain", |value| {
            let mut chain = texts(value)?;
            if chain.len() > MAX_CHAIN_ENTRIES || chain.first()? != token {
                return None;
            }
            chain.retain(|entry| is_token(entry));
            Some(chain)
        })
    }

    fn attachments(&mut self) -> Read<Vec<AttachmentBody>> {
        self.required("attachments", |value| {
            entries(value)?.into_iter().map(|entry| attachment(entry).ok()).collect()
        })
    }
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text),
        _ => None,
    }
}

fn entries(value: Value) -> Option<Vec<Value>> {
    match value {
        Value::Array(entries) => Some(entries),
        _ => None,
    }
}

fn texts(value: Value) -> Option<Vec<String>> {
    entries(value)?.into_iter().map(text).collect()
}

fn attachment(value: Value) -> Read<AttachmentBody> {
    let Value::Object(object) = value else {
        return Err(BodyRefusal::Field("attachments"));
    };
    let mut fields = Fields(object);
    Ok(AttachmentBody {
        id: fields.uuid("id")?,
        filename: fields.text("filename")?,
        mime_type: fields.if_fit("mimeType", is_mime_type)?.unwrap_or_else(|| FALLBACK_MIME_TYPE.to_string()),
        size: fields.required("size", |value| whole(&value).filter(|size| (0..=MAX_WHOLE).contains(size)))?,
        extra: fields.0,
    })
}

// A struct's fields are read in the order they are written in, which is the fixture's:
// the first bad one is named

fn note(mut fields: Fields) -> Read<NoteBody> {
    let mut read = NoteBody {
        id: fields.uuid("id")?,
        created_at: fields.date("createdAt")?,
        modified_at: fields.date("modifiedAt")?,
        content: fields.text("content")?,
        tags: fields.required("tags", texts)?,
        attachments: fields.attachments()?,
        pinned: fields.flag("pinned")?.unwrap_or(false),
        archived: fields.flag("archived")?.unwrap_or(false),
        archived_at: fields.optional_date("archivedAt")?,
        locked: fields.flag("locked")?.unwrap_or(false),
        locked_at: fields.optional_date("lockedAt")?,
        deleted: fields.flag("deleted")?.unwrap_or(false),
        deleted_at: fields.optional_date("deletedAt")?,
        version: fields.version()?,
        word_wrap: fields.flag("wordWrap")?,
        syntax_language: fields.if_fit("syntaxLanguage", is_name)?,
        color: fields.if_fit("color", is_name)?,
        content_hash: fields.token()?,
        parent_hash: fields.if_fit("parentHash", is_token)?,
        hash_chain: Vec::new(),
        extra: Extra::new(),
    };
    read.hash_chain = fields.chain(&read.content_hash)?;
    read.extra = fields.0;
    Ok(read)
}

fn version(mut fields: Fields) -> Read<VersionBody> {
    let version_key = fields.text("versionKey")?;
    let body_note_id = fields.uuid("noteId")?;
    let number = fields.version()?;
    let created_at = fields.date("createdAt")?;
    let read = VersionBody {
        version: number,
        created_at,
        synced_at: fields.optional_date("syncedAt")?.unwrap_or(created_at),
        content: fields.text("content")?,
        tags: fields.required("tags", texts)?,
        attachments: fields.attachments()?,
        syntax_language: fields.if_fit("syntaxLanguage", is_name)?,
        word_wrap: fields.flag("wordWrap")?,
        color: fields.if_fit("color", is_name)?,
        reason: fields.if_fit("reason", is_name)?.unwrap_or_else(|| "sync".to_string()),
        content_hash: fields.token()?,
        parent_hash: fields.if_fit("parentHash", is_token)?,
        version_key,
        note_id: body_note_id,
        extra: fields.0,
    };
    // Its note's id and a colon, for one from before UUIDs
    let is_old_key = read.version_key.strip_prefix(&read.note_id).is_some_and(|rest| rest.starts_with(':'));
    if !is_uuid(&read.version_key) && !is_old_key {
        return Err(BodyRefusal::Field("versionKey"));
    }
    Ok(read)
}

fn search(mut fields: Fields) -> Read<SearchBody> {
    let mut read = SearchBody {
        id: fields.uuid("id")?,
        name: fields.text("name")?,
        query: fields.text("query")?,
        order: fields.optional("order", |value| {
            // A number that is no place is dropped, not refused
            let place = whole(&value).filter(|order| (-MAX_WHOLE..=MAX_WHOLE).contains(order));
            value.is_number().then_some(place)
        })?.flatten().unwrap_or(0),
        created_at: fields.date("createdAt")?,
        modified_at: fields.date("modifiedAt")?,
        deleted: fields.flag("deleted")?.unwrap_or(false),
        deleted_at: fields.optional_date("deletedAt")?,
        version: fields.version()?,
        content_hash: fields.token()?,
        hash_chain: Vec::new(),
        extra: Extra::new(),
    };
    read.hash_chain = fields.chain(&read.content_hash)?;
    read.extra = fields.0;
    Ok(read)
}

fn deletion(mut fields: Fields) -> Read<DeletionBody> {
    fields.required("gone", |value| (value == Value::Bool(true)).then_some(()))?;
    let deleted_at = fields.date("deletedAt")?;
    let content_hash = fields.token()?;
    let hash_chain = fields.chain(&content_hash)?;
    Ok(DeletionBody { deleted_at, content_hash, hash_chain, extra: fields.0 })
}

/// Any JSON without the key by which `serde_json` marks a value as the JSON in a text. With
/// that key first, `Value` reads an object as what its text holds, which no other client does.
struct OrdinaryKeys;

impl<'de> Deserialize<'de> for OrdinaryKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(OrdinaryKeys)
    }
}

impl<'de> Visitor<'de> for OrdinaryKeys {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self, E> { Ok(self) }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> { Ok(self) }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> { Ok(self) }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> { Ok(self) }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> { Ok(self) }
    fn visit_unit<E>(self) -> Result<Self, E> { Ok(self) }

    fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self, A::Error> {
        while entries.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self, A::Error> {
        // Its name in the source of serde_json, which doesn't export it
        while let Some(name) = fields.next_key::<Cow<'_, str>>()? {
            if name == "$serde_json::private::RawValue" {
                return Err(serde::de::Error::custom("not an ordinary key"));
            }
            fields.next_value::<Self>()?;
        }
        Ok(self)
    }
}

/// The body, by itself: whether it is that of the item it came from is for `read_body` to
/// say.
fn decode(kind: BodyKind, bytes: &[u8]) -> Read<Body> {
    serde_json::from_slice::<OrdinaryKeys>(bytes).map_err(|_| BodyRefusal::Unreadable)?;
    // This refuses a byte order mark, half a surrogate pair, a number no double can hold,
    // and more than 127 levels, which the other clients have to look for
    let Ok(Value::Object(object)) = serde_json::from_slice(bytes) else {
        return Err(BodyRefusal::Unreadable);
    };
    let gone = object.contains_key("gone");
    let fields = Fields(object);
    match kind {
        // A version goes with its note
        BodyKind::Version if gone => Err(BodyRefusal::Field("gone")),
        BodyKind::Version => version(fields).map(Body::Version),
        BodyKind::Note | BodyKind::Search if gone => deletion(fields).map(Body::Deletion),
        BodyKind::Note => note(fields).map(Body::Note),
        BodyKind::Search => search(fields).map(Body::Search),
    }
}

/// Read an opened item.
pub fn read_body(item: &BodyItem<'_>, bytes: &[u8], keys: &SyncKeys) -> Result<Body, BodyRefusal> {
    let body = decode(item.kind, bytes)?;

    let (is_its_own, kind, id, token) = match &body {
        // The rev is that of the state it holds
        Body::Version(version) => {
            (version.version_key == item.id, RevisionKind::Note, version.note_id.as_str(), &version.content_hash)
        }
        Body::Note(note) => (note.id == item.id, RevisionKind::Note, item.id, &note.content_hash),
        Body::Search(search) => (search.id == item.id, RevisionKind::Search, item.id, &search.content_hash),
        // It has no id: the rev is made from the item's
        Body::Deletion(deletion) => {
            let kind = if item.kind == BodyKind::Search { RevisionKind::Search } else { RevisionKind::Note };
            (is_uuid(item.id), kind, item.id, &deletion.content_hash)
        }
    };
    if !is_its_own {
        return Err(BodyRefusal::WrongItem);
    }
    if keys.revision_id(kind, id, token).ok().as_deref() != Some(item.rev) {
        return Err(BodyRefusal::WrongRevision);
    }
    Ok(body)
}

// ---------------------------------------------------------------- Writing

/// The known fields over the unknown ones. One that is absent is left out, even if an
/// unknown one has its name.
fn write_fields<const N: usize>(extra: &Extra, known: [(&str, Value); N]) -> Map<String, Value> {
    let mut written = extra.clone();
    for (name, value) in known {
        if value.is_null() {
            written.remove(name);
        } else {
            written.insert(name.to_string(), value);
        }
    }
    written
}

fn write_attachments(attachments: &[AttachmentBody]) -> Value {
    attachments.iter()
        .map(|attachment| {
            Value::Object(write_fields(&attachment.extra, [
                ("id", json!(attachment.id)),
                ("filename", json!(attachment.filename)),
                ("mimeType", json!(attachment.mime_type)),
                ("size", json!(attachment.size)),
            ]))
        })
        .collect()
}

/// A body as another device reads it, which can be less than what is written: a value that no
/// client takes is dropped. None if none would read it at all.
pub fn as_read_back(body: &Body) -> Option<Body> {
    let kind = match body {
        Body::Note(_) => BodyKind::Note,
        Body::Version(_) => BodyKind::Version,
        Body::Search(_) => BodyKind::Search,
        Body::Deletion(_) => return None, // It doesn't say of what
    };
    decode(kind, &write_body(body).ok()?).ok()
}

/// Write a body for sealing. Dates are written in UTC.
///
/// Fails for one that no client would read: sent, it would lock its item out of sync on
/// every other device. What reading only drops is no error.
pub fn write_body(body: &Body) -> Result<Vec<u8>, BodyRefusal> {
    let (kind, mut written) = match body {
        Body::Note(note) => (BodyKind::Note, write_fields(&note.extra, [
            ("id", json!(note.id)),
            ("createdAt", json!(note.created_at)),
            ("modifiedAt", json!(note.modified_at)),
            ("content", json!(note.content)),
            ("tags", json!(note.tags)),
            ("attachments", write_attachments(&note.attachments)),
            ("pinned", json!(note.pinned)),
            ("archived", json!(note.archived)),
            ("archivedAt", json!(note.archived_at)),
            ("locked", json!(note.locked)),
            ("lockedAt", json!(note.locked_at)),
            ("deleted", json!(note.deleted)),
            ("deletedAt", json!(note.deleted_at)),
            ("version", json!(note.version)),
            ("wordWrap", json!(note.word_wrap)),
            ("syntaxLanguage", json!(note.syntax_language)),
            ("color", json!(note.color)),
            ("contentHash", json!(note.content_hash)),
            ("parentHash", json!(note.parent_hash)),
            ("hashChain", json!(note.hash_chain)),
        ])),
        Body::Version(version) => (BodyKind::Version, write_fields(&version.extra, [
            ("versionKey", json!(version.version_key)),
            ("noteId", json!(version.note_id)),
            ("version", json!(version.version)),
            ("createdAt", json!(version.created_at)),
            ("syncedAt", json!(version.synced_at)),
            ("content", json!(version.content)),
            ("tags", json!(version.tags)),
            ("attachments", write_attachments(&version.attachments)),
            ("syntaxLanguage", json!(version.syntax_language)),
            ("wordWrap", json!(version.word_wrap)),
            ("color", json!(version.color)),
            ("reason", json!(version.reason)),
            ("contentHash", json!(version.content_hash)),
            ("parentHash", json!(version.parent_hash)),
        ])),
        Body::Search(search) => (BodyKind::Search, write_fields(&search.extra, [
            ("id", json!(search.id)),
            ("name", json!(search.name)),
            ("query", json!(search.query)),
            ("order", json!(search.order)),
            ("createdAt", json!(search.created_at)),
            ("modifiedAt", json!(search.modified_at)),
            ("deleted", json!(search.deleted)),
            ("deletedAt", json!(search.deleted_at)),
            ("version", json!(search.version)),
            ("contentHash", json!(search.content_hash)),
            ("hashChain", json!(search.hash_chain)),
        ])),
        Body::Deletion(deletion) => (BodyKind::Note, write_fields(&deletion.extra, [
            ("gone", json!(true)),
            ("deletedAt", json!(deletion.deleted_at)),
            ("contentHash", json!(deletion.content_hash)),
            ("hashChain", json!(deletion.hash_chain)),
        ])),
    };
    if !matches!(body, Body::Deletion(_)) {
        // An unknown one would make it a deletion
        written.remove("gone");
    }
    let bytes = Value::Object(written).to_string().into_bytes();
    // With the reader itself, so that the two can't come to differ
    decode(kind, &bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAA";

    /// A deletion's body with `field` in it
    fn deletion_with(field: &str) -> String {
        format!(r#"{{{field}"gone":true,"deletedAt":"2026-01-01T00:00:00Z","contentHash":"{TOKEN}","hashChain":["{TOKEN}"]}}"#)
    }

    #[test]
    fn refuses_the_key_serde_json_takes_for_a_body_in_a_text() {
        let whole = deletion_with("");
        assert!(decode(BodyKind::Note, whole.as_bytes()).is_ok());

        // First in its object, it would stand for the body in its text. Further on it would be
        // kept as an unknown field, and written back first, as they are sorted
        let inside = Value::String(whole);
        for key in ["$serde_json::private::RawValue", r"\u0024serde_json::private::RawValue"] {
            let bodies = [
                format!(r#"{{"{key}":{inside}}}"#),
                deletion_with(&format!(r#""{key}":"1","#)),
                deletion_with(&format!(r#""new":[{{"a":1,"{key}":"1"}}],"#)),
            ];
            for body in bodies {
                assert_eq!(decode(BodyKind::Note, body.as_bytes()), Err(BodyRefusal::Unreadable), "{body}");
            }
        }

        // As a value it's only text
        assert!(decode(BodyKind::Note, deletion_with(r#""new":"$serde_json::private::RawValue","#).as_bytes()).is_ok());
    }
}
