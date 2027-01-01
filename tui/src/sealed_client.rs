//! The routes of version 2 of the sync protocol that syncing needs (docs/sync-protocol.md):
//! the vault and its key, push, pull, one item, and files.
//!
//! Every reply is read up to a limit and checked before any of it is given on
//! (`sealed_replies`). Whether an item is genuine shows only when it is opened
//! (`sealed_items`). Nothing is tried again here, except that a push that is too large or has
//! a bad item in it is cut into smaller ones: the rest is for the sync to decide.
//!
//! An error says what happened and nothing of what was sent or came back.

mod moving;

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::blocking::{Client, Request, Response};
use reqwest::header::{HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE, IF_MATCH, RETRY_AFTER};
use reqwest::Method;
use serde::Serialize;
use serde_json::value::RawValue;

use crate::sealed_items::{is_item_id, OutgoingItem, SealedItem};
use crate::sealed_replies::{
    is_kind, object, parse, read_item, read_key_reply, read_page, read_push_reply, read_vault, text, PushOutcome, RefusedAs, SealedPage, Vault,
    MIN_SEALED_BYTES,
};

pub use moving::{Committed, MoveCommit, MoveStart};

// ---------------------------------------------------------------- Limits

const KB: usize = 1024;
const MB: usize = 1024 * KB;

/// The server's own: more are refused with a 413
const MAX_PUSH_ITEMS: usize = 1000;
/// The most that a server gives in one page
pub const MAX_PAGE_ITEMS: usize = 500;
/// What a push starts at, by `counted_size`. An account's upload limit is 5 MB unless its
/// administrator has changed it, and no reply says what it is
const FIRST_PUSH_BYTES: usize = 4 * MB;
/// Refusals don't lower the limit any further, or there could be a request for each item
const LEAST_PUSH_BYTES: usize = 64 * KB;

/// A vault, the status and a refusal are a wrapped key and a few short fields.
const MAX_SMALL_REPLY: usize = 64 * KB;
/// A page holds 16 MiB, which takes a third more as JSON, or one item that is larger by itself.
/// A push's first rejection has two items at once, whatever their size: 30 MiB as JSON with the
/// 11 MiB that a server allows an item by default. This has room for one that allows twice that.
const MAX_ITEMS_REPLY: usize = 64 * MB;
/// What a server takes for one request by default, and so for one file
const MAX_FILE: usize = 100 * MB;

/// How long a request may take. A total alone would either cut off a slow line or let a dead
/// one hold a sync, so each part has its own.
#[derive(Clone, Copy)]
struct TimeLimits {
    /// To the start of an answer that needs little work
    small_answer: Duration,
    /// To the start of any other, besides the time to send the request
    bulk_answer: Duration,
    /// For sending, at the slowest that a line may be
    per_mebibyte: Duration,
    /// To the start of any answer. The server gives up on a request after 15 minutes, and its
    /// answer to that says more than a cut does
    longest_answer: Duration,
    /// While an answer comes in: a line without a byte for this long is dead
    idle: Duration,
    /// For all of an answer, so that a server can't hold a sync by a byte a minute. Enough for
    /// 56 MiB on the slowest line
    whole_reply: Duration,
}

const TIME_LIMITS: TimeLimits = TimeLimits {
    small_answer: Duration::from_secs(30),
    bulk_answer: Duration::from_secs(2 * 60),
    per_mebibyte: Duration::from_secs(64), // 16 KiB a second
    longest_answer: Duration::from_secs(16 * 60),
    idle: Duration::from_secs(60),
    whole_reply: Duration::from_secs(60 * 60),
};

impl TimeLimits {
    /// To the start of an answer to a request of this size
    fn answer(&self, sent: usize) -> Duration {
        (self.bulk_answer + self.per_mebibyte.mul_f64(sent as f64 / MB as f64)).min(self.longest_answer)
    }
}

/// Up to here a request goes by the client with the shorter limit. Few pushes are larger, and no
/// other request but a file
const SMALL_REQUEST: usize = 64 * KB;

/// How often a request that is waited for looks whether it was cancelled
const TICK: Duration = Duration::from_millis(50);

const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(60);
/// The server isn't trusted, so it can't put a sync off for longer
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

// ---------------------------------------------------------------- Errors

/// Why there is no answer. The first are the server's own codes; the rest is told from its
/// status, or from there being none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SealedSyncError {
    #[error("the account has another copy or key by now")]
    VaultChanged,
    #[error("the account's key was written meanwhile")]
    KeyChanged,
    #[error("another device is moving the account")]
    MoveInProgress,
    #[error("this device doesn't hold the move any more")]
    MoveLost,
    #[error("the account's copy changed during the move")]
    CopyChanged,
    #[error("the new copy isn't complete")]
    CopyIncomplete,
    #[error("the account needs a newer version of the protocol")]
    UpdateRequired,
    /// Nothing of the request was stored. Deletions still go, in a push of their own
    #[error("the account's storage is full")]
    StorageQuotaExceeded,
    #[error("the server lets no account move yet")]
    SealedSyncOff,

    /// It takes the key, but has no version 2
    #[error("the server is from before version 2")]
    OldServer,
    /// It doesn't take the key, on the routes of version 1 either
    #[error("the server doesn't know this device")]
    Revoked,
    #[error("the account is closed or not approved")]
    Disabled,
    #[error("the server found the request too large")]
    TooLarge,
    #[error("the server found the request bad")]
    BadRequest,
    #[error("the server is busy")]
    Busy { retry_after: Duration },
    #[error("the server had a fault ({status})")]
    ServerError { status: u16 },
    /// The server gave up, which may say how long to wait, or this client did
    #[error("the request took too long")]
    TimedOut { retry_after: Option<Duration> },
    #[error("there is no connection to the server")]
    Offline,
    /// The connection ended before the whole reply had come. A file far over the account's limit
    /// can end this way too: the server answers and closes while it is still being sent
    #[error("the connection was lost")]
    ConnectionLost,
    #[error("the server's reply can't be read")]
    UnreadableReply,
    /// More than this client holds in memory
    #[error("the server's reply is too large")]
    ReplyTooLarge,
    /// To another address, which isn't followed (`http::sealed_client`): the one in the settings
    /// has to be changed
    #[error("the server is at another address")]
    Redirected,
    /// An answer that the protocol doesn't have
    #[error("the server gave an unexpected answer ({status})")]
    Unexpected { status: u16 },

    /// Nothing was sent: the address or the key can't be used, or no address can hold the id
    #[error("the request can't be made")]
    CannotAsk,
    /// The vault was locked, or the sync ended
    #[error("the request was cancelled")]
    Cancelled,
}

impl SealedSyncError {
    /// Whether the server may have done what was asked all the same. Every request here can be
    /// sent again safely.
    pub fn may_have_taken_effect(self) -> bool {
        matches!(
            self,
            Self::TimedOut { .. } | Self::ServerError { .. } | Self::ConnectionLost | Self::UnreadableReply
                | Self::ReplyTooLarge | Self::Cancelled
        )
    }

    fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "vault_changed" => Self::VaultChanged,
            "key_changed" => Self::KeyChanged,
            "move_in_progress" => Self::MoveInProgress,
            "move_lost" => Self::MoveLost,
            "copy_changed" => Self::CopyChanged,
            "copy_incomplete" => Self::CopyIncomplete,
            "update_required" => Self::UpdateRequired,
            "storage_quota_exceeded" => Self::StorageQuotaExceeded,
            "sealed_sync_off" => Self::SealedSyncOff,
            _ => return None,
        })
    }
}

type Answered<T> = Result<T, SealedSyncError>;

// ---------------------------------------------------------------- One request

struct Reply {
    status: u16,
    retry_after: Option<Duration>,
    /// None if there was more than there may be
    body: Option<Vec<u8>>,
}

/// What a refusal means: by its code if this client knows it, or else by its status.
fn refusal(reply: &Reply) -> SealedSyncError {
    let code = reply.body.as_deref().and_then(parse)
        .and_then(|body| SealedSyncError::from_code(&text(object(body)?.get("code")?)?));
    code.unwrap_or(match reply.status {
        301 | 302 | 303 | 307 | 308 => SealedSyncError::Redirected,
        400 => SealedSyncError::BadRequest,
        401 => SealedSyncError::Revoked,
        403 => SealedSyncError::Disabled,
        408 => SealedSyncError::TimedOut { retry_after: reply.retry_after },
        413 => SealedSyncError::TooLarge,
        426 => SealedSyncError::UpdateRequired,
        429 | 503 => SealedSyncError::Busy { retry_after: reply.retry_after.unwrap_or(DEFAULT_RETRY_AFTER) },
        507 => SealedSyncError::StorageQuotaExceeded,
        status @ 500..=599 => SealedSyncError::ServerError { status },
        status => SealedSyncError::Unexpected { status },
    })
}

/// How far a request has got
enum Step {
    /// The answer has begun, and says it's this long, or nothing about that
    Answering(usize),
    More(Vec<u8>),
    Done(Answered<Head>),
}

/// A reply but for its body, which went ahead of it
struct Head {
    status: u16,
    retry_after: Option<Duration>,
    /// Whether that was all of it, rather than more than there may be
    is_whole: bool,
}

/// Until when to wait for the next step
struct Wait {
    limits: TimeLimits,
    until: Instant,
    reply_until: Option<Instant>,
}

impl Wait {
    fn new(limits: TimeLimits, answer: Duration, now: Instant) -> Self {
        Self { limits, until: now + answer, reply_until: None }
    }

    fn more_came(&mut self, now: Instant) {
        let reply_until = *self.reply_until.get_or_insert(now + self.limits.whole_reply);
        self.until = (now + self.limits.idle).min(reply_until);
    }
}

/// Why no reply came, or only a part. The error itself isn't told, as it has the address in it.
fn failure(error: Option<&reqwest::Error>) -> SealedSyncError {
    match error {
        Some(error) if error.is_connect() => SealedSyncError::Offline,
        Some(error) if error.is_timeout() => SealedSyncError::TimedOut { retry_after: None },
        _ => SealedSyncError::ConnectionLost,
    }
}

