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
