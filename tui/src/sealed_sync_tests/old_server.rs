//! An account as a server of version 1 has it: what docs/sync-protocol.md says of a push and a pull
//! by cursor, until somebody moves the account. It is honest, and its clock is the devices'.

use std::collections::{BTreeMap, BTreeSet};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use super::device::Account;
use super::server::{Answer, Seen};
use crate::crypto::{CryptoService, EncryptedData};
use crate::sealed_convert::{convert_deletion, convert_note, convert_search, convert_version};
use crate::sealed_items::SealedItems;

/// By id, each as it was sent, with its place among the changes
type Held = BTreeMap<String, (u64, Value)>;

#[derive(Default, Clone)]
pub struct OldServer {
    pub notes: Held,
    tombstones: Held,
    pub versions: Held,
    searches: Held,
    pub blobs: BTreeMap<String, String>,
    /// It answers nothing of version 1 any more
    pub is_sealed: bool,
    /// The account's key, and how often that was written
    pub wrapped_key: Option<(Value, u32)>,
    seq: u64,
}

fn date(item: &Value, field: &str) -> DateTime<Utc> {
    item[field].as_str().unwrap().parse().unwrap()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(|text| text.as_str().unwrap().to_string()).collect()
}

fn of(request: &Value, field: &str) -> Vec<Value> {
    request[field].as_array().cloned().unwrap_or_default()
}

fn text(item: &Value, field: &str) -> String {
    item[field].as_str().unwrap_or_default().to_string()
}

fn is_built_on(note: &Value, held: &Value) -> bool {
    let has = |item: &Value, field: &str| item[field].is_string();
    if has(note, "contentHash") && has(note, "parentHash") && has(held, "contentHash") {
        let mut chain = texts(&note["hashChain"]);
        chain.extend([text(note, "parentHash"), text(note, "contentHash")]);
        return chain.contains(&text(held, "contentHash"));
    }
    date(held, "modifiedAt") <= date(note, "modifiedAt")
}

/// What the server has of it, as the answer to a push names that
fn rejected(held: &Value) -> Value {
    let mut rejection = json!({ "id": held["id"], "reason": "conflict" });
    for (field, value) in held.as_object().unwrap().iter().filter(|(field, _)| *field != "id") {
        let (first, rest) = field.split_at(1);
        rejection[format!("server{}{rest}", first.to_uppercase())] = value.clone();
    }
    rejection
}

impl OldServer {
    pub fn answer(&mut self, request: &Seen) -> Option<Answer> {
        let path = request.path.strip_prefix("/api/v1/").filter(|path| {
            path.starts_with("sync/") && *path != "sync/status" || *path == "auth/wrapped-key"
        })?;
        if self.is_sealed {
            return Some(Answer::coded(426, "update_required"));
        }
        let path = path.trim_start_matches("sync/");
        Some(match path {
            "auth/wrapped-key" if request.method == "GET" => match &self.wrapped_key {
                Some((key, _)) => {
                    let mut key = key.clone();
                    key["updatedAt"] = json!(self.key_updated_at());
                    Answer::json(key)
                }
                None => Answer::refused(404),
            },
            "auth/wrapped-key" => {
                let key = request.json();
                let is_first = key["replace"] == json!(false);
                if is_first && self.wrapped_key.is_some() || request.if_match.is_some() && request.if_match != self.key_updated_at() {
                    return Some(Answer::coded(409, "conflict"));
                }
                self.wrap(json!({ "blob": key["blob"], "kdfVersion": key["kdfVersion"], "kdfIterations": key["kdfIterations"] }));
                Answer::json(json!({ "success": true }))
            }
            "push" => Answer::json(self.push(&request.json())),
            "pull" => Answer::json(self.pull(&request.json())),
            _ => {
                let id = super::server::percent_decoded(path.strip_prefix("attachments/")?);
                self.blobs.get(&id).map_or(Answer::refused(404), |data| Answer::json(json!({ "id": id, "data": data })))
            }
        })
    }

    /// Have the account's key be this one.
    pub fn wrap(&mut self, key: Value) {
        let writes = self.wrapped_key.as_ref().map_or(0, |(_, writes)| *writes);
        self.wrapped_key = Some((key, writes + 1));
    }

    pub fn wrapped(&self) -> Option<Value> {
        self.wrapped_key.as_ref().map(|(key, _)| key.clone())
    }

    pub fn key_updated_at(&self) -> Option<String> {
        self.wrapped_key.as_ref().map(|(_, writes)| format!("old write {writes}"))
    }

