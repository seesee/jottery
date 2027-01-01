//! A server of version 2 of the sync protocol, in memory, for the tests of the sync. It does
//! what docs/sync-protocol.md says; `acceptance` holds it to that, and the real server to the
//! same. A test can also have it misbehave, through `before`, `after` and what it stores.

mod moving;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::old_server::OldServer;
use crate::test_support::{local_server, made_up, read_request};

pub use moving::Moving;

const MB: usize = 1024 * 1024;
const PAGE_BYTES: usize = 16 * MB;
const MAX_ITEM_BYTES: usize = 11 * MB;
pub const KEY_ID: &str = "9zKDgsQSvjsn5iAmQCwYcQ";

/// An item as it goes over the wire
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireItem {
    pub kind: String,
    pub id: String,
    pub note_id: Option<String>,
    pub rev: String,
    pub ancestors: Vec<String>,
    pub blobs: Vec<String>,
    pub gone: bool,
    pub data: String,
}

/// An account with a vault, and a device's key for it
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestAccount {
    pub endpoint: String,
    pub api_key: String,
    pub generation: u64,
    pub key_id: String,
    #[serde(default)]
    pub user_id: String,
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// Without the query
    pub path: String,
    pub query: HashMap<String, String>,
    pub body: Vec<u8>,
    pub api_key: String,
    pub if_match: Option<String>,
    /// The header `Jottery-Format`
    pub format: Option<String>,
}

impl Seen {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    /// The items of a push
    pub fn items(&self) -> Vec<WireItem> {
        serde_json::from_value(self.json()["items"].clone()).unwrap_or_default()
    }

    /// Such as `POST sync/push`
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path.trim_start_matches("/api/v2/").trim_start_matches("/api/"))
    }

    pub fn is(&self, line: &str) -> bool {
        self.line().starts_with(line)
    }
}

#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
    pub retry_after: Option<u64>,
    /// The connection is closed instead
    pub is_lost: bool,
    /// The body is sent over and over, until the client has had enough
    pub is_endless: bool,
}

impl Answer {
    pub fn bytes(status: u16, body: Vec<u8>) -> Self {
        Self { status, body, retry_after: None, is_lost: false, is_endless: false }
    }

    pub fn json(body: Value) -> Self {
        Self::bytes(200, body.to_string().into_bytes())
    }

    pub fn refused(status: u16) -> Self {
        Self::bytes(status, json!({ "error": "refused" }).to_string().into_bytes())
    }

    pub fn coded(status: u16, code: &str) -> Self {
        Self::bytes(status, json!({ "error": "refused", "code": code }).to_string().into_bytes())
    }

    pub fn lost() -> Self {
        Self { is_lost: true, ..Self::bytes(200, Vec::new()) }
    }

    pub fn endless(byte: u8) -> Self {
        Self { is_endless: true, ..Self::bytes(200, vec![byte; 256 * 1024]) }
    }