/// Send a request and pass on its reply, piece by piece. This is a thread of its own, because
/// nothing can end a blocking read from outside. Whoever waits for it can go, and what came in
/// is let go with them, as the thread keeps no more than one piece.
///
/// It notices with the next piece that nobody is waiting. If there is none, it ends when the
/// client's time is up (`SealedClient::client_for`). A request that is being sent goes on until
/// all of it has gone or that time is up, whether or not anyone waits. All it has is what is
/// sent, which is sealed, and the API key.
fn run(client: &Client, request: Request, most: usize, steps: &Sender<Step>, is_cancelled: &AtomicBool) -> Answered<Head> {
    // It may have been a while since the caller looked
    if is_cancelled.load(Ordering::SeqCst) {
        return Err(SealedSyncError::Cancelled);
    }
    let mut response: Response = client.execute(request).map_err(|error| failure(Some(&error)))?;

    let status = response.status().as_u16();
    let most = if matches!(status, 200 | 201) { most } else { MAX_SMALL_REPLY };
    let retry_after = response.headers().get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .map(|seconds| Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
    let head = |is_whole| Ok(Head { status, retry_after, is_whole });

    // A server need not say how long its reply is, or tell the truth about it
    let length = response.content_length().unwrap_or(0);
    if length > most as u64 {
        return head(false);
    }
    // Whoever is gone takes no more steps
    let pass_on = |step| steps.send(step).map_err(|_| SealedSyncError::Cancelled);
    pass_on(Step::Answering(length as usize))?;
    let mut chunk = vec![0; 64 * KB];
    let mut size = 0;
    loop {
        let read = match response.read(&mut chunk) {
            Ok(0) => return head(true),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(failure(error.get_ref().and_then(|error| error.downcast_ref()))),
        };
        size += read;
        if size > most {
            return head(false);
        }
        pass_on(Step::More(chunk[..read].to_vec()))?;
    }
}

// ---------------------------------------------------------------- The client

/// What every request but the first names, so that the server can refuse one that is out of date
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultRef {
    pub generation: u64,
    pub key_id: String,
}

struct Call {
    method: Method,
    path: String,
    /// Besides the API key and the content type
    headers: Vec<(HeaderName, HeaderValue)>,
    /// With its content type
    body: Option<(Vec<u8>, &'static str)>,
    most: usize,
    answer: Duration,
}

/// Which wrapped key a new one may take the place of
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCondition<'a> {
    /// None: it's an empty account's first
    First,
    /// Only the one that was written at this time
    Unchanged(&'a str),
    /// Whichever is there, of the same key
    Replace,
}

/// Whether a file was new to the server
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobPut {
    Stored,
    /// It had one under this id, and kept that
    Held,
}

pub struct SealedClient {
    client: Client,
    /// For requests that take long to send
    patient_client: Client,
    endpoint: String,
    authorization: HeaderValue,
    /// Set by whoever locks the vault or ends the sync. It ends every request here
    is_cancelled: Arc<AtomicBool>,
    limits: TimeLimits,
}

impl SealedClient {
    pub fn new(endpoint: &str, api_key: &str, is_cancelled: Arc<AtomicBool>) -> Answered<Self> {
        Self::with_limits(endpoint, api_key, is_cancelled, TIME_LIMITS)
    }

    fn with_limits(endpoint: &str, api_key: &str, is_cancelled: Arc<AtomicBool>, limits: TimeLimits) -> Answered<Self> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}")).map_err(|_| SealedSyncError::CannotAsk)?;
        authorization.set_sensitive(true); // so that nothing below logs it
        let client = |timeout| crate::http::sealed_client(endpoint, timeout).map_err(|_| SealedSyncError::CannotAsk);
        Ok(Self {
            client: client(limits.answer(SMALL_REQUEST))?,
            patient_client: client(limits.longest_answer)?,
            endpoint: endpoint.trim_end_matches('/').to_string(),
            authorization,
            is_cancelled,
            limits,
        })
    }

    /// The client whose own time limit is enough for a request. That limit is what ends a
    /// request that was given up on while its server is silent. reqwest has one for both the
    /// start of an answer and each part of it, so the one for large requests is long for both.
    fn client_for(&self, sent: usize) -> &Client {
        if sent <= SMALL_REQUEST { &self.client } else { &self.patient_client }
    }

    /// One request and its whole reply, within its time and only until it's cancelled.
    fn send(&self, call: Call) -> Answered<Reply> {
        let client = self.client_for(call.body.as_ref().map_or(0, |(body, _)| body.len())).clone();
        let mut request = self.client.request(call.method, format!("{}{}", self.endpoint, call.path))
            .header(AUTHORIZATION, self.authorization.clone());
        for (name, value) in call.headers {
            request = request.header(name, value);
        }
        if let Some((body, content_type)) = call.body {
            // Whole, not from a reader: with that, an answer that comes before all is sent is lost
            request = request.header(CONTENT_TYPE, content_type).body(body);
        }
        let request = request.build().map_err(|_| SealedSyncError::CannotAsk)?;
        if self.is_cancelled.load(Ordering::SeqCst) {
            return Err(SealedSyncError::Cancelled);
        }

        let (steps, progress) = channel();
        let (is_cancelled, most) = (self.is_cancelled.clone(), call.most);
        std::thread::Builder::new()
            .name("sealed-sync".to_string())
            .spawn(move || {
                let done = run(&client, request, most, &steps, &is_cancelled);
                let _ = steps.send(Step::Done(done));
            })
            .map_err(|_| SealedSyncError::CannotAsk)?;

        self.wait_for(&progress, call.answer)
    }

    fn wait_for(&self, progress: &Receiver<Step>, answer: Duration) -> Answered<Reply> {
        let mut wait = Wait::new(self.limits, answer, Instant::now());
        let mut body = Vec::new();
        loop {
            if self.is_cancelled.load(Ordering::SeqCst) {
                return Err(SealedSyncError::Cancelled);
            }
            let left = wait.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(SealedSyncError::TimedOut { retry_after: None });
            }
            match progress.recv_timeout(left.min(TICK)) {
                Ok(Step::Answering(length)) => {
                    wait.more_came(Instant::now());
                    body.reserve_exact(length);
                }
                Ok(Step::More(more)) => {
                    wait.more_came(Instant::now());
                    body.extend_from_slice(&more);
                }
                Ok(Step::Done(head)) => {
                    let Head { status, retry_after, is_whole } = head?;
                    return Ok(Reply { status, retry_after, body: is_whole.then_some(body) });
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(SealedSyncError::ConnectionLost),
            }
        }
    }

    /// Whether a key that version 2 didn't take is still good. A server from before version 2
    /// answers 401 there whatever the key is.
    fn old_server_or_refusal(&self) -> SealedSyncError {
        let status = self.send(Call {
            method: Method::GET,
            path: "/api/v1/sync/status".to_string(),
            headers: Vec::new(),
            body: None,
            most: MAX_SMALL_REPLY,
            answer: self.limits.small_answer,
        });
        let reply = match status {
            Ok(reply) => reply,
            Err(error) => return error,
        };
        if reply.status == 200 {
            // All that is needed to tell the server's reply from a proxy's page
            return match read(reply, |status| text(object(status)?.get("clientId")?)) {
                Ok(_) => SealedSyncError::OldServer,
                Err(error) => error,
            };
        }
        match refusal(&reply) {
            // Those would be taken for the answer to what was asked first
            SealedSyncError::BadRequest | SealedSyncError::TooLarge => SealedSyncError::Unexpected { status: reply.status },
            refused => refused,
        }
    }

    /// A reply with one of the statuses that the route has for success, and 404 where that is an
    /// answer.
    fn ask(&self, call: Call, expected: &[u16]) -> Answered<Reply> {
        let reply = self.send(call)?;
        if expected.contains(&reply.status) {
            return Ok(reply);
        }
        Err(match reply.status {
            // A proxy may say 404 of what the server behind it says 401 of
            401 | 404 => self.old_server_or_refusal(),
            _ => refusal(&reply),
        })
    }

    fn get(&self, path: String, most: usize) -> Call {
        Call { method: Method::GET, path, headers: Vec::new(), body: None, most, answer: self.limits.answer(0) }
    }

    fn post<T: Serialize>(&self, path: &str, body: &T) -> Answered<Reply> {
        let body = serde_json::to_vec(body).map_err(|_| SealedSyncError::CannotAsk)?;
        let answer = self.limits.answer(body.len());
        let path = path.to_string();
        let body = Some((body, "application/json"));
        self.ask(Call { method: Method::POST, path, headers: Vec::new(), body, most: MAX_ITEMS_REPLY, answer }, &[200])
    }

    // ------------------------------------------------------------ The vault

    /// Where the account stands.
    pub fn vault(&self) -> Answered<Vault> {
        let call = Call { answer: self.limits.small_answer, ..self.get("/api/v2/vault".to_string(), MAX_SMALL_REPLY) };
        read(self.ask(call, &[200])?, read_vault)
    }

    /// Have the server hold this wrapped key for the vault, if the condition allows it. Gives the
    /// time that it goes by from then on.
    pub fn put_key(&self, vault: &VaultRef, wrapped_key: &str, condition: KeyCondition<'_>) -> Answered<String> {
        let (mut headers, mut replace) = (Vec::new(), None);
        match condition {
            KeyCondition::First => replace = Some(false),
            KeyCondition::Replace => replace = Some(true),
            KeyCondition::Unchanged(at) => {
                headers.push((IF_MATCH, HeaderValue::from_bytes(at.as_bytes()).map_err(|_| SealedSyncError::CannotAsk)?));
            }
        }
        let request = KeyRequest { generation: vault.generation, key_id: &vault.key_id, wrapped_key, replace };
        let body = serde_json::to_vec(&request).map_err(|_| SealedSyncError::CannotAsk)?;
        let call = Call {
            method: Method::PUT,
            path: "/api/v2/vault/key".to_string(),
            headers,
            answer: self.limits.answer(body.len()),
            body: Some((body, "application/json")),
            most: MAX_SMALL_REPLY,
        };
        read(self.ask(call, &[200])?, |reply| read_key_reply(reply, vault.generation))
    }

    // ------------------------------------------------------------ Items

    /// Push any number of items, in as many requests as that takes. Each step of the iterator
    /// makes one and gives what it did, so that it can be recorded before the next one fails.
    /// Whoever stops asking for more stops the pushing.
    ///
    /// `items` is read a little ahead of what the next request needs, so that it can keep a note
    /// and its versions together. That an item was taken from it doesn't mean that it was sent:
    /// after an error, what was read ahead gets no outcome, and neither does what was in the
    /// request that failed. Only an outcome says what became of an item.
    ///
    /// Give a note before its versions:
    /// those that follow it go in the same request where they fit, and the server skips one of a
    /// note that it doesn't have yet.
    ///
    /// Requests that the server finds too large or bad are cut smaller, down to the item it is
    /// about. Any other failure is given once and ends it, one of this device's own too, as it says
    /// nothing of an item. What came before it is done, and the request that failed may be too.
    pub fn push_items<I: Iterator<Item = OutgoingItem>>(&self, vault: &VaultRef, items: I) -> PushItems<'_, I> {
        PushItems {
            client: self,
            vault: vault.clone(),
            items: Groups { items, ahead: None },
            waiting: None,
            halves: Vec::new(),
            limit: FIRST_PUSH_BYTES,
            too_large: None,
            is_over: false,
        }
    }

    fn push_once(&self, vault: &VaultRef, items: Vec<OutgoingItem>) -> Result<PushOutcome, (SealedSyncError, Vec<OutgoingItem>)> {
        let request = PushRequest {
            generation: vault.generation,
            key_id: &vault.key_id,
            items: items.iter().map(|outgoing| WireItem::new(&outgoing.item)).collect(),
        };
        match self.post("/api/v2/sync/push", &request) {
            Ok(reply) => {
                drop(request);
                read(reply, |reply| read_push_reply(reply, items)).map_err(|error| (error, Vec::new()))
            }
            Err(error) => {
                drop(request);
                Err((error, items))
            }
        }
    }

    /// One page of what changed after a cursor, which is empty for everything.
    pub fn pull(&self, vault: &VaultRef, cursor: &str, limit: usize) -> Answered<SealedPage> {
        let limit = limit.clamp(1, MAX_PAGE_ITEMS);
        let request = PullRequest { generation: vault.generation, key_id: &vault.key_id, cursor, limit };
        read(self.post("/api/v2/sync/pull", &request)?, |page| read_page(page, cursor, limit))
    }

    /// The server's copy of an item, or None if it has none.
    pub fn item(&self, vault: &VaultRef, kind: &str, id: &str) -> Answered<Option<SealedItem>> {
        if !is_kind(kind) {
            return Err(SealedSyncError::CannotAsk);
        }
        let reply = self.ask(self.get(path_of(&format!("items/{kind}"), id, vault)?, MAX_ITEMS_REPLY), &[200, 404])?;
        if reply.status == 404 {
            return Ok(None);
        }
        read(reply, |item| read_item(item).filter(|item| (item.kind.as_str(), item.id.as_str()) == (kind, id))).map(Some)
    }

    // ------------------------------------------------------------ Files

    /// Send a file as `SealedItems::seal_file` gives it. Once this returns, the server has one
    /// under its id.
    pub fn put_blob(&self, vault: &VaultRef, id: &str, sealed: Vec<u8>) -> Answered<BlobPut> {
        let call = Call {
            method: Method::PUT,
            path: path_of("blobs", id, vault)?,
            headers: Vec::new(),
            answer: self.limits.answer(sealed.len()),
            body: Some((sealed, "application/octet-stream")),
            most: MAX_SMALL_REPLY,
        };
        let reply = self.ask(call, &[200, 201])?;
        Ok(if reply.status == 201 { BlobPut::Stored } else { BlobPut::Held })
    }

    /// A file for `SealedItems::open_file`, or None if the server has none, perhaps yet: another
    /// device may still be sending it.
    pub fn blob(&self, vault: &VaultRef, id: &str) -> Answered<Option<Vec<u8>>> {
        let reply = self.ask(self.get(path_of("blobs", id, vault)?, MAX_FILE), &[200, 404])?;
        if reply.status == 404 {
            return Ok(None);
        }
        let sealed = reply.body.ok_or(SealedSyncError::ReplyTooLarge)?;
        if sealed.len() < MIN_SEALED_BYTES {
            return Err(SealedSyncError::UnreadableReply);
        }
        Ok(Some(sealed))
    }
}

