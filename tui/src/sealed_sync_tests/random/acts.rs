//! What people do, by the keys and functions of the interface. Whoever has a note open can only do
//! what the note view offers.

use std::collections::BTreeSet;
use std::rc::Rc;

use crossterm::event::{KeyCode, KeyEvent};
use rust_i18n::t;
use serde_json::json;

use super::household::{Home, Household, Saved};
use super::texts::{numbers_in, FileGone, Gone};
use crate::backup::{create_backup, restore_backup, RestoreKeys};
use crate::change_tests::vault::Vault;
use crate::export::ImportStrategy;
use crate::models::Note;
use crate::sealed_sync_tests::device::{attach, bin};
use crate::ui::operations::{attachments, bulk, notes};
use crate::ui::state::AppState;

fn press(vault: &mut Vault, key: KeyCode) {
    vault.app.handle_key(KeyEvent::from(key)).unwrap();
}

/// The program has ended, and is there again with nothing open.
pub fn start_again(home: &Home) {
    let mut vault = home.device.vault.borrow_mut();
    let app = &mut vault.app;
    (app.state, app.editing_note_id, app.error) = (AppState::NoteList, None, None);
    app.note_input.clear();
    app.current_tags.clear();
    press(&mut vault, KeyCode::F(12));
    notes::load_notes(&mut vault.app).unwrap();
}

pub fn restore(home: &Home, saved: &Saved) {
    let mut keys = RestoreKeys::within(saved.key);
    keys.vault_key = home.device.key;
    let vault = home.device.vault.borrow();
    let summary = restore_backup(vault.app.db.as_ref().unwrap(), &saved.data, &keys, None).unwrap();
    assert_eq!(summary.failed, 0);
}

impl Household {
    fn listed(&self, home: &Home, which: impl Fn(&Note) -> bool) -> Vec<Note> {
        let mut notes: Vec<Note> = home.note_ids().iter().map(|id| home.device.note(id)).collect();
        notes.retain(which);
        notes
    }

    pub fn act(self: &Rc<Self>, home: &Rc<Home>) {
        match self.throw(24) {
            0 => self.kill(home),
            1 if self.throw(2) == 0 => self.see_changes(|| self.lose(home)),
            2 | 3 => self.see_changes(|| self.close_elsewhere(home)),
            _ => self.act_but_sync(home),
        }
    }

    /// What can be done during a sync too
    pub fn act_but_sync(self: &Rc<Self>, home: &Rc<Home>) {
        self.count("acts");
        self.see_changes(|| self.act_here(home));
    }

    fn act_here(self: &Rc<Self>, home: &Rc<Home>) {
        if home.is_note_open() {
            return match self.throw(5) {
                0..=2 => self.type_text(home),
                _ => self.close(home),
            };
        }
        if let Some(note) = self.pick(&home.conflicts()).filter(|_| self.throw(3) == 0) {
            return self.settle(home, &note);
        }
        if home.device.notes().count_held_deletions().unwrap() > 0 && self.throw(3) == 0 {
            return self.answer(home);
        }
        match self.throw(20) {
            0..=6 => self.open(home),
            7 | 8 => self.change_flag(home),
            9 => self.change_many(home),
            10 => self.change_files(home),
            11 | 12 => self.bin_or_restore(home),
            13 => self.delete_for_good(home),
            14 => self.import(home),
            15 => self.sit_long(home),
            16 => self.restore_a_version(home),
            17 => self.change_searches(home),
            18 => self.write_new(home),
            _ => self.back_up_or_restore(home),
        }
    }

    // ------------------------------------------------------------ The note view

    fn open(&self, home: &Home) {
        let Some(mut note) = self.pick(&self.listed(home, |note| !note.deleted && !note.locked)) else { return };
        // Else few notes that somebody has open have one
        if self.throw(4) == 0 {
            self.attach_file(home, &note);
            note = home.device.note(&note.id);
        }
        self.say(format!("{} opens {}", home.name, note.id));
        {
            let mut vault = home.device.vault.borrow_mut();
            vault.select(&note.id);
            press(&mut vault, KeyCode::Char('t'));
            press(&mut vault, KeyCode::Esc);
        }
        assert!(home.is_note_open());
        let held = home.files();
        *home.files_open.borrow_mut() = note.attachments.into_iter().map(|file| file.id).filter(|file| held.contains(file)).collect();
        self.type_text(home);
        // Most are closed at once, as with `$EDITOR`
        if self.throw(3) > 0 {
            self.close(home);
        }
    }

