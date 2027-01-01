//! An account of each kind with some of everything in it, that can be moved again and again

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::repository::sealed::ItemKind;
use crate::sealed_sync::run::Point;
use crate::sealed_sync_tests::device::{id, note_body, search_body, version_body, Kept};
use crate::sealed_sync_tests::old_server::OldServer;
use crate::sealed_sync_tests::server::{Answer, Vault as OnServer};

pub struct Either {
    pub server: FakeServer,
    pub device: Device,
    /// In the same account, and up to date
    pub other: Device,
    pub ask: Ask,
    pub password: String,
    /// None for an account from before sealed sync
    sync_key: Option<[u8; 32]>,
    kept: (Kept, Kept, OnServer, Option<OldServer>),
}

/// What the program ends with as somebody kills it
struct Killed;

pub const PURPOSES: [MovePurpose; 2] = [MovePurpose::Upgrade, MovePurpose::ReplaceKey];

impl Either {
    pub fn new(purpose: MovePurpose) -> Self {
        match purpose {
            MovePurpose::Upgrade => Self::old(),
            MovePurpose::ReplaceKey => Self::sealed(),
        }
    }

    fn old() -> Self {
        let world = OldWorld::new();
        world.there("note", &id(1), "groceries", json!({ "attachments": [world.file(&id(51), "a receipt")], "pinned": true }));
        world.there("version", &format!("{}:1", id(1)), "groceries before", json!({ "attachments": [world.file(&id(52), "an older receipt")] }));
        world.there("deletion", &id(3), "", json!({}));
        world.there("search", &id(4), "work", json!({}));
        world.there("note", &id(6), "damaged", json!({ "content": "nonsense" }));
        world.there("note", "bad", "a trip", json!({ "attachments": [world.file(&id(53), "a map")] }));
        world.there("version", "bad:1", "a trip before", json!({}));
        let other = world.another();
        world.sync(&other);
        world.device.write(&id(5), "written here");
        let ask = world.ask();
        Self::kept(world.server, world.device, other, ask, world.password, None)
    }

    fn sealed() -> Self {
        let world = NewWorld::new();
        let account = &world.account;
        let (two, one) = (token("two"), token("one"));
        let mut note = note_body(&id(1), "groceries", &[&two, &one]);
        note.attachments = vec![account.put_file("a receipt")];
        account.put_note(note);
        let mut version = version_body(&format!("{}:1", id(1)), &id(1), "groceries before", &one);
        version.attachments = vec![account.put_file("an older receipt")];
        account.put_version(version);
        account.put_deletion(ItemKind::Note, &id(3), &[&two, &one]);
        account.put_search(search_body(&id(4), "work", LONG_AGO, &[&one]));
        world.device.sync();
        let other = account.device();
        super::super::entries::connect(&other);
        other.vault.borrow_mut().app.settings.sync_enabled = false;
        set_local_password(&other, &world.password);
        other.sync();
        world.device.write(&id(5), "written here");
        let (ask, key) = (world.ask(), world.account.sync_key());
        Self::kept(world.server, world.device, other, ask, world.password, Some(key))
    }

    fn kept(server: FakeServer, device: Device, other: Device, ask: Ask, password: String, sync_key: Option<[u8; 32]>) -> Self {
        let kept = (device.keep(), other.keep(), server.vault(&device.account, |vault| vault.clone()), server.store().old.clone());
        Self { server, device, other, ask: Ask { copy_notes: true, ..ask }, password, sync_key, kept }
    }

    /// Everything as it was, here and there
    pub fn start(&mut self) -> &Self {
        self.server.behave();
        self.device.put_back(&self.kept.0);
        self.other.put_back(&self.kept.1);
        self.server.vault(&self.device.account, |vault| *vault = self.kept.2.clone());
        let mut store = self.server.store();
        (store.old, store.minutes) = (self.kept.3.clone(), 0);
        drop(store);
        self.server.seen();
        self
    }

    /// Move it, and agree to whatever can't be moved.
    pub fn run(&self) -> MoveOutcome {
        self.run_on(&self.device, &self.ask)
    }

    pub fn run_on(&self, device: &Device, ask: &Ask) -> MoveOutcome {
        let mut outcome = ask.by(device);
        for _ in 0..3 {
            let MoveResult::NeedsAgreement(left) = &outcome.result else { break };
            outcome = ask.clone().agreeing(left).by(device);
        }
        outcome
    }

    /// The program is started again, however it ended, and everybody behaves.
    pub fn restart(&mut self) {
        Device::at_no_points();
        self.server.behave();
        self.device.link = SyncLink::default();
    }

