//! What the server has of a move, and its routes (docs/sync-protocol.md, "Moving an account").

use std::collections::{BTreeMap, BTreeSet};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};

use super::{fault_of, is_id, is_rev, percent_decoded, size_of, Answer, Held, Seen, State, Store, Vault, WireItem, MB};
use crate::test_support::made_up;

const PAGE_ENTRIES: usize = 2000;
const IDLE_MINUTES: u32 = 15;

type Name = (String, String);

/// A copy that is being made
#[derive(Clone)]
pub struct Moving {
    pub id: String,
    /// Its API key
    device: String,
    pub generation: u64,
    pub items: BTreeMap<Name, WireItem>,
    pub blobs: BTreeMap<String, Vec<u8>>,
    /// In minutes of the server's clock
    active_at: u32,
}

impl Moving {
    pub fn size(&self) -> usize {
        self.items.values().map(size_of).sum::<usize>() + self.blobs.values().map(Vec::len).sum::<usize>()
    }

    /// As `GET /vault` has it
    pub fn told(&self, to: &str) -> Value {
        json!({
            "device": name_of(&self.device), "startedAt": time(0), "lastActivity": time(self.active_at), "mine": self.device == to,
        })
    }
}

fn name_of(api_key: &str) -> String {
    format!("device {}", api_key.split('-').next().unwrap())
}

fn time(minutes: u32) -> String {
    let start: DateTime<Utc> = "2026-12-30T12:00:00.123456Z".parse().unwrap();
    (start + Duration::minutes(minutes.into())).to_rfc3339()
}

fn bad_request() -> Answer {
    Answer::refused(400)
}

fn no_body(status: u16) -> Answer {
    Answer::bytes(status, Vec::new())
}

pub fn answer(store: &mut Store, index: usize, request: &Seen) -> Option<Answer> {
    let route = request.path.strip_prefix("/api/v2/vault/next")?;
    Some(match (request.method.as_str(), route) {
        ("POST", "") => start(store, index, request),
        ("GET", "") => list(store, index, request),
        ("DELETE", "") => give_up(store, index, request),
        ("PUT", "/items") => put_items(store, index, request),
        ("POST", "/commit") => commit(store, index, request),
        ("PUT", route) => put_blob(store, index, &percent_decoded(route.trim_start_matches("/blobs/")), request),
        _ => Answer::refused(404),
    })
}

fn start(store: &mut Store, index: usize, request: &Seen) -> Answer {
    let body = request.json();
    let takes_over = match &body["takeOver"] {
        Value::Bool(takes_over) => *takes_over,
        Value::Null if body.is_object() && !body.as_object().unwrap().contains_key("takeOver") => false,
        _ => return bad_request(),
    };
    if store.is_switched_off {
        return Answer::coded(403, "sealed_sync_off");
    }
    let now = store.minutes;
    let vault = &mut store.vaults[index];
    if vault.state == State::Empty {
        vault.moving = None;
        return Answer::coded(409, "vault_changed");
    }
    if let Some(other) = &mut vault.moving {
        if other.device == request.api_key {
            other.active_at = now;
            return started(other);
        }
        if !takes_over || now < other.active_at + IDLE_MINUTES {
            let (device, active_at) = (name_of(&other.device), time(other.active_at));
            let refusal = json!({ "error": "refused", "code": "move_in_progress", "device": device, "lastActivity": active_at });
            return Answer::bytes(409, refusal.to_string().into_bytes());
        }
    }
    let generation = vault.highest.max(vault.generation) + 1;
    if generation >= 1 << 53 {
        return bad_request();
    }
    vault.highest = generation;
    let moving = Moving {
        id: format!("move-{generation}-{}", made_up()), device: request.api_key.clone(), generation, items: BTreeMap::new(), blobs: BTreeMap::new(), active_at: now,
    };
    let answer = started(&moving);
    vault.moving = Some(moving);
    answer
}

fn started(moving: &Moving) -> Answer {
    Answer { status: 201, ..Answer::json(json!({ "moveId": moving.id, "generation": moving.generation })) }
}