    fn type_text(&self, home: &Home) {
        let (number, text) = self.texts.borrow_mut().new_text();
        let mut vault = home.device.vault.borrow_mut();
        let app = &mut vault.app;
        let before = numbers_in(&app.note_input);
        if self.throw(3) == 0 {
            app.note_input.push_str(&format!("\n{text}"));
            self.say(format!("{} adds {number}", home.name));
        } else {
            // What was typed before this and not saved was on the screen, and no more than that goes
            let over = home.on_screen.take();
            assert!(over.is_subset(&before));
            self.texts.borrow_mut().allow(over, Gone::TypedOver);
            app.note_input = text;
            self.say(format!("{} types {number}", home.name));
        }
        if self.throw(5) == 0 {
            app.current_tags.push(format!("tag {number}"));
        }
        home.on_screen.borrow_mut().insert(number);
    }

    /// Close the note, if one is open. What was typed is saved then, wherever it goes.
    pub fn close(&self, home: &Home) {
        if !home.is_note_open() {
            return;
        }
        let notes = home.note_ids();
        let (typed, tags, told) = {
            let mut vault = home.device.vault.borrow_mut();
            let typed = numbers_in(&vault.app.note_input);
            let tags = vault.app.current_tags.clone();
            press(&mut vault, KeyCode::Char('q'));
            assert!(matches!(vault.app.state, AppState::NoteList), "{:?}", vault.app.error);
            (typed, tags, vault.app.error.clone())
        };
        self.say(format!("{} closes the note with {typed:?}{}", home.name, told.as_ref().map(|told| format!(": {told}")).unwrap_or_default()));
        for (told_as, count) in [("note.deleted_saved_as_new", "closed: deleted meanwhile"), ("note.closed_saved_as_new", "closed: locked or archived meanwhile")] {
            if told == Some(t!(told_as).to_string()) {
                self.count(count);
                let new: Vec<String> = home.note_ids().into_iter().filter(|id| !notes.contains(id)).collect();
                let [new] = &new[..] else { panic!("{new:?} are new") };
                let new = home.device.note(new);
                assert_eq!(new.tags, tags);
                let files: BTreeSet<String> = new.attachments.into_iter().map(|file| file.id).collect();
                assert!(files.is_superset(&home.files_open.borrow()), "of {:?}, only {files:?} are in the new note", home.files_open);
                assert!(home.files().is_superset(&home.files_open.borrow()), "{:?} were there", home.files_open);
            }
        }
        if !home.on_screen.take().is_empty() {
            assert!(home.texts().is_superset(&typed), "{typed:?} isn't saved");
        }
    }

    /// Whoever isn't typing locks, archives or deletes what somebody else has open, and both sync.
    fn close_elsewhere(self: &Rc<Self>, home: &Rc<Home>) {
        let open_there = |other: &Rc<Home>| {
            let note = other.device.vault.borrow().app.editing_note_id.clone()?;
            (!Rc::ptr_eq(home, other) && !home.is_note_open()).then_some((other.clone(), note))
        };
        let open: Vec<(Rc<Home>, String)> = self.homes().iter().filter_map(open_there).collect();
        let Some((other, note)) = self.pick(&open) else { return self.act_but_sync(home) };
        if let Some(stored) = home.device.find(&note).filter(|note| !note.deleted && !note.locked && !note.archived) {
            if !stored.attachments.is_empty() && self.throw(2) == 0 {
                self.take_file_out(home, &stored);
            }
            let key = ['L', 'z', 'd'][self.throw(3)];
            self.say(format!("{} presses {key} on {note}, which is open at {}", home.name, other.name));
            self.count("locked, archived or deleted while open elsewhere");
            if key == 'd' {
                home.device.act(|vault| bin(vault, &note));
                self.delete_for_good(home);
            } else {
                home.device.act(|vault| vault.press(&note, key));
            }
        }
        self.sync(home, false);
        self.sync(&other, false);
    }

    // ------------------------------------------------------------ The list

    fn change_flag(&self, home: &Home) {
        let Some(note) = self.pick(&self.listed(home, |note| !note.deleted)) else { return };
        let keys = if note.locked { vec!['L'] } else { vec!['p', 'L', 'z', 'C', ']', 'D', 'w'] };
        let key = self.pick(&keys).unwrap();
        self.say(format!("{} presses {key} on {}", home.name, note.id));
        home.device.act(|vault| {
            vault.select(&note.id);
            if key == 'w' { notes::toggle_word_wrap(&mut vault.app).unwrap() } else { vault.press(&note.id, key) }
        });
    }