/// A reply that was cut off isn't one that makes no sense: raising a limit would help.
fn read<T>(reply: Reply, read: impl FnOnce(&RawValue) -> Option<T>) -> Answered<T> {
    let body = reply.body.ok_or(SealedSyncError::ReplyTooLarge)?;
    parse(&body).and_then(read).ok_or(SealedSyncError::UnreadableReply)
}

/// Every part of an id is escaped, `/` and `%` too. An address drops `.` and `..` even then, so
/// those can't be asked for.
fn path_part(id: &str) -> Answered<Cow<'_, str>> {
    if !is_item_id(id) || id == "." || id == ".." {
        return Err(SealedSyncError::CannotAsk);
    }
    Ok(urlencoding::encode(id))
}

fn path_of(route: &str, id: &str, vault: &VaultRef) -> Answered<String> {
    Ok(format!("/api/v2/{route}/{}?generation={}&keyId={}", path_part(id)?, vault.generation, urlencoding::encode(&vault.key_id)))
}

// ---------------------------------------------------------------- What is sent

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyRequest<'a> {
    generation: u64,
    key_id: &'a str,
    wrapped_key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    replace: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PushRequest<'a> {
    generation: u64,
    key_id: &'a str,
    items: Vec<WireItem<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest<'a> {
    generation: u64,
    key_id: &'a str,
    cursor: &'a str,
    limit: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireItem<'a> {
    kind: &'a str,
    id: &'a str,
    /// Null, not left out
    note_id: Option<&'a str>,
    rev: &'a str,
    ancestors: &'a [String],
    blobs: &'a [String],
    gone: bool,
    data: String,
}

impl<'a> WireItem<'a> {
    fn new(item: &'a SealedItem) -> Self {
        Self {
            kind: &item.kind,
            id: &item.id,
            note_id: item.note_id.as_deref(),
            rev: &item.rev,
            ancestors: &item.ancestors,
            blobs: &item.blobs,
            gone: item.gone,
            data: STANDARD.encode(&item.data),
        }
    }
}

// ---------------------------------------------------------------- Cutting a push

/// How large an item is for the server's limits (`counted_size` in server/src/db/items.rs)
pub fn counted_size(item: &SealedItem) -> usize {
    const USER_ID: usize = 36;
    let ancestors = if item.ancestors.is_empty() { 2 } else { 25 * item.ancestors.len() + 1 }; // as JSON
    let links: usize = if item.gone {
        0
    } else {
        let owner = USER_ID + item.kind.len() + item.id.len();
        item.blobs.iter().collect::<HashSet<_>>().into_iter().map(|blob| 2 * (owner + blob.len())).sum()
    };
    item.data.len() + ancestors + links
}

/// Items that go in one request
#[derive(Default)]
struct Part {
    items: Vec<OutgoingItem>,
    size: usize,
    names: HashSet<(String, String)>,
}

impl Part {
    fn of(outgoing: OutgoingItem) -> Self {
        Self {
            size: counted_size(&outgoing.item),
            names: [(outgoing.item.kind.clone(), outgoing.item.id.clone())].into(),
            items: vec![outgoing],
        }
    }

    /// A request can't name an item twice.
    fn has_room_for(&self, other: &Part, limit: usize) -> bool {
        self.items.len() + other.items.len() <= MAX_PUSH_ITEMS
            && self.size + other.size <= limit
            && self.names.is_disjoint(&other.names)
    }

    fn add(&mut self, other: Part) {
        self.items.extend(other.items);
        self.size += other.size;
        self.names.extend(other.names);
    }
}

/// The items to push, each with what follows it and belongs with it
struct Groups<I> {
    items: I,
    /// Read, but not given on yet
    ahead: Option<Part>,
}

impl<I: Iterator<Item = OutgoingItem>> Groups<I> {
    fn next_item(&mut self) -> Option<Part> {
        self.ahead.take().or_else(|| self.items.next().map(Part::of))
    }

    /// The next item, and the versions of the same note that follow it, as far as one request
    /// can hold them.
    fn next(&mut self, limit: usize) -> Option<Part> {
        let mut group = self.next_item()?;
        let first = &group.items[0].item;
        let note_id = first.note_id.clone().or_else(|| (first.kind == "note").then(|| first.id.clone()));
        while let Some(next) = self.next_item() {
            let item = &next.items[0].item;
            let is_its = note_id.is_some() && item.kind == "version" && item.note_id == note_id;
            if !is_its || !group.has_room_for(&next, limit) {
                self.ahead = Some(next);
                break;
            }
            group.add(next);
        }
        Some(group)
    }
}

/// What `SealedClient::push_items` gives: one request, and what it did, for each step
pub struct PushItems<'a, I> {
    client: &'a SealedClient,
    vault: VaultRef,
    items: Groups<I>,
    /// A group that didn't fit in the last request, and is left whole for the next
    waiting: Option<Part>,
    /// Of requests that were refused, the next one last
    halves: Vec<Vec<OutgoingItem>>,
    limit: usize,
    /// The size of the smallest request of several items that was too large, until all that was
    /// in it has gone
    too_large: Option<usize>,
    is_over: bool,
}

impl<I: Iterator<Item = OutgoingItem>> PushItems<'_, I> {
    fn next_part(&mut self) -> Option<Vec<OutgoingItem>> {
        if let Some(half) = self.halves.pop() {
            return Some(half);
        }
        if let Some(size) = self.too_large.take() {
            // No single item was to blame, so the server takes less than it was sent
            self.limit = self.limit.min(size / 2).max(LEAST_PUSH_BYTES);
        }
        let mut part = self.waiting.take().or_else(|| self.items.next(self.limit))?;
        while let Some(group) = self.items.next(self.limit) {
            if !part.has_room_for(&group, self.limit) {
                self.waiting = Some(group);
                break;
            }
            part.add(group);
        }
        Some(part.items)
    }

    /// Cut a refused request in two, or say that it's this one item that the server refuses.
    fn cut(&mut self, mut items: Vec<OutgoingItem>, refused: RefusedAs) -> Option<PushOutcome> {
        if items.len() == 1 {
            if refused == RefusedAs::TooLarge {
                self.too_large = None;
            }
            let refused = items.into_iter().map(|item| (item, refused)).collect();
            return Some(PushOutcome { refused, ..Default::default() });
        }
        let middle = match refused {
            RefusedAs::BadRequest => items.len() / 2,
            RefusedAs::TooLarge => {
                let sizes: Vec<usize> = items.iter().map(|outgoing| counted_size(&outgoing.item)).collect();
                let whole: usize = sizes.iter().sum();
                self.too_large = Some(whole);
                let mut before = 0;
                let reaches_half = sizes.iter().position(|size| {
                    before += size;
                    before >= whole / 2
                });
                reaches_half.map_or(1, |last| last + 1).min(items.len() - 1)
            }
        };
        let rest = items.split_off(middle);
        self.halves.push(rest);
        self.halves.push(items);
        None
    }
}

