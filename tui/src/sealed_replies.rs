//! What version 2 of the sync protocol answers (docs/sync-protocol.md, "Version 2"), and the
//! checks of it. The server isn't trusted: a field that is missing, of the wrong type or out
//! of bounds makes a reply unreadable. A field this client doesn't know doesn't.
//!
//! A reply is checked as JSON once, and its values are read only when they are asked for. So
//! one that nothing here can hold, like half a character or `1e999`, costs just what it's in.

use std::collections::HashMap;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::sealed_body::whole;
use crate::sealed_items::{is_item_id, OutgoingItem, SealedItem};

/// The most files that one reply names. If there are this many there may be more.
pub const MAX_MISSING_BLOBS: usize = 1000;
/// A version byte, a nonce and a tag, around nothing
pub const MIN_SEALED_BYTES: usize = 29;
const MAX_WRAPPED_KEY_BYTES: usize = 8 * 1024;
const MAX_CURSOR_BYTES: usize = 1024;
/// As much of a device's name as is worth showing
const MAX_DEVICE_NAME: usize = 200;
/// The most names of one kind in a page of a new copy, and in what a commit says is absent
const MAX_LISTED: usize = 2000;

/// The most values and the deepest nesting in a reply. They are counted before it is parsed,
/// because a value of two bytes takes many times that once read. The most that a
/// server can send is a rejection with two copies that each have 1 MiB of ancestors (47,662) and
/// 1 MiB of ids of files (about 353,000, as short ids run out): 802,000. The deepest are the
/// ancestors of a copy, at five.
const MAX_JSON_VALUES: usize = 1_000_000;
const MAX_JSON_DEPTH: usize = 32;

// ---------------------------------------------------------------- Parsing

/// Whether JSON holds no more, and no deeper, than a reply can. Of what isn't JSON it says
/// nothing.
fn is_within_reason(json: &str) -> bool {
    let (mut depth, mut values) = (0usize, 1usize); // each comma and bracket can bring one more
    let (mut in_text, mut escaped) = (false, false);
    for byte in json.as_bytes() {
        if in_text {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_text = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_text = true,
            b',' => values += 1,
            b'[' | b'{' => (values, depth) = (values + 1, depth + 1),
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if values > MAX_JSON_VALUES || depth > MAX_JSON_DEPTH {
            return false;
        }
    }
    true
}

/// A reply that is JSON, or None. It has to be UTF-8, as other encodings would pass the
/// counting, and why it can't be read isn't told, because a parser's error can quote it.
pub fn parse(reply: &[u8]) -> Option<&RawValue> {
    if reply.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(reply).ok()?;
    if !is_within_reason(text) {
        return None;
    }
    serde_json::from_str(text).ok()
}

type Fields<'a> = HashMap<String, &'a RawValue>;

fn read<'a, T: serde::Deserialize<'a>>(value: &'a RawValue) -> Option<T> {
    serde_json::from_str(value.get()).ok()
}

fn is_null(value: &RawValue) -> bool {
    value.get() == "null"
}

pub fn text(value: &RawValue) -> Option<String> {
    read(value)
}

pub fn object(value: &RawValue) -> Option<Fields<'_>> {
    read(value)
}

fn count(value: &RawValue) -> Option<u64> {
    whole(&read(value)?).filter(|count| *count < 1 << 53).and_then(|count| u64::try_from(count).ok())
}

pub fn is_kind(kind: &str) -> bool {
    (1..=20).contains(&kind.len()) && kind.as_bytes().iter().all(u8::is_ascii_lowercase)
}

/// The form of a rev, and of a key's id
fn is_tag(text: &str) -> bool {
    text.len() == 22 && text.as_bytes().iter().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(byte))
}

fn is_plain(text: &str, most: usize) -> bool {
    !text.is_empty() && text.len() <= most && !text.chars().any(char::is_control)
}

fn texts(value: &RawValue, is_one: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    read(value).filter(|texts: &Vec<String>| texts.iter().all(|text| is_one(text)))
}

// ---------------------------------------------------------------- Items

/// An item that has every field, each of its type. What it says may still be untrue.
pub fn read_item(value: &RawValue) -> Option<SealedItem> {
    let fields = object(value)?;
    let take = |name: &str| fields.get(name).copied();
    let item = SealedItem {
        kind: text(take("kind")?).filter(|kind| is_kind(kind))?,
        id: text(take("id")?).filter(|id| is_item_id(id))?,
        note_id: match take("noteId")? {
            note_id if is_null(note_id) => None,
            note_id => Some(text(note_id).filter(|id| is_item_id(id))?),
        },
        rev: text(take("rev")?).filter(|rev| is_tag(rev))?,
        ancestors: texts(take("ancestors")?, is_tag)?,
        blobs: texts(take("blobs")?, is_item_id)?,
        gone: read(take("gone")?)?,
        // The standard engine takes only what an encoder writes
        data: STANDARD.decode(text(take("data")?)?).ok().filter(|data| data.len() >= MIN_SEALED_BYTES)?,
    };
    // A version goes with its note
    let is_whole = item.kind != "version" || (item.note_id.is_some() && !item.gone);
    is_whole.then_some(item)
}

/// An entry that is no item, with as much of its name as could be read
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnreadableItem {
    pub kind: Option<String>,
    pub id: Option<String>,
    pub note_id: Option<String>,
    pub rev: Option<String>,
}

fn name_of(entry: &RawValue) -> UnreadableItem {
    let fields = object(entry).unwrap_or_default();
    let field = |name: &str, is_one: fn(&str) -> bool| {
        fields.get(name).and_then(|value| text(value)).filter(|text| is_one(text))
    };
    UnreadableItem { kind: field("kind", is_kind), id: field("id", is_item_id), note_id: field("noteId", is_item_id), rev: field("rev", is_tag) }
}

/// One page of what has changed
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedPage {
    /// In the order the server stored them
    pub items: Vec<SealedItem>,
    /// These don't cost the rest of the page
    pub unreadable: Vec<UnreadableItem>,
    /// For the next page, or the next pull
    pub next_cursor: String,
    pub has_more: bool,
    /// How many items are after this page
    pub remaining: u64,
    /// How many wait in the inbox, which is read by version 1
    pub inbox_count: u64,
}