    pub fn value(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    fn write(&self, stream: &mut TcpStream) -> bool {
        if self.is_lost {
            return false;
        }
        if self.is_endless {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            while stream.write_all(&self.body).is_ok() {}
            return false;
        }
        let retry_after = self.retry_after.map(|seconds| format!("Retry-After: {seconds}\r\n")).unwrap_or_default();
        let head = format!("HTTP/1.1 {} Status\r\n{retry_after}Content-Length: {}\r\n\r\n", self.status, self.body.len());
        stream.write_all(&[head.as_bytes(), &self.body].concat()).is_ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Empty,
    Legacy,
}

#[derive(Clone)]
struct Held {
    item: WireItem,
    seq: u64,
}

/// What an account has on the server
#[derive(Clone)]
pub struct Vault {
    pub state: State,
    pub generation: u64,
    pub key_id: String,
    pub wrapped_key: String,
    /// How often that was written, which its time goes by
    pub key_writes: u32,
    items: BTreeMap<(String, String), Held>,
    pub blobs: BTreeMap<String, Vec<u8>>,
    pub inbox: Vec<Value>,
    /// The copy that a device is making
    pub moving: Option<Moving>,
    /// The highest generation that any copy of it was to have
    highest: u64,
    seq: u64,
}

impl Vault {
    fn new(generation: u64, key_id: &str) -> Self {
        Self {
            state: State::Ready,
            generation,
            key_id: key_id.to_string(),
            wrapped_key: "opaque".to_string(),
            key_writes: 1,
            items: BTreeMap::new(),
            blobs: BTreeMap::new(),
            inbox: Vec::new(),
            moving: None,
            highest: generation,
            seq: 0,
        }
    }

    /// Opaque to a client, so it needn't be a time
    pub fn key_updated_at(&self) -> String {
        format!("write {}", self.key_writes)
    }

    /// Have another device wrap the key anew.
    pub fn wrap(&mut self, wrapped_key: &str) {
        self.wrapped_key = wrapped_key.to_string();
        self.key_writes += 1;
    }

    /// Delete everything, as a user can.
    pub fn empty(&mut self, at_least: u64) {
        let writes = self.key_writes;
        *self = Self { state: State::Empty, key_writes: writes, ..Self::new((self.generation + 1).max(at_least + 1), "") };
    }

    pub fn held(&self, kind: &str, id: &str) -> Option<&WireItem> {
        self.items.get(&(kind.to_string(), id.to_string())).map(|held| &held.item)
    }

    /// Put an item there whatever it was built on, at the end of the sequence.
    pub fn plant(&mut self, item: WireItem) {
        self.seq += 1;
        self.items.insert((item.kind.clone(), item.id.clone()), Held { item, seq: self.seq });
    }

    /// Lose an item, without a trace.
    pub fn lose(&mut self, kind: &str, id: &str) {
        self.items.remove(&(kind.to_string(), id.to_string()));
    }

    /// Have an item as it was in `earlier`, or not at all, as if it had never been pushed since.
    pub fn undo(&mut self, earlier: &Vault, kind: &str, id: &str) {
        let name = (kind.to_string(), id.to_string());
        match earlier.items.get(&name) {
            Some(held) => self.items.insert(name, held.clone()),
            None => self.items.remove(&name),
        };
    }

    /// Everything it has, in the order it came
    pub fn all(&self) -> Vec<WireItem> {
        self.after(0).into_iter().map(|held| held.item.clone()).collect()
    }

    /// Where a cursor of this vault is. None if it has given none like it
    fn place(&self, cursor: &str) -> Option<u64> {
        let (generation, seq) = cursor.strip_prefix("v2.")?.split_once('.')?;
        let (generation, seq): (u64, u64) = (generation.parse().ok()?, seq.parse().ok()?);
        (generation == self.generation && seq <= self.seq).then_some(seq)
    }

    fn after(&self, seq: u64) -> Vec<&Held> {
        let mut held: Vec<&Held> = self.items.values().filter(|held| held.seq > seq).collect();
        held.sort_by_key(|held| held.seq);
        held
    }

    fn drop_versions_of(&mut self, note_id: &str) {
        self.items.retain(|_, held| held.item.kind != "version" || held.item.note_id.as_deref() != Some(note_id));
    }

    fn put_blob(&mut self, id: &str, data: Vec<u8>) {
        self.blobs.insert(id.to_string(), data);
        let mut naming: Vec<&mut Held> = self.items.values_mut().filter(|held| held.item.blobs.iter().any(|blob| blob == id)).collect();
        naming.sort_by_key(|held| held.seq);
        for held in naming {
            self.seq += 1;
            held.seq = self.seq;
        }
    }
}

type IsBad = Box<dyn Fn(&WireItem) -> bool + Send>;

pub struct Store {
    vaults: Vec<Vault>,
    /// By the devices' API keys
    devices: HashMap<String, usize>,
    /// Over its quota: takes deletions, and what it holds already
    pub is_full: bool,
    /// Its administrator lets no account have a first key
    pub is_switched_off: bool,
    pub upload_limit: usize,
    /// Most items in an answer to a pull, if that is less than what was asked for
    pub page_limit: usize,
    /// What its only account is synced with, until that is moved
    pub old: Option<OldServer>,
    /// Items that it refuses with a 400, by themselves or with others
    pub is_bad: IsBad,
    /// And those that it finds too large for a new copy
    pub is_too_large: IsBad,
    /// Its clock, by which a move is abandoned
    pub minutes: u32,
    /// Most entries in a page of what a new copy has, how large that may become, and a file in it
    pub list_limit: usize,
    pub copy_quota: usize,
    pub file_limit: usize,
}

type Before = Box<dyn FnMut(&Seen) -> Option<Answer> + Send>;
type After = Box<dyn FnMut(&Seen, Answer) -> Answer + Send>;

struct Shared {
    store: Mutex<Store>,
    before: Mutex<Option<Before>>,
    after: Mutex<Option<After>>,
    seen: Mutex<Vec<Seen>>,
    /// Requests that have arrived, and whose answer isn't made yet
    at_work: AtomicUsize,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone)]
pub struct FakeServer {
    pub endpoint: String,
    shared: Arc<Shared>,
}

impl FakeServer {
    pub fn new() -> Self {
        let (listener, endpoint) = local_server();
        let shared = Arc::new(Shared {
            store: Mutex::new(Store {
                vaults: Vec::new(), devices: HashMap::new(), is_full: false, is_switched_off: false, upload_limit: 5 * MB, page_limit: 500,
                old: None, is_bad: Box::new(|_| false), is_too_large: Box::new(|_| false), minutes: 0, list_limit: usize::MAX,
                copy_quota: usize::MAX, file_limit: 100 * MB,
            }),
            before: Mutex::default(),
            after: Mutex::default(),
            seen: Mutex::default(),
            at_work: AtomicUsize::new(0),
        });
        let serving = shared.clone();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                let shared = serving.clone();
                std::thread::spawn(move || serve(&shared, stream));
            }
        });
        Self { endpoint, shared }
    }

    /// A new account with a vault
    pub fn account(&self) -> TestAccount {
        self.account_of(1, KEY_ID)
    }

    pub fn account_of(&self, generation: u64, key_id: &str) -> TestAccount {
        let mut store = self.store();
        store.vaults.push(Vault::new(generation, key_id));
        let index = store.vaults.len() - 1;
        self.device(&mut store, index)
    }

    /// A new account that has nothing yet
    pub fn empty_account(&self) -> TestAccount {
        let account = self.account_of(0, "");
        self.vault(&account, |vault| vault.state = State::Empty);
        account
    }

    /// The server's only account, from before sealed sync
    pub fn old_account(&self) -> TestAccount {
        let account = self.account_of(0, "");
        self.vault(&account, |vault| vault.state = State::Legacy);
        self.store().old = Some(OldServer::default());
        account
    }

    /// Another device of an account
    pub fn another(&self, account: &TestAccount) -> TestAccount {
        let mut store = self.store();
        let index = store.devices[&account.api_key];
        self.device(&mut store, index)
    }

    fn device(&self, store: &mut Store, index: usize) -> TestAccount {
        let api_key = format!("{}-{}", store.devices.len() + 1, made_up());
        store.devices.insert(api_key.clone(), index);
        let vault = &store.vaults[index];
        TestAccount {
            endpoint: self.endpoint.clone(), api_key, generation: vault.generation, key_id: vault.key_id.clone(),
            user_id: format!("50000000-0000-4000-8000-{index:012}"),
        }
    }

    pub fn store(&self) -> MutexGuard<'_, Store> {
        locked(&self.shared.store)
    }

    /// Look at what an account has, or change it behind the clients' backs.
    pub fn vault<T>(&self, account: &TestAccount, act: impl FnOnce(&mut Vault) -> T) -> T {
        let mut store = self.store();
        let index = store.devices[&account.api_key];
        act(&mut store.vaults[index])
    }

    pub fn revoke(&self, account: &TestAccount) {
        self.store().devices.remove(&account.api_key);
    }

    /// Answer in place of the server, before anything is stored.
    pub fn before(&self, answer: impl FnMut(&Seen) -> Option<Answer> + Send + 'static) {
        *locked(&self.shared.before) = Some(Box::new(answer));
    }

    /// See an answer before the client does, to change or lose it.
    pub fn after(&self, answer: impl FnMut(&Seen, Answer) -> Answer + Send + 'static) {
        *locked(&self.shared.after) = Some(Box::new(answer));
    }

    /// Behave again.
    pub fn behave(&self) {
        *locked(&self.shared.before) = None;
        *locked(&self.shared.after) = None;
    }

    /// Have a request that was on its way get there after all.
    pub fn send(&self, late: &Seen) {
        assert!(answer(&mut self.store(), late).status < 300);
    }

    /// Whether it does nothing for a request that somebody doesn't wait for any more.
    pub fn is_at_rest(&self) -> bool {
        self.shared.at_work.load(Ordering::SeqCst) == 0
    }

    /// Every request that arrived since this was last asked, in order
    pub fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut locked(&self.shared.seen))
    }
}