fn list(store: &Store, index: usize, request: &Seen) -> Answer {
    let after: Option<Vec<String>> = match request.query.get("after") {
        None => Some(vec![String::new(), String::new()]),
        Some(after) => URL_SAFE_NO_PAD.decode(after).ok().and_then(|place| serde_json::from_slice(&place).ok()),
    };
    let Some(after) = after else { return bad_request() };
    let Some(moving) = store.vaults[index].moving.as_ref().filter(|moving| moving.device == request.api_key) else {
        return Answer::refused(404);
    };
    // The files come after every item
    let after_item = |name: &Name| after.len() == 2 && *name > (after[0].clone(), after[1].clone());
    let after_blob = |id: &String| after.len() == 2 || *id > after[0];
    let most = store.list_limit.min(PAGE_ENTRIES);
    let items: Vec<&WireItem> = moving.items.iter().filter(|(name, _)| after_item(name)).map(|(_, item)| item).take(most + 1).collect();
    let blobs: Vec<&String> = moving.blobs.keys().filter(|id| after_blob(id)).take(most + 1 - items.len()).collect();
    let has_more = items.len() + blobs.len() > most;
    let shown = (items.len().min(most), blobs.len().min(most - items.len().min(most)));
    let (items, blobs) = (&items[..shown.0], &blobs[..shown.1]);
    let last = match (blobs.last(), items.last()) {
        (Some(id), _) => json!([id]),
        (None, Some(item)) => json!([item.kind, item.id]),
        (None, None) => Value::Null,
    };
    Answer::json(json!({
        "moveId": moving.id, "generation": moving.generation,
        "items": items.iter().map(|item| json!({ "kind": item.kind, "id": item.id, "rev": item.rev })).collect::<Vec<_>>(),
        "blobs": blobs, "after": has_more.then(|| URL_SAFE_NO_PAD.encode(last.to_string())),
    }))
}

/// The move that a request names, if the device has it. That counts as a sign of life
fn held<'a>(vault: &'a mut Vault, request: &Seen, move_id: Option<&str>, now: u32) -> Option<&'a mut Moving> {
    let moving = vault.moving.as_mut().filter(|moving| moving.device == request.api_key && Some(moving.id.as_str()) == move_id)?;
    moving.active_at = now;
    Some(moving)
}

fn lost() -> Answer {
    Answer::coded(409, "move_lost")
}

fn give_up(store: &mut Store, index: usize, request: &Seen) -> Answer {
    let Some(move_id) = request.query.get("moveId") else { return bad_request() };
    let vault = &mut store.vaults[index];
    if held(vault, request, Some(move_id), store.minutes).is_none() {
        return lost();
    }
    vault.moving = None;
    no_body(204)
}

fn put_items(store: &mut Store, index: usize, request: &Seen) -> Answer {
    let (body, items) = (request.json(), request.items());
    if !body["moveId"].is_string() || body["items"].as_array().is_none_or(|sent| sent.len() != items.len()) {
        return bad_request();
    }
    if items.len() > 1000 {
        return Answer::refused(413);
    }
    if let Some(status) = items.iter().find_map(fault_of) {
        return Answer::refused(status);
    }
    let names: BTreeSet<(&str, &str)> = items.iter().map(|item| (item.kind.as_str(), item.id.as_str())).collect();
    if names.len() < items.len() || items.iter().any(|item| (store.is_bad)(item)) {
        return bad_request();
    }
    if items.iter().any(|item| (store.is_too_large)(item)) {
        return Answer::refused(413);
    }
    let (now, quota, limit) = (store.minutes, store.copy_quota, store.upload_limit.max(16 * MB));
    let Some(moving) = held(&mut store.vaults[index], request, body["moveId"].as_str(), now) else { return lost() };
    if items.len() > 1 && items.iter().map(size_of).sum::<usize>() > limit {
        return Answer::refused(413);
    }
    let mut grown = moving.clone();
    for item in items {
        let blobs: BTreeSet<String> = if item.gone { BTreeSet::new() } else { item.blobs.iter().cloned().collect() };
        grown.items.insert((item.kind.clone(), item.id.clone()), WireItem { blobs: blobs.into_iter().collect(), ..item });
    }
    if grown.size() > quota {
        return Answer::coded(507, "storage_quota_exceeded");
    }
    *moving = grown;
    no_body(204)
}

fn put_blob(store: &mut Store, index: usize, id: &str, request: &Seen) -> Answer {
    let (now, quota, limit) = (store.minutes, store.copy_quota, store.file_limit);
    if !is_id(id) || request.body.len() < 29 {
        return bad_request();
    }
    let Some(moving) = held(&mut store.vaults[index], request, request.query.get("moveId").map(String::as_str), now) else { return lost() };
    if request.body.len() > limit {
        return Answer::refused(413);
    }
    if moving.blobs.contains_key(id) {
        return no_body(200);
    }
    if moving.size() + request.body.len() > quota {
        return Answer::coded(507, "storage_quota_exceeded");
    }
    moving.blobs.insert(id.to_string(), request.body.clone());
    no_body(201)
}