impl<I: Iterator<Item = OutgoingItem>> Iterator for PushItems<'_, I> {
    type Item = Answered<PushOutcome>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.is_over {
            let Some(items) = self.next_part() else {
                self.is_over = true;
                break;
            };
            let refused = match self.client.push_once(&self.vault, items) {
                Ok(outcome) => return Some(Ok(outcome)),
                Err((SealedSyncError::TooLarge, items)) => self.cut(items, RefusedAs::TooLarge),
                Err((SealedSyncError::BadRequest, items)) => self.cut(items, RefusedAs::BadRequest),
                Err((error, _)) => {
                    self.is_over = true;
                    return Some(Err(error));
                }
            };
            if let Some(outcome) = refused {
                return Some(Ok(outcome));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::sealed::{ItemName, SyncKeys};
    use crate::sealed_items::SealedItems;
    use crate::sealed_replies::ServersCopy;
    use crate::test_support::{api_key, local_server, read_request, Request};
    use serde_json::{json, Value};
    use std::collections::BTreeSet;
    use std::io::Write;
    use std::net::TcpStream;

    const KEY_ID: &str = "RWexNqVI_FLKfqPW3pXGwg";
    const REV: &str = "Dian730uAlXHiPm3N41_0w";
    const OTHER_REV: &str = "hF0dsWjU67giwf5BqLnexQ";
    const FILE: &str = "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d";
    const STATUS: &str = "/api/v1/sync/status";

    // ------------------------------------------------------------ A scripted server

    struct Server {
        endpoint: String,
        requests: Receiver<Request>,
        is_cancelled: Arc<AtomicBool>,
    }

    impl Server {
        /// `answer` writes to the connection, which is closed after it.
        fn raw(mut answer: impl FnMut(&Request, &mut TcpStream) + Send + 'static) -> Self {
            let (listener, endpoint) = local_server();
            let (seen, requests) = channel();
            std::thread::spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    let Some(request) = read_request(&mut stream) else { continue };
                    // First, or whoever has the answer could look before it's noted
                    let _ = seen.send(request.clone());
                    answer(&request, &mut stream);
                }
            });
            Self { endpoint, requests, is_cancelled: Arc::default() }
        }

        fn new(mut answer: impl FnMut(&Request) -> Vec<u8> + Send + 'static) -> Self {
            Self::raw(move |request, stream| {
                let _ = stream.write_all(&answer(request));
            })
        }

        /// The same answer to everything
        fn always(answer: Vec<u8>) -> Self {
            Self::new(move |_| answer.clone())
        }

        fn client(&self) -> SealedClient {
            self.client_with(TIME_LIMITS)
        }

        fn client_with(&self, limits: TimeLimits) -> SealedClient {
            SealedClient::with_limits(&self.endpoint, api_key(), self.is_cancelled.clone(), limits).unwrap()
        }

        /// What came in so far
        fn seen(&self, count: usize) -> Vec<Request> {
            let seen: Vec<Request> = (0..count).map(|_| self.requests.recv().unwrap()).collect();
            assert!(self.requests.try_recv().is_err(), "more than {count} requests");
            seen
        }
    }

    fn answer(status: u16, headers: &str, body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len());
        [head.as_bytes(), body].concat()
    }

    fn ok(body: Value) -> Vec<u8> {
        answer(200, "", body.to_string())
    }

    fn refused(status: u16, code: &str) -> Vec<u8> {
        answer(status, "", json!({ "error": "Some text", "code": code }).to_string())
    }

    fn vault() -> VaultRef {
        VaultRef { generation: 3, key_id: KEY_ID.to_string() }
    }

    fn empty_vault() -> Value {
        json!({ "state": "empty", "generation": 0, "keyId": null, "wrappedKey": null, "keyUpdatedAt": null, "move": null, "sealedSync": true })
    }

    fn empty_page() -> Value {
        json!({ "items": [], "nextCursor": "v2.3.9", "hasMore": false, "remaining": 0, "inboxCount": 0 })
    }

    fn quick() -> TimeLimits {
        let quick = Duration::from_millis(50);
        TimeLimits { small_answer: quick, bulk_answer: quick, per_mebibyte: quick, idle: quick, ..TIME_LIMITS }
    }

    // ------------------------------------------------------------ Items

    /// The items of docs/sealed-item-fixture.json, which were sealed with fixed nonces
    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../docs/sealed-item-fixture.json")).unwrap()
    }

    fn fixture_item(index: usize) -> OutgoingItem {
        let entry = fixture()["items"][index].clone();
        let field = |name: &str| entry[name].as_str().unwrap().to_string();
        let id = field("id");
        OutgoingItem {
            token: field("token"),
            item: SealedItem {
                note_id: id.split_once(':').map(|(note_id, _)| note_id.to_string()),
                kind: field("kind"), rev: field("rev"), id, ancestors: vec![], blobs: vec![], gone: false,
                data: STANDARD.decode(field("sealed")).unwrap(),
            },
        }
    }

    fn of_size(kind: &str, id: &str, note_id: Option<&str>, counted: usize) -> OutgoingItem {
        OutgoingItem {
            token: format!("token of {id}"),
            item: SealedItem {
                kind: kind.to_string(), id: id.to_string(), note_id: note_id.map(str::to_string), rev: REV.to_string(),
                ancestors: vec![], blobs: vec![], gone: false, data: vec![7; counted - 2],
            },
        }
    }

    fn note(id: &str, counted: usize) -> OutgoingItem {
        of_size("note", id, None, counted)
    }

    fn version(id: &str, counted: usize) -> OutgoingItem {
        of_size("version", id, Some(id.split_once(':').unwrap().0), counted)
    }

    // ------------------------------------------------------------ A server that judges pushes

    /// What the server's checks refuse (server/src/api/v2/checks.rs), and the names of the rest
    fn judge(request: &Request) -> Result<Vec<(String, String)>, &'static str> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Item {
            kind: String, id: String, note_id: Value, rev: String, ancestors: Vec<String>, blobs: Vec<String>, gone: bool, data: String,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Push {
            generation: u64, key_id: String, items: Vec<Item>,
        }
        let push: Push = serde_json::from_slice(&request.body).map_err(|_| "not a push")?;
        let is_id = |id: &str| !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control);
        let is_rev = |rev: &String| rev.len() == 22 && rev.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if (push.generation, push.key_id.as_str()) != (3, KEY_ID) {
            return Err("another vault");
        }
        let mut names = Vec::new();
        for item in push.items {
            let is_good = (1..=20).contains(&item.kind.len()) && item.kind.bytes().all(|b| b.is_ascii_lowercase())
                && is_id(&item.id) && item.note_id.as_str().is_none_or(is_id) && (item.note_id.is_null() || item.note_id.is_string())
                && (item.kind != "version" || (item.note_id.is_string() && !item.gone))
                && is_rev(&item.rev) && item.ancestors.iter().all(is_rev) && item.blobs.iter().all(|id| is_id(id))
                && STANDARD.decode(&item.data).is_ok_and(|data| data.len() >= 29);
            let name = (item.kind, item.id);
            if !is_good || names.contains(&name) {
                return Err("a bad item");
            }
            names.push(name);
        }
        Ok(names)
    }

    fn accepted(names: &[(String, String)]) -> Vec<u8> {
        let accepted: Vec<Value> = names.iter().map(|(kind, id)| json!({ "kind": kind, "id": id, "rev": REV })).collect();
        ok(json!({ "accepted": accepted, "rejected": [], "skipped": [], "missingBlobs": [] }))
    }

    /// Takes requests of up to `most` items and data that is `most_bytes` long as base64, and
    /// none with an item whose id has "bad" in it. A single item may be larger, unless it's "huge".
    fn judging_server(most: usize, most_bytes: usize) -> Server {
        Server::new(move |request| {
            let names = judge(request).expect("a push that the server takes");
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let bytes: usize = body["items"].as_array().unwrap().iter().map(|item| item["data"].as_str().unwrap().len()).sum();
            let has = |text: &str| names.iter().any(|(_, id)| id.contains(text));
            if names.len() > most || (names.len() > 1 && bytes > most_bytes) || has("huge") {
                answer(413, "", r#"{"error":"Too large"}"#)
            } else if has("bad") {
                answer(400, "", r#"{"error":"Bad"}"#)
            } else {
                accepted(&names)
            }
        })
    }

    fn ids(items: &[OutgoingItem]) -> Vec<&str> {
        items.iter().map(|outgoing| outgoing.item.id.as_str()).collect()
    }

    /// The ids in each request, in order
    fn sent(server: &Server) -> Vec<Vec<String>> {
        server.requests.try_iter().map(|request| {
            judge(&request).unwrap().into_iter().map(|(_, id)| id).collect()
        }).collect()
    }

    /// Everything that was accepted, and everything that was refused
    fn push_all(client: &SealedClient, items: Vec<OutgoingItem>) -> (Vec<String>, Vec<(String, RefusedAs)>) {
        let (mut accepted, mut refused) = (vec![], vec![]);
        for outcome in client.push_items(&vault(), items.into_iter()) {
            let outcome = outcome.unwrap();
            assert!(outcome.rejected.is_empty() && outcome.skipped.is_empty());
            for (outgoing, rev) in outcome.accepted {
                assert_eq!((outgoing.token, rev.as_str()), (format!("token of {}", outgoing.item.id), REV));
                accepted.push(outgoing.item.id);
            }
            refused.extend(outcome.refused.into_iter().map(|(outgoing, why)| (outgoing.item.id, why)));
        }
        (accepted, refused)
    }

    // ------------------------------------------------------------ What is sent

    /// The bytes of each request, for the items of the shared fixture
    #[test]
    fn requests_are_exactly_these() {
        let sealed = |index: usize| fixture()["items"][index]["sealed"].as_str().unwrap().to_string();
        let server = Server::new(|request| match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/v2/vault") => ok(empty_vault()),
            ("POST", "/api/v2/sync/push") => ok(json!({
                "accepted": [
                    { "kind": "note", "id": "3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34", "rev": REV },
                    { "kind": "version", "id": "3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34:5", "rev": OTHER_REV },
                    { "kind": "note", "id": "550e8400-e29b-41d4-a716-446655440000", "rev": "IPKALh2A6xMNql_vC5q6Ig" },
                ],
                "rejected": [], "skipped": [], "missingBlobs": [],
            })),
            ("POST", "/api/v2/sync/pull") => ok(empty_page()),
            ("PUT", _) => answer(201, "", ""),
            _ => answer(404, "", ""),
        });
        let client = SealedClient::new(&format!("{}/", server.endpoint), api_key(), Arc::default()).unwrap();

        let mut note = fixture_item(0);
        note.item.ancestors = vec![OTHER_REV.to_string()];
        note.item.blobs = vec![FILE.to_string()];
        let mut deletion = fixture_item(4);
        deletion.item.gone = true;
        client.vault().unwrap();
        let outcomes: Vec<_> = client.push_items(&vault(), vec![note, fixture_item(2), deletion].into_iter()).collect();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].as_ref().unwrap().accepted.len(), 3);
        client.pull(&vault(), "v2.3.8", 100).unwrap();
        client.item(&vault(), "version", "a:1").unwrap();
        client.put_blob(&vault(), FILE, vec![0, 255, b'"']).unwrap();
        client.blob(&vault(), FILE).unwrap();

        let push = format!(
            concat!(
                r#"{{"generation":3,"keyId":"{key_id}","items":["#,
                r#"{{"kind":"note","id":"3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34","noteId":null,"rev":"{rev}","#,
                r#""ancestors":["{other}"],"blobs":["{file}"],"gone":false,"data":"{note}"}},"#,
                r#"{{"kind":"version","id":"3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34:5","noteId":"3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34","#,
                r#""rev":"{other}","ancestors":[],"blobs":[],"gone":false,"data":"{version}"}},"#,
                r#"{{"kind":"note","id":"550e8400-e29b-41d4-a716-446655440000","noteId":null,"rev":"IPKALh2A6xMNql_vC5q6Ig","#,
                r#""ancestors":[],"blobs":[],"gone":true,"data":"{deletion}"}}]}}"#,
            ),
            key_id = KEY_ID, rev = REV, other = OTHER_REV, file = FILE, note = sealed(0), version = sealed(2), deletion = sealed(4),
        );
        let query = format!("?generation=3&keyId={KEY_ID}");
        let requests = server.seen(6);
        for (request, (line, content_type, body)) in requests.iter().zip([
            ("GET /api/v2/vault".to_string(), None, vec![]),
            ("POST /api/v2/sync/push".to_string(), Some("application/json"), push.into_bytes()),
            (
                "POST /api/v2/sync/pull".to_string(), Some("application/json"),
                format!(r#"{{"generation":3,"keyId":"{KEY_ID}","cursor":"v2.3.8","limit":100}}"#).into_bytes(),
            ),
            (format!("GET /api/v2/items/version/a%3A1{query}"), None, vec![]),
            (format!("PUT /api/v2/blobs/{FILE}{query}"), Some("application/octet-stream"), vec![0, 255, b'"']),
            (format!("GET /api/v2/blobs/{FILE}{query}"), None, vec![]),
        ]) {
            assert_eq!(request.line(), format!("{line} HTTP/1.1"));
            assert_eq!(String::from_utf8_lossy(&request.body), String::from_utf8_lossy(&body), "{line}");
            assert_eq!(request.header("authorization"), Some(format!("Bearer {}", api_key()).as_str()));
            assert_eq!(request.header("content-type"), content_type, "{line}");
            assert_eq!(request.header("user-agent"), Some(concat!("jottery-tui/", env!("CARGO_PKG_VERSION"))));
        }
        judge(&requests[1]).unwrap();
    }

    #[test]
    fn a_wrapped_key_goes_with_its_condition_and_its_reply_is_checked() {
        let server = Server::always(answer(200, "", r#"{"generation":3,"keyUpdatedAt":"later"}"#));
        let client = server.client();
        for (condition, if_match, replace) in [
            (KeyCondition::First, None, r#","replace":false"#), (KeyCondition::Replace, None, r#","replace":true"#),
            (KeyCondition::Unchanged("before"), Some("before"), ""),
        ] {
            assert_eq!(client.put_key(&vault(), "wrapped", condition).as_deref(), Ok("later"));
            let [request] = &server.seen(1)[..] else { unreachable!() };
            assert_eq!(request.line(), "PUT /api/v2/vault/key HTTP/1.1");
            assert_eq!(request.header("if-match"), if_match);
            let body = format!(r#"{{"generation":3,"keyId":"{KEY_ID}","wrappedKey":"wrapped"{replace}}}"#);
            assert_eq!(String::from_utf8_lossy(&request.body), body);
        }
        // Whatever time a server gave can be sent back to it
        assert!(client.put_key(&vault(), "wrapped", KeyCondition::Unchanged("sp\u{e4}ter")).is_ok());

        for reply in [r#"{"generation":4,"keyUpdatedAt":"later"}"#, r#"{"generation":3}"#, r#"{"generation":3,"keyUpdatedAt":""}"#, "[]", ""] {
            let server = Server::always(answer(200, "", reply));
            assert_eq!(server.client().put_key(&vault(), "wrapped", KeyCondition::Replace), Err(SealedSyncError::UnreadableReply), "{reply}");
        }
    }

    #[test]
    fn an_id_stays_one_part_of_the_address() {
        let server = Server::always(answer(404, "", ""));
        let client = server.client();
        let query = format!("?generation=3&keyId={KEY_ID}");
        for (id, escaped) in [
            ("a/b", "a%2Fb"), ("../vault", "..%2Fvault"), ("a%2Fb", "a%252Fb"), ("a?b#c&d", "a%3Fb%23c%26d"), ("a b+c", "a%20b%2Bc"),
            ("\u{e9}", "%C3%A9"), ("%2e%2e", "%252e%252e"), ("...", "..."), ("A1-b_c.d~", "A1-b_c.d~"), ("\\..\\", "%5C..%5C"),
        ] {
            assert_eq!(client.item(&vault(), "note", id), Ok(None));
            assert_eq!(client.blob(&vault(), id), Ok(None));
            let [item, blob] = &server.seen(2)[..] else { unreachable!() };
            assert_eq!(item.path, format!("/api/v2/items/note/{escaped}{query}"));
            assert_eq!(blob.path, format!("/api/v2/blobs/{escaped}{query}"));
        }
        for id in ["", ".", "..", "a\nb", &"a".repeat(201)] {
            assert_eq!(client.item(&vault(), "note", id), Err(SealedSyncError::CannotAsk));
            assert_eq!(client.blob(&vault(), id), Err(SealedSyncError::CannotAsk));
            assert_eq!(client.put_blob(&vault(), id, vec![]), Err(SealedSyncError::CannotAsk));
        }
        for kind in ["", "..", "a/b", "Note"] {
            assert_eq!(client.item(&vault(), kind, "a"), Err(SealedSyncError::CannotAsk));
        }
        server.seen(0);
    }

    #[test]
    fn an_address_or_a_key_that_cannot_be_used_is_this_devices_fault() {
        for endpoint in ["", "notes.example.com", "/sync"] {
            let client = SealedClient::new(endpoint, api_key(), Arc::default()).unwrap();
            assert_eq!(client.vault(), Err(SealedSyncError::CannotAsk), "{endpoint}");
            // Nor is that a verdict on any item
            let outcomes: Vec<_> = client.push_items(&vault(), vec![note("a", 100), note("b", 100)].into_iter()).collect();
            assert_eq!(outcomes, [Err(SealedSyncError::CannotAsk)]);
        }
        assert_eq!(SealedClient::new("http://localhost", "a\nkey", Arc::default()).err(), Some(SealedSyncError::CannotAsk));
    }

    #[test]
    fn a_page_is_never_asked_for_with_a_limit_that_the_server_does_not_know() {
        let server = Server::always(ok(empty_page()));
        let client = server.client();
        for (asked, limit) in [(0, 1), (1, 1), (500, 500), (501, 500)] {
            client.pull(&vault(), "", asked).unwrap();
            let body: Value = serde_json::from_slice(&server.seen(1)[0].body).unwrap();
            assert_eq!(body["limit"], json!(limit));
        }
    }

    // ------------------------------------------------------------ Refusals

    /// Asks one client, as building one takes a while
    fn assert_errors(replies: Vec<(Vec<u8>, SealedSyncError)>) {
        let (mut answers, errors): (Vec<_>, Vec<_>) = replies.into_iter().unzip();
        answers.reverse();
        let client = Server::new(move |_| answers.pop().unwrap()).client();
        for error in errors {
            assert_eq!(client.vault(), Err(error));
        }
    }

    #[test]
    fn each_code_of_the_protocol_is_an_error_of_its_own() {
        assert_errors([
            (409, "vault_changed", SealedSyncError::VaultChanged),
            (409, "key_changed", SealedSyncError::KeyChanged),
            (409, "move_in_progress", SealedSyncError::MoveInProgress),
            (409, "move_lost", SealedSyncError::MoveLost),
            (409, "copy_changed", SealedSyncError::CopyChanged),
            (409, "copy_incomplete", SealedSyncError::CopyIncomplete),
            (426, "update_required", SealedSyncError::UpdateRequired),
            (507, "storage_quota_exceeded", SealedSyncError::StorageQuotaExceeded),
            (403, "sealed_sync_off", SealedSyncError::SealedSyncOff),
        ].into_iter().map(|(status, code, error)| (refused(status, code), error)).collect());
    }

    #[test]
    fn a_refusal_without_a_known_code_is_told_by_its_status() {
        let busy = |seconds| SealedSyncError::Busy { retry_after: Duration::from_secs(seconds) };
        let mut replies = Vec::new();
        for (status, error) in [
            (400, SealedSyncError::BadRequest),
            (403, SealedSyncError::Disabled),
            (408, SealedSyncError::TimedOut { retry_after: None }),
            (409, SealedSyncError::Unexpected { status: 409 }),
            (413, SealedSyncError::TooLarge),
            (426, SealedSyncError::UpdateRequired),
            (429, busy(60)),
            (500, SealedSyncError::ServerError { status: 500 }),
            (502, SealedSyncError::ServerError { status: 502 }),
            (503, busy(60)),
            (507, SealedSyncError::StorageQuotaExceeded),
            (201, SealedSyncError::Unexpected { status: 201 }),
            (204, SealedSyncError::Unexpected { status: 204 }),
            (300, SealedSyncError::Unexpected { status: 300 }),
            (304, SealedSyncError::Unexpected { status: 304 }),
        ] {
            replies.push((answer(status, "", ""), error));
            if status != 204 && status != 304 { // which have no body
                replies.push((refused(status, "from_a_later_version"), error));
                replies.push((answer(status, "", r#"{"code":7}"#), error));
                replies.push((answer(status, "", "<html>Sorry</html>"), error));
                // Nobody reads that much of an apology
                replies.push((answer(status, "", " ".repeat(MAX_SMALL_REPLY + 1)), error));
            }
        }
        assert_errors(replies);
    }

    #[test]
    fn the_server_says_how_long_to_wait_but_not_for_ever() {
        let mut replies = Vec::new();
        for (header, seconds) in [
            ("17", Some(17)), (" 0 ", Some(0)), ("3600", Some(3600)), ("999999999", Some(3600)),
            ("", None), ("-5", None), ("1.5", None), ("soon", None), ("Wed, 30 Dec 2026 12:00:00 GMT", None), ("99999999999999999999999", None),
        ] {
            let headers = format!("Retry-After: {header}\r\n");
            let wait = seconds.map(Duration::from_secs);
            for status in [429, 503] {
                let retry_after = wait.unwrap_or(DEFAULT_RETRY_AFTER);
                replies.push((answer(status, &headers, ""), SealedSyncError::Busy { retry_after }));
            }
            replies.push((answer(408, &headers, ""), SealedSyncError::TimedOut { retry_after: wait }));
        }
        assert_errors(replies);
    }

    /// A server from before version 2 answers all of it with 401, whoever asks.
    #[test]
    fn a_refused_key_is_tried_on_a_route_that_every_server_has() {
        let status_reply = |client_id: Value| ok(json!({ "clientId": client_id, "lastSyncAt": null }));
        for (status, error) in [
            (status_reply(json!("a device")), SealedSyncError::OldServer),
            (status_reply(json!(null)), SealedSyncError::UnreadableReply),
            (answer(200, "", "<html>Sign in to this network</html>"), SealedSyncError::UnreadableReply),
            (answer(200, "", " ".repeat(MAX_SMALL_REPLY + 1)), SealedSyncError::ReplyTooLarge),
            (answer(401, "", ""), SealedSyncError::Revoked),
            (answer(403, "", ""), SealedSyncError::Disabled),
            (answer(404, "", ""), SealedSyncError::Unexpected { status: 404 }),
            (answer(429, "Retry-After: 5\r\n", ""), SealedSyncError::Busy { retry_after: Duration::from_secs(5) }),
            (answer(500, "", ""), SealedSyncError::ServerError { status: 500 }),
            (refused(426, "update_required"), SealedSyncError::UpdateRequired),
            // These would be taken for a verdict on what was pushed
            (answer(400, "", ""), SealedSyncError::Unexpected { status: 400 }),
            (answer(413, "", ""), SealedSyncError::Unexpected { status: 413 }),
        ] {
            for first in [401, 404] {
                let status = status.clone();
                let server = Server::new(move |request| if request.path == STATUS { status.clone() } else { answer(first, "", "") });
                let client = server.client();
                assert_eq!(client.vault(), Err(error));
                assert_eq!(client.pull(&vault(), "", 100).err(), Some(error));
                assert_eq!(client.push_items(&vault(), vec![note("a", 100), note("b", 100)].into_iter()).collect::<Vec<_>>(), [Err(error)]);
                assert_eq!(client.put_blob(&vault(), FILE, vec![]), Err(error));
                let seen = server.seen(8);
                assert!(seen.iter().skip(1).step_by(2).all(|request| request.path == STATUS
                    && request.method == "GET" && request.header("authorization") == Some(format!("Bearer {}", api_key()).as_str())));
            }
        }
    }

    #[test]
    fn what_the_server_has_not_got_is_not_an_error() {
        let server = Server::always(answer(404, "", r#"{"error":"Not found"}"#));
        assert_eq!(server.client().item(&vault(), "note", "a"), Ok(None));
        assert_eq!(server.client().blob(&vault(), FILE), Ok(None));
        server.seen(2); // and nothing was asked about the key

        let server = Server::always(answer(401, "", ""));
        assert_eq!(server.client().item(&vault(), "note", "a"), Err(SealedSyncError::Revoked));
        assert_eq!(server.client().blob(&vault(), FILE), Err(SealedSyncError::Revoked));
    }

    #[test]
    fn a_redirect_is_not_followed() {
        let elsewhere = Server::always(ok(empty_vault()));
        for location in ["/api/v2/other", &elsewhere.endpoint] {
            let location = format!("Location: {location}\r\n");
            let mut statuses = [301, 302, 303, 307, 308].into_iter().flat_map(|status| [status; 2]);
            let server = Server::new(move |_| answer(statuses.next().unwrap(), &location, ""));
            let client = server.client();
            for status in [301, 302, 303, 307, 308] {
                assert_eq!(client.vault(), Err(SealedSyncError::Redirected), "{status}");
                assert_eq!(client.pull(&vault(), "", 1).err(), Some(SealedSyncError::Redirected), "{status}");
            }
            server.seen(10);
        }
        elsewhere.seen(0);
    }

    // ------------------------------------------------------------ Replies

    #[test]
    fn a_reply_that_makes_no_sense_is_an_error_on_every_route() {
        for reply in ["", "<html>", "{}", "[]", "null"] {
            let server = Server::always(answer(200, "", reply));
            let client = server.client();
            assert_eq!(client.vault(), Err(SealedSyncError::UnreadableReply));
            assert_eq!(client.pull(&vault(), "", 100).err(), Some(SealedSyncError::UnreadableReply));
            assert_eq!(client.item(&vault(), "note", "a"), Err(SealedSyncError::UnreadableReply));
            assert_eq!(client.blob(&vault(), FILE), Err(SealedSyncError::UnreadableReply), "too short to be sealed");
            let outcomes: Vec<_> = client.push_items(&vault(), vec![note("a", 100), note("b", 100)].into_iter()).collect();
            assert_eq!(outcomes, [Err(SealedSyncError::UnreadableReply)], "and the push isn't cut");
        }
    }

    #[test]
    fn an_item_that_was_not_asked_for_is_no_answer() {
        let item = fixture_item(0).item;
        let id = item.id.clone();
        let reply = serde_json::to_value(WireItem::new(&item)).unwrap();
        let client = Server::always(ok(reply)).client();
        assert_eq!(client.item(&vault(), "note", &id), Ok(Some(item)));
        assert_eq!(client.item(&vault(), "note", "another"), Err(SealedSyncError::UnreadableReply));
        assert_eq!(client.item(&vault(), "search", &id), Err(SealedSyncError::UnreadableReply));
    }

    fn get(most: usize) -> Call {
        Call { method: Method::GET, path: "/".to_string(), headers: Vec::new(), body: None, most, answer: TIME_LIMITS.small_answer }
    }

    #[test]
    fn a_reply_is_read_no_further_than_its_limit() {
        let without_length = |body: &str| format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}").into_bytes();
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\n012345\r\n5\r\n6789a\r\n0\r\n\r\n".to_vec();
        for (reply, length) in [(answer(200, "", "0123456789a"), 11), (without_length("0123456789a"), 11), (chunked, 11)] {
            let client = Server::always(reply).client();
            assert_eq!(client.send(get(length)).unwrap().body.unwrap(), b"0123456789a");
            assert!(client.send(get(length - 1)).unwrap().body.is_none());
        }
    }

    /// A page may be long, but a refusal in its place may not: what is in this one goes unread.
    #[test]
    fn a_refusal_has_a_small_limit_on_every_route() {
        let long = |length: usize| {
            let code = r#"{"code":"vault_changed","error":""#;
            answer(409, "", format!("{code}{}\"}}", " ".repeat(length - code.len() - 2)))
        };
        let mut replies = [long(MAX_SMALL_REPLY + 1), long(MAX_SMALL_REPLY)];
        let client = Server::new(move |_| replies.iter_mut().rev().find(|reply| !reply.is_empty()).map(std::mem::take).unwrap()).client();
        assert_eq!(client.pull(&vault(), "", 1).err(), Some(SealedSyncError::VaultChanged));
        assert_eq!(client.pull(&vault(), "", 1).err(), Some(SealedSyncError::Unexpected { status: 409 }));
    }

    /// By the length that the server gives, so that none of it needs sending
    #[test]
    fn each_route_has_the_limit_of_its_reply() {
        let claiming = |length: usize| {
            let client = Server::always(format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n[").into_bytes()).client();
            [
                client.vault().err(), client.pull(&vault(), "", 100).err(), client.item(&vault(), "note", "a").err(),
                client.push_items(&vault(), vec![note("a", 100)].into_iter()).next().unwrap().err(), client.blob(&vault(), FILE).err(),
            ]
        };
        let (large, lost) = (Some(SealedSyncError::ReplyTooLarge), Some(SealedSyncError::ConnectionLost));
        assert_eq!(claiming(64 * 1024), [lost; 5]);
        assert_eq!(claiming(64 * 1024 + 1), [large, lost, lost, lost, lost]);
        assert_eq!(claiming(64 * 1024 * 1024), [large, lost, lost, lost, lost]);
        assert_eq!(claiming(64 * 1024 * 1024 + 1), [large, large, large, large, lost]);
        assert_eq!(claiming(100 * 1024 * 1024), [large, large, large, large, lost]);
        assert_eq!(claiming(100 * 1024 * 1024 + 1), [large; 5]);
    }

    #[test]
    fn a_reply_that_breaks_off_is_a_lost_connection() {
        let replies = [&b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{\"state\":"[..], b"HTTP/1.1 200 OK\r\nContent-Le", b"", b"nonsense\r\n\r\n"];
        assert_errors(replies.map(|reply| (reply.to_vec(), SealedSyncError::ConnectionLost)).to_vec());
    }

    #[test]
    fn a_server_that_is_not_there_is_offline() {
        let (listener, endpoint) = local_server();
        drop(listener);
        let client = SealedClient::new(&endpoint, api_key(), Arc::default()).unwrap();
        assert_eq!(client.vault(), Err(SealedSyncError::Offline));
        assert!(!SealedSyncError::Offline.may_have_taken_effect());
    }

    // ------------------------------------------------------------ Files

    fn sync_keys() -> SyncKeys {
        SyncKeys::derive(&std::array::from_fn(|n| n as u8))
    }

    #[test]
    fn a_file_goes_there_and_back() {
        let stored: Arc<std::sync::Mutex<Option<Vec<u8>>>> = Arc::default();
        let server = Server::new({
            let stored = stored.clone();
            move |request| {
                let mut stored = stored.lock().unwrap();
                match (request.method.as_str(), stored.as_ref()) {
                    ("PUT", Some(_)) => answer(200, "", ""),
                    ("PUT", None) => {
                        *stored = Some(request.body.clone());
                        answer(201, "", "")
                    }
                    (_, Some(file)) => answer(200, "", file),
                    (_, None) => answer(404, "", ""),
                }
            }
        });
        let (client, local_key, keys) = (server.client(), [9; 32], sync_keys());
        let items = SealedItems::new(&local_key, &keys);
        let file: Vec<u8> = (0..=255).cycle().take(200_000).collect();

        assert_eq!(client.blob(&vault(), FILE), Ok(None));
        let sealed = items.seal_file(FILE, &file).unwrap();
        assert_eq!(client.put_blob(&vault(), FILE, sealed.clone()), Ok(BlobPut::Stored));
        assert_eq!(client.put_blob(&vault(), FILE, items.seal_file(FILE, b"other").unwrap()), Ok(BlobPut::Held));
        let fetched = client.blob(&vault(), FILE).unwrap().unwrap();
        assert_eq!(fetched, sealed);
        assert!(items.open_file(FILE, &fetched).unwrap() == file);

        // One that was changed is there, and doesn't open: that's no 404
        stored.lock().unwrap().as_mut().unwrap()[100] ^= 1;
        let changed = client.blob(&vault(), FILE).unwrap().unwrap();
        assert!(items.open_file(FILE, &changed).is_err());
    }

    /// From one device to another, by way of what is really sent
    #[test]
    fn an_item_goes_there_and_back() {
        let server = Server::new(|request| {
            let sent: Value = serde_json::from_slice(&request.body).unwrap();
            if request.path.ends_with("push") {
                return accepted(&judge(request).unwrap());
            }
            // The pull names, as its cursor, what to give
            let item: Value = serde_json::from_str(sent["cursor"].as_str().unwrap()).unwrap();
            ok(json!({ "items": [item], "nextCursor": "v2.3.9", "hasMore": false, "remaining": 0, "inboxCount": 0 }))
        });
        let client = server.client();
        client.push_items(&vault(), vec![fixture_item(0)].into_iter()).next().unwrap().unwrap();
        let sent: Value = serde_json::from_slice(&server.seen(1)[0].body).unwrap();

        let page = client.pull(&vault(), &sent["items"][0].to_string(), 1).unwrap();
        let item = &page.items[0];
        assert_eq!(item, &fixture_item(0).item);
        let name = ItemName { kind: &item.kind, id: &item.id, rev: &item.rev };
        assert_eq!(sync_keys().open_item(&name, &item.data).unwrap(), fixture()["items"][0]["body"].as_str().unwrap());
    }

    // ------------------------------------------------------------ Pushing

    /// As `counted_size` in server/src/db/items.rs, whose own test has these numbers' parts
    #[test]
    fn an_item_counts_as_much_here_as_on_the_server() {
        let mut item = note("note", 1000).item;
        assert_eq!(counted_size(&item), 1000);
        item.ancestors = vec![REV.to_string()];
        assert_eq!(counted_size(&item), 998 + 26); // ["..."]
        item.ancestors.push(OTHER_REV.to_string());
        assert_eq!(counted_size(&item), 998 + 51); // ["...","..."]
        item.ancestors.clear();
        item.blobs = vec!["file".to_string(), "\u{e9}".to_string(), "file".to_string()];
        assert_eq!(counted_size(&item), 1000 + 2 * (36 + 4 + 4 + 4) + 2 * (36 + 4 + 4 + 2));
        item.gone = true;
        assert_eq!(counted_size(&item), 1000);
    }

    #[test]
    fn a_push_is_cut_by_the_number_of_items() {
        let server = judging_server(1000, usize::MAX);
        let items: Vec<OutgoingItem> = (0..2001).map(|n| note(&n.to_string(), 31)).collect();
        let expected: Vec<String> = ids(&items).iter().map(|id| id.to_string()).collect();
        assert_eq!(push_all(&server.client(), items), (expected, vec![]));
        assert_eq!(sent(&server).iter().map(Vec::len).collect::<Vec<_>>(), [1000, 1000, 1]);

        assert_eq!(server.client().push_items(&vault(), std::iter::empty()).count(), 0);
        assert!(sent(&server).is_empty(), "nothing to push, and a request");
    }

    #[test]
    fn a_push_is_cut_by_size() {
        let server = judging_server(1000, usize::MAX);
        let half = FIRST_PUSH_BYTES / 2;
        let items = vec![note("a", half), note("b", half), note("c", half + 1), note("d", half), note("e", 9 * MB), note("f", 100)];
        assert_eq!(push_all(&server.client(), items).0, ["a", "b", "c", "d", "e", "f"]);
        // The large one is sent all the same, by itself: the server may take it
        assert_eq!(sent(&server), [vec!["a", "b"], vec!["c"], vec!["d"], vec!["e"], vec!["f"]]);
    }

    /// Else the server skips a version whose note comes in a later request.
    #[test]
    fn a_note_and_its_versions_go_together_where_they_fit() {
        let server = judging_server(1000, usize::MAX);
        let part = FIRST_PUSH_BYTES / 4;
        let items = vec![
            note("a", part), version("a:1", part),
            note("b", part), version("b:1", part), version("b:2", part), // fit, but not after a
            note("c", part), // fits after b
            note("d", 3 * part), version("d:1", part), version("d:2", part), // too large for one
            version("x:1", part), version("y:1", part), // whose notes are there already
        ];
        assert_eq!(push_all(&server.client(), items).0.len(), 11);
        assert_eq!(sent(&server), [
            vec!["a", "a:1"], vec!["b", "b:1", "b:2", "c"], vec!["d", "d:1"], vec!["d:2", "x:1", "y:1"],
        ]);
    }

    /// The server refuses a request that names an item twice.
    #[test]
    fn an_item_that_is_given_twice_goes_in_two_requests() {
        let server = judging_server(1000, usize::MAX);
        let items = vec![note("a", 100), version("a:1", 100), version("a:1", 100), note("a", 100), of_size("search", "a", None, 100)];
        assert_eq!(push_all(&server.client(), items).0, ["a", "a:1", "a:1", "a", "a"]);
        assert_eq!(sent(&server), [vec!["a", "a:1"], vec!["a:1", "a", "a"]]);
    }

    #[test]
    fn a_push_that_is_too_large_is_halved_until_the_server_takes_it() {
        // Takes 250,000 bytes of base64, which is 187,500 of data
        let server = judging_server(1000, 250_000);
        let items: Vec<OutgoingItem> = (0..12).map(|n| note(&n.to_string(), 90_000)).collect();
        let all: Vec<String> = ids(&items).iter().map(|id| id.to_string()).collect();
        assert_eq!(push_all(&server.client(), items), (all, vec![]));
        assert_eq!(sent(&server).iter().map(Vec::len).collect::<Vec<_>>(), [12, 6, 3, 2, 1, 3, 2, 1, 6, 3, 2, 1, 3, 2, 1]);
    }

    #[test]
    fn what_comes_after_a_push_that_was_too_large_is_sent_in_smaller_ones() {
        let server = judging_server(1000, 1_500_000);
        let items: Vec<OutgoingItem> = (0..80).map(|n| note(&n.to_string(), 100_000)).collect();
        assert_eq!(push_all(&server.client(), items).0.len(), 80);
        let sizes: Vec<usize> = sent(&server).iter().map(Vec::len).collect();
        // The limit is half of the last that was too large, 2.1 MB: no more are refused
        assert_eq!(sizes, [41, 21, 11, 10, 20, 10, 10, 10, 10, 10, 9]);
    }

    #[test]
    fn a_limit_is_not_lowered_for_ever() {
        let server = judging_server(1, usize::MAX);
        let client = server.client();
        let mut push = client.push_items(&vault(), (0..40).map(|n| note(&n.to_string(), 20_000)));
        assert_eq!(push.by_ref().map(|outcome| outcome.unwrap().accepted.len()).sum::<usize>(), 40);
        assert_eq!(push.limit, LEAST_PUSH_BYTES);
    }

    #[test]
    fn one_item_that_is_too_large_costs_the_others_nothing() {
        let server = judging_server(1000, usize::MAX);
        let client = server.client();
        let mut push = client.push_items(&vault(), vec![note("a", 100_000), note("huge", 300_000), note("b", 100_000)].into_iter());
        let first = push.next().unwrap().unwrap();
        assert_eq!((ids(&[first.accepted[0].0.clone()]), first.refused.len()), (vec!["a"], 0));
        let second = push.next().unwrap().unwrap();
        assert_eq!(second.refused, [(note("huge", 300_000), RefusedAs::TooLarge)]);
        assert!(second.accepted.is_empty());
        assert_eq!(push.next().unwrap().unwrap().accepted[0].0.item.id, "b");
        assert_eq!(push.next(), None);
        assert_eq!(push.limit, FIRST_PUSH_BYTES, "the server takes as much as before");
    }

    #[test]
    fn a_bad_item_is_found_and_the_rest_sent() {
        let server = judging_server(1000, usize::MAX);
        let items: Vec<OutgoingItem> = (0..64).map(|n| note(&if n == 17 || n == 40 { format!("bad {n}") } else { n.to_string() }, 100)).collect();
        let client = server.client();
        let (accepted, refused) = push_all(&client, items);
        assert_eq!(accepted.len(), 62);
        assert_eq!(refused, [("bad 17".to_string(), RefusedAs::BadRequest), ("bad 40".to_string(), RefusedAs::BadRequest)]);
        assert!(accepted.iter().map(|id| id.parse::<u32>().unwrap()).is_sorted());
        assert!(sent(&server).len() <= 1 + 2 * 2 * 6);
    }

    /// Whatever the server's limits are, each item gets one verdict, and none is lost.
    #[test]
    fn every_item_gets_one_verdict() {
        for (most, most_bytes) in [(1000, usize::MAX), (3, usize::MAX), (1, usize::MAX), (1000, 20_000), (7, 9_000)] {
            for seed in 0..3usize {
                let mut items = Vec::new();
                for n in 0..30usize {
                    let mixed = (n * 7919 + seed * 104_729) % 97;
                    let name = match mixed % 11 { 0 => "bad", 1 => "huge", _ => "good" };
                    items.push(note(&format!("{name}{n}"), 100 + mixed * 90));
                    items.extend((0..mixed % 4).map(|v| version(&format!("{name}{n}:{v}"), 100 + mixed * 30)));
                }
                let all: BTreeSet<String> = ids(&items).iter().map(|id| id.to_string()).collect();
                let count = items.len();
                let (accepted, refused) = push_all(&judging_server(most, most_bytes).client(), items);
                assert_eq!(accepted.len() + refused.len(), count);
                assert!(accepted.iter().all(|id| id.starts_with("good")));
                assert!(refused.iter().all(|(id, why)| match why {
                    RefusedAs::TooLarge => id.starts_with("huge"),
                    RefusedAs::BadRequest => id.starts_with("bad"),
                }));
                assert_eq!(accepted.into_iter().chain(refused.into_iter().map(|(id, _)| id)).collect::<BTreeSet<_>>(), all);
            }
        }
    }

    #[test]
    fn a_rejection_comes_with_the_servers_copy() {
        let head = fixture_item(0).item;
        let reply = json!({
            "accepted": [], "skipped": [], "missingBlobs": [],
            "rejected": [{ "kind": "note", "id": head.id, "head": WireItem::new(&head), "ancestor": null }],
        });
        let mine = note(&head.id, 100);
        let client = Server::always(ok(reply)).client();
        let outcome = client.push_items(&vault(), vec![mine.clone()].into_iter()).next().unwrap().unwrap();
        assert_eq!(outcome.rejected, [(mine, ServersCopy::Item { head: Box::new(head), ancestor: None })]);
    }

    /// What was done before stays done, and is known before the next request is made.
    #[test]
    fn a_failure_ends_a_push_and_says_nothing_of_the_items() {
        for (reply, error) in [
            (refused(409, "vault_changed"), SealedSyncError::VaultChanged),
            (refused(507, "storage_quota_exceeded"), SealedSyncError::StorageQuotaExceeded),
            (answer(408, "", ""), SealedSyncError::TimedOut { retry_after: None }),
            (answer(500, "", ""), SealedSyncError::ServerError { status: 500 }),
            (Vec::new(), SealedSyncError::ConnectionLost),
        ] {
            let mut requests = 0;
            let server = Server::new(move |request| {
                requests += 1;
                if requests == 1 { accepted(&judge(request).unwrap()) } else { reply.clone() }
            });
            let client = server.client();
            let read = std::cell::Cell::new(0);
            let items = (0..9).map(|n| {
                read.set(n + 1);
                note(&n.to_string(), FIRST_PUSH_BYTES)
            });
            let mut push = client.push_items(&vault(), items);
            assert_eq!(push.next().unwrap().unwrap().accepted.len(), 1);
            // One ahead of the one that was sent, and one after that to see if it's a version
            assert_eq!(read.get(), 3);
            assert_eq!(server.seen(1).len(), 1, "nothing more is sent until it's asked for");
            assert_eq!(push.next(), Some(Err(error)));
            assert_eq!(push.next(), None);
            server.seen(1);
        }
    }

    // ------------------------------------------------------------ Time

    #[test]
    fn a_large_request_has_longer_but_not_for_ever() {
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        assert_eq!(TIME_LIMITS.small_answer, Duration::from_secs(30));
        assert_eq!(TIME_LIMITS.answer(0), minutes(2));
        assert_eq!(TIME_LIMITS.answer(15 * MB / 4), minutes(6)); // 16 KiB a second
        assert_eq!(TIME_LIMITS.answer(MAX_FILE), minutes(16));
        assert_eq!(TIME_LIMITS.answer(usize::MAX), minutes(16));
    }

    #[test]
    fn a_reply_that_keeps_coming_has_an_hour() {
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut wait = Wait::new(TIME_LIMITS, Duration::from_secs(120), start);
        assert_eq!(wait.until, after(120));
        wait.more_came(after(100)); // It has begun, and the first limit is no more
        assert_eq!(wait.until, after(160));
        wait.more_came(after(159));
        assert_eq!(wait.until, after(219));
        wait.more_came(after(3699));
        assert_eq!(wait.until, after(3700));
    }

    /// Answers nothing, or only the start, until the test is over
    fn holding(start: &'static [u8]) -> (Server, Sender<()>) {
        let (release, held) = channel::<()>();
        let server = Server::raw(move |_, stream| {
            let _ = stream.write_all(start);
            let _ = held.recv();
        });
        (server, release)
    }

    #[test]
    fn a_server_that_goes_quiet_is_given_up_on() {
        for start in [&b""[..], b"HTTP/1.1 200 OK\r\n", b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n", b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{"] {
            let (server, _release) = holding(start);
            assert_eq!(server.client_with(quick()).vault(), Err(SealedSyncError::TimedOut { retry_after: None }), "{start:?}");
            let (server, _release) = holding(start);
            assert_eq!(server.client_with(quick()).pull(&vault(), "", 1).err(), Some(SealedSyncError::TimedOut { retry_after: None }));
        }
        assert!(SealedSyncError::TimedOut { retry_after: None }.may_have_taken_effect());
    }

    /// The thread's own limit can run out first on a busy machine.
    #[test]
    fn a_stall_that_the_thread_notices_itself_is_one_too() {
        for start in [&b""[..], b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{"] {
            let (server, _release) = holding(start);
            let client = server.client_with(quick());
            let request = client.client.get(&server.endpoint).build().unwrap();
            let (steps, _progress) = channel();
            let done = run(&client.client, request, MAX_FILE, &steps, &AtomicBool::new(false));
            assert_eq!(done.err(), Some(SealedSyncError::TimedOut { retry_after: None }), "{start:?}");
        }
    }

    #[test]
    fn only_a_large_request_has_a_patient_client() {
        let client = SealedClient::new("http://localhost", api_key(), Arc::default()).unwrap();
        assert!(std::ptr::eq(client.client_for(SMALL_REQUEST), &client.client));
        assert!(std::ptr::eq(client.client_for(SMALL_REQUEST + 1), &client.patient_client));
    }

    /// A server that stalls must not collect connections and threads: they end soon after they
    /// were given up on, also where nothing more comes that would tell them.
    #[test]
    fn a_request_that_was_given_up_on_does_not_linger() {
        for start in [&b""[..], b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{"] {
            let (ended, closed) = channel();
            let server = Server::raw(move |_, stream| {
                let _ = stream.write_all(start);
                // Returns once the other end is closed
                let _ = stream.read(&mut [0]);
                let _ = ended.send(());
            });
            let client = server.client_with(quick());
            for _ in 0..2 {
                assert!(client.pull(&vault(), "", 1).is_err());
                // The limit is for the failure, which would be a quarter of an hour
                assert!(closed.recv_timeout(Duration::from_secs(20)).is_ok(), "still there: {start:?}");
            }
        }
    }

    // ------------------------------------------------------------ Cancelling

    #[test]
    fn once_cancelled_nothing_is_sent() {
        let server = Server::always(ok(empty_vault()));
        let client = server.client();
        client.vault().unwrap();
        server.seen(1);
        server.is_cancelled.store(true, Ordering::SeqCst);
        assert_eq!(client.vault(), Err(SealedSyncError::Cancelled));
        assert_eq!(client.put_blob(&vault(), FILE, vec![]), Err(SealedSyncError::Cancelled));
        assert_eq!(client.push_items(&vault(), vec![note("a", 100)].into_iter()).collect::<Vec<_>>(), [Err(SealedSyncError::Cancelled)]);
        // One that was sent all the same would come in before this
        SealedClient::new(&server.endpoint, api_key(), Arc::default()).unwrap().vault().unwrap();
        server.seen(1);
    }

    /// Cancelled after the request's thread was started, and before it had the connection
    #[test]
    fn a_thread_that_starts_late_sends_nothing() {
        let server = Server::always(ok(empty_vault()));
        let client = server.client();
        let request = client.client.get(format!("{}/late", server.endpoint)).build().unwrap();
        let (steps, _progress) = channel();
        let done = run(&client.client, request, MAX_FILE, &steps, &AtomicBool::new(true));
        assert_eq!(done.err(), Some(SealedSyncError::Cancelled));
        client.vault().unwrap();
        server.seen(1);
    }

    /// With the usual limits, so that only the cancelling can end it in time
    #[test]
    fn cancelling_ends_a_request_that_waits() {
        for start in [&b""[..], b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{"] {
            let is_cancelled: Arc<AtomicBool> = Arc::default();
            let (release, held) = channel::<()>();
            let mut server = Server::raw({
                let is_cancelled = is_cancelled.clone();
                move |_, stream| {
                    let _ = stream.write_all(start);
                    is_cancelled.store(true, Ordering::SeqCst);
                    let _ = held.recv();
                }
            });
            server.is_cancelled = is_cancelled;
            assert_eq!(server.client().vault(), Err(SealedSyncError::Cancelled));
            drop(release);
        }
    }

    /// The thread that reads isn't left reading what nobody wants.
    #[test]
    fn cancelling_ends_a_download() {
        let is_cancelled: Arc<AtomicBool> = Arc::default();
        let (ended, sent) = channel();
        let mut server = Server::raw({
            let is_cancelled = is_cancelled.clone();
            move |_, stream| {
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {MAX_FILE}\r\n\r\n").as_bytes());
                let chunk = vec![7; 64 * KB];
                let mut count = 0;
                while count < MAX_FILE && stream.write_all(&chunk).is_ok() {
                    count += chunk.len();
                    is_cancelled.store(true, Ordering::SeqCst);
                }
                let _ = ended.send(count);
            }
        });
        server.is_cancelled = is_cancelled;
        assert_eq!(server.client().blob(&vault(), FILE), Err(SealedSyncError::Cancelled));
        assert!(sent.recv().unwrap() < MAX_FILE);
    }

    // ------------------------------------------------------------ Secrets

    #[test]
    fn an_error_says_nothing_of_what_was_sent_or_came_back() {
        let secret = json!({ "error": "SECRET", "code": "SECRET", "clientId": "SECRET" }).to_string();
        for status in [200, 302, 400, 401, 403, 404, 408, 409, 413, 429, 500] {
            let server = Server::always(answer(status, "Location: /SECRET\r\nRetry-After: SECRET\r\n", &secret));
            let error = server.client().pull(&VaultRef { generation: 1, key_id: "SECRET".to_string() }, "SECRET", 1).unwrap_err();
            let shown = format!("{error} {error:?} {:?}", anyhow::Error::from(error));
            for hidden in ["SECRET", api_key(), "127.0.0.1"] {
                assert!(!shown.contains(hidden), "{shown}");
            }
        }
        let client = Server::always(Vec::new()).client();
        assert!(!format!("{:?}", client.authorization).contains(api_key()));
        assert_eq!(client.vault().unwrap_err().to_string(), "the connection was lost");
    }
}