    /// Whether a pull from there would bring anything
    pub fn has_changed_since(&self, cursor: &str) -> bool {
        let from: u64 = cursor.parse().unwrap_or(0);
        [&self.notes, &self.tombstones, &self.versions, &self.searches].into_iter().flat_map(|held| held.values()).any(|(seq, _)| *seq > from)
    }

    /// Everything by the name that it has once it's moved, and the note of each version
    pub fn names(&self) -> Vec<((String, String), Option<String>)> {
        let named = |kind: &str, held: &Held| held.keys().map(|id| ((kind.to_string(), id.clone()), None)).collect::<Vec<_>>();
        let versions = self.versions.iter().map(|(key, (_, version))| (("version".to_string(), key.clone()), Some(text(version, "noteId"))));
        [named("note", &self.notes), named("note", &self.tombstones), named("search", &self.searches)].concat().into_iter().chain(versions).collect()
    }

    /// Have an item under its name whatever it's built on, as a device that has synced would
    pub fn plant(&mut self, kind: &str, item: Value) {
        match kind {
            "note" => {
                self.tombstones.remove(&text(&item, "id"));
                self.hold(|server| &mut server.notes, text(&item, "id"), item);
            }
            "version" => self.hold(|server| &mut server.versions, text(&item, "versionKey"), item),
            "search" => self.hold(|server| &mut server.searches, text(&item, "id"), item),
            _ => {
                let id = text(&item, "id");
                self.notes.remove(&id);
                self.versions.retain(|_, (_, version)| version["noteId"] != json!(id));
                self.hold(|server| &mut server.tombstones, id, item);
            }
        }
    }

    fn hold(&mut self, which: fn(&mut Self) -> &mut Held, id: String, item: Value) {
        self.seq += 1;
        let seq = self.seq;
        which(self).insert(id, (seq, item));
    }

    fn push(&mut self, request: &Value) -> Value {
        let now = Utc::now().to_rfc3339();
        let (mut accepted, mut conflicts, mut skipped, mut refused, mut lacking) = (vec![], vec![], vec![], vec![], vec![]);
        for file in of(request, "attachments") {
            self.blobs.insert(text(&file, "id"), text(&file, "data"));
        }
        for note in of(request, "notes") {
            let id = text(&note, "id");
            if self.tombstones.get(&id).is_some_and(|(_, tombstone)| date(&note, "modifiedAt") <= date(tombstone, "deletedAt")) {
                skipped.push(id);
                continue;
            }
            match self.notes.get(&id) {
                Some((_, held)) if !is_built_on(&note, held) => conflicts.push(rejected(held)),
                _ => {
                    self.tombstones.remove(&id);
                    accepted.push(json!({ "id": id, "serverVersion": note["version"], "syncedAt": now }));
                    let files: Vec<String> = of(&note, "attachments").iter().map(|file| text(file, "id")).filter(|file| !self.blobs.contains_key(file)).collect();
                    if !files.is_empty() {
                        lacking.push(json!({ "noteId": id, "attachmentIds": files }));
                    }
                    self.hold(|server| &mut server.notes, id, note);
                }
            }
        }
        for version in of(request, "versions") {
            let key = text(&version, "versionKey");
            if accepted.iter().any(|note| note["id"] == version["noteId"]) && !self.versions.contains_key(&key) {
                self.hold(|server| &mut server.versions, key, version);
            }
        }
        for search in of(request, "savedSearches") {
            let id = text(&search, "id");
            if self.searches.get(&id).is_none_or(|(_, held)| date(&search, "modifiedAt") > date(held, "modifiedAt")) {
                self.hold(|server| &mut server.searches, id, search);
            }
        }
        for deletion in of(request, "deletions") {
            let id = text(&deletion, "id");
            let Some((_, held)) = self.notes.get(&id).cloned() else { continue };
            if date(&held, "modifiedAt") > date(&deletion, "deletedAt") {
                refused.push(id.clone());
                self.hold(|server| &mut server.notes, id, held);
            } else {
                self.notes.remove(&id);
                self.versions.retain(|_, (_, version)| version["noteId"] != json!(id));
                self.hold(|server| &mut server.tombstones, id, deletion);
            }
        }
        json!({
            "accepted": accepted, "rejected": conflicts, "errors": [], "rejectedDeletions": refused, "skippedDeleted": skipped,
            "attachmentWarnings": lacking, "syncedAt": now,
        })
    }

