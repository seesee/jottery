//! The routes of a move (docs/sync-protocol.md, "Moving an account"), and those of version 1 that
//! read an account from before sealed sync. Each makes one request. What to do after a refusal, and
//! how often to ask again, is for the move to decide.

use reqwest::header::{HeaderName, HeaderValue};
use reqwest::Method;
use serde::Serialize;

use super::{
    object, parse, path_part, read, refusal, Answered, Call, SealedClient, SealedSyncError, WireItem, MAX_FILE, MAX_ITEMS_REPLY, MAX_SMALL_REPLY, MB,
};
use crate::sealed_items::SealedItem;
use crate::sealed_replies::{
    read_absent, read_committed, read_move_list, read_mover, read_old_file, read_old_key, read_old_page, read_started, Absent, ItemRef, MoveList, Mover, OldPage,
    OldWrappedKey, StartedMove,
};

/// 2,000 names of 200 bytes, each with its kind and rev
const MAX_LIST_REPLY: usize = 4 * MB;
/// A page of version 1 brings the files of its notes, but for those that it's told of. So this is for
/// one note, whose files may take half a gibibyte
const MAX_OLD_REPLY: usize = 1024 * MB;

/// Says to a server that would refuse version 1 that this client is moving the account
const FORMAT: HeaderName = HeaderName::from_static("jottery-format");

/// What came of starting a move
#[derive(Debug, PartialEq, Eq)]
pub enum MoveStart {
    Started(StartedMove),
    ByAnother(Mover),
}

/// What a move gives the account
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveCommit<'a> {
    pub move_id: &'a str,
    pub key_id: &'a str,
    pub wrapped_key: &'a str,
    /// The time of the one that is replaced. None only if the account has none
    pub key_updated_at: Option<&'a str>,
    pub items: usize,
    pub blobs: usize,
    pub read_up_to: &'a str,
    pub left_behind: &'a Absent,
}

/// What came of a commit that the server could read
#[derive(Debug, PartialEq, Eq)]
pub enum Committed {
    /// The account's generation and the time of its key. The server says so, and the vault has to as well
    Done(u64, String),
    /// Without these it would be lost what they name
    Lacks(Absent),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    take_over: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemsRequest<'a> {
    move_id: &'a str,
    items: Vec<WireItem<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OldPullRequest<'a> {
    cursor: &'a str,
    limit: usize,
    known_attachment_ids: &'a [String],
    known_note_ids: [String; 0],
}

impl SealedClient {
    fn body_call<T: Serialize>(&self, method: Method, path: &str, body: &T, most: usize) -> Answered<Call> {
        let body = serde_json::to_vec(body).map_err(|_| SealedSyncError::CannotAsk)?;
        let answer = self.limits.answer(body.len());
        Ok(Call { method, path: path.to_string(), headers: Vec::new(), body: Some((body, "application/json")), most, answer })
    }

    /// Start a move, or get this device's own back.
    pub fn start_move(&self, take_over: bool) -> Answered<MoveStart> {
        let reply = self.send(self.body_call(Method::POST, "/api/v2/vault/next", &StartRequest { take_over }, MAX_SMALL_REPLY)?)?;
        if reply.status == 201 {
            return read(reply, read_started).map(MoveStart::Started);
        }
        match refusal(&reply) {
            SealedSyncError::MoveInProgress => read(reply, |other| Some(MoveStart::ByAnother(read_mover(other)))),
            SealedSyncError::Revoked | SealedSyncError::Unexpected { status: 404 } => Err(self.old_server_or_refusal()),
            error => Err(error),
        }
    }

    /// A page of what has arrived in the new copy. None if this device has no move.
    pub fn list_move(&self, after: Option<&str>) -> Answered<Option<MoveList>> {
        let path = match after {
            Some(after) => format!("/api/v2/vault/next?after={}", urlencoding::encode(after)),
            None => "/api/v2/vault/next".to_string(),
        };
        let reply = self.ask(self.get(path, MAX_LIST_REPLY), &[200, 404])?;
        if reply.status == 404 {
            return Ok(None);
        }
        read(reply, |list| read_move_list(list, after)).map(Some)
    }