fn commit(store: &mut Store, index: usize, request: &Seen) -> Answer {
    let body = request.json();
    let text = |field: &str| body[field].as_str();
    let (Some(move_id), Some(key_id), Some(wrapped_key), Some(items), Some(blobs), Some(read_up_to)) =
        (text("moveId"), text("keyId"), text("wrappedKey"), body["items"].as_u64(), body["blobs"].as_u64(), text("readUpTo"))
    else {
        return bad_request();
    };
    let names = |list: &Value| list.as_array().into_iter().flatten().cloned().collect::<Vec<_>>();
    let left_items = names(&body["leftBehind"]["items"]);
    let left_blobs = names(&body["leftBehind"]["blobs"]);
    if !is_rev(key_id) || wrapped_key.is_empty() || left_items.iter().any(|name| !name["kind"].is_string() || !name["id"].is_string()) {
        return bad_request();
    }
    if wrapped_key.len() > 8192 || [&body["leftBehind"]["items"], &body["leftBehind"]["blobs"]].iter().any(|list| list.to_string().len() > MB) {
        return Answer::refused(413);
    }
    let now = store.minutes;
    let vault = &mut store.vaults[index];
    if vault.state == State::Ready && vault.key_id == key_id {
        if held(vault, request, Some(move_id), now).is_some() {
            return bad_request();
        }
        return Answer::json(json!({ "generation": vault.generation, "keyUpdatedAt": vault.key_updated_at() }));
    }
    if held(vault, request, Some(move_id), now).is_none() {
        return lost();
    }
    if vault.state == State::Empty {
        return Answer::coded(409, "vault_changed");
    }
    let old = store.old.as_mut().filter(|old| !old.is_sealed);
    let key_time = match &old {
        Some(old) => old.key_updated_at(),
        None => Some(vault.key_updated_at()),
    };
    if key_time.as_deref() != text("keyUpdatedAt") {
        return Answer::coded(409, "key_changed");
    }
    let has_changed = match &old {
        Some(old) => old.has_changed_since(read_up_to),
        None => vault.place(read_up_to).is_none_or(|seq| !vault.after(seq).is_empty()) && !vault.items.is_empty(),
    };
    if has_changed {
        return Answer::coded(409, "copy_changed");
    }
    let moving = vault.moving.as_ref().unwrap();
    if (moving.items.len() as u64, moving.blobs.len() as u64) != (items, blobs) {
        return Answer::coded(409, "copy_incomplete");
    }
    let absent = absent(vault, old.as_deref(), &left_items, &left_blobs);
    if let Some(absent) = absent {
        let refusal = json!({ "error": "refused", "code": "copy_incomplete", "absent": absent });
        return Answer::bytes(409, refusal.to_string().into_bytes());
    }

    if let Some(old) = old {
        old.is_sealed = true;
    }
    let moving = vault.moving.take().unwrap();
    vault.state = State::Ready;
    (vault.generation, vault.key_id) = (moving.generation, key_id.to_string());
    vault.items = moving.items.into_iter().enumerate().map(|(at, (name, item))| (name, Held { item, seq: at as u64 + 1 })).collect();
    vault.seq = vault.items.len() as u64;
    vault.blobs = moving.blobs;
    for id in vault.items.values().filter(|held| held.item.gone && held.item.kind == "note").map(|held| held.item.id.clone()).collect::<Vec<_>>() {
        vault.drop_versions_of(&id);
    }
    vault.wrap(wrapped_key);
    Answer::json(json!({ "generation": vault.generation, "keyUpdatedAt": vault.key_updated_at() }))
}

/// What the copy in use has under a name that the new one lacks, and nobody has said is left behind
fn absent(vault: &Vault, old: Option<&super::OldServer>, left_items: &[Value], left_blobs: &[Value]) -> Option<Value> {
    let moving = vault.moving.as_ref().unwrap();
    let is_gone = |note: &str| moving.items.get(&("note".to_string(), note.to_string())).is_some_and(|item| item.gone);
    // Each with the note of a version
    let held: Vec<(Name, Option<String>)> = match old {
        Some(old) => old.names(),
        None => vault.items.iter().map(|(name, held)| (name.clone(), held.item.note_id.clone().filter(|_| name.0 == "version"))).collect(),
    };
    let blobs: Vec<&String> = old.map_or_else(|| vault.blobs.keys().collect(), |old| old.blobs.keys().collect());
    let items: Vec<Value> = held.into_iter()
        .filter(|(name, note)| !moving.items.contains_key(name) && !note.as_deref().is_some_and(is_gone))
        .map(|((kind, id), _)| json!({ "kind": kind, "id": id }))
        .filter(|name| !left_items.contains(name))
        .take(1000)
        .collect();
    let blobs: Vec<&String> = blobs.into_iter()
        .filter(|id| !moving.blobs.contains_key(*id) && !left_blobs.contains(&json!(id)))
        .take(1000 - items.len())
        .collect();
    (!items.is_empty() || !blobs.is_empty()).then(|| json!({ "items": items, "blobs": blobs }))
}
