//! What has to be true when every device has synced until nothing was left to do.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::household::{Home, Household};
use crate::repository::sealed::ItemKind;
use crate::sealed_body::{as_read_back, Body, NoteBody};
use crate::sealed_items::SealedItems;
use crate::sealed_sync::sync_sealed;
use crate::sealed_sync::run::Start;
use crate::repository::StoredNote;

/// All that the server has, opened
struct Sent {
    notes: BTreeMap<String, NoteBody>,
    gone: BTreeSet<String>,
    versions: BTreeMap<String, Body>,
    searches: BTreeMap<String, Body>,
}

/// Version 1 numbered the versions on each device, so two can have the same name, and are then told
/// apart by their times. Only here do two devices make one within the same millisecond.
fn are_of_the_same_millisecond(one: &Body, other: &Body) -> bool {
    let (Body::Version(one), Body::Version(other)) = (one, other) else { return false };
    one.content != other.content && one.content_hash == other.content_hash
        && one.created_at != other.created_at && one.created_at.timestamp_millis() == other.created_at.timestamp_millis()
}

impl Household {
    fn sent(&self) -> Sent {
        let mut sent = Sent { notes: BTreeMap::new(), gone: BTreeSet::new(), versions: BTreeMap::new(), searches: BTreeMap::new() };
        let account = self.account();
        for item in account.server.vault(&account.on_server, |vault| vault.all()) {
            match account.open(&item).unwrap() {
                Body::Note(note) => { sent.notes.insert(item.id, note); }
                Body::Deletion(_) if item.kind == "note" => { sent.gone.insert(item.id); }
                Body::Deletion(_) => {}
                body @ Body::Version(_) => { sent.versions.insert(item.id, body); }
                Body::Search(search) if search.deleted => {}
                body @ Body::Search(_) => { sent.searches.insert(item.id, body); }
            }
        }
        sent
    }

