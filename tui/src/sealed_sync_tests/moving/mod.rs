//! Moving an account: `whole` about what is in it afterwards, `passwords` about the key and who may,
//! `left` about what can't be moved, `meanwhile` about what others and the user do during it, `refused`
//! about a server that says no or nothing, `record` about what is stored of a move, `stops` about one
//! that is ended anywhere, and `hostile` about a server that lies.

mod whole;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

use super::device::{id, Account, Device, LONG_AGO};
use super::joining::vault::{joiner, LATER};
use super::keys::set_local_password;
use super::old_server::OldServer;
use super::server::{FakeServer, TestAccount};
use crate::change_tests::vault::token;
use crate::crypto::sealed::generate_sync_key;
use crate::crypto::{CryptoService, WRAPPING_ITERATIONS, WRAPPING_KDF_VERSION};
use crate::repository::sync::SyncRepository;
use crate::sealed_body::Body;
use crate::sealed_move::{give_up_move, run_move, Agreed, GaveUp, LeftItem, MoveEvent, MoveOutcome, MovePurpose, MoveRequest, MoveResult, MoveStop, Pace};
use crate::sealed_sync::{Joiner, JoinResult};
use crate::test_support::made_up;
use crate::ui::operations::sync::{sync_vault, SyncLink};

// ---------------------------------------------------------------- Time

/// Nobody waits: the time is over at once, and is noted
#[derive(Default)]
pub struct Clockwork {
    now: Cell<Duration>,
    pub waits: RefCell<Vec<Duration>>,
    /// What each look at the time takes
    pub step: Cell<Duration>,
}

impl Pace for Clockwork {
    fn now(&self) -> Duration {
        self.now.set(self.now.get() + self.step.get());
        self.now.get()
    }

    fn wait(&self, time: Duration, _: &SyncLink) {
        self.now.set(self.now.get() + time);
        self.waits.borrow_mut().push(time);
    }
}

// ---------------------------------------------------------------- Asking for a move

/// A `MoveRequest` that owns what is in it
#[derive(Clone)]
pub struct Ask {
    pub purpose: MovePurpose,
    pub password: String,
    pub new_password: Option<String>,
    pub take_over: bool,
    pub agreed: Vec<Agreed>,
    pub copy_notes: bool,
}

impl Ask {
    pub fn upgrade(password: &str) -> Self {
        Self { purpose: MovePurpose::Upgrade, password: password.to_string(), new_password: None, take_over: false, agreed: Vec::new(), copy_notes: false }
    }

    pub fn replace(password: &str) -> Self {
        Self { purpose: MovePurpose::ReplaceKey, ..Self::upgrade(password) }
    }

    pub fn agreeing(self, items: &[LeftItem]) -> Self {
        Self { agreed: items.iter().map(LeftItem::agreed).collect(), ..self }
    }

    pub fn by(&self, device: &Device) -> MoveOutcome {
        self.at(device, &Clockwork::default(), &mut |_| {})
    }