/// `cursor` and `limit` are those of the request. More of the same page is no answer to it:
/// asking for that would never end.
pub fn read_page(value: &RawValue, cursor: &str, limit: usize) -> Option<SealedPage> {
    let fields = object(value)?;
    let entries: Vec<&RawValue> = read(fields.get("items")?)?;
    let next_cursor = text(fields.get("nextCursor")?).filter(|cursor| is_plain(cursor, MAX_CURSOR_BYTES))?;
    let has_more: bool = read(fields.get("hasMore")?)?;
    if entries.len() > limit || (has_more && (entries.is_empty() || next_cursor == cursor)) {
        return None;
    }
    let mut page = SealedPage {
        items: Vec::with_capacity(entries.len()),
        unreadable: Vec::new(),
        next_cursor,
        has_more,
        remaining: count(fields.get("remaining")?)?,
        inbox_count: count(fields.get("inboxCount")?)?,
    };
    for entry in entries {
        match read_item(entry) {
            Some(item) => page.items.push(item),
            None => page.unreadable.push(name_of(entry)),
        }
    }
    Some(page)
}

// ---------------------------------------------------------------- A push

/// What the server has instead of an item that it rejected
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServersCopy {
    /// The reply had no room for it: ask for the item, or push it by itself
    NotGiven,
    /// The server gave one, but not one that can be read
    Unreadable,
    Item {
        head: Box<SealedItem>,
        /// The version that both were built on, if the server has it
        ancestor: Option<Box<SealedItem>>,
    },
}

/// Why the server doesn't take an item even by itself
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedAs {
    TooLarge,
    BadRequest,
}

/// What one request did. Every item that is pushed is in one of the lists of one outcome, once
/// for each time it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushOutcome {
    /// With the rev the server has now, which for a version can be another than was sent
    pub accepted: Vec<(OutgoingItem, String)>,
    pub rejected: Vec<(OutgoingItem, ServersCopy)>,
    /// Versions of a note that wasn't accepted, or that the server doesn't have
    pub skipped: Vec<OutgoingItem>,
    pub refused: Vec<(OutgoingItem, RefusedAs)>,
    /// Files that the accepted items name and the server doesn't have, up to
    /// `MAX_MISSING_BLOBS`
    pub missing_blobs: Vec<String>,
}

fn read_copy(item: &SealedItem, head: Option<&RawValue>, ancestor: Option<&RawValue>) -> ServersCopy {
    let Some(head) = head.filter(|head| !is_null(head)) else {
        return ServersCopy::NotGiven;
    };
    let Some(head) = read_item(head).filter(|head| (&head.kind, &head.id) == (&item.kind, &item.id)) else {
        return ServersCopy::Unreadable;
    };
    // A conflict can be settled without one, so one that is no good is none
    let ancestor = ancestor.and_then(read_item)
        .filter(|ancestor| ancestor.kind == "version" && ancestor.note_id.as_ref() == Some(&item.id));
    ServersCopy::Item { head: Box::new(head), ancestor: ancestor.map(Box::new) }
}

/// What became of the items of a request, if the reply says it of each of them once, and of
/// nothing else.
pub fn read_push_reply(value: &RawValue, items: Vec<OutgoingItem>) -> Option<PushOutcome> {
    let fields = object(value)?;
    let entries = |name: &str| read::<Vec<&RawValue>>(fields.get(name)?);
    let (accepted, rejected, skipped) = (entries("accepted")?, entries("rejected")?, entries("skipped")?);
    let missing_blobs = texts(fields.get("missingBlobs")?, is_item_id)
        .filter(|missing| missing.len() <= MAX_MISSING_BLOBS)?;

    let mut left: HashMap<(String, String), OutgoingItem> = items.into_iter()
        .map(|outgoing| ((outgoing.item.kind.clone(), outgoing.item.id.clone()), outgoing))
        .collect();
    // The item that an entry is about, each only once, and the entry's other fields
    let mut take = |entry| {
        let fields = object(entry)?;
        let name = (text(fields.get("kind")?)?, text(fields.get("id")?)?);
        Some((left.remove(&name)?, fields))
    };

    let mut outcome = PushOutcome { missing_blobs, ..Default::default() };
    for entry in accepted {
        let (outgoing, fields) = take(entry)?;
        let rev = text(fields.get("rev")?).filter(|rev| is_tag(rev))?;
        if outgoing.item.kind != "version" && rev != outgoing.item.rev {
            return None;
        }
        outcome.accepted.push((outgoing, rev));
    }
    for entry in rejected {
        let (outgoing, fields) = take(entry)?;
        if outgoing.item.kind == "version" {
            return None;
        }
        let copy = read_copy(&outgoing.item, fields.get("head").copied(), fields.get("ancestor").copied());
        outcome.rejected.push((outgoing, copy));
    }
    for entry in skipped {
        let (outgoing, _) = take(entry)?;
        if outgoing.item.kind != "version" {
            return None;
        }
        outcome.skipped.push(outgoing);
    }
    left.is_empty().then_some(outcome)
}

// ---------------------------------------------------------------- The vault

/// The account's key, encrypted under the user's password. Showing it shows only the id.
#[derive(Clone, PartialEq, Eq)]
pub struct VaultKey {
    pub key_id: String,
    pub wrapped_key: String,
    /// Opaque: what to send as `If-Match` to write only over this key
    pub updated_at: String,
}

impl std::fmt::Debug for VaultKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VaultKey({})", self.key_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultState {
    /// The account has notes from before sealed sync
    Legacy,
    /// It has nothing, and no key
    Empty,
    Ready(VaultKey),
}

/// Another device, or this one, is moving the account to a new copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultMove {
    /// The device's name, fit to show. None if it has been removed
    pub device: Option<String>,
    pub started_at: String,
    pub last_activity: String,
    /// Whether that is this device
    pub mine: bool,
}

/// Where an account stands
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    pub state: VaultState,
    /// Which copy of the account the server uses
    pub generation: u64,
    pub in_progress: Option<VaultMove>,
    /// Whether the server's administrator lets accounts move
    pub sealed_sync: bool,
}

/// A text from the server that is shown in a terminal, without what that would act on, or what could
/// have the line around it read as something else
pub fn fit_to_show(text: &str, most: usize) -> String {
    let is_invisible = |c: char| matches!(
        c,
        '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}'
    );
    text.chars().filter(|c| !c.is_control() && !is_invisible(*c)).take(most).collect()
}