    fn change_many(&self, home: &Home) {
        let notes = self.listed(home, |note| !note.deleted && !note.archived && !note.locked);
        let (Some(one), Some(other)) = (self.pick(&notes), self.pick(&notes)) else { return };
        let ids = if one.id == other.id { vec![one.id.as_str()] } else { vec![one.id.as_str(), other.id.as_str()] };
        let (number, what) = (self.throw(100), self.throw(4 + ids.len()));
        self.say(format!("{} does {} with {ids:?}", home.name, ["tag", "untag", "colour", "archive", "bin", "combine"][what]));
        home.device.act(|vault| {
            vault.select_all(&ids);
            match what {
                0 => bulk::add_tags_to_selected(&mut vault.app, &[format!("bulk {number}")]),
                1 => bulk::remove_tags_from_selected(&mut vault.app, &one.tags),
                2 => bulk::set_colour_of_selected(&mut vault.app, "yellow"),
                3 => bulk::archive_selected(&mut vault.app),
                4 => bulk::delete_selected(&mut vault.app),
                _ => bulk::combine_selected(&mut vault.app),
            }.unwrap();
            vault.app.selected_note_ids.clear();
            vault.app.is_multi_select_mode = false;
        });
    }

    fn change_files(&self, home: &Home) {
        let with_files = self.listed(home, |note| !note.deleted && !note.locked && !note.attachments.is_empty());
        let note = self.pick(&with_files).filter(|_| self.throw(2) == 0);
        let Some(note) = note.or_else(|| self.pick(&self.listed(home, |note| !note.deleted && !note.locked))) else { return };
        if note.attachments.is_empty() || self.throw(4) == 0 {
            self.attach_file(home, &note);
        } else {
            self.take_file_out(home, &note);
        }
    }

    fn attach_file(&self, home: &Home, note: &Note) {
        self.say(format!("{} attaches a file to {}", home.name, note.id));
        home.device.act(|vault| attach(vault, &note.id, "a file"));
        self.count("files attached");
    }

    fn take_file_out(&self, home: &Home, note: &Note) {
        let file = note.attachments[0].id.clone();
        self.say(format!("{} takes the file {file} out of {}", home.name, note.id));
        home.device.act(|vault| {
            vault.select(&note.id);
            vault.app.selected_attachment = 0;
            attachments::remove_attachment_from_current_note(&mut vault.app).unwrap();
        });
        self.count("files taken out");
        // A sync that was cut off can have sent the note without it too
        let is_named_there = || self.account().note(&note.id).is_some_and(|there| there.attachments.iter().any(|named| named.id == file));
        if !home.files().contains(&file) && !self.files_there().contains(&file) && (home.is_syncing.get() || is_named_there()) {
            self.texts.borrow_mut().allow_files([file], FileGone::TakenOutWhileSent);
        }
    }

    fn bin_or_restore(&self, home: &Home) {
        let Some(note) = self.pick(&self.listed(home, |note| !note.locked)) else { return };
        self.say(format!("{} {} {}", home.name, if note.deleted { "restores" } else { "bins" }, note.id));
        home.device.act(|vault| if note.deleted { vault.press(&note.id, 'r') } else { bin(vault, &note.id) });
    }

    fn delete_for_good(self: &Rc<Self>, home: &Rc<Home>) {
        let binned = self.listed(home, |note| note.deleted);
        let all = self.listed(home, |note| !note.deleted);
        if all.len() >= 10 && self.throw(2) == 0 {
            // So many that the other devices ask before they go
            all.iter().for_each(|note| home.device.act(|vault| bin(vault, &note.id)));
        } else if binned.is_empty() {
            // Else it would hardly ever happen
            let Some(note) = self.pick(&self.listed(home, |note| !note.locked)) else { return };
            home.device.act(|vault| bin(vault, &note.id));
        }
        let binned: Vec<String> = self.listed(home, |note| note.deleted).into_iter().map(|note| note.id).collect();
        let is_emptied = self.throw(4) > 0;
        self.say(format!("{} {} {binned:?}", home.name, if is_emptied { "empties the bin of" } else { "has had for 30 days" }));
        self.see_what_goes(home, |vault| {
            if is_emptied {
                return notes::empty_trash(&mut vault.app).unwrap();
            }
            let later = chrono::Utc::now() + chrono::Duration::days(40);
            vault.purge_expired_bin(later);
            vault.purge_remote_deletions(later);
        });
        self.comebacks.borrow_mut().ever_gone.extend(binned);
        self.look_at_gone(home);
        self.count("bins emptied");
    }