    pub fn at(&self, device: &Device, pace: &Clockwork, on_event: &mut dyn FnMut(MoveEvent)) -> MoveOutcome {
        let request = MoveRequest {
            purpose: self.purpose, password: &self.password, new_password: self.new_password.as_deref(), take_over: self.take_over, agreed: &self.agreed,
            copy_notes: self.copy_notes,
        };
        joiner(device, |joiner: &Joiner<'_>| run_move(joiner, &request, pace, on_event))
    }
}

pub fn give_up(device: &Device, move_id: &str) -> GaveUp {
    joiner(device, |joiner| give_up_move(joiner, move_id, &Clockwork::default(), &mut |_| {}))
}

/// The one that this device has stored
pub fn move_id_of(device: &Device) -> Option<String> {
    device.sealed().move_record(&device.account.user_id).unwrap().map(|record| record.move_id)
}

/// How many were left behind, and whether the passwords differ now
#[track_caller]
pub fn assert_done(device: &Device, outcome: &MoveOutcome) -> (usize, bool) {
    let MoveResult::Done { join: JoinResult::Joined { sync, has_other_password }, left_behind, may_hold_old_copies: false } = &outcome.result else {
        panic!("not done: {:?}", outcome.result);
    };
    assert_eq!(sync.stopped, None, "{:?}", sync.error);
    super::joining::vault::assert_joined(device);
    assert_eq!(move_id_of(device), None);
    for table in ["pending_key", "move_items"] {
        assert_eq!(device.count(table), 0, "{table}");
    }
    (*left_behind, *has_other_password)
}

/// What stopped it, with what it says of a commit
#[track_caller]
pub fn stop_of(outcome: &MoveOutcome) -> (MoveStop, bool) {
    match &outcome.result {
        MoveResult::Stopped { reason, may_be_done, .. } => (*reason, *may_be_done),
        other => panic!("not stopped: {other:?}"),
    }
}

#[track_caller]
pub fn left_of(outcome: MoveOutcome) -> Vec<LeftItem> {
    match outcome.result {
        MoveResult::NeedsAgreement(items) => items,
        other => panic!("nothing to agree to: {other:?}"),
    }
}

/// The account as it is now, with the key that a device that is in it holds
pub fn account_of(server: &FakeServer, device: &Device) -> Account {
    Account::existing(server, device.account.clone(), *device.sealed().sync_key(&device.key).unwrap().unwrap())
}

// ---------------------------------------------------------------- An account from before sealed sync

pub struct OldWorld {
    pub server: FakeServer,
    pub on_server: TestAccount,
    /// What all of its devices encrypt with
    pub key: [u8; 32],
    /// The notes password, of the account and of the devices
    pub password: String,
    pub device: Device,
}

impl OldWorld {
    /// A device that has synced it, and an account with nothing in it
    pub fn new() -> Self {
        let server = FakeServer::new();
        let (on_server, key, password) = (server.old_account(), *generate_sync_key(), made_up());
        let device = Self::device_of(&on_server, key, &password);
        let world = Self { server, on_server, key, password, device };
        world.wrap(&world.password);
        world
    }

    fn device_of(on_server: &TestAccount, key: [u8; 32], password: &str) -> Device {
        let device = Device::with_key(on_server.clone(), key);
        super::entries::connect(&device);
        // Nobody waits for the app to sync by itself
        device.vault.borrow_mut().app.settings.sync_enabled = false;
        SyncRepository::new(device.conn()).record_sealed_pull(chrono::Utc::now()).unwrap();
        set_local_password(&device, password);
        device
    }

    /// Another device of it, which has synced nothing yet
    pub fn another(&self) -> Device {
        Self::device_of(&self.server.another(&self.on_server), self.key, &self.password)
    }

    /// Have the account's key be under this password.
    pub fn wrap(&self, password: &str) {
        let crypto = CryptoService::new();
        let wrapping_key = crypto.derive_wrapping_key(password, &self.on_server.user_id).unwrap();
        let blob = serde_json::to_string(&crypto.wrap_master_key(&wrapping_key, &self.key).unwrap()).unwrap();
        self.old(|old| old.wrap(json!({ "blob": blob, "kdfVersion": WRAPPING_KDF_VERSION, "kdfIterations": WRAPPING_ITERATIONS })));
    }

    pub fn old<T>(&self, act: impl FnOnce(&mut OldServer) -> T) -> T {
        act(self.server.store().old.as_mut().unwrap())
    }

    pub fn ask(&self) -> Ask {
        Ask::upgrade(&self.password)
    }

    pub fn encrypted(&self, text: &str) -> String {
        encrypted(text, &self.key)
    }