/// None for a device that has been deleted
fn read_device_name(value: &RawValue) -> Option<Option<String>> {
    match value {
        name if is_null(name) => Some(None),
        name => Some(Some(fit_to_show(&text(name)?, MAX_DEVICE_NAME))),
    }
}

fn read_move(value: &RawValue) -> Option<VaultMove> {
    let fields = object(value)?;
    let device = read_device_name(fields.get("device")?)?;
    let date = |name: &str| text(fields.get(name)?).filter(|date| is_plain(date, 200));
    Some(VaultMove {
        device,
        started_at: date("startedAt")?,
        last_activity: date("lastActivity")?,
        mine: read(fields.get("mine")?)?,
    })
}

pub fn read_vault(value: &RawValue) -> Option<Vault> {
    let fields = object(value)?;
    let generation = count(fields.get("generation")?)?;
    let sealed_sync = read(fields.get("sealedSync")?)?;
    let in_progress = match *fields.get("move")? {
        in_progress if is_null(in_progress) => None,
        in_progress => Some(read_move(in_progress)?),
    };
    let (key_id, wrapped_key, updated_at) =
        (*fields.get("keyId")?, *fields.get("wrappedKey")?, *fields.get("keyUpdatedAt")?);
    let has_no_key = is_null(key_id) && is_null(wrapped_key) && is_null(updated_at);
    let state = match text(fields.get("state")?)?.as_str() {
        "legacy" if has_no_key => VaultState::Legacy,
        "empty" if has_no_key => VaultState::Empty,
        "ready" if generation > 0 => VaultState::Ready(VaultKey {
            key_id: text(key_id).filter(|id| is_tag(id))?,
            wrapped_key: text(wrapped_key).filter(|key| (1..=MAX_WRAPPED_KEY_BYTES).contains(&key.len()))?,
            updated_at: text(updated_at).filter(|date| is_plain(date, 200))?,
        }),
        _ => return None,
    };
    Some(Vault { state, generation, in_progress, sealed_sync })
}

/// When a wrapped key was written, for the generation that it was sent for
pub fn read_key_reply(value: &RawValue, generation: u64) -> Option<String> {
    let fields = object(value)?;
    count(fields.get("generation")?).filter(|named| *named == generation)?;
    text(fields.get("keyUpdatedAt")?).filter(|date| is_plain(date, 200))
}

// ---------------------------------------------------------------- A move

/// A move that this device has
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedMove {
    pub move_id: String,
    /// The one that the new copy will have
    pub generation: u64,
}

/// Who is moving the account instead
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mover {
    /// Fit to show. None if it has been deleted
    pub device: Option<String>,
    /// None if the server gave none that can be read
    pub last_activity: Option<DateTime<Utc>>,
}

impl From<&VaultMove> for Mover {
    fn from(other: &VaultMove) -> Self {
        Self { device: other.device.clone(), last_activity: other.last_activity.parse().ok() }
    }
}

/// An item, as it's named without what is in it
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct ItemRef {
    pub kind: String,
    pub id: String,
}

/// A page of what has arrived in a new copy
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveList {
    pub started: StartedMove,
    /// Each with its rev
    pub items: Vec<(ItemRef, String)>,
    pub blobs: Vec<String>,
    /// For the next page. None on the last
    pub after: Option<String>,
}

/// What a vault has, and its new copy hasn't
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Absent {
    pub items: Vec<ItemRef>,
    pub blobs: Vec<String>,
}

fn read_ref(fields: &Fields<'_>) -> Option<ItemRef> {
    Some(ItemRef {
        kind: text(fields.get("kind")?).filter(|kind| is_kind(kind))?,
        id: text(fields.get("id")?).filter(|id| is_item_id(id))?,
    })
}

/// A list that isn't longer than it may be
fn entries<'a>(fields: &Fields<'a>, name: &str) -> Option<Vec<&'a RawValue>> {
    read(fields.get(name)?).filter(|entries: &Vec<&RawValue>| entries.len() <= MAX_LISTED)
}

fn read_names(fields: &Fields<'_>, name: &str) -> Option<Vec<String>> {
    texts(fields.get(name)?, is_item_id).filter(|names| names.len() <= MAX_LISTED)
}

pub fn read_started(value: &RawValue) -> Option<StartedMove> {
    let fields = object(value)?;
    Some(StartedMove {
        move_id: text(fields.get("moveId")?).filter(|id| is_plain(id, 200))?,
        generation: count(fields.get("generation")?).filter(|generation| *generation > 0)?,
    })
}

/// What a refusal says of the other device. It is refused whatever else that says
pub fn read_mover(value: &RawValue) -> Mover {
    let fields = object(value).unwrap_or_default();
    Mover {
        device: fields.get("device").and_then(|name| read_device_name(name)).flatten(),
        last_activity: fields.get("lastActivity").and_then(|at| text(at)?.parse().ok()),
    }
}

/// `after` is that of the request. A page that says to ask for the same again, or has nothing and
/// says that there is more, would be read for ever
pub fn read_move_list(value: &RawValue, after: Option<&str>) -> Option<MoveList> {
    let fields = object(value)?;
    let items = entries(&fields, "items")?.into_iter()
        .map(|entry| {
            let fields = object(entry)?;
            Some((read_ref(&fields)?, text(fields.get("rev")?).filter(|rev| is_tag(rev))?))
        })
        .collect::<Option<Vec<_>>>()?;
    let blobs = read_names(&fields, "blobs")?;
    let next = match *fields.get("after")? {
        next if is_null(next) => None,
        next => Some(text(next).filter(|next| is_plain(next, MAX_CURSOR_BYTES))?),
    };
    if next.is_some() && (next.as_deref() == after || items.is_empty() && blobs.is_empty()) {
        return None;
    }
    Some(MoveList { started: read_started(value)?, items, blobs, after: next })
}

/// What a refused commit says is absent. None if it doesn't
pub fn read_absent(value: &RawValue) -> Option<Absent> {
    let fields = object(object(value)?.get("absent")?)?;
    let items = entries(&fields, "items")?.into_iter().map(|entry| read_ref(&object(entry)?)).collect::<Option<Vec<_>>>()?;
    Some(Absent { items, blobs: read_names(&fields, "blobs")? })
}