    fn import(self: &Rc<Self>, home: &Rc<Home>) {
        let known: Vec<String> = home.note_ids().into_iter().chain(self.comebacks.borrow().ever_gone.iter().cloned()).collect();
        let Some(id) = self.pick(&known) else { return };
        let (number, text) = self.texts.borrow_mut().new_text();
        let strategy = [ImportStrategy::Replace, ImportStrategy::Replace, ImportStrategy::Newer, ImportStrategy::Merge][self.throw(4)];
        // Before all else that is dated here, or after it
        let modified = ["2021-01-02T00:00:00Z", "2099-01-02T00:00:00Z"][self.throw(2)];
        if strategy == ImportStrategy::Replace {
            // A deletion made before on a device that is still to join counts as the later one then, as in version 1
            let still_to_join = self.homes().iter().filter(|home| !home.has_joined()).map(|home| home.name.clone()).collect();
            self.texts.borrow_mut().is_dated(&id, number, modified.parse().unwrap(), still_to_join);
        }
        let mut file = json!({ "content": text, "tags": ["File"], "pinned": self.throw(2) == 0, "modifiedAt": modified });
        let has_drawing = self.throw(3) == 0;
        if has_drawing {
            let page = uuid::Uuid::new_v4().to_string();
            file["content"] = json!(format!("{text}\n![Page 1](attachment:{page})"));
            file["attachments"] = json!([{ "id": page, "filename": "page.ink", "mimeType": "application/vnd.jottery.ink", "data": "aW5r" }]);
        }
        let is_newer_here = home.device.find(&id).is_some_and(|here| here.modified_at >= modified.parse::<chrono::DateTime<chrono::Utc>>().unwrap());
        self.say(format!("{} imports {text} of {modified} as {id}{}, {strategy:?}", home.name, if has_drawing { " with a drawing" } else { "" }));
        self.count("imports");
        let before = home.texts();
        home.device.act(|vault| vault.import(Vault::in_file(&id, file), strategy));
        assert!(home.texts().is_superset(&before), "what the file replaced is in the history");
        if !home.texts().is_superset(&numbers_in(&text)) {
            assert!(is_newer_here && strategy == ImportStrategy::Newer);
            self.texts.borrow_mut().allow(numbers_in(&text), Gone::NeverStored);
            assert_eq!(home.texts(), before);
        }
    }

    /// Long enough to cut the chain, and in some with a version for each save
    fn sit_long(&self, home: &Home) {
        let Some(note) = self.pick(&self.listed(home, |note| !note.deleted && !note.locked)) else { return };
        let saves = 45 + self.throw(20);
        self.say(format!("{} saves {} {saves} times", home.name, note.id));
        self.count("long sittings");
        for _ in 0..saves {
            home.device.vault.borrow_mut().change(&note.id, |note| note.pinned = !note.pinned);
        }
    }

    fn restore_a_version(&self, home: &Home) {
        let Some(note) = self.pick(&self.listed(home, |note| !note.deleted && !note.locked)) else { return };
        let Some(version) = self.pick(&home.device.history(&note.id)) else { return };
        let before = home.texts();
        self.say(format!("{} goes back to {:?} in {}", home.name, version.content, note.id));
        self.count("versions restored");
        home.device.act(|vault| vault.restore_version(&note.id, &version.version_key));
        assert!(home.texts().is_superset(&before));
    }

    fn change_searches(&self, home: &Home) {
        let names: Vec<String> = home.device.search_names().into_iter().collect();
        let deleted = self.pick(&names).filter(|_| self.throw(3) == 0);
        let name = format!("Search {}", self.throw(4));
        self.say(format!("{} {}", home.name, deleted.as_ref().map_or(format!("saves {name}"), |name| format!("deletes {name}"))));
        self.count("searches changed");
        home.device.act(|vault| match deleted {
            Some(name) => vault.delete_search(&name),
            None => {
                vault.save_search(&name);
                vault.app.search_input.clear();
            }
        });
    }

    fn write_new(&self, home: &Home) {
        let (_, text) = self.texts.borrow_mut().new_text();
        self.say(format!("{} writes {text}", home.name));
        home.device.act(|vault| vault.write_new(&text));
    }

    fn back_up_or_restore(&self, home: &Home) {
        let backups = self.saved.borrow().clone();
        if let Some(saved) = self.pick(&backups).filter(|_| self.throw(2) == 0) {
            let before = home.texts();
            self.say(format!("{} restores a backup", home.name));
            self.count("backups restored");
            restore(home, &saved);
            home.has_restored.set(true);
            notes::load_notes(&mut home.device.vault.borrow_mut().app).unwrap();
            assert!(home.texts().is_superset(&before), "a restore lost {:?}", before.difference(&home.texts()));
            return;
        }
        self.say(format!("{} is backed up", home.name));
        let data = create_backup(home.device.vault.borrow().app.db.as_ref().unwrap(), &home.device.key, None).unwrap();
        self.saved.borrow_mut().push(Rc::new(Saved { data, key: home.device.key }));
    }
}