fn serve(shared: &Shared, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    while let Some(request) = read_request(&mut stream) {
        let (path, query) = request.path.split_once('?').unwrap_or((&request.path, ""));
        let request = Seen {
            method: request.method.clone(),
            path: path.to_string(),
            query: reqwest::Url::parse(&format!("http://host/?{query}")).unwrap().query_pairs().into_owned().collect(),
            api_key: request.header("Authorization").unwrap_or_default().replace("Bearer ", ""),
            if_match: request.header("If-Match").map(str::to_string),
            format: request.header("Jottery-Format").map(str::to_string),
            body: request.body,
        };
        shared.at_work.fetch_add(1, Ordering::SeqCst);
        locked(&shared.seen).push(request.clone());
        let given = locked(&shared.before).as_mut().and_then(|before| before(&request));
        let mut answer = given.unwrap_or_else(|| answer(&mut locked(&shared.store), &request));
        if let Some(after) = locked(&shared.after).as_mut() {
            answer = after(&request, answer);
        }
        shared.at_work.fetch_sub(1, Ordering::SeqCst);
        if !answer.write(&mut stream) {
            return;
        }
    }
    leave_no_port_waiting(&stream);
}

/// The client has closed this connection. Closed as usual here too, it would keep a port of the
/// client's for half a minute, and the random devices make so many that a Mac has none left.
fn leave_no_port_waiting(stream: &TcpStream) {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd as _;
        let reset = libc::linger { l_onoff: 1, l_linger: 0 };
        // Safety: the socket is open, and the option is read from a value of its own size
        unsafe {
            let size = std::mem::size_of_val(&reset) as libc::socklen_t;
            libc::setsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, (&raw const reset).cast(), size);
        }
    }
    #[cfg(not(unix))]
    let _ = stream;
}