    /// An item as version 1 has it, with these changes. Null takes a field away
    pub fn there(&self, kind: &str, id: &str, text: &str, changes: Value) {
        let mut item = match kind {
            "note" => json!({
                "id": id, "createdAt": LONG_AGO, "modifiedAt": LONG_AGO, "content": self.encrypted(text), "tags": [self.encrypted("[\"home\"]")],
                "attachments": [], "pinned": false, "deleted": false, "version": 1, "contentHash": token(&format!("{id} {text}")),
            }),
            "version" => json!({
                "versionKey": id, "noteId": id.split(':').next().unwrap(), "version": id.split(':').nth(1).unwrap_or("1").parse::<i64>().unwrap_or(1),
                "createdAt": LONG_AGO, "syncedAt": LONG_AGO, "content": self.encrypted(text), "tags": [], "attachments": [], "reason": "sync",
                "contentHash": token(&format!("{id} {text}")),
            }),
            "search" => json!({
                "id": id, "name": self.encrypted(text), "query": self.encrypted("#work"), "order": 1, "createdAt": LONG_AGO, "modifiedAt": LONG_AGO,
                "deleted": false, "version": 1,
            }),
            _ => json!({ "id": id, "deletedAt": LATER }),
        };
        merge(&mut item, changes);
        self.old(|old| old.plant(kind, item));
    }

    /// A file as version 1 has it, and what a note says of it
    pub fn file(&self, id: &str, text: &str) -> Value {
        let sealed = CryptoService::new().encrypt_binary(text.as_bytes(), &self.key).unwrap();
        let data = STANDARD.encode(serde_json::to_vec(&sealed).unwrap());
        self.old(|old| old.blobs.insert(id.to_string(), data));
        self.names(id, text)
    }

    pub fn names(&self, id: &str, text: &str) -> Value {
        json!({ "id": id, "filename": self.encrypted(&format!("{text}.txt")), "mimeType": "text/plain", "size": text.len() })
    }

    /// Sync a device as a program of today does
    #[track_caller]
    pub fn sync(&self, device: &Device) {
        let log = |_: &str| {};
        sync_vault(device.conn(), &CryptoService::new(), &device.key, false, &log, &device.link, std::time::Instant::now()).unwrap();
    }

    pub fn account(&self) -> Account {
        account_of(&self.server, &self.device)
    }
}

pub fn merge(item: &mut Value, changes: Value) {
    let Value::Object(changes) = changes else { return };
    for (field, value) in changes {
        if value.is_null() {
            item.as_object_mut().unwrap().remove(&field);
        } else {
            item[field] = value;
        }
    }
}

pub fn encrypted(text: &str, key: &[u8; 32]) -> String {
    serde_json::to_string(&CryptoService::new().encrypt_text(text, key).unwrap()).unwrap()
}

// ---------------------------------------------------------------- What an account has

/// Every text of an account, each after what it is
pub fn texts_of(account: &Account) -> BTreeSet<String> {
    let (items, blobs) = account.server.vault(&account.on_server, |vault| (vault.all(), vault.blobs.clone()));
    let items = items.iter().map(|item| match account.open(item).unwrap_or_else(|| panic!("{} {} doesn't open", item.kind, item.id)) {
        Body::Note(note) => format!("note {}", note.content),
        Body::Version(version) => format!("version {}", version.content),
        Body::Search(search) => format!("search {}", search.name),
        Body::Deletion(_) => format!("gone {}", item.id),
    });
    let files = blobs.iter().map(|(id, sealed)| format!("file {}", String::from_utf8(account.keys.open_blob(id, sealed).unwrap()).unwrap()));
    items.chain(files).collect()
}

pub fn set<const N: usize>(texts: [&str; N]) -> BTreeSet<String> {
    texts.map(str::to_string).into()
}

pub fn has_synced(device: &Device, has: bool) {
    let at = has.then(|| LONG_AGO.to_string());
    device.conn().execute("UPDATE sync_metadata SET last_sync_at = ?1", [at]).unwrap();
    assert_eq!(SyncRepository::new(device.conn()).get_metadata().unwrap().unwrap().last_sync_at.is_some(), has);
}

#[allow(unused_imports)]
use id as _;