    pub fn check_agreement(self: &std::rc::Rc<Self>) {
        let sent = self.sent();
        let homes = self.homes();
        let back: Vec<String> = self.comebacks.borrow().are_to_be_gone().iter().filter(|note| sent.notes.contains_key(*note)).cloned().collect();
        assert!(back.is_empty(), "deleted for good, and back: {back:?}");
        let mut lacking: Vec<&Rc<Home>> = Vec::new();
        for home in &homes {
            self.check_notes(home, &sent);
            self.check_searches(home, &sent);
            self.check_records(home);
            if !self.has_same_history(home, &sent, false) {
                lacking.push(home);
            }
        }
        // 15(a): the versions of a note that is back come with the full pull
        for home in lacking {
            self.count_allowed("15(a) versions of a note that is back, until the full pull");
            home.device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}));
            assert!(self.has_same_history(home, &sent, true));
        }
        self.check_texts_and_files(&homes);
        for home in &homes {
            self.check_quiet(home);
        }
    }

    fn count_allowed(&self, what: &str) {
        self.texts.borrow_mut().count_allowed(what.to_string());
    }

    fn check_notes(&self, home: &Home, sent: &Sent) {
        let about = |id: &str| format!("{} and {id}", home.name);
        let device = &home.device;
        let mut live = BTreeSet::new();
        for id in home.note_ids() {
            assert!(!device.is_unsent(&id) && device.conflict(&id).is_none(), "{}", about(&id));
            if device.note(&id).deleted_elsewhere {
                assert!(sent.gone.contains(&id), "it isn't gone there: {}", about(&id));
                continue;
            }
            let row = StoredNote { attachments_complete: true, ..device.notes().stored(&id).unwrap().unwrap() };
            let here = SealedItems::new(&device.key, &self.account().keys).body_of_note(&row).unwrap();
            let Some(Body::Note(here)) = as_read_back(&Body::Note(here)) else { panic!("{}", about(&id)) };
            let there = sent.notes.get(&id).unwrap_or_else(|| panic!("it isn't there: {}", about(&id)));
            assert_eq!(&here, there, "{}", about(&id));
            live.insert(id);
        }
        let there: BTreeSet<String> = sent.notes.keys().cloned().collect();
        assert_eq!(live, there, "{}", about("which notes"));
    }

    fn check_searches(&self, home: &Home, sent: &Sent) {
        let account = self.account();
        let items = SealedItems::new(&home.device.key, &account.keys);
        let here: BTreeMap<String, Body> = home.device.searches().list(&home.device.key).unwrap().into_iter()
            .map(|search| {
                let body = items.body_of_search(&home.device.searches().stored(&search.id).unwrap().unwrap()).unwrap();
                (search.id, as_read_back(&Body::Search(body)).unwrap())
            }).collect();
        assert_eq!(here, sent.searches, "{}", home.name);
        assert_eq!(home.count_of("saved_searches WHERE needs_sync = 1"), 0, "{}", home.name);
    }

    fn check_records(&self, home: &Home) {
        let tables = [
            "unverified_items", "held_back_items", "lost_uploads", "waiting_versions", "held_deletions", "note_deletions WHERE synced = 0",
            // Those of a note that was deleted elsewhere wait for it to come back
            "note_versions WHERE pushed = 0 AND version_key NOT LIKE '%:local:%' AND note_id NOT IN (SELECT id FROM notes WHERE deleted_elsewhere = 1)",
        ];
        for table in tables {
            assert_eq!(home.count_of(table), 0, "{} has {table}", home.name);
        }
        let deletions = home.device.sealed().deletions().unwrap();
        assert!(deletions.iter().all(|deletion| deletion.sent || deletion.kind != ItemKind::Note), "{}", home.name);
    }

    /// Whether this device has the versions that the server has. `comebacks` has to know of each that
    /// it lacks, and of each that only it has, which is counted.
    fn has_same_history(&self, home: &Home, sent: &Sent, is_last: bool) -> bool {
        let account = self.account();
        let items = SealedItems::new(&home.device.key, &account.keys);
        let mut here: BTreeMap<String, Body> = BTreeMap::new();
        for id in home.note_ids().into_iter().filter(|id| !home.device.note(id).deleted_elsewhere) {
            for version in home.device.history(&id).into_iter().filter(|version| !version.is_device_only()) {
                let stored = home.device.versions().stored(&version.version_key).unwrap().unwrap();
                let body = as_read_back(&Body::Version(items.body_of_version(&stored).unwrap())).unwrap();
                here.insert(version.version_key, body);
            }
        }
        let comebacks = self.comebacks.borrow();
        for (key, body) in &here {
            match sent.versions.get(key) {
                Some(there) if are_of_the_same_millisecond(body, there) => self.count_allowed("two versions with the same number and time"),
                Some(there) => assert_eq!(body, there, "{} and the version {key}", home.name),
                None => {
                    assert!(comebacks.may_be_alone_with(home, key), "only {} has {body:?}", home.name);
                    if is_last || sent.versions.keys().all(|key| here.contains_key(key)) {
                        self.count_allowed("15(a) versions of a note that is back, on one device only");
                    }
                }
            }
        }
        let lacks: Vec<(&String, &Body)> = sent.versions.iter().filter(|(key, _)| !here.contains_key(*key)).collect();
        assert!(lacks.iter().all(|(key, _)| comebacks.may_lack(home, key)), "{} lacks {lacks:#?}", home.name);
        lacks.is_empty()
    }

    fn check_texts_and_files(&self, homes: &[Rc<Home>]) {
        let (mut somewhere, mut in_histories, mut missing) = (self.texts_there(), BTreeSet::new(), BTreeSet::new());
        let there = self.files_there();
        for home in homes {
            somewhere.extend(home.texts());
            in_histories.extend(home.in_histories());
            let device = &home.device;
            let held = home.files();
            let mut named: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for id in home.note_ids() {
                let of_note = named.entry(id.clone()).or_default();
                of_note.extend(device.note(&id).attachments.into_iter().map(|file| file.id));
                of_note.extend(device.history(&id).into_iter().flat_map(|version| version.attachments).map(|file| file.id));
            }
            let outcome = device.sync();
            let told = outcome.lacking_files.unwrap_or_default();
            for (note, files) in &named {
                let its_own: BTreeSet<String> = device.note(note).attachments.into_iter().map(|file| file.id).collect();
                for file in files.difference(&held) {
                    // Those of a version are fetched once it's restored
                    if !its_own.contains(file) && there.contains(file) {
                        continue;
                    }
                    assert!(!there.contains(file), "{} lacks {file} of {note}, and the server has it", home.name);
                    let is_told = told.get(note).is_some_and(|told| told.contains(file));
                    assert!(is_told || !its_own.contains(file), "{} doesn't say that it lacks {file} of {note}", home.name);
                    missing.insert(file.clone());
                }
                if !device.note(note).deleted_elsewhere {
                    // Nor is a version sent that stays on this device, as some of version 1's do
                    let is_kept_apart = |file: &String| !its_own.contains(file) && device.history(note).iter()
                        .filter(|version| version.attachments.iter().any(|named| named.id == *file)).all(|version| version.is_device_only());
                    let unsent = files.intersection(&held).find(|file| !there.contains(*file) && !is_kept_apart(file));
                    assert_eq!(unsent, None, "{} has this of {note}, and the server doesn't", home.name);
                }
            }
            let named: BTreeSet<String> = named.into_values().flatten().collect();
            let of_before = home.files_of_before.borrow();
            let nameless: Vec<&String> = held.difference(&named).filter(|file| !of_before.contains(*file)).collect();
            assert!(nameless.is_empty(), "{} keeps {nameless:?}, which nothing names", home.name);
        }
        let checked = self.texts.borrow_mut().check(&somewhere, &in_histories, &missing);
        assert_eq!(checked, Ok(()));
    }

    /// Another sync sends nothing and stores nothing.
    fn check_quiet(&self, home: &Home) {
        self.account().server.seen();
        let before = home.device.keep();
        home.device.sync();
        let pushed = self.account().pushes().concat();
        assert!(pushed.is_empty(), "{} sends {:?}", home.name, pushed.iter().map(|item| (&item.kind, &item.id)).collect::<Vec<_>>());
        assert!(home.device.keep().is_same_but_for(&before, &["sync_metadata"]), "{} stores something", home.name);
    }
}