/// The account's generation and the time of its key after a commit
pub fn read_committed(value: &RawValue) -> Option<(u64, String)> {
    let fields = object(value)?;
    Some((count(fields.get("generation")?)?, text(fields.get("keyUpdatedAt")?).filter(|date| is_plain(date, 200))?))
}

// ---------------------------------------------------------------- An account from before sealed sync

/// The account's key as version 1 has it
pub struct OldWrappedKey {
    pub blob: String,
    pub kdf_version: u64,
    pub kdf_iterations: u64,
    /// Opaque. None from a server that doesn't say
    pub updated_at: Option<String>,
}

/// A page of changes of every kind, each entry as the server sent it: what is wrong with one is no
/// reason not to read the others. The files that came along are left out
#[derive(Debug)]
pub struct OldPage {
    pub notes: Vec<Box<RawValue>>,
    pub versions: Vec<Box<RawValue>>,
    pub searches: Vec<Box<RawValue>>,
    pub deletions: Vec<Box<RawValue>>,
    pub next_cursor: String,
    pub has_more: bool,
    /// How many notes there are on this page and after it, for showing
    pub notes_left: Option<u64>,
}

pub fn read_old_key(value: &RawValue) -> Option<OldWrappedKey> {
    let fields = object(value)?;
    Some(OldWrappedKey {
        blob: text(fields.get("blob")?)?,
        kdf_version: count(fields.get("kdfVersion")?)?,
        kdf_iterations: count(fields.get("kdfIterations")?)?,
        updated_at: fields.get("updatedAt").and_then(|at| text(at)).filter(|at| is_plain(at, 200)),
    })
}

/// `cursor` is that of the request
pub fn read_old_page(value: &RawValue, cursor: &str) -> Option<OldPage> {
    let fields = object(value)?;
    let entries = |name: &str| read::<Vec<Box<RawValue>>>(fields.get(name)?);
    let page = OldPage {
        notes: entries("notes")?,
        versions: entries("versions")?,
        searches: entries("savedSearches")?,
        deletions: entries("deletions")?,
        next_cursor: text(fields.get("nextCursor")?).filter(|cursor| cursor.len() <= MAX_CURSOR_BYTES && !cursor.chars().any(char::is_control))?,
        has_more: read(fields.get("hasMore")?)?,
        notes_left: fields.get("totalCount").and_then(|total| count(total)),
    };
    let is_empty = [&page.notes, &page.versions, &page.searches, &page.deletions].into_iter().all(Vec::is_empty);
    (!page.has_more || !is_empty && page.next_cursor != cursor).then_some(page)
}