    /// Put items into the new copy, all of them or none. Each replaces what is there by its name.
    pub fn put_move_items(&self, move_id: &str, items: &[SealedItem]) -> Answered<()> {
        let request = ItemsRequest { move_id, items: items.iter().map(WireItem::new).collect() };
        self.ask(self.body_call(Method::PUT, "/api/v2/vault/next/items", &request, MAX_SMALL_REPLY)?, &[204]).map(|_| ())
    }

    /// A copy that has one under this id keeps that.
    pub fn put_move_blob(&self, move_id: &str, id: &str, sealed: Vec<u8>) -> Answered<()> {
        let call = Call {
            method: Method::PUT,
            path: format!("/api/v2/vault/next/blobs/{}?moveId={}", path_part(id)?, urlencoding::encode(move_id)),
            headers: Vec::new(),
            answer: self.limits.answer(sealed.len()),
            body: Some((sealed, "application/octet-stream")),
            most: MAX_SMALL_REPLY,
        };
        self.ask(call, &[200, 201]).map(|_| ())
    }

    /// Have the server switch to the new copy.
    pub fn commit_move(&self, commit: &MoveCommit<'_>) -> Answered<Committed> {
        let reply = self.send(self.body_call(Method::POST, "/api/v2/vault/next/commit", commit, MAX_SMALL_REPLY.max(MB))?)?;
        if reply.status == 200 {
            return read(reply, read_committed).map(|(generation, at)| Committed::Done(generation, at));
        }
        match refusal(&reply) {
            SealedSyncError::CopyIncomplete => {
                // One that says nothing of what is absent is about the counts
                let has_names = reply.body.as_deref().and_then(parse).and_then(object).is_some_and(|body| body.contains_key("absent"));
                if !has_names {
                    return Err(SealedSyncError::CopyIncomplete);
                }
                read(reply, read_absent).map(Committed::Lacks)
            }
            SealedSyncError::Revoked | SealedSyncError::Unexpected { status: 404 } => Err(self.old_server_or_refusal()),
            error => Err(error),
        }
    }

    /// End a move and delete its copy.
    pub fn end_move(&self, move_id: &str) -> Answered<()> {
        let path = format!("/api/v2/vault/next?moveId={}", urlencoding::encode(move_id));
        self.ask(Call { method: Method::DELETE, ..self.get(path, MAX_SMALL_REPLY) }, &[204]).map(|_| ())
    }

    // ------------------------------------------------------------ An account from before sealed sync

    fn of_old_format(call: Call) -> Call {
        Call { headers: vec![(FORMAT, HeaderValue::from_static("2"))], ..call }
    }

    /// The account's key as version 1 has it, or None if it has none.
    pub fn old_wrapped_key(&self) -> Answered<Option<OldWrappedKey>> {
        let call = Call { answer: self.limits.small_answer, ..self.get("/api/v1/auth/wrapped-key".to_string(), MAX_SMALL_REPLY) };
        let reply = self.ask(Self::of_old_format(call), &[200, 404])?;
        if reply.status == 404 {
            return Ok(None);
        }
        read(reply, read_old_key).map(Some)
    }

    /// A page of what changed after a cursor, which is empty for everything. `known_files` needn't come
    /// along. Too large a reply says that there are too many others: ask for fewer changes.
    pub fn old_page(&self, cursor: &str, limit: usize, known_files: &[String]) -> Answered<OldPage> {
        let request = OldPullRequest { cursor, limit, known_attachment_ids: known_files, known_note_ids: [] };
        let most = if limit == 1 { MAX_OLD_REPLY } else { MAX_ITEMS_REPLY };
        let call = self.body_call(Method::POST, "/api/v1/sync/pull", &request, most)?;
        read(self.ask(Self::of_old_format(call), &[200])?, |page| read_old_page(page, cursor))
    }

    /// A file as version 1 stored it, encrypted, or None if the server has none.
    pub fn old_file(&self, id: &str) -> Answered<Option<Vec<u8>>> {
        let call = self.get(format!("/api/v1/sync/attachments/{}", path_part(id)?), MAX_FILE);
        let reply = self.ask(Self::of_old_format(call), &[200, 404])?;
        if reply.status == 404 {
            return Ok(None);
        }
        read(reply, read_old_file).map(Some)
    }
}

/// So that whoever reads a list needn't know where its names come from
impl From<&SealedItem> for ItemRef {
    fn from(item: &SealedItem) -> Self {
        Self { kind: item.kind.clone(), id: item.id.clone() }
    }
}