fn answer(store: &mut Store, request: &Seen) -> Answer {
    let Some(index) = store.devices.get(&request.api_key).copied() else {
        return Answer::refused(401);
    };
    if let Some(answer) = store.old.as_mut().and_then(|old| old.answer(request)) {
        return answer;
    }
    let vault = &store.vaults[index];
    match request.path.as_str() {
        "/api/v1/sync/status" => {
            return Answer::json(json!({ "clientId": request.api_key, "deviceName": "test", "serverLastModified": "", "noteCount": 0 }));
        }
        "/api/v1/inbox" => return Answer::json(json!(vault.inbox)),
        "/api/v2/vault" => {
            let ready = |value: &str| if vault.state == State::Ready { json!(value) } else { Value::Null };
            return Answer::json(json!({
                "state": match vault.state { State::Ready => "ready", State::Empty => "empty", State::Legacy => "legacy" },
                "generation": vault.generation, "keyId": ready(&vault.key_id), "wrappedKey": ready(&vault.wrapped_key),
                "keyUpdatedAt": ready(&vault.key_updated_at()), "move": vault.moving.as_ref().map(|moving| moving.told(&request.api_key)), "sealedSync": !store.is_switched_off,
            }));
        }
        "/api/v2/vault/key" => return put_key(store, index, request),
        _ => {}
    }
    if let Some(answer) = moving::answer(store, index, request) {
        return answer;
    }

    let vault = &store.vaults[index];
    let body = if request.method == "POST" { request.json() } else { Value::Null };
    let named = |field: &str| body[field].as_str().map(str::to_string).or_else(|| request.query.get(field).cloned());
    let generation = body["generation"].as_u64().or_else(|| request.query.get("generation")?.parse().ok());
    if vault.state != State::Ready || generation != Some(vault.generation) || named("keyId").as_ref() != Some(&vault.key_id) {
        return Answer::coded(409, "vault_changed");
    }

    let decoded = |part: &str| percent_decoded(part);
    let route: Vec<&str> = request.path.trim_start_matches("/api/v2/").split('/').collect();
    match (request.method.as_str(), route.as_slice()) {
        ("PUT", ["blobs", id]) => put_blob(store, index, &decoded(id), &request.body),
        ("GET", ["blobs", id]) => vault.blobs.get(&decoded(id))
            .map_or(Answer::refused(404), |data| Answer::bytes(200, data.clone())),
        ("GET", ["items", kind, id]) => vault.held(kind, &decoded(id))
            .map_or(Answer::refused(404), |item| Answer::json(json!(item))),
        ("POST", ["sync", "push"]) => push(store, index, request.items()),
        ("POST", ["sync", "pull"]) => pull(vault, body["cursor"].as_str().unwrap_or(""), (body["limit"].as_u64().unwrap_or(100) as usize).min(store.page_limit)),
        _ => Answer::refused(404),
    }
}