/// A file as version 1 has it: its bytes, which are an encrypted JSON text
pub fn read_old_file(value: &RawValue) -> Option<Vec<u8>> {
    STANDARD.decode(text(object(value)?.get("data")?)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const REV: &str = "Dian730uAlXHiPm3N41_0w";
    const OTHER_REV: &str = "hF0dsWjU67giwf5BqLnexQ";
    const TIME: &str = "2026-12-30T12:00:00.123456+00:00";

    // The readers, for a reply that is written as a value

    fn raw(value: &Value) -> Box<RawValue> {
        serde_json::value::to_raw_value(value).unwrap()
    }

    fn read_item(value: Value) -> Option<SealedItem> {
        super::read_item(&raw(&value))
    }

    fn read_page(value: Value, cursor: &str, limit: usize) -> Option<SealedPage> {
        super::read_page(&raw(&value), cursor, limit)
    }

    fn read_push_reply(value: Value, items: Vec<OutgoingItem>) -> Option<PushOutcome> {
        super::read_push_reply(&raw(&value), items)
    }

    fn read_move(value: Value) -> Option<VaultMove> {
        super::read_move(&raw(&value))
    }

    fn read_vault(value: Value) -> Option<Vault> {
        super::read_vault(&raw(&value))
    }

    fn sealed(kind: &str, id: &str, note_id: Option<&str>) -> SealedItem {
        SealedItem {
            kind: kind.to_string(), id: id.to_string(), note_id: note_id.map(str::to_string), rev: REV.to_string(),
            ancestors: vec![OTHER_REV.to_string()], blobs: vec!["a file".to_string()], gone: false, data: vec![7; 29],
        }
    }

    fn wire(item: &SealedItem) -> Value {
        json!({
            "kind": item.kind, "id": item.id, "noteId": item.note_id, "rev": item.rev, "ancestors": item.ancestors,
            "blobs": item.blobs, "gone": item.gone, "data": STANDARD.encode(&item.data),
        })
    }

    fn with(base: &Value, field: &str, value: Value) -> Value {
        let mut changed = base.clone();
        changed[field] = value;
        changed
    }

    /// Every field has to be there and of its type; one that isn't known does no harm. `fine`
    /// has what a field may hold of the values that are tried in all of them.
    fn assert_strict<T: PartialEq + std::fmt::Debug>(base: &Value, read: impl Fn(Value) -> Option<T>, fine: &[(&str, &[Value])]) {
        let good = read(base.clone());
        assert!(good.is_some(), "the reply itself");
        assert_eq!(read(with(base, "fromALaterVersion", json!({ "a": [1] }))), good);
        for name in base.as_object().unwrap().keys() {
            let mut without = base.clone();
            without.as_object_mut().unwrap().remove(name);
            assert_eq!(read(without), None, "without {name}");

            let is_fine = |value: &Value| fine.iter().any(|(field, values)| field == name && values.contains(value));
            for value in [
                json!(null), json!(true), json!(-1), json!(0), json!(1.5), json!(9_007_199_254_740_992_u64), json!(""), json!("1"),
                json!("a\u{7}b"), json!("x".repeat(9000)), json!([]), json!([1]), json!([[]]), json!([null]), json!([""]), json!({}),
            ] {
                let read = read(with(base, name, value.clone()));
                assert_eq!(read.is_some(), is_fine(&value), "{name}: {:.50}", value.to_string());
            }
        }
        for reply in [json!(null), json!([]), json!([base]), json!("text"), json!(1)] {
            assert_eq!(read(reply), None);
        }
    }

    // ------------------------------------------------------------ Parsing

    #[test]
    fn a_reply_is_utf_8_text_without_anything_around_it() {
        assert_eq!(object(parse(br#"{"a":"\u00e9"}"#).unwrap()).unwrap()["a"].get(), r#""\u00e9""#);
        assert_eq!(parse(" [1]\n".as_bytes()).unwrap().get(), "[1]");

        let utf_16: Vec<u8> = "[1]".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let marked: Vec<u8> = [0xfe, 0xff].into_iter().chain("[1]".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        for reply in [&b""[..], b"<html>", b"[1", b"[1] [2]", b"[NaN]", b"\xef\xbb\xbf[1]", b"[\"\xff\"]", b"[1]\0", &utf_16, &marked] {
            assert!(parse(reply).is_none(), "{reply:?}");
        }
    }

    #[test]
    fn a_reply_is_counted_before_it_is_parsed() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(parse(nested(MAX_JSON_DEPTH).as_bytes()).is_some());
        assert!(parse(nested(MAX_JSON_DEPTH + 1).as_bytes()).is_none());
        // Side by side isn't deep
        assert!(parse(format!("[{}[]]", "[[]],".repeat(100)).as_bytes()).is_some());

        // One is counted at the start, one for the list, and one for each comma
        let many = |values: usize| format!("[{}0]", "0,".repeat(values - 2));
        assert!(is_within_reason(&many(MAX_JSON_VALUES)));
        assert!(!is_within_reason(&many(MAX_JSON_VALUES + 1)));
        assert!(parse(many(MAX_JSON_VALUES + 1).as_bytes()).is_none());
        assert!(!is_within_reason(&format!("[{}0]", "{},".repeat(MAX_JSON_VALUES / 2))));

        // What is in a text is text, also after an escaped quote
        assert!(is_within_reason(&json!(["[".repeat(100), "\"[".repeat(100), "\\"]).to_string()));
        assert!(!is_within_reason(&format!(r#"["\\",{}]"#, nested(MAX_JSON_DEPTH))));
    }

    /// 1 MiB of ids for each of two copies, as many as there can be
    #[test]
    fn the_longest_lists_that_a_server_takes_are_not_too_many() {
        let alphabet: Vec<char> = (' '..='~').collect();
        let ids: Vec<String> = alphabet.iter().map(char::to_string)
            .chain(alphabet.iter().flat_map(|a| alphabet.iter().map(move |b| format!("{a}{b}"))))
            .chain(alphabet.iter().flat_map(|a| alphabet.iter().flat_map(move |b| ('!'..='z').map(move |c| format!("{a}{b}{c}")))))
            .scan(0, |size, id| {
                *size += id.len();
                (*size <= 1024 * KB).then_some(id)
            })
            .collect();
        const KB: usize = 1024;
        assert!(ids.len() > 340_000, "{}", ids.len());
        let copy = SealedItem { ancestors: vec![REV.to_string(); 1024 * KB / 22], blobs: ids, ..sealed("note", "a", None) };
        let reply = json!({ "head": wire(&copy), "ancestor": wire(&copy) }).to_string();
        assert!(is_within_reason(&reply));
    }

    // ------------------------------------------------------------ Items

    #[test]
    fn an_item_has_every_field_each_of_its_type() {
        let version = sealed("version", "a:1", Some("a"));
        assert_eq!(read_item(wire(&version)), Some(version.clone()));
        assert_strict(&wire(&version), read_item, &[
            ("id", &[json!("1")]),
            ("noteId", &[json!("1")]),
            ("ancestors", &[json!([])]),
            ("blobs", &[json!([])]),
            ("data", &[json!("x".repeat(9000))]), // which is base64
        ]);

        let gone = SealedItem { gone: true, blobs: vec![], ..sealed("note", "a", None) };
        assert_eq!(read_item(wire(&gone)), Some(gone.clone()));
        assert_strict(&wire(&gone), read_item, &[
            ("id", &[json!("1")]),
            ("noteId", &[json!(null), json!("1")]),
            ("ancestors", &[json!([])]),
            ("blobs", &[json!([])]),
            ("gone", &[json!(true)]),
            ("data", &[json!("x".repeat(9000))]),
        ]);
    }

    #[test]
    fn an_items_fields_have_their_form() {
        let base = wire(&sealed("note", "a", None));
        let is_read = |field: &str, value: Value| read_item(with(&base, field, value)).is_some();

        for kind in ["note", "drawing", "abcdefghijklmnopqrst"] {
            assert!(is_read("kind", json!(kind)), "{kind}");
        }
        for kind in ["Note", "a note", "note2", "abcdefghijklmnopqrstu", "n\u{f6}te"] {
            assert!(!is_read("kind", json!(kind)), "{kind}");
        }
        for (id, is_id) in [("a/b%?", true), (&"\u{e9}".repeat(100), true), (&"\u{e9}".repeat(101), false), ("a\nb", false), ("a\u{85}", false)] {
            assert_eq!(is_read("id", json!(id)), is_id, "{id}");
            assert_eq!(is_read("noteId", json!(id)), is_id, "{id}");
            assert_eq!(is_read("blobs", json!(["b", id])), is_id, "{id}");
        }
        for (rev, is_rev) in [(REV, true), (&REV[1..], false), (&format!("{REV}a"), false), ("Dian730uAlXHiPm3N41+0w", false), ("Dian730uAlXHiPm3N41_\u{e9}", false)] {
            assert_eq!(is_read("rev", json!(rev)), is_rev, "{rev}");
            assert_eq!(is_read("ancestors", json!([REV, rev])), is_rev, "{rev}");
        }
        // Long enough to be sealed, and base64 as an encoder writes it: 29 bytes end in "Bw=="
        // or, with an empty bit set, in "Bx=="
        let data = STANDARD.encode([7; 29]);
        assert!(is_read("data", json!(data)));
        for data in [STANDARD.encode([7; 28]), data.trim_end_matches('=').to_string(), format!("{data}\n"), format!("{}x==", &data[..data.len() - 3]), "-_".repeat(20)] {
            assert!(!is_read("data", json!(data)), "{data}");
        }
        // A version by itself, or deleted by itself
        let version = wire(&sealed("version", "a:1", Some("a")));
        assert_eq!(read_item(with(&version, "noteId", json!(null))), None);
        assert_eq!(read_item(with(&version, "gone", json!(true))), None);
    }

    // ------------------------------------------------------------ A page

    fn page(items: &[Value]) -> Value {
        json!({ "items": items, "nextCursor": "v2.3.9", "hasMore": true, "remaining": 5, "inboxCount": 2 })
    }

    #[test]
    fn a_page_has_every_field_each_of_its_type() {
        let item = sealed("note", "a", None);
        let read = |reply| read_page(reply, "v2.3.8", 100);
        assert_eq!(read(page(&[wire(&item)])), Some(SealedPage {
            items: vec![item.clone()], unreadable: vec![], next_cursor: "v2.3.9".to_string(), has_more: true, remaining: 5, inbox_count: 2,
        }));
        assert_strict(&page(&[wire(&item)]), read, &[
            // An entry that is no item doesn't cost the page
            ("items", &[json!([1]), json!([[]]), json!([null]), json!([""])]),
            ("nextCursor", &[json!("1")]),
            ("hasMore", &[json!(true)]),
            ("remaining", &[json!(0)]),
            ("inboxCount", &[json!(0)]),
        ]);
        let last = with(&page(&[]), "hasMore", json!(false));
        assert!(!read(last.clone()).unwrap().has_more);
        assert!(read(with(&last, "nextCursor", json!("c".repeat(MAX_CURSOR_BYTES)))).is_some());
        assert!(read(with(&last, "nextCursor", json!("c".repeat(MAX_CURSOR_BYTES + 1)))).is_none());
        // Whole, however it is written
        assert_eq!(read(with(&last, "remaining", json!(7.0))).unwrap().remaining, 7);
    }

    #[test]
    fn an_item_that_cannot_be_read_is_named_and_the_rest_of_the_page_kept() {
        let (first, last) = (sealed("note", "first", None), sealed("search", "last", None));
        let bad = with(&wire(&sealed("note", "bad", None)), "data", json!("!"));
        let page = read_page(page(&[
            wire(&first), bad.clone(), with(&with(&bad, "rev", json!(1)), "id", json!("a\u{1b}[2J")), json!("text"), wire(&last),
        ]), "", 5).unwrap();

        assert_eq!(page.items, [first, last]);
        let named = |kind: Option<&str>, id: Option<&str>, rev: Option<&str>| UnreadableItem {
            kind: kind.map(str::to_string), id: id.map(str::to_string), note_id: None, rev: rev.map(str::to_string),
        };
        assert_eq!(page.unreadable, [
            named(Some("note"), Some("bad"), Some(REV)), named(Some("note"), None, None), named(None, None, None),
        ]);
    }

    /// Valid JSON that no text or number here can hold: half a character, and a number that is
    /// too large. They cost what they're in, and in a field that isn't known, nothing.
    #[test]
    fn a_value_that_cannot_be_held_costs_only_its_entry() {
        let (first, last) = (sealed("note", "first", None), sealed("search", "last", None));
        let entry = |field: &str, value: &str| {
            let item = with(&wire(&sealed("note", "odd", None)), field, json!("VALUE"));
            item.to_string().replace("\"VALUE\"", value)
        };
        let half = r#""\ud800""#;
        let entries = [
            wire(&first).to_string(), entry("id", half), entry("rev", "1e999"), entry("blobs", &format!("[{half}]")),
            entry("fromALaterVersion", half), entry("later", "[1e999]"), wire(&last).to_string(),
        ].join(",");
        let reply = page(&[json!("ENTRIES")]).to_string().replace("\"ENTRIES\"", &entries);
        let page = parse(reply.as_bytes()).and_then(|reply| super::read_page(reply, "", 7)).expect("the page is lost");

        assert_eq!(page.items, [first, sealed("note", "odd", None), sealed("note", "odd", None), last]);
        let names: Vec<_> = page.unreadable.iter().map(|name| (name.id.as_deref(), name.rev.as_deref())).collect();
        assert_eq!(names, [(None, Some(REV)), (Some("odd"), None), (Some("odd"), Some(REV))]);

        // So does a copy that comes with a rejection
        let reply = push_reply();
        let rejected = with(&reply["rejected"][0], "head", json!("HEAD"));
        let reply = with(&reply, "rejected", json!([rejected])).to_string().replace("\"HEAD\"", &entry("id", half));
        let outcome = parse(reply.as_bytes()).and_then(|reply| super::read_push_reply(reply, pushed())).expect("the outcome is lost");
        assert_eq!(outcome.rejected[0].1, ServersCopy::Unreadable);
    }

    #[test]
    fn a_page_that_would_never_end_is_no_answer() {
        let item = wire(&sealed("note", "a", None));
        let is_read = |reply: &Value, cursor: &str, limit| read_page(reply.clone(), cursor, limit).is_some();
        let full = page(&[item.clone(), item]);
        assert!(is_read(&full, "v2.3.8", 2));
        assert!(!is_read(&full, "v2.3.8", 1), "more than was asked for");
        assert!(!is_read(&full, "v2.3.9", 2), "more to come, from the same place");
        assert!(!is_read(&page(&[]), "v2.3.8", 2), "more to come, and nothing yet");
        // The last page may well be the one that was there before
        assert!(is_read(&with(&page(&[]), "hasMore", json!(false)), "v2.3.9", 2));
    }

    // ------------------------------------------------------------ A push

    fn outgoing(item: SealedItem) -> OutgoingItem {
        OutgoingItem { token: format!("token of {}", item.id), item }
    }

    fn pushed() -> Vec<OutgoingItem> {
        vec![
            outgoing(sealed("note", "a", None)), outgoing(sealed("version", "a:1", Some("a"))),
            outgoing(sealed("note", "b", None)), outgoing(sealed("version", "b:1", Some("b"))),
        ]
    }

    fn push_reply() -> Value {
        json!({
            "accepted": [{ "kind": "note", "id": "a", "rev": REV }, { "kind": "version", "id": "a:1", "rev": OTHER_REV }],
            "rejected": [{
                "kind": "note", "id": "b",
                "head": wire(&SealedItem { rev: OTHER_REV.to_string(), ..sealed("note", "b", None) }),
                "ancestor": wire(&sealed("version", "b:0", Some("b"))),
            }],
            "skipped": [{ "kind": "version", "id": "b:1" }],
            "missingBlobs": ["a file"],
        })
    }

    #[test]
    fn a_push_reply_tells_of_every_item() {
        let read = |reply| read_push_reply(reply, pushed());
        let outcome = read(push_reply()).unwrap();
        let [a, a1, b, b1]: [OutgoingItem; 4] = pushed().try_into().unwrap();
        assert_eq!(outcome, PushOutcome {
            // The server had another state of the version, and keeps that
            accepted: vec![(a, REV.to_string()), (a1, OTHER_REV.to_string())],
            rejected: vec![(b, ServersCopy::Item {
                head: Box::new(SealedItem { rev: OTHER_REV.to_string(), ..sealed("note", "b", None) }),
                ancestor: Some(Box::new(sealed("version", "b:0", Some("b")))),
            })],
            skipped: vec![b1],
            refused: vec![],
            missing_blobs: vec!["a file".to_string()],
        });
        assert_strict(&push_reply(), read, &[("missingBlobs", &[json!([])])]);

        let files = |count: usize| with(&push_reply(), "missingBlobs", json!(vec!["f"; count]));
        assert_eq!(read(files(MAX_MISSING_BLOBS)).unwrap().missing_blobs.len(), MAX_MISSING_BLOBS);
        assert_eq!(read(files(MAX_MISSING_BLOBS + 1)), None);
    }

    #[test]
    fn a_push_reply_that_does_not_add_up_is_no_answer() {
        let reply = push_reply();
        let (note, version) = (reply["accepted"][0].clone(), reply["accepted"][1].clone());
        let (rejected, skipped) = (reply["rejected"][0].clone(), reply["skipped"][0].clone());
        let accepted_b1 = json!({ "kind": "version", "id": "b:1", "rev": REV });
        for (what, changed) in [
            ("one is left out", with(&reply, "skipped", json!([]))),
            ("one is there twice", with(&reply, "accepted", json!([note, version, note]))),
            ("one is in two lists", with(&reply, "accepted", json!([note, version, accepted_b1]))),
            ("one that wasn't sent", with(&reply, "skipped", json!([skipped, { "kind": "version", "id": "c:1" }]))),
            ("another kind of that id", with(&reply, "accepted", json!([{ "kind": "search", "id": "a", "rev": REV }, version]))),
            ("a note has another rev than was sent", with(&reply, "accepted", json!([with(&note, "rev", json!(OTHER_REV)), version]))),
            ("a version has no rev", with(&reply, "accepted", json!([note, with(&version, "rev", json!("short"))]))),
            ("a note is skipped", with(&with(&reply, "rejected", json!([])), "skipped", json!([skipped, { "kind": "note", "id": "b" }]))),
            ("a version is rejected", with(&with(&reply, "skipped", json!([])), "rejected", json!([rejected, { "kind": "version", "id": "b:1", "head": null, "ancestor": null }]))),
        ] {
            assert_eq!(read_push_reply(changed, pushed()), None, "{what}");
        }
    }

    /// Without the server's copy the conflict can be fetched and settled; with one that isn't
    /// the note's, it can't.
    #[test]
    fn the_copy_with_a_rejection_is_of_that_item_or_none() {
        let copy_with = |field: &str, value: Value| {
            let reply = push_reply();
            let rejected = with(&reply["rejected"][0], field, value);
            let mut outcome = read_push_reply(with(&reply, "rejected", json!([rejected])), pushed()).unwrap();
            outcome.rejected.remove(0).1
        };
        let head = wire(&sealed("note", "b", None));
        assert_eq!(copy_with("head", json!(null)), ServersCopy::NotGiven);
        for unreadable in [json!("text"), json!({}), with(&head, "data", json!("")), with(&head, "id", json!("a")), with(&head, "kind", json!("search"))] {
            assert_eq!(copy_with("head", unreadable), ServersCopy::Unreadable);
        }

        let ancestor = wire(&sealed("version", "b:0", Some("b")));
        for none in [json!(null), json!("text"), with(&ancestor, "rev", json!("")), with(&ancestor, "noteId", json!("a")), head] {
            assert!(matches!(copy_with("ancestor", none.clone()), ServersCopy::Item { ancestor: None, .. }), "{none}");
        }
    }

    // ------------------------------------------------------------ The vault

    fn ready() -> Value {
        json!({
            "state": "ready", "generation": 3, "keyId": REV, "wrappedKey": "a wrapped key", "keyUpdatedAt": TIME,
            "move": { "device": "Laptop", "startedAt": TIME, "lastActivity": "2026-12-30T13:00:00Z", "mine": true }, "sealedSync": true,
        })
    }

    #[test]
    fn a_vault_has_every_field_each_of_its_type() {
        let vault = read_vault(ready()).unwrap();
        assert_eq!(vault, Vault {
            state: VaultState::Ready(VaultKey { key_id: REV.to_string(), wrapped_key: "a wrapped key".to_string(), updated_at: TIME.to_string() }),
            generation: 3,
            in_progress: Some(VaultMove {
                device: Some("Laptop".to_string()), started_at: TIME.to_string(), last_activity: "2026-12-30T13:00:00Z".to_string(), mine: true,
            }),
            sealed_sync: true,
        });
        assert_strict(&ready(), read_vault, &[
            ("wrappedKey", &[json!("1"), json!("a\u{7}b")]),
            ("keyUpdatedAt", &[json!("1")]),
            ("move", &[json!(null)]),
            ("sealedSync", &[json!(true)]),
        ]);
        let in_progress = ready()["move"].clone();
        assert_strict(&in_progress, read_move, &[
            ("device", &[json!(null), json!(""), json!("1"), json!("a\u{7}b"), json!("x".repeat(9000))]),
            ("startedAt", &[json!("1")]),
            ("lastActivity", &[json!("1")]),
            ("mine", &[json!(true)]),
        ]);

        let other = with(&with(&ready(), "sealedSync", json!(false)), "move", with(&in_progress, "mine", json!(false)));
        let other = read_vault(other).unwrap();
        assert!(!other.sealed_sync && !other.in_progress.unwrap().mine);
        assert!(read_vault(with(&ready(), "wrappedKey", json!("k".repeat(MAX_WRAPPED_KEY_BYTES)))).is_some());
        assert!(read_vault(with(&ready(), "wrappedKey", json!("k".repeat(MAX_WRAPPED_KEY_BYTES + 1)))).is_none());
        assert!(read_vault(with(&ready(), "generation", json!((1_u64 << 53) - 1))).is_some());
    }

    #[test]
    fn only_a_ready_account_has_a_key() {
        for (name, state) in [("legacy", VaultState::Legacy), ("empty", VaultState::Empty)] {
            let none = json!({
                "state": name, "generation": 0, "keyId": null, "wrappedKey": null, "keyUpdatedAt": null, "move": null, "sealedSync": false,
            });
            assert_eq!(read_vault(none.clone()).unwrap(), Vault { state, generation: 0, in_progress: None, sealed_sync: false });
            for field in ["keyId", "wrappedKey", "keyUpdatedAt"] {
                assert_eq!(read_vault(with(&none, field, ready()[field].clone())), None, "{name} with {field}");
            }
            assert_eq!(read_vault(with(&none, "state", json!("ready"))), None);
        }
        assert_eq!(read_vault(with(&ready(), "state", json!("moving"))), None);
    }

    #[test]
    fn a_device_name_is_fit_for_a_terminal() {
        let device = |name: &str| {
            read_move(with(&ready()["move"], "device", json!(name))).unwrap().device.unwrap()
        };
        assert_eq!(device("My\u{1b}[31m Mac\r\n\u{9b}"), "My[31m Mac");
        assert_eq!(device(&"\u{e9}".repeat(500)).chars().count(), MAX_DEVICE_NAME);
    }

    #[test]
    fn showing_a_vault_does_not_show_its_key() {
        let shown = format!("{:?}", read_vault(ready()).unwrap());
        assert!(shown.contains(REV) && !shown.contains("a wrapped key"), "{shown}");
    }

    // ------------------------------------------------------------ Moves

    #[test]
    fn a_move_is_named_with_the_generation_that_it_makes() {
        let started = json!({ "moveId": "a move", "generation": 2 });
        let read = |value: Value| read_started(&raw(&value));
        assert_eq!(read(started.clone()).unwrap(), StartedMove { move_id: "a move".to_string(), generation: 2 });
        assert_strict(&started, read, &[("moveId", &[json!("1")])]);
    }

    /// The name of a device comes from its owner, or from whoever has the server
    #[test]
    fn who_moves_the_account_is_told_in_a_name_that_can_be_shown() {
        for (device, at, name, is_dated) in [
            (json!("My \u{1b}[2J\u{202e}laptop\u{200b}\n"), json!(TIME), Some("My [2Jlaptop"), true), (json!(null), json!("lately"), None, false),
            (json!(7), json!(null), None, false), (json!("x".repeat(300)), json!(7), Some("x".repeat(MAX_DEVICE_NAME).as_str()), false),
        ] {
            let mover = read_mover(&raw(&json!({ "code": "move_in_progress", "device": device, "lastActivity": at })));
            assert_eq!((mover.device.as_deref(), mover.last_activity.is_some()), (name, is_dated));
        }
        assert_eq!(read_mover(&raw(&json!([]))), Mover::default());
    }

    #[test]
    fn a_page_of_the_new_copy_is_read_whole_or_not_at_all() {
        let page = json!({
            "moveId": "a move", "generation": 2, "items": [{ "kind": "note", "id": "one", "rev": REV }], "blobs": ["a file"], "after": "next",
        });
        let read = |value: Value| read_move_list(&raw(&value), Some("here"));
        let list = read(page.clone()).unwrap();
        assert_eq!(list.items, [(ItemRef { kind: "note".to_string(), id: "one".to_string() }, REV.to_string())]);
        assert_eq!((list.blobs, list.after.as_deref()), (vec!["a file".to_string()], Some("next")));
        assert_strict(&page, read, &[("moveId", &[json!("1")]), ("items", &[json!([])]), ("blobs", &[json!([])]), ("after", &[json!(null), json!("1")])]);

        for (about, field, value) in [
            ("the same page again", "after", json!("here")), ("more than a page has", "blobs", json!(vec!["a file"; MAX_LISTED + 1])),
            ("an item without a rev", "items", json!([{ "kind": "note", "id": "one" }])), ("a kind that is none", "items", json!([{ "kind": "A", "id": "one", "rev": REV }])),
        ] {
            assert!(read(with(&page, field, value)).is_none(), "{about}");
        }
        assert!(read(with(&with(&page, "items", json!([])), "blobs", json!([]))).is_none(), "nothing, and more of it");
    }

    #[test]
    fn what_a_commit_lacks_is_read_whole_or_not_at_all() {
        let absent = json!({ "items": [{ "kind": "version", "id": "one:1" }], "blobs": ["a file"] });
        let read = |absent: Value| read_absent(&raw(&json!({ "code": "copy_incomplete", "absent": absent })));
        let named = Absent { items: vec![ItemRef { kind: "version".to_string(), id: "one:1".to_string() }], blobs: vec!["a file".to_string()] };
        assert_eq!(read(absent.clone()), Some(named));
        assert_strict(&absent, read, &[("items", &[json!([])]), ("blobs", &[json!([])])]);
    }

    #[test]
    fn a_page_of_version_1_keeps_each_entry_as_it_came() {
        let page = json!({
            "notes": [{ "id": "one" }, "odd"], "versions": [], "savedSearches": [], "deletions": [], "nextCursor": "1", "hasMore": true, "totalCount": 3,
            "attachments": [{ "id": "a file", "data": "" }],
        });
        let read = |value: Value| read_old_page(&raw(&value), "0");
        let found = read(page.clone()).unwrap();
        assert_eq!(found.notes.iter().map(|entry| entry.get()).collect::<Vec<_>>(), [r#"{"id":"one"}"#, r#""odd""#]);
        assert_eq!((found.has_more, found.notes_left, found.next_cursor.as_str()), (true, Some(3), "1"));
        for field in ["notes", "versions", "savedSearches", "deletions", "nextCursor", "hasMore"] {
            assert!(read(with(&page, field, json!(null))).is_none(), "{field}");
        }
        assert!(read(with(&page, "nextCursor", json!("0"))).is_none(), "the same page again");
        assert!(read(with(&page, "notes", json!([]))).is_none(), "nothing, and more of it");
        assert!(read(with(&with(&page, "hasMore", json!(false)), "nextCursor", json!("0"))).is_some());
        assert_eq!(read(with(&page, "totalCount", json!("many"))).unwrap().notes_left, None);
    }
}