    fn pull(&self, request: &Value) -> Value {
        let from: u64 = request["cursor"].as_str().unwrap_or_default().parse().unwrap_or(0);
        let limit = request["limit"].as_u64().unwrap_or(100) as usize;
        let mut waiting: Vec<u64> = [&self.notes, &self.tombstones, &self.versions, &self.searches].into_iter()
            .flat_map(|held| held.values().map(|(seq, _)| *seq)).filter(|seq| *seq > from).collect();
        waiting.sort_unstable();
        let last = waiting.iter().take(limit).next_back().copied().unwrap_or(from);
        let page = |held: &Held| {
            let mut items: Vec<&(u64, Value)> = held.values().filter(|(seq, _)| (from + 1..=last).contains(seq)).collect();
            items.sort_by_key(|(seq, _)| *seq);
            items.into_iter().map(|(_, item)| item.clone()).collect::<Vec<_>>()
        };
        let (notes, known) = (page(&self.notes), texts(&request["knownAttachmentIds"]));
        let files: BTreeSet<String> = notes.iter().flat_map(|note| of(note, "attachments")).map(|file| text(&file, "id"))
            .filter(|file| !known.contains(file)).collect();
        json!({
            "attachments": files.iter().filter_map(|id| Some(json!({ "id": id, "data": self.blobs.get(id)? }))).collect::<Vec<_>>(),
            "notes": notes, "deletions": page(&self.tombstones), "versions": page(&self.versions), "savedSearches": page(&self.searches),
            "syncedAt": Utc::now().to_rfc3339(), "hasMore": waiting.len() > limit, "nextCursor": last.to_string(), "inboxItems": [],
        })
    }

    /// The texts that it has in the history of each note, and with `has_notes` in the note itself
    pub fn texts(&self, master_key: &[u8; 32], has_notes: bool) -> Vec<(String, String)> {
        let of_notes = self.notes.iter().filter(|_| has_notes).map(|(id, (_, note))| (id.clone(), note));
        let of_versions = self.versions.values().map(|(_, version)| (text(version, "noteId"), version));
        of_notes.chain(of_versions).map(|(id, item)| (id, decrypted(&text(item, "content"), master_key))).collect()
    }

    /// Move it: all of it is in the account from now on, sealed, as with the master key that its devices
    /// have. `sealed_convert` is what does that in the program.
    pub fn move_into(&mut self, account: &Account, master_key: &[u8; 32]) {
        let items = SealedItems::new(master_key, &account.keys);
        for (_, note) in self.notes.values() {
            account.put_note(convert_note(&opened(note, master_key), &items).unwrap());
        }
        for (_, version) in self.versions.values().filter(|(_, version)| self.notes.contains_key(&text(version, "noteId"))) {
            account.put_version(convert_version(&opened(version, master_key), &items).unwrap());
        }
        for (_, search) in self.searches.values() {
            account.put_search(convert_search(&opened(search, master_key), &items).unwrap());
        }
        for (id, (_, deletion)) in &self.tombstones {
            account.put_body_of_deletion(id, convert_deletion(&opened(deletion, master_key), &items).unwrap());
        }
        let blobs: Vec<(String, Vec<u8>)> = self.blobs.iter().map(|(id, data)| {
            let bytes = decrypted_file(data, master_key);
            (id.clone(), account.keys.seal_blob(id, &bytes).unwrap())
        }).collect();
        account.server.vault(&account.on_server, |vault| vault.blobs.extend(blobs));
        self.is_sealed = true;
    }
}

pub fn decrypted(text: &str, key: &[u8; 32]) -> String {
    let encrypted: EncryptedData = serde_json::from_str(text).unwrap();
    CryptoService::new().decrypt_text(&encrypted, key).unwrap()
}

fn decrypted_file(data: &str, key: &[u8; 32]) -> Vec<u8> {
    let encrypted: EncryptedData = serde_json::from_slice(&STANDARD.decode(data).unwrap()).unwrap();
    CryptoService::new().decrypt_binary(&encrypted, key).unwrap()
}

/// An item with its texts in the clear, and without what isn't converted
fn opened<T: DeserializeOwned>(item: &Value, key: &[u8; 32]) -> T {
    let mut item: Map<String, Value> = item.as_object().unwrap().clone();
    for (field, value) in &mut item {
        match field.as_str() {
            "content" | "name" | "query" => *value = json!(decrypted(value.as_str().unwrap(), key)),
            "tags" => *value = texts(value).iter().map(|tag| serde_json::from_str::<Value>(&decrypted(tag, key)).unwrap()).collect(),
            "attachments" => {
                for file in value.as_array_mut().unwrap() {
                    file["filename"] = json!(decrypted(file["filename"].as_str().unwrap(), key));
                    file.as_object_mut().unwrap().remove("data");
                }
            }
            _ => {}
        }
    }
    item.remove("showPreview");
    serde_json::from_value(Value::Object(item)).unwrap()
}