fn put_key(store: &mut Store, index: usize, request: &Seen) -> Answer {
    let (body, is_switched_off) = (request.json(), store.is_switched_off);
    let vault = &mut store.vaults[index];
    let (Some(generation), Some(key_id), Some(wrapped_key)) = (body["generation"].as_u64(), body["keyId"].as_str(), body["wrappedKey"].as_str()) else {
        return Answer::refused(400);
    };
    if generation == 0 || generation >= 1 << 53 || !is_rev(key_id) || wrapped_key.is_empty() {
        return Answer::refused(400);
    }
    if wrapped_key.len() > 8192 {
        return Answer::refused(413);
    }
    let replace = body["replace"].as_bool();
    if replace.is_none() && request.if_match.is_none() {
        return Answer::refused(400);
    }
    let is_first = request.if_match.is_none() && replace == Some(false);
    if is_first && vault.state == State::Empty && generation >= vault.generation {
        if is_switched_off {
            return Answer::coded(403, "sealed_sync_off");
        }
        (vault.state, vault.generation, vault.key_id) = (State::Ready, generation, key_id.to_string());
    } else {
        if vault.state != State::Ready || (generation, key_id) != (vault.generation, vault.key_id.as_str()) {
            return Answer::coded(409, "vault_changed");
        }
        let is_over_another = request.if_match.as_ref().is_some_and(|at| at.trim_matches('"') != vault.key_updated_at());
        if is_first || is_over_another {
            return Answer::coded(409, "key_changed");
        }
    }
    vault.wrap(wrapped_key);
    Answer::json(json!({ "generation": generation, "keyUpdatedAt": vault.key_updated_at() }))
}

