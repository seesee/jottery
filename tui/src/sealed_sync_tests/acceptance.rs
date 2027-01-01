//! What a server of version 2 answers (docs/sync-protocol.md, "How a push is judged" and what
//! goes with it), as cases that run against any server: the one that these tests use, and, with
//! the ignored test at the end, the real one, so that the two can't come to differ.

use std::collections::BTreeSet;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use super::server::{FakeServer, TestAccount, WireItem};
use crate::crypto::sealed::new_token;

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Clone)]
struct Name {
    kind: String,
    id: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Clone)]
struct Accepted {
    kind: String,
    id: String,
    rev: String,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Rejected {
    kind: String,
    id: String,
    head: Option<WireItem>,
    ancestor: Option<WireItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushReply {
    accepted: Vec<Accepted>,
    rejected: Vec<Rejected>,
    skipped: Vec<Name>,
    missing_blobs: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    items: Vec<WireItem>,
    next_cursor: String,
    has_more: bool,
    remaining: usize,
    inbox_count: usize,
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn bytes(length: usize) -> String {
    STANDARD.encode(vec![0; length])
}

fn note() -> WireItem {
    WireItem {
        kind: "note".to_string(), id: uuid(), note_id: None, rev: new_token(), ancestors: vec![], blobs: vec![],
        gone: false, data: bytes(29),
    }
}

fn of_kind(kind: &str) -> WireItem {
    WireItem { kind: kind.to_string(), ..note() }
}

fn gone() -> WireItem {
    WireItem { gone: true, ..note() }
}

fn version_of(note: &WireItem) -> WireItem {
    WireItem { note_id: Some(note.id.clone()), rev: note.rev.clone(), ..of_kind("version") }
}

/// The same item after a change
fn next(item: &WireItem) -> WireItem {
    let ancestors = std::iter::once(&item.rev).chain(&item.ancestors).cloned().collect();
    WireItem { rev: new_token(), ancestors, ..item.clone() }
}

fn name(item: &WireItem) -> Name {
    Name { kind: item.kind.clone(), id: item.id.clone() }
}

fn names<'a>(items: impl IntoIterator<Item = &'a WireItem>) -> BTreeSet<Name> {
    items.into_iter().map(name).collect()
}

/// Requests as they are, with nothing of the client in between
pub struct TestDevice {
    account: TestAccount,
    client: Client,
}

impl TestDevice {
    pub fn new(account: TestAccount) -> Self {
        Self { account, client: Client::builder().no_proxy().build().unwrap() }
    }

    fn ask(&self, method: &str, path: &str, body: Option<Vec<u8>>) -> (u16, Vec<u8>) {
        let is_file = path.contains("/blobs/");
        let mut request = self.client
            .request(method.parse().unwrap(), format!("{}{path}", self.account.endpoint))
            .bearer_auth(&self.account.api_key)
            .header("Content-Type", if is_file { "application/octet-stream" } else { "application/json" });
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().unwrap();
        (response.status().as_u16(), response.bytes().unwrap().to_vec())
    }

    fn post(&self, path: &str, mut body: Value) -> (u16, Vec<u8>) {
        for (field, value) in [("generation", json!(self.account.generation)), ("keyId", json!(self.account.key_id))] {
            if body[field].is_null() {
                body[field] = value;
            }
        }
        self.ask("POST", path, Some(body.to_string().into_bytes()))
    }

    fn pushing(&self, items: &[&WireItem]) -> u16 {
        self.post("/api/v2/sync/push", json!({ "items": items })).0
    }

    fn push(&self, items: &[&WireItem]) -> PushReply {
        let (status, body) = self.post("/api/v2/sync/push", json!({ "items": items }));
        assert_eq!(status, 200);
        serde_json::from_slice(&body).unwrap()
    }

    fn takes(&self, items: &[&WireItem]) {
        is_accepted(self.push(items), items);
    }

    fn page(&self, cursor: &str, limit: usize) -> Page {
        let (status, body) = self.post("/api/v2/sync/pull", json!({ "cursor": cursor, "limit": limit }));
        assert_eq!(status, 200);
        serde_json::from_slice(&body).unwrap()
    }

    fn all(&self) -> Vec<WireItem> {
        let mut page = self.page("", 100);
        let mut items = page.items;
        while page.has_more {
            page = self.page(&page.next_cursor, 100);
            items.append(&mut page.items);
        }
        items
    }

    fn vault(&self) -> Value {
        serde_json::from_slice(&self.ask("GET", "/api/v2/vault", None).1).unwrap()
    }

    fn put_key(&self, wrapped_key: &str, replace: Option<bool>, if_match: Option<&String>) -> (u16, Vec<u8>) {
        let mut body = json!({ "generation": self.account.generation, "keyId": self.account.key_id, "wrappedKey": wrapped_key });
        if let Some(replace) = replace {
            body["replace"] = json!(replace);
        }
        let mut request = self.client.put(format!("{}/api/v2/vault/key", self.account.endpoint)).bearer_auth(&self.account.api_key).json(&body);
        if let Some(at) = if_match {
            request = request.header("If-Match", at);
        }
        let response = request.send().unwrap();
        (response.status().as_u16(), response.bytes().unwrap().to_vec())
    }

    fn query(&self) -> String {
        format!("?generation={}&keyId={}", self.account.generation, self.account.key_id)
    }

    fn item(&self, kind: &str, id: &str) -> Option<WireItem> {
        let (status, body) = self.ask("GET", &format!("/api/v2/items/{kind}/{id}{}", self.query()), None);
        (status != 404).then(|| serde_json::from_slice(&body).unwrap())
    }

    fn put(&self, id: &str, data: Vec<u8>) -> u16 {
        self.ask("PUT", &format!("/api/v2/blobs/{id}{}", self.query()), Some(data)).0
    }

    fn get(&self, id: &str) -> (u16, Vec<u8>) {
        self.ask("GET", &format!("/api/v2/blobs/{id}{}", self.query()), None)
    }
}

fn is_accepted(reply: PushReply, items: &[&WireItem]) {
    assert_eq!((reply.rejected, reply.skipped), (vec![], vec![]));
    let expected: BTreeSet<Accepted> = items.iter()
        .map(|item| Accepted { kind: item.kind.clone(), id: item.id.clone(), rev: item.rev.clone() })
        .collect();
    assert_eq!(reply.accepted.len(), items.len());
    assert_eq!(reply.accepted.into_iter().collect::<BTreeSet<_>>(), expected);
}

fn code(reply: (u16, Vec<u8>)) -> (u16, String) {
    let body: Value = serde_json::from_slice(&reply.1).unwrap();
    (reply.0, body["code"].as_str().unwrap_or("").to_string())
}

type Case = (&'static str, fn(&TestDevice));

const CASES: &[Case] = &[
    ("takes what it has none of, a deletion too", |server| {
        let items = [note(), of_kind("search"), gone(), of_kind("later")];
        server.takes(&items.each_ref());
        assert_eq!(server.all(), items);
    }),
    ("takes the same revision again, which changes nothing", |server| {
        let items = [note(), of_kind("search"), gone()];
        let version = version_of(&items[0]);
        server.push(&[&items[0], &items[1], &items[2], &version]);
        let cursor = server.page("", 100).next_cursor;
        // Whatever else it says, as a revision is one state
        let again = [&items[0], &items[1], &items[2], &version]
            .map(|item| WireItem { data: bytes(40), ancestors: vec![new_token()], ..item.clone() });
        server.takes(&again.each_ref());
        assert_eq!(server.page(&cursor, 100).items, []);
        assert_eq!(server.item("note", &items[0].id).as_ref(), Some(&items[0]));
    }),
    ("takes what is built on its copy, however far back, and moves it to the end", |server| {
        let (first, other) = (note(), note());
        server.push(&[&first, &other]);
        let edited = WireItem { ancestors: vec![new_token(), new_token(), first.rev.clone()], ..next(&first) };
        server.takes(&[&edited]);
        assert_eq!(server.all(), [other, edited]);
    }),
    ("rejects anything else with its copy, for every kind", |server| {
        for held in [note(), of_kind("search"), gone()] {
            server.push(&[&held]);
            let reply = server.push(&[&WireItem { rev: new_token(), ancestors: vec![new_token()], gone: false, ..held.clone() }]);
            assert_eq!((reply.accepted, reply.skipped, reply.missing_blobs), (vec![], vec![], vec![]));
            let expected = Rejected { kind: held.kind.clone(), id: held.id.clone(), head: Some(held.clone()), ancestor: None };
            assert_eq!(reply.rejected, [expected]);
            assert_eq!(server.item(&held.kind, &held.id), Some(held));
        }
    }),
    ("takes an edit built on a deletion, and rejects a deletion that isn't built on its copy", |server| {
        let first = note();
        server.push(&[&first]);
        let reply = server.push(&[&WireItem { id: first.id.clone(), ..gone() }]);
        assert_eq!(reply.rejected[0].head.as_ref(), Some(&first));
        let deleted = WireItem { gone: true, ..next(&first) };
        server.takes(&[&deleted]);
        let back = WireItem { gone: false, ..next(&deleted) };
        server.takes(&[&back]);
        assert_eq!(server.all(), [back]);
    }),
    ("drops the versions of a deleted note, and tells of them no more", |server| {
        let (first, other) = (note(), note());
        let (mine, another) = (version_of(&first), version_of(&other));
        server.push(&[&first, &other, &mine, &another]);
        let deleted = WireItem { gone: true, ..next(&first) };
        server.push(&[&deleted]);
        assert_eq!(server.item("version", &mine.id), None);
        assert_eq!(names(&server.all()), names([&first, &other, &another]));
        // Even once it is back, until a device sends them again
        server.push(&[&WireItem { gone: false, ..next(&deleted) }]);
        assert_eq!(server.item("version", &mine.id), None);
        server.takes(&[&mine]);
    }),
    ("keeps a version that it has, and says which", |server| {
        let first = note();
        let held = version_of(&first);
        server.push(&[&first, &held]);
        let reply = server.push(&[&WireItem { rev: new_token(), ..held.clone() }]);
        assert_eq!(reply.accepted, [Accepted { kind: held.kind.clone(), id: held.id.clone(), rev: held.rev.clone() }]);
        assert_eq!(server.item("version", &held.id), Some(held));
    }),
    ("takes a version with its note in any order, and with one that it rejects", |server| {
        let first = note();
        let version = version_of(&first);
        server.takes(&[&version, &first]);
        let second = version_of(&first);
        let reply = server.push(&[&second, &WireItem { id: first.id.clone(), ..note() }]);
        assert_eq!(reply.accepted.iter().map(|item| &item.id).collect::<Vec<_>>(), [&second.id]);
        assert_eq!(reply.rejected.iter().map(|item| &item.id).collect::<Vec<_>>(), [&first.id]);
    }),
    ("skips a version whose note it lacks, or has as deleted", |server| {
        let deleted = gone();
        server.push(&[&deleted]);
        let versions = [version_of(&note()), version_of(&deleted)];
        let reply = server.push(&versions.each_ref());
        assert_eq!(reply.skipped.into_iter().collect::<BTreeSet<_>>(), names(&versions));
        assert_eq!((reply.accepted, reply.rejected), (vec![], vec![]));
    }),
    ("gives the newest version that both sides have in their history", |server| {
        let base = note();
        let shared = next(&base);
        let theirs = next(&shared);
        let versions = [version_of(&base), version_of(&shared), version_of(&theirs)];
        server.push(&[&theirs, &versions[0], &versions[1], &versions[2]]);
        let reply = server.push(&[&next(&shared)]);
        let expected = Rejected {
            kind: "note".to_string(), id: base.id.clone(), head: Some(theirs), ancestor: Some(versions[1].clone()),
        };
        assert_eq!(reply.rejected, [expected]);
        // One that came with the push counts, and one that only the pushed side has doesn't
        let mine = next(&base);
        assert_eq!(server.push(&[&mine, &version_of(&mine)]).rejected[0].ancestor.as_ref(), Some(&versions[0]));
    }),
    ("names the files it lacks of what it took, and only of that", |server| {
        let mut files = [uuid(), uuid(), uuid()];
        files.sort();
        assert_eq!(server.put(&files[1], vec![0; 29]), 201);
        let named = WireItem { blobs: [2, 1, 0, 2].map(|index: usize| files[index].clone()).to_vec(), ..note() };
        let lacking = [files[0].clone(), files[2].clone()];
        assert_eq!(server.push(&[&named, &WireItem { blobs: vec![uuid()], ..gone() }]).missing_blobs, lacking);
        assert_eq!(server.item("note", &named.id).unwrap().blobs, files);
        // Again, for one that it held already
        assert_eq!(server.push(&[&named]).missing_blobs, lacking);
        assert!(server.push(&[&WireItem { id: named.id.clone(), blobs: vec![uuid()], ..note() }]).missing_blobs.is_empty());
    }),
    ("names a thousand files at most", |server| {
        let mut blobs: Vec<String> = (0..1001).map(|_| uuid()).collect();
        blobs.sort();
        assert_eq!(server.push(&[&WireItem { blobs: blobs.clone(), ..note() }]).missing_blobs, blobs[..1000]);
    }),
    ("keeps the first file of an id", |server| {
        let id = uuid();
        assert_eq!(server.get(&id).0, 404);
        assert_eq!(server.put(&id, vec![7; 30]), 201);
        assert_eq!(server.put(&id, vec![0; 29]), 200);
        assert_eq!(server.get(&id), (200, vec![7; 30]));
        assert_eq!(server.put(&uuid(), vec![0; 28]), 400);
    }),
    ("sends the items that name a late file again", |server| {
        let file = uuid();
        let (named, other) = (WireItem { blobs: vec![file.clone()], ..note() }, note());
        let version = WireItem { blobs: vec![file.clone()], ..version_of(&named) };
        server.push(&[&named, &version, &other]);
        let cursor = server.page("", 100).next_cursor;
        server.put(&file, vec![0; 29]);
        let again = server.page(&cursor, 100);
        assert_eq!(names(&again.items), names([&named, &version]));
        server.put(&file, vec![0; 29]);
        assert_eq!(server.page(&again.next_cursor, 100).items, []);
    }),
    ("pages in the order things came, and starts afresh from a cursor it can't use", |server| {
        let items: Vec<WireItem> = (0..5).map(|_| note()).collect();
        for item in &items {
            server.push(&[item]);
        }
        let first = server.page("", 2);
        assert_eq!((&first.items[..], first.has_more, first.remaining, first.inbox_count), (&items[..2], true, 3, 0));
        let second = server.page(&first.next_cursor, 2);
        assert_eq!((&second.items[..], second.has_more, second.remaining), (&items[2..4], true, 1));
        let third = server.page(&second.next_cursor, 2);
        assert_eq!((&third.items[..], third.has_more, third.remaining), (&items[4..], false, 0));
        for cursor in ["nonsense", "17", "v2.99.1", "v2.1.999999"] {
            assert_eq!(server.page(cursor, 2).items, items[..2], "{cursor}");
        }
    }),
    ("ends a page at 16 MiB, and leaves out the copies that would pass it", |server| {
        let large: Vec<WireItem> = (0..3).map(|_| WireItem { data: bytes(9 * 1024 * 1024), ..note() }).collect();
        for item in &large {
            server.push(&[item]);
        }
        let page = server.page("", 100);
        assert_eq!((names(&page.items), page.has_more, page.remaining), (names(&large[..1]), true, 2));
        let others: Vec<WireItem> = large.iter().map(|item| WireItem { id: item.id.clone(), ..note() }).collect();
        let rejected = server.push(&others.iter().collect::<Vec<_>>()).rejected;
        assert_eq!(rejected.iter().filter(|item| item.head.is_some()).count(), 1);
        let without = rejected.iter().find(|item| item.head.is_none()).unwrap();
        let alone = server.push(&[&WireItem { id: without.id.clone(), ..note() }]);
        assert_eq!(alone.rejected[0].head.as_ref().map(|head| &head.id), Some(&without.id));
    }),
    ("refuses what breaks a rule, and stores none of the request", |server| {
        let good = note();
        let bad = [
            of_kind("Note"), of_kind(""),
            WireItem { id: String::new(), ..note() }, WireItem { id: "a\nb".to_string(), ..note() }, WireItem { id: "a".repeat(201), ..note() },
            WireItem { rev: "short".to_string(), ..note() }, WireItem { ancestors: vec!["short".to_string()], ..note() },
            WireItem { blobs: vec![String::new()], ..note() },
            WireItem { data: bytes(28), ..note() }, WireItem { data: "!".to_string(), ..note() },
            of_kind("version"), WireItem { gone: true, ..version_of(&good) },
        ];
        for item in &bad {
            assert_eq!(server.pushing(&[&good, item]), 400, "{item:?}");
        }
        assert_eq!(server.pushing(&[&good, &good]), 400);
        let many: Vec<WireItem> = (0..1001).map(|_| note()).collect();
        assert_eq!(server.pushing(&many.iter().collect::<Vec<_>>()), 413);
        // Five MiB for a request, but one item always goes
        let large = [(); 2].map(|()| WireItem { data: bytes(3 * 1024 * 1024), ..note() });
        assert_eq!(server.pushing(&large.each_ref()), 413);
        assert_eq!(server.all(), []);
        server.takes(&[&WireItem { data: bytes(6 * 1024 * 1024), ..note() }]);
        assert_eq!(server.put(&uuid(), vec![0; 5 * 1024 * 1024 + 1]), 413);
    }),
    ("refuses another generation or key", |server| {
        let changed = (409, "vault_changed".to_string());
        for (generation, key_id) in [(2, server.account.key_id.clone()), (1, "A".repeat(22))] {
            let vault = json!({ "generation": generation, "keyId": key_id, "items": [note()], "cursor": "" });
            assert_eq!(code(server.post("/api/v2/sync/push", vault.clone())), changed);
            assert_eq!(code(server.post("/api/v2/sync/pull", vault)), changed);
            let query = format!("?generation={generation}&keyId={key_id}");
            assert_eq!(code(server.ask("GET", &format!("/api/v2/items/note/x{query}"), None)), changed);
            assert_eq!(code(server.ask("PUT", &format!("/api/v2/blobs/x{query}"), Some(vec![0; 29]))), changed);
        }
    }),
    ("wraps the key anew only over what was asked for", |server| {
        let refused = |status, code: &str| (status, code.to_string());
        let time = server.vault()["keyUpdatedAt"].as_str().unwrap().to_string();
        assert_eq!(code(server.put_key("new", None, Some(&"another time".to_string()))), refused(409, "key_changed"));
        assert_eq!(code(server.put_key("new", Some(false), None)), refused(409, "key_changed"));
        assert_eq!(server.put_key("new", None, None).0, 400);
        assert_eq!(server.put_key("", Some(true), None).0, 400);
        assert_eq!(server.put_key(&"x".repeat(8193), Some(true), None).0, 413);
        assert_eq!(server.vault()["keyUpdatedAt"], time);

        let (status, body) = server.put_key("new", None, Some(&time));
        let reply: Value = serde_json::from_slice(&body).unwrap();
        let vault = server.vault();
        assert_eq!((status, &reply["generation"], &vault["wrappedKey"]), (200, &json!(1), &json!("new")));
        assert_eq!(reply["keyUpdatedAt"], vault["keyUpdatedAt"]);
        assert_ne!(vault["keyUpdatedAt"], time);
        // If-Match goes before replace
        assert_eq!(code(server.put_key("newer", Some(true), Some(&time))), refused(409, "key_changed"));
        assert_eq!(server.put_key(&"x".repeat(8192), Some(true), None).0, 200);

        for (generation, key_id) in [(2, server.account.key_id.clone()), (1, "A".repeat(22))] {
            for replace in [true, false] {
                let body = json!({ "generation": generation, "keyId": key_id, "wrappedKey": "new", "replace": replace });
                assert_eq!(code(server.ask("PUT", "/api/v2/vault/key", Some(body.to_string().into_bytes()))), refused(409, "vault_changed"));
            }
        }
    }),
];

// ---------------------------------------------------------------- Moving an account

impl TestDevice {
    /// With the status that it's to have, and what came with that
    fn says(&self, method: &str, path: &str, body: Value, status: u16) -> Value {
        let body = (!body.is_null()).then(|| body.to_string().into_bytes());
        let (answered, reply) = self.ask(method, path, body);
        assert_eq!(answered, status, "{method} {path}: {}", String::from_utf8_lossy(&reply));
        serde_json::from_slice(&reply).unwrap_or_default()
    }

    fn is_refused(&self, method: &str, path: &str, body: Value, status: u16, with: &str) -> Value {
        let reply = self.says(method, path, body, status);
        assert_eq!(reply["code"].as_str().unwrap_or(""), with, "{method} {path}");
        reply
    }

    fn start_move(&self) -> String {
        self.says("POST", "/api/v2/vault/next", json!({}), 201)["moveId"].as_str().unwrap().to_string()
    }

    fn send(&self, move_id: &str, items: &[&WireItem]) {
        self.says("PUT", "/api/v2/vault/next/items", json!({ "moveId": move_id, "items": items }), 204);
    }

    fn send_file(&self, move_id: &str, id: &str) -> u16 {
        self.ask("PUT", &format!("/api/v2/vault/next/blobs/{id}?moveId={move_id}"), Some(vec![7; 40])).0
    }

    /// What is in the new copy, in pages
    fn listed(&self) -> (BTreeSet<Accepted>, BTreeSet<String>) {
        let (mut items, mut blobs, mut after) = (BTreeSet::new(), BTreeSet::new(), String::new());
        loop {
            let page = self.says("GET", &format!("/api/v2/vault/next{after}"), Value::Null, 200);
            items.extend(serde_json::from_value::<Vec<Accepted>>(page["items"].clone()).unwrap());
            blobs.extend(serde_json::from_value::<Vec<String>>(page["blobs"].clone()).unwrap());
            match page["after"].as_str() {
                Some(next) => after = format!("?after={next}"),
                None => return (items, blobs),
            }
        }
    }

    /// What goes with a commit, as the account and the copy are now
    fn commit_of(&self, move_id: &str, key_id: &str) -> Value {
        let (items, blobs) = self.listed();
        let vault = self.vault();
        let is_sealed = vault["state"] == "ready";
        let (read_up_to, key_updated_at) = if is_sealed {
            let account = TestAccount { generation: vault["generation"].as_u64().unwrap(), key_id: vault["keyId"].as_str().unwrap().to_string(), ..self.account.clone() };
            (TestDevice::new(account).page("", 500).next_cursor, vault["keyUpdatedAt"].clone())
        } else {
            let old_key = self.ask("GET", "/api/v1/auth/wrapped-key", None);
            let at = serde_json::from_slice::<Value>(&old_key.1).unwrap()["updatedAt"].clone();
            (self.old_page("")["nextCursor"].as_str().unwrap().to_string(), at)
        };
        json!({
            "moveId": move_id, "keyId": key_id, "wrappedKey": "new", "keyUpdatedAt": key_updated_at, "items": items.len(), "blobs": blobs.len(),
            "readUpTo": read_up_to, "leftBehind": { "items": [], "blobs": [] },
        })
    }

    fn commit(&self, commit: &Value, status: u16, with: &str) -> Value {
        self.is_refused("POST", COMMIT, commit.clone(), status, with)
    }

    fn old_page(&self, cursor: &str) -> Value {
        self.says("POST", "/api/v1/sync/pull", json!({ "cursor": cursor, "knownAttachmentIds": [], "knownNoteIds": [], "limit": 500 }), 200)
    }

    fn old_push(&self, what: Value) -> Value {
        let mut body = json!({ "notes": [], "deletions": [], "attachments": [], "versions": [], "savedSearches": [] });
        body.as_object_mut().unwrap().extend(what.as_object().unwrap().clone());
        self.says("POST", "/api/v1/sync/push", body, 200)
    }
}

const COMMIT: &str = "/api/v2/vault/next/commit";

fn with(value: &Value, field: &str, to: Value) -> Value {
    let mut changed = value.clone();
    changed[field] = to;
    changed
}

type MoveCase = (&'static str, fn([&TestDevice; 2]));

/// Each has two devices of an account that is `ready`, and has nothing in it
const MOVE_CASES: &[MoveCase] = &[
    ("gives a device its own move again, and no other one", |[one, two]| {
        assert_eq!(one.vault()["move"], Value::Null);
        one.says("GET", "/api/v2/vault/next", Value::Null, 404);
        let started = one.says("POST", "/api/v2/vault/next", json!({ "takeOver": false }), 201);
        assert!(started["generation"].as_u64().unwrap() > one.account.generation);
        assert_eq!(one.says("POST", "/api/v2/vault/next", json!({ "takeOver": true }), 201), started);
        for take_over in [false, true] {
            let refusal = two.is_refused("POST", "/api/v2/vault/next", json!({ "takeOver": take_over }), 409, "move_in_progress");
            assert!(refusal["device"].is_string() && refusal["lastActivity"].is_string());
        }
        assert_eq!((&one.vault()["move"]["mine"], &two.vault()["move"]["mine"]), (&json!(true), &json!(false)));
        for body in [json!({ "takeOver": null }), json!("text")] {
            one.says("POST", "/api/v2/vault/next", body, 400);
        }
    }),
    ("lists what has arrived, whatever that is, and replaces it", |[one, _]| {
        let id = one.start_move();
        assert_eq!(one.listed(), Default::default());
        let (first, search, deleted) = (note(), of_kind("search"), gone());
        let items = [&version_of(&note()), &first, &search, &deleted, &of_kind("later")];
        one.send(&id, &items);
        let edited = WireItem { rev: new_token(), ..first.clone() };
        one.send(&id, &[&edited]);
        let files = [uuid(), uuid()];
        assert_eq!([one.send_file(&id, &files[0]), one.send_file(&id, &files[1]), one.send_file(&id, &files[0])], [201, 201, 200]);
        let expected = [items[0], &edited, items[2], items[3], items[4]];
        let (items, blobs) = one.listed();
        assert_eq!(items, expected.iter().map(|item| Accepted { kind: item.kind.clone(), id: item.id.clone(), rev: item.rev.clone() }).collect());
        assert_eq!(blobs, files.into_iter().collect());
        for after in ["", "nothing"] {
            one.says("GET", &format!("/api/v2/vault/next?after={after}"), Value::Null, 400);
        }
        assert_eq!(one.all(), [], "the one in use is as it was");
    }),
    ("lists more than fits in a page", |[one, _]| {
        let id = one.start_move();
        let items: Vec<WireItem> = (0..2001).map(|_| note()).collect();
        for part in items.chunks(1000) {
            one.send(&id, &part.iter().collect::<Vec<_>>());
        }
        assert_eq!(one.send_file(&id, &uuid()), 201);
        let page = one.says("GET", "/api/v2/vault/next", Value::Null, 200);
        assert!(page["items"].as_array().unwrap().len() == 2000 && page["blobs"] == json!([]) && page["after"].is_string());
        let (items, blobs) = one.listed();
        assert_eq!((items.len(), blobs.len()), (2001, 1));
    }),
    ("refuses items that are bad or too many, and all with them", |[one, _]| {
        let id = one.start_move();
        let (good, many) = (note(), (0..1001).map(|_| note()).collect::<Vec<_>>());
        let send = |items: Vec<&WireItem>, status| {
            one.says("PUT", "/api/v2/vault/next/items", json!({ "moveId": id, "items": items }), status);
        };
        send(vec![&good, &good], 400);
        send(vec![&good, &WireItem { rev: "short".to_string(), ..note() }], 400);
        send(vec![&good, &WireItem { note_id: None, ..version_of(&good) }], 400);
        send(many.iter().collect(), 413);
        assert_eq!(one.ask("PUT", &format!("/api/v2/vault/next/blobs/{}?moveId={id}", uuid()), Some(vec![7; 28])).0, 400);
        assert_eq!(one.listed(), Default::default());
    }),
    ("knows no move but the one that it gave this device", |[one, two]| {
        let id = one.start_move();
        for (device, id) in [(one, "another"), (two, id.as_str())] {
            device.is_refused("PUT", "/api/v2/vault/next/items", json!({ "moveId": id, "items": [note()] }), 409, "move_lost");
            assert_eq!(device.send_file(id, &uuid()), 409);
            device.is_refused("DELETE", &format!("/api/v2/vault/next?moveId={id}"), Value::Null, 409, "move_lost");
            device.commit(&json!({
                "moveId": id, "keyId": new_token(), "wrappedKey": "new", "items": 0, "blobs": 0, "readUpTo": "",
            }), 409, "move_lost");
        }
        one.says("DELETE", &format!("/api/v2/vault/next?moveId={id}"), Value::Null, 204);
        one.is_refused("DELETE", &format!("/api/v2/vault/next?moveId={id}"), Value::Null, 409, "move_lost");
        assert_eq!(one.vault()["move"], Value::Null);
        assert_ne!(two.start_move(), id);
    }),
    ("switches only to a copy of all there is", |[one, two]| {
        let (first, second) = (WireItem { blobs: vec![uuid()], ..note() }, note());
        let versions = [version_of(&first), version_of(&second)];
        one.push(&[&first, &second, &versions[0], &versions[1]]);
        one.put(&first.blobs[0], vec![7; 40]);
        let id = one.start_move();
        let key_id = new_token();

        // In the order in which it looks
        let commit = one.commit_of(&id, &key_id);
        for bad in [with(&commit, "keyId", json!("short")), with(&commit, "wrappedKey", json!("")), with(&commit, "keyId", json!(one.account.key_id))] {
            one.commit(&bad, 400, "");
        }
        one.commit(&with(&commit, "wrappedKey", json!("x".repeat(8193))), 413, "");
        let wrong = with(&with(&commit, "items", json!(1)), "readUpTo", json!(""));
        one.commit(&with(&wrong, "keyUpdatedAt", json!("then")), 409, "key_changed");
        one.commit(&with(&wrong, "keyUpdatedAt", Value::Null), 409, "key_changed");
        one.commit(&wrong, 409, "copy_changed");
        assert!(one.commit(&with(&commit, "items", json!(1)), 409, "copy_incomplete")["absent"].is_null());

        let lacks = |names: &[&WireItem], blobs: &[&String]| {
            let refusal = one.commit(&one.commit_of(&id, &key_id), 409, "copy_incomplete");
            let absent: BTreeSet<Name> = serde_json::from_value::<Vec<Name>>(refusal["absent"]["items"].clone()).unwrap().into_iter().collect();
            assert_eq!((absent, &refusal["absent"]["blobs"]), (self::names(names.iter().copied()), &json!(blobs)));
        };
        let file = &first.blobs[0];
        lacks(&[&first, &second, &versions[0], &versions[1]], &[file]);
        one.send(&id, &[&WireItem { rev: new_token(), ..first.clone() }, &versions[0]]);
        lacks(&[&second, &versions[1]], &[file]);
        assert_eq!(one.send_file(&id, file), 201);
        // The versions of a note that is gone there aren't missing
        one.send(&id, &[&WireItem { gone: true, ..second.clone() }]);
        assert_eq!(one.send_file(&id, &uuid()), 201);

        // Whatever comes to the one in use meanwhile has to be read
        let commit = one.commit_of(&id, &key_id);
        let third = note();
        two.push(&[&third]);
        one.commit(&commit, 409, "copy_changed");
        let commit = one.commit_of(&id, &key_id);
        let left = json!({ "items": [{ "kind": "note", "id": third.id }, { "kind": "note", "id": "never there" }], "blobs": ["nor this"] });
        let done = one.commit(&with(&commit, "leftBehind", left), 200, "");
        let vault = one.vault();
        assert_eq!((&vault["generation"], &vault["keyUpdatedAt"]), (&done["generation"], &done["keyUpdatedAt"]));
        assert_eq!((&vault["keyId"], &vault["wrappedKey"], &vault["move"]), (&json!(key_id), &json!("new"), &Value::Null));
        assert_eq!(two.pushing(&[&note()]), 409, "nothing goes to the one before");

        // Once more, whatever else it says: it's known by its key
        let again = json!({ "moveId": id, "keyId": key_id, "wrappedKey": "another", "items": 0, "blobs": 0, "readUpTo": "" });
        assert_eq!(one.commit(&again, 200, ""), done);
        one.commit(&with(&again, "keyId", json!(new_token())), 409, "move_lost");

        let account = TestAccount { generation: done["generation"].as_u64().unwrap(), key_id, ..two.account.clone() };
        let moved = TestDevice::new(account);
        assert_eq!(names(&moved.all()), names([&first, &second, &versions[0]]));
        assert_eq!(moved.get(file), (200, vec![7; 40]));
    }),
    ("leaves files that nothing names in no doubt", |[one, _]| {
        let (file, first) = (uuid(), note());
        one.push(&[&first]);
        one.put(&file, vec![7; 40]);
        let id = one.start_move();
        one.send(&id, &[&first]);
        let commit = one.commit_of(&id, &new_token());
        assert_eq!(one.commit(&commit, 409, "copy_incomplete")["absent"], json!({ "items": [], "blobs": [file] }));
        one.commit(&with(&commit, "leftBehind", json!({ "blobs": [file] })), 200, "");
    }),
    ("has a late file for a note as a change", |[one, two]| {
        let first = WireItem { blobs: vec![uuid()], ..note() };
        one.push(&[&first]);
        let id = one.start_move();
        one.send(&id, &[&first]);
        let commit = one.commit_of(&id, &new_token());
        two.put(&first.blobs[0], vec![7; 40]);
        one.commit(&commit, 409, "copy_changed");
    }),
];

/// The same, of an account from before sealed sync that has nothing yet
const OLD_MOVE_CASES: &[MoveCase] = &[
    ("switches from the old format only to a copy of all there is", |[one, two]| {
        let time = "2026-01-01T00:00:00+00:00";
        let (id, deleted, search, file) = (uuid(), uuid(), uuid(), uuid());
        let old_note = |id: &str| json!({
            "id": id, "createdAt": time, "modifiedAt": time, "content": "{}", "tags": [], "attachments": [], "pinned": false, "archived": false,
            "locked": false, "deleted": false, "version": 1,
        });
        let version = json!({
            "versionKey": format!("{id}:1"), "noteId": id, "version": 1, "createdAt": time, "syncedAt": time, "content": "{}", "tags": [],
            "attachments": [], "reason": "sync",
        });
        let named = json!([{ "id": file, "filename": "{}", "mimeType": "text/plain", "size": 3, "data": file }]);
        two.old_push(json!({
            "notes": [with(&old_note(&id), "attachments", named), old_note(&deleted)], "versions": [version], "attachments": [{ "id": file, "data": bytes(40) }],
            "savedSearches": [{ "id": search, "name": "{}", "query": "{}", "order": 1, "createdAt": time, "modifiedAt": time, "deleted": false, "version": 1 }],
        }));
        two.old_push(json!({ "deletions": [{ "id": deleted, "deletedAt": time }] }));
        one.says("GET", "/api/v1/auth/wrapped-key", Value::Null, 404);
        let key = json!({ "blob": "old", "kdfVersion": 1, "kdfIterations": 1_000_000, "replace": false });
        two.says("PUT", "/api/v1/auth/wrapped-key", key.clone(), 200);

        assert_eq!(one.vault()["state"], "legacy");
        let page = one.old_page("");
        let count = |field: &str| page[field].as_array().unwrap().len();
        assert_eq!(["notes", "versions", "savedSearches", "deletions"].map(count), [1, 1, 1, 1]);
        assert!(page["hasMore"] == json!(false) && page["nextCursor"].is_string());
        assert_eq!(one.says("GET", &format!("/api/v1/sync/attachments/{file}"), Value::Null, 200)["data"], json!(bytes(40)));

        let move_id = one.start_move();
        let key_id = new_token();
        let commit = one.commit_of(&move_id, &key_id);
        one.commit(&with(&commit, "keyUpdatedAt", Value::Null), 409, "key_changed");
        two.says("PUT", "/api/v1/auth/wrapped-key", with(&key, "replace", json!(true)), 200);
        one.commit(&commit, 409, "key_changed");
        let commit = one.commit_of(&move_id, &key_id);
        one.commit(&with(&commit, "readUpTo", json!("")), 409, "copy_changed");
        let absent = one.commit(&commit, 409, "copy_incomplete")["absent"].clone();
        let absent_items: BTreeSet<Name> = serde_json::from_value::<Vec<Name>>(absent["items"].clone()).unwrap().into_iter().collect();
        let named = |kind: &str, id: &str| Name { kind: kind.to_string(), id: id.to_string() };
        let all = [named("note", &id), named("note", &deleted), named("version", &format!("{id}:1")), named("search", &search)];
        assert_eq!((absent_items, &absent["blobs"]), (all.into_iter().collect(), &json!([file])));

        let first = WireItem { id: id.clone(), ..note() };
        let items = [&first, &WireItem { id: format!("{id}:1"), ..version_of(&first) }, &WireItem { id: deleted, ..gone() }, &WireItem { id: search, ..of_kind("search") }];
        one.send(&move_id, &items);
        one.send_file(&move_id, &file);
        let commit = one.commit_of(&move_id, &key_id);
        two.old_push(json!({ "notes": [old_note(&uuid())] }));
        one.commit(&commit, 409, "copy_changed");
        let commit = one.commit_of(&move_id, &key_id);
        let absent = one.commit(&commit, 409, "copy_incomplete")["absent"].clone();
        one.commit(&with(&commit, "leftBehind", absent), 200, "");

        for (method, path, body) in [
            ("POST", "/api/v1/sync/pull", json!({ "cursor": "", "knownAttachmentIds": [], "knownNoteIds": [] })),
            ("GET", "/api/v1/auth/wrapped-key", Value::Null), ("GET", &format!("/api/v1/sync/attachments/{file}"), Value::Null),
        ] {
            one.is_refused(method, path, body, 426, "update_required");
        }
    }),
];

fn run_moves(cases: &[MoveCase], mut account: impl FnMut() -> [TestAccount; 2]) {
    for (name, case) in cases {
        eprintln!("{name}");
        let [one, two] = account().map(TestDevice::new);
        case([&one, &two]);
    }
}

#[test]
fn an_account_moves_at_the_server_of_these_tests_as_the_protocol_says() {
    run_moves(MOVE_CASES, || {
        let server = FakeServer::new();
        let account = server.account();
        [account.clone(), server.another(&account)]
    });
    run_moves(OLD_MOVE_CASES, || {
        let server = FakeServer::new();
        let account = server.old_account();
        [account.clone(), server.another(&account)]
    });
}

/// `SEALED_SERVER_MOVES` names a file with two devices of each of as many accounts as there are
/// cases. All of them have nothing yet.
#[test]
#[ignore = "needs a real server"]
fn an_account_moves_at_the_real_server_in_the_same_way() {
    let file = std::env::var("SEALED_SERVER_MOVES").unwrap();
    let accounts: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let accounts = std::cell::RefCell::new(accounts.into_iter());
    let next = || accounts.borrow_mut().next().unwrap();
    run_moves(MOVE_CASES, || {
        let key_id = new_token();
        let both = [next(), next()].map(|account| TestAccount { generation: 1, key_id: key_id.clone(), ..account });
        assert_eq!(TestDevice::new(both[0].clone()).put_key("first", Some(false), None).0, 200);
        both
    });
    run_moves(OLD_MOVE_CASES, || [next(), next()]);
}

#[test]
fn the_server_of_these_tests_answers_as_the_protocol_says() {
    let server = FakeServer::new();
    for (name, case) in CASES {
        eprintln!("{name}");
        case(&TestDevice::new(server.account()));
    }
}

/// `SEALED_SERVER_ACCOUNTS` names a file with a list of accounts, one for each case, that are
/// `ready` and have nothing in them.
#[test]
#[ignore = "needs a real server"]
fn the_real_server_answers_the_same() {
    let file = std::env::var("SEALED_SERVER_ACCOUNTS").unwrap();
    let accounts: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert!(accounts.len() >= CASES.len());
    for ((name, case), account) in CASES.iter().zip(accounts) {
        eprintln!("{name}");
        case(&TestDevice::new(account));
    }
}

/// `SEALED_SERVER_DEVICES` names a file with two devices of one account that has no vault yet.
/// Its `generation` and `keyId` don't matter.
#[test]
#[ignore = "needs a real server"]
fn two_real_clients_agree_through_the_real_server() {
    use super::device::{id, Account};
    use crate::change_tests::vault::Choice;
    use crate::crypto::sealed::{generate_sync_key, SyncKeys};

    let file = std::env::var("SEALED_SERVER_DEVICES").unwrap();
    let mut on_server: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let sync_key = *generate_sync_key();
    let key_id = SyncKeys::derive(&sync_key).key_id().to_string();
    for device in &mut on_server {
        (device.generation, device.key_id) = (1, key_id.clone());
    }
    let made = Client::new().put(format!("{}/api/v2/vault/key", on_server[0].endpoint)).bearer_auth(&on_server[0].api_key)
        .json(&json!({ "generation": 1, "keyId": key_id, "wrappedKey": "not a real wrapped key", "replace": false })).send().unwrap();
    assert!(made.status().is_success(), "{}", made.status());
    // Only the devices speak to the real one
    let account = Account::existing(&FakeServer::new(), on_server[0].clone(), sync_key);
    let (one, two) = (account.device_as(on_server[0].clone()), account.device_as(on_server[1].clone()));
    let both = || {
        for device in [&one, &two, &one, &two] {
            let outcome = device.sync();
            assert!(outcome.unverified.is_empty() && outcome.held_back.is_empty() && outcome.lost_by_server.is_empty());
        }
    };

    for number in 1..=6 {
        one.write(&id(number), &format!("Note {number}"));
    }
    one.edit(&id(1), "Edited, with a version");
    let file = one.attach(&id(2), "A file");
    one.save_search("Work");
    both();
    assert_eq!(two.text(&id(1)), "Edited, with a version");
    assert_eq!(two.history_texts(&id(1)), one.history_texts(&id(1)));
    assert_eq!(two.file_text(&file).as_deref(), Some("A file"));
    assert_eq!(two.search_names(), one.search_names());

    // Both change one note, and each choice settles it for both
    for (number, choice, expected) in [(1, Choice::Mine, "Two"), (3, Choice::Servers, "One"), (4, Choice::Both, "Two")] {
        one.edit(&id(number), "One");
        two.edit(&id(number), "Two");
        one.sync();
        assert_eq!(two.sync().conflicts.len(), 1);
        assert_eq!(two.conflict_text(&id(number)).as_deref(), Some("One"));
        two.settle(&id(number), choice);
        both();
        assert_eq!(one.text(&id(number)), two.text(&id(number)));
        assert_eq!(one.text(&id(number)), expected);
    }

    // An edit beats a deletion, and a deletion what was only read
    one.purge(&id(5));
    two.edit(&id(5), "Still wanted");
    one.purge(&id(6));
    both();
    assert_eq!(one.text(&id(5)), "Still wanted");
    assert!(two.note(&id(6)).deleted_elsewhere);

    // Longer than a chain, with a sync now and then
    for save in 1..=130 {
        one.retype(&id(2), &format!("Save {save}"));
        if save % 40 == 0 {
            one.sync();
        }
    }
    both();
    assert_eq!(two.text(&id(2)), "Save 130");
    one.bin(&id(2));
    both();
    assert!(two.note(&id(2)).deleted);
    two.restore(&id(2));
    both();
    assert!(!one.note(&id(2)).deleted);

    // Somebody new gets all of it
    let new = account.device_as(on_server[1].clone());
    new.sync();
    for note in one.notes().list(false, &one.key).unwrap() {
        assert_eq!((new.text(&note.id), new.note(&note.id).content_hash), (note.content, note.content_hash));
    }
}

/// `SEALED_SERVER_KEYS` names a file with two devices of each of four accounts that have nothing
/// yet, one after the other, with the accounts' `userId`.
#[test]
#[ignore = "needs a real server"]
fn the_first_key_an_owed_key_and_the_situation_go_by_the_real_server() {
    let file = std::env::var("SEALED_SERVER_KEYS").unwrap();
    let devices: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert!(super::keys::through_a_server(devices.try_into().unwrap()));
}

#[test]
fn the_first_key_an_owed_key_and_the_situation_go_by_the_server_of_these_tests() {
    let server = FakeServer::new();
    let devices = (0..4).flat_map(|_| {
        let account = server.empty_account();
        [account.clone(), server.another(&account)]
    });
    super::keys::through_a_server(devices.collect::<Vec<_>>().try_into().unwrap());
}

/// `SEALED_SERVER_JOINING` names a file with two devices of an account that has nothing yet, with
/// its `userId`.
#[test]
#[ignore = "needs a real server"]
fn two_devices_join_at_once_through_the_real_server() {
    let file = std::env::var("SEALED_SERVER_JOINING").unwrap();
    let devices: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    super::joining::entering::at_once_through_a_server(devices.try_into().unwrap());
}

#[test]
fn two_devices_join_at_once_through_the_server_of_these_tests() {
    let server = FakeServer::new();
    let account = server.empty_account();
    let other = server.another(&account);
    super::joining::entering::at_once_through_a_server([account, other]);
}

/// `SEALED_SERVER_WHOLE_MOVE` names a file with two devices of an account that has nothing yet, with its `userId`.
#[test]
#[ignore = "needs a real server"]
fn two_devices_move_an_account_at_once_through_the_real_server() {
    let file = std::env::var("SEALED_SERVER_WHOLE_MOVE").unwrap();
    let devices: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    super::moving::whole::by_two_devices(devices.try_into().unwrap());
}

#[test]
fn two_devices_move_an_account_at_once_through_the_server_of_these_tests() {
    let server = FakeServer::new();
    let account = server.old_account();
    let other = server.another(&account);
    super::moving::whole::by_two_devices([account, other]);
}

/// `SEALED_SERVER_LARGE` names a file with an account that has nothing yet, with its `userId`.
#[test]
#[ignore = "takes long, measures, and needs a real server"]
fn a_large_account_moves_through_the_real_server() {
    let file = std::env::var("SEALED_SERVER_LARGE").unwrap();
    let devices: Vec<TestAccount> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    super::moving::whole::measured(&devices[0], 20_000, 500);
}