    /// Move it until the program is killed as this point comes. False if it ended before that.
    pub fn killed_at(&mut self, nth: usize) -> bool {
        let mut passed = 0;
        Device::at_points(move |point| {
            if point != Point::BeforeReading {
                passed += 1;
                if passed > nth {
                    std::panic::resume_unwind(Box::new(Killed));
                }
            }
        });
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run()));
        self.restart();
        match ended {
            Ok(_) => false,
            Err(panicked) if panicked.is::<Killed>() => true,
            Err(panicked) => std::panic::resume_unwind(panicked),
        }
    }

    /// Move it until the network goes, just after the server has done what the nth request asked for.
    pub fn cut_off_at(&mut self, nth: usize) -> bool {
        let count = Arc::new(AtomicUsize::new(0));
        let (before, after) = (count.clone(), count.clone());
        self.server.before(move |_| (before.load(Ordering::SeqCst) > nth).then(Answer::lost));
        self.server.after(move |_, answer| if after.fetch_add(1, Ordering::SeqCst) >= nth { Answer::lost() } else { answer });
        self.run();
        self.restart();
        count.load(Ordering::SeqCst) > nth
    }

    pub fn is_moved(&self) -> bool {
        self.server.vault(&self.device.account, |vault| vault.state == super::super::server::State::Ready && vault.generation > self.kept.2.generation)
    }

    pub fn is_in(&self, device: &Device) -> bool {
        self.is_moved() && device.sealed().is_joined().unwrap() && move_id_of(device).is_none()
            && device.sealed().device().unwrap().unwrap().key_id == self.server.vault(&device.account, |vault| vault.key_id.clone())
    }

    /// Go on to the end, and say what there is then.
    #[track_caller]
    pub fn end(&self, about: &str) -> BTreeSet<String> {
        if !self.is_in(&self.device) {
            match self.run().result {
                MoveResult::Done { join: JoinResult::Joined { .. }, .. } => {}
                other => panic!("{about}: {other:?}"),
            }
        }
        self.everything(about)
    }

    #[track_caller]
    pub fn everything(&self, about: &str) -> BTreeSet<String> {
        for _ in 0..2 {
            let outcome = self.device.sync();
            assert_eq!(outcome.stopped, None, "{about}: {:?}", outcome.error);
        }
        for table in ["pending_key", "move_items"] {
            assert_eq!(self.device.count(table), 0, "{about}: {table}");
        }
        let account = account_of(&self.server, &self.device);
        assert!(super::super::keys::opens(&account, &self.password), "{about}");
        if let Some(before) = self.sync_key {
            let before = Account::existing(&self.server, self.device.account.clone(), before);
            assert!(self.server.vault(&before.on_server, |vault| vault.all()).iter().all(|item| before.open(item).is_none()), "{about}");
        }
        let mut all: BTreeSet<String> = texts_of(&account).into_iter().map(|text| format!("there: {text}")).collect();
        all.extend(self.device.all_texts().into_iter().map(|text| format!("here: {text}")));
        all.insert(format!("{} notes and {} files here", self.device.count("notes"), self.device.count("attachments")));
        all
    }

    /// What it has as it is moved by nobody who stops, and how many points and requests that has
    pub fn undisturbed(&mut self) -> (BTreeSet<String>, usize, usize) {
        self.start();
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = count.clone();
        Device::at_points(move |point| counted.set(counted.get() + usize::from(point != Point::BeforeReading)));
        let outcome = self.run();
        Device::at_no_points();
        assert!(matches!(outcome.result, MoveResult::Done { .. }), "{outcome:?}");
        let requests = self.server.seen().len();
        (self.end("undisturbed"), count.get(), requests)
    }

    /// What the account has as long as it isn't moved, in whatever it is encrypted
    pub fn texts_of_old(&self) -> BTreeSet<String> {
        match self.sync_key {
            Some(key) => texts_of(&Account::existing(&self.server, self.device.account.clone(), key)),
            None => self.server.store().old.as_ref().unwrap().names().into_iter().map(|(name, _)| format!("{name:?}")).collect(),
        }
    }

    /// Another device's note, in the form that the account has now. False if the server takes it no more
    pub fn arrival(&self) -> impl Fn(&FakeServer) -> bool + Send + 'static {
        let chain = token("meanwhile");
        let body = note_body(&id(30), "sent meanwhile", &[&chain]);
        let sealed = self.sync_key.map(|key| (Account::existing(&self.server, self.device.account.clone(), key), self.kept.2.generation));
        let old = json!({
            "id": id(30), "createdAt": LONG_AGO, "modifiedAt": LONG_AGO, "content": encrypted("sent meanwhile", &self.device.key), "tags": [],
            "attachments": [], "pinned": false, "deleted": false, "version": 1, "contentHash": hash_of_old("sent meanwhile"),
        });
        move |server| {
            let Some((account, generation)) = &sealed else {
                let mut store = server.store();
                let there = store.old.as_mut().unwrap();
                if !there.is_sealed {
                    there.plant("note", old.clone());
                }
                return !there.is_sealed;
            };
            let is_taken = server.vault(&account.on_server, |vault| vault.generation == *generation);
            if is_taken {
                account.put_note(body.clone());
            }
            is_taken
        }
    }
}