pub fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((first, after)) = rest.split_first() {
        let code = (*first == b'%').then(|| u8::from_str_radix(std::str::from_utf8(after.get(..2)?).ok()?, 16).ok()).flatten();
        bytes.push(code.unwrap_or(*first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8(bytes).unwrap()
}

// ---------------------------------------------------------------- What it takes

fn data_length(data: &str) -> usize {
    data.len() / 4 * 3 - data.bytes().rev().take_while(|byte| *byte == b'=').count()
}

fn size_of(item: &WireItem) -> usize {
    let ancestors = json!(item.ancestors).to_string().len();
    let blobs: BTreeSet<&String> = if item.gone { BTreeSet::new() } else { item.blobs.iter().collect() };
    let links: usize = blobs.iter().map(|blob| 2 * (36 + item.kind.len() + item.id.len() + blob.len())).sum();
    data_length(&item.data) + ancestors + links
}

fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)
}

fn is_rev(rev: &str) -> bool {
    rev.len() == 22 && rev.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

/// The status that an item by itself is refused with
fn fault_of(item: &WireItem) -> Option<u16> {
    let is_kind = !item.kind.is_empty() && item.kind.len() <= 20 && item.kind.bytes().all(|byte| byte.is_ascii_lowercase());
    let is_good = is_kind
        && is_id(&item.id)
        && item.note_id.as_deref().is_none_or(is_id)
        && (item.kind != "version" || (item.note_id.is_some() && !item.gone))
        && is_rev(&item.rev)
        && item.ancestors.iter().all(|rev| is_rev(rev))
        && item.blobs.iter().all(|id| is_id(id))
        && STANDARD.decode(&item.data).is_ok_and(|data| data.len() >= 29);
    if !is_good {
        return Some(400);
    }
    (data_length(&item.data) > MAX_ITEM_BYTES).then_some(413)
}

fn push(store: &mut Store, index: usize, items: Vec<WireItem>) -> Answer {
    if items.len() > 1000 {
        return Answer::refused(413);
    }
    if let Some(status) = items.iter().find_map(fault_of) {
        return Answer::refused(status);
    }
    let names: HashSet<(&str, &str)> = items.iter().map(|item| (item.kind.as_str(), item.id.as_str())).collect();
    if names.len() < items.len() || items.iter().any(|item| (store.is_bad)(item)) {
        return Answer::refused(400);
    }
    if items.len() > 1 && items.iter().map(size_of).sum::<usize>() > store.upload_limit {
        return Answer::refused(413);
    }

    let vault = &store.vaults[index];
    let stores = |vault: &Vault, item: &WireItem| match vault.held(&item.kind, &item.id) {
        _ if item.kind == "version" => vault.held("version", &item.id).is_none(),
        Some(head) => head.rev != item.rev && item.ancestors.contains(&head.rev),
        None => true,
    };
    // All of a request or nothing. What it would skip doesn't count
    let is_live = |id: &str| {
        let pushed = items.iter().find(|item| item.kind == "note" && item.id == id);
        pushed.or(vault.held("note", id)).is_some_and(|note| !note.gone)
    };
    if store.is_full && items.iter().any(|item| !item.gone && stores(vault, item) && item.note_id.as_deref().is_none_or(is_live)) {
        return Answer::coded(507, "storage_quota_exceeded");
    }

    let vault = &mut store.vaults[index];
    let (mut accepted, mut rejected, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    let (versions, others): (Vec<_>, Vec<_>) = items.into_iter().partition(|item| item.kind == "version");
    for item in others.into_iter().chain(versions) {
        let is_version = item.kind == "version";
        let has_note = || vault.held("note", item.note_id.as_deref().unwrap_or("")).is_some_and(|note| !note.gone);
        if stores(vault, &item) {
            if is_version && !has_note() {
                skipped.push(item);
                continue;
            }
            if item.gone && item.kind == "note" {
                vault.drop_versions_of(&item.id);
            }
            let blobs: BTreeSet<String> = if item.gone { BTreeSet::new() } else { item.blobs.iter().cloned().collect() };
            vault.plant(WireItem { blobs: blobs.into_iter().collect(), ..item.clone() });
        }
        let head = vault.held(&item.kind, &item.id).unwrap();
        if is_version || head.rev == item.rev {
            accepted.push(head.clone());
        } else {
            rejected.push(item);
        }
    }

    let missing: BTreeSet<&String> = accepted.iter().flat_map(|item| &item.blobs).filter(|id| !vault.blobs.contains_key(*id)).collect();
    Answer::json(json!({
        "accepted": accepted.iter().map(|item| json!({ "kind": item.kind, "id": item.id, "rev": item.rev })).collect::<Vec<_>>(),
        "rejected": rejections(vault, &rejected),
        "skipped": skipped.iter().map(|item| json!({ "kind": item.kind, "id": item.id })).collect::<Vec<_>>(),
        "missingBlobs": missing.into_iter().take(1000).collect::<Vec<_>>(),
    }))
}

/// Each with the server's copy and the version that both have, as far as one reply goes
fn rejections(vault: &Vault, rejected: &[WireItem]) -> Vec<Value> {
    let (mut size, mut is_over) = (0, false);
    rejected.iter().enumerate()
        .map(|(index, item)| {
            let head = vault.held(&item.kind, &item.id).unwrap();
            let theirs: HashSet<&String> = std::iter::once(&head.rev).chain(&head.ancestors).collect();
            let versions: Vec<&WireItem> = vault.after(0).into_iter().map(|held| &held.item)
                .filter(|other| other.kind == "version" && other.note_id.as_ref() == Some(&item.id))
                .collect();
            let ancestor = std::iter::once(&item.rev).chain(&item.ancestors)
                .filter(|rev| item.kind == "note" && theirs.contains(rev))
                .find_map(|rev| versions.iter().find(|version| version.rev == *rev));
            size += size_of(head) + ancestor.map_or(0, |ancestor| size_of(ancestor));
            is_over |= index > 0 && size > PAGE_BYTES;
            let mut rejection = json!({ "kind": item.kind, "id": item.id });
            if !is_over {
                rejection["head"] = json!(head);
                if let Some(ancestor) = ancestor {
                    rejection["ancestor"] = json!(ancestor);
                }
            }
            rejection
        })
        .collect()
}

fn put_blob(store: &mut Store, index: usize, id: &str, data: &[u8]) -> Answer {
    if data.len() > store.upload_limit {
        return Answer::refused(413);
    }
    if data.len() < 29 {
        return Answer::refused(400);
    }
    let vault = &mut store.vaults[index];
    if vault.blobs.contains_key(id) {
        return Answer::bytes(200, Vec::new());
    }
    if store.is_full {
        return Answer::coded(507, "storage_quota_exceeded");
    }
    vault.put_blob(id, data.to_vec());
    Answer::bytes(201, Vec::new())
}

fn pull(vault: &Vault, cursor: &str, limit: usize) -> Answer {
    let from = vault.place(cursor).unwrap_or(0);
    let waiting = vault.after(from);
    let mut size = 0;
    let page: Vec<&&Held> = waiting.iter()
        .take(limit.clamp(1, 500))
        .enumerate()
        .take_while(|(index, held)| {
            size += size_of(&held.item);
            *index == 0 || size <= PAGE_BYTES
        })
        .map(|(_, held)| held)
        .collect();
    let remaining = waiting.len() - page.len();
    Answer::json(json!({
        "items": page.iter().map(|held| &held.item).collect::<Vec<_>>(),
        "nextCursor": format!("v2.{}.{}", vault.generation, page.last().map_or(from, |held| held.seq)),
        "hasMore": remaining > 0,
        "remaining": remaining,
        "inboxCount": vault.inbox.len(),
    }))
}
