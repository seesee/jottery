//! What the app shows of an account and asks about it (`crate::ui::account`), from the keys that are
//! pressed to what the server has in the end. Each screen is read as it is drawn.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{backend::TestBackend, Terminal};
use rust_i18n::t;
use serde_json::json;

use super::device::{id, note_body, Account, Device};
use super::joining::vault::old_device;
use super::keys::{apart, opens, put_first_key, set_local_password, stored, wrap_for};
use super::moving::{account_of, Ask, has_synced, lines, once, set, texts_of, NewWorld, OldWorld, COMMIT, ITEMS};
use super::server::{Answer as Reply, FakeServer, Seen};
use crate::api::SessionClient;
use crate::change_tests::vault::token;
use crate::repository::account_answers::{AccountAnswers, Answer};
use crate::db::Database;
use crate::sealed_sync::lock::{alone, while_a_note_is_open, LOCK_SUFFIX, NOTE_LOCK_SUFFIX};
use crate::test_support::{database_password, made_up, text_of};
use crate::sealed_account::Need;
use crate::sealed_move::MovePurpose;
use crate::ui::account::command::{self, Options, Password};
use crate::ui::account::{cards, holds_syncs, Known, MoveView, Screen};
use crate::ui::app::App;
use crate::ui::operations::sync::perform_sync;
use crate::ui::operations::{auth, settings};
use crate::ui::state::AppState;

fn say(key: &str) -> String {
    t!(format!("account_sync.{key}")).to_string()
}

/// Somebody at a device. Its keys are pressed a second apart, unless one is held
struct Person<'d> {
    device: &'d Device,
    now: Cell<Instant>,
}

impl<'d> Person<'d> {
    /// The vault is locked. `database_password` unlocks it
    fn at(device: &'d Device) -> Self {
        set_local_password(device, database_password());
        device.act(|vault| {
            vault.app.settings.sync_enabled = true;
            settings::save_settings(&mut vault.app).unwrap();
            vault.app.lock();
        });
        Self { device, now: Cell::new(Instant::now()) }
    }

    fn app<T>(&self, act: impl FnOnce(&mut App) -> T) -> T {
        act(&mut self.device.vault.borrow_mut().app)
    }

    /// Unlock, and let what that starts come to its end
    fn unlock(&self) -> &Self {
        self.app(|app| {
            app.password_input = database_password().to_string();
            auth::unlock(app).unwrap();
        });
        self.tick()
    }

    fn lock(&self) -> &Self {
        self.app(App::lock);
        self
    }

    fn tick(&self) -> &Self {
        // What comes of one thing can start another
        for _ in 0..4 {
            self.app(App::on_tick);
        }
        self
    }

    /// Let what is on a thread of its own come to its end
    #[track_caller]
    fn wait_for_the_end(&self) -> &Self {
        until("what the account is at is over", || !self.tick().app(|app| app.account.is_at_work()));
        self
    }

    fn press_at_once(&self, code: KeyCode) {
        self.app(|app| app.handle_key_at(KeyEvent::from(code), self.now.get()).unwrap());
    }

    fn press(&self, code: KeyCode) -> &Self {
        self.now.set(self.now.get() + Duration::from_secs(1));
        self.press_at_once(code);
        self.tick()
    }

    fn key(&self, key: char) -> &Self {
        self.press(KeyCode::Char(key))
    }

    fn type_in(&self, text: &str) -> &Self {
        for letter in text.chars() {
            self.key(letter);
        }
        self
    }

    fn enter(&self, password: &str) -> &Self {
        self.type_in(password).press(KeyCode::Enter)
    }

    /// Go to a button by its name, and press it.
    #[track_caller]
    fn choose(&self, button: &str) -> &Self {
        for _ in 0..12 {
            let is_there = self.screen().contains(&format!("▶[ {button} ]"));
            if is_there {
                return self.press(KeyCode::Enter);
            }
            self.press(KeyCode::Tab);
        }
        panic!("no button {button}:\n{}", self.screen());
    }

    fn drawn(&self, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        self.app(|app| {
            app.need_redraw = false;
            terminal.draw(|frame| app.render(frame)).unwrap();
        });
        text_of(terminal.backend().buffer())
    }

    fn screen(&self) -> String {
        self.drawn(100, 60)
    }

    /// Whether the screen says something, wherever its lines are broken
    fn sees(&self, text: &str) -> bool {
        let is_open = self.app(|app| app.account.dialog.is_some());
        is_said(&self.screen(), text, is_open)
    }

    #[track_caller]
    fn reads(&self, key: &str) -> &Self {
        let text = say(key);
        // What a text leaves open is looked at without
        let text = text.split("%{").next().unwrap();
        assert!(self.sees(text), "{key} isn't there:\n{}", self.screen());
        self
    }

    #[track_caller]
    fn reads_nothing_of(&self, key: &str) -> &Self {
        assert!(!self.sees(&say(key)), "{key} is there:\n{}", self.screen());
        self
    }

    fn settings(&self) -> &Self {
        self.key('s')
    }

    fn screen_is(&self, screen: Option<&Screen>) -> bool {
        self.app(|app| app.account.dialog.as_ref().map(|dialog| &dialog.screen) == screen)
    }
}

/// Look again and again, but not for ever: a fault is to fail a test, and not to hang it
#[track_caller]
fn until(what: &str, is_so: impl Fn() -> bool) {
    const FOR_EVER: Duration = Duration::from_secs(60);
    let begun = Instant::now();
    while !is_so() {
        assert!(begun.elapsed() < FOR_EVER, "it never comes to this: {what}");
        std::thread::yield_now();
    }
}

/// Wait for what a lock has ended, and nobody hears of any more, to give the turn of a sync back. The server is
/// at rest before that: its last answer is still to be read
#[track_caller]
fn until_it_lets_go(device: &Device) {
    until("what ran has let go", || alone(device.conn()).is_some());
}

/// Only letters and digits are compared, as the ends of lines come between. A dialogue is read without what
/// is beside it
fn is_said(screen: &str, text: &str, is_open: bool) -> bool {
    let plain = |text: &str| text.chars().filter(|letter| letter.is_alphanumeric()).collect::<String>();
    let inside: String = screen.lines().map(|line| line.chars().skip(12).take(76).collect::<String>()).collect();
    plain(if is_open { &inside } else { screen }).contains(&plain(text))
}

/// An account from before sealed sync, whose password is the one of its devices
fn old_world() -> OldWorld {
    let mut world = OldWorld::new();
    world.password = database_password().to_string();
    world.wrap(&world.password);
    world.there("note", &id(1), "groceries", json!({}));
    world
}

fn new_world() -> NewWorld {
    let mut world = NewWorld::new();
    world.password = database_password().to_string();
    wrap_for(&world.account, &world.password, 2);
    world
}

/// A device that still syncs as before, and an account that another has given a key under a password
fn upgraded(password: &str) -> (Account, Device) {
    let account = Account::new();
    wrap_for(&account, password, account.on_server.generation);
    account.put_note(note_body(&id(1), "from elsewhere", &[&token("a")]));
    let device = old_device(&account);
    (account, device)
}

fn has_answer(device: &Device, answer: Answer) -> bool {
    AccountAnswers::new(device.conn()).has(&device.account.user_id, answer).unwrap()
}

/// Have the server answer with something that doesn't open.
fn spoil(account: &Account) {
    let mut bad = account.head("note", &id(1)).unwrap();
    bad.data = bad.data.chars().rev().collect();
    account.plant(bad);
}

fn are_down(server: &FakeServer, from: &'static str) {
    let mut is_down = false;
    server.before(move |seen: &Seen| {
        is_down |= seen.is(from);
        is_down.then(Reply::lost)
    });
}

// ---------------------------------------------------------------- The upgrade

#[test]
fn the_upgrade_is_offered_once_and_then_only_in_settings() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().reads("upgrade.title");
    assert!(person.app(|app| app.all_notes().len()) == 1, "today's sync goes on");

    person.key('u').reads("upgrade.body").reads("upgrade.old_version").choose(&say("later"));
    assert!(person.screen_is(None) && has_answer(&world.device, Answer::OfferPutOff));
    person.reads_nothing_of("upgrade.title").settings().reads("upgrade.title");
    person.lock().unlock().reads_nothing_of("upgrade.title");
    lines(&world.server);
    person.key('y');
    assert!(lines(&world.server).iter().any(|line| line.contains("v1/sync/push") || line.contains("v1/sync/pull")), "it still syncs as before");
}

#[test]
fn the_upgrade_goes_from_the_offer_to_its_end() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u').enter(&made_up()).reads("join.wrong_here");
    assert!(!world.device.sealed().is_joined().unwrap() && !lines(&world.server).iter().any(|line| line.contains("vault/next")));
    person.enter(database_password()).reads("move.upgrade_done").reads("move.upgrade_done_body").choose(&say("close"));
    assert!(world.device.sealed().is_joined().unwrap());
    assert_eq!(texts_of(&world.account()), set(["note groceries"]));
    person.reads_nothing_of("upgrade.title").reads_nothing_of("move.upgrade_done").settings().reads_nothing_of("upgrade.title");
}

#[test]
fn a_device_that_never_synced_is_warned_and_an_enter_too_many_upgrades_nothing() {
    let world = old_world();
    has_synced(&world.device, false);
    // So that the first sync isn't what makes it one that has
    world.server.before(|seen| seen.is("POST v1/sync/push").then(Reply::lost));
    let person = Person::at(&world.device);
    person.unlock().key('u').reads("upgrade.never_synced");
    person.press(KeyCode::Enter);
    assert!(person.screen_is(None) && has_answer(&world.device, Answer::OfferPutOff), "the safe one comes first");
    person.settings().key('u').choose(&say("upgrade.go_ahead")).reads("upgrade.body");
}

#[test]
fn what_cannot_be_converted_is_shown_and_stays_behind_only_by_its_own_button() {
    let world = old_world();
    world.there("note", &id(2), "", json!({ "content": "nothing that opens" }));
    world.there("note", &id(3), "", json!({ "content": "nor this" }));
    let person = Person::at(&world.device);
    person.unlock().key('u').enter(database_password()).reads("left.title").reads("left.old_only").reads("left.reason.unreadable");
    assert!(!world.device.sealed().is_joined().unwrap());
    // Enter alone agrees to nothing
    person.press(KeyCode::Enter).reads("stop.cancelled.title");
    assert!(has_answer(&world.device, Answer::MoveStopped) && !world.device.sealed().is_joined().unwrap());

    // What is new since is marked as such
    person.choose(&say("carry_on")).enter(database_password());
    world.there("note", &id(4), "", json!({ "content": "one more" }));
    person.choose(&t!("account_sync.left.agree", count = 2)).reads("left.grown");
    assert_eq!(person.screen().matches(&format!("[{}]", say("left.new"))).count(), 1);
    person.choose(&t!("account_sync.left.agree", count = 3)).reads("move.upgrade_done");
    assert!(person.sees(&t!("account_sync.move.left_behind", count = 3)));
}

#[test]
fn a_move_that_stops_says_what_is_known_and_no_more() {
    type Case = (&'static str, fn(&OldWorld), &'static str, &'static [&'static str], &'static [&'static str]);
    let cases: [Case; 5] = [
        ("offline before the switch", |world| are_down(&world.server, ITEMS), "stop.offline.title", &["move.stopped"], &["move.may_be_done", "move.switched"]),
        ("offline at the switch", |world| are_down(&world.server, COMMIT), "stop.offline.title", &["move.may_be_done"], &["move.stopped", "move.switched"]),
        ("offline after the switch", |world| once(&world.server, "GET vault/next", |_| {}), "move.upgrade_done", &[], &["move.stopped", "move.may_be_done"]),
        ("no room", |world| world.server.before(|seen| seen.is(ITEMS).then(|| Reply::coded(507, "storage_quota_exceeded"))), "stop.over_quota.title", &["move.stopped"], &["move.may_be_done"]),
        ("switched off", |world| world.server.before(|seen| seen.is("POST vault/next").then(|| Reply::coded(403, "sealed_sync_off"))), "stop.switched_off.title", &[], &["move.may_be_done", "move.switched"]),
    ];
    for (name, meddle, title, said, unsaid) in cases {
        let world = old_world();
        let person = Person::at(&world.device);
        person.unlock().key('u');
        meddle(&world);
        person.enter(database_password());
        assert!(person.sees(&say(title)), "{name}:\n{}", person.screen());
        for key in said {
            assert!(person.sees(&say(key)), "{name}: {key}:\n{}", person.screen());
        }
        for key in unsaid {
            assert!(!person.sees(&say(key)), "{name}: {key}:\n{}", person.screen());
        }
    }
}

/// The server is gone from some request after the switch on. Whatever the screen says is so
#[test]
fn a_move_is_done_only_once_this_device_is_in() {
    let mut seen_switched = 0;
    for nth in 0.. {
        let world = old_world();
        let person = Person::at(&world.device);
        person.unlock().key('u');
        let (mut since, is_down) = (None, Arc::new(AtomicBool::new(false)));
        let down = is_down.clone();
        world.server.after(move |seen, answer| {
            if seen.is(COMMIT) {
                since = Some(0);
                return answer;
            }
            let Some(count) = &mut since else { return answer };
            *count += 1;
            down.fetch_or(*count > nth, Ordering::SeqCst);
            if down.load(Ordering::SeqCst) { Reply::lost() } else { answer }
        });
        person.enter(database_password());
        let is_in = world.device.sealed().is_joined().unwrap();
        let says = |key: &str| person.sees(&say(key));
        assert_eq!(says("move.upgrade_done"), is_in, "{nth}:\n{}", person.screen());
        assert!(!says("move.stopped"), "{nth}:\n{}", person.screen());
        if !is_in {
            assert!(says("stop.offline.title") && (says("move.switched") || says("move.may_be_done")), "{nth}:\n{}", person.screen());
            seen_switched += usize::from(says("move.switched"));
        }
        if !is_down.load(Ordering::SeqCst) {
            break;
        }
    }
    assert!(seen_switched > 0);
}

/// A server that was put back in the middle of a move. What it had of that may be gone
#[test]
fn of_a_server_that_was_put_back_nobody_says_that_what_was_prepared_is_kept() {
    let world = new_world();
    world.device.write(&id(1), "One");
    world.device.sync();
    let person = Person::at(&world.device);
    person.unlock().settings().key('K').enter(database_password());
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    person.choose(&say("replace.keep")).reads("stop.offline.title").reads("move.stopped").choose(&say("carry_on"));
    world.server.behave();
    world.server.vault(&world.account.on_server, |vault| vault.generation -= 1);
    person.enter(database_password()).reads("stop.restored.title").reads_nothing_of("move.stopped").reads_nothing_of("move.switched");
}

/// Point 45: the program is started again, and the server can't be reached
#[test]
fn nobody_reads_that_nothing_was_switched_while_that_is_uncertain() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    are_down(&world.server, COMMIT);
    person.enter(database_password()).reads("move.may_be_done").choose(&say("close"));
    person.lock().unlock();
    person.reads_nothing_of("move.stopped").settings().reads_nothing_of("move.stopped").reads_nothing_of("move.unfinished");
    assert!(person.sees(&say("move.uncertain_title")) || person.sees(&say("stop.offline.title")), "{}", person.screen());
    world.server.behave();
    person.lock().unlock();
    assert!(world.device.sealed().is_joined().unwrap(), "{}", person.screen());
}

#[test]
fn a_move_goes_on_after_an_unlock_unless_it_was_stopped() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    person.enter(database_password()).reads("stop.offline.title");
    person.lock();
    world.server.behave();
    person.unlock();
    assert!(world.device.sealed().is_joined().unwrap());
    person.reads("move.upgrade_done");

    let world = old_world();
    world.there("note", &id(2), "", json!({ "content": "nothing that opens" }));
    let person = Person::at(&world.device);
    person.unlock().key('u').enter(database_password()).choose(&say("left.not_now")).choose(&say("close"));
    lines(&world.server);
    person.lock().unlock().reads("move.unfinished_upgrade");
    assert!(!lines(&world.server).iter().any(|line| line.contains("vault/next")), "the person had stopped it");
    // It can be given up, and the offer comes back
    person.key('u').choose(&say("move.give_up")).reads("move.gave_up").choose(&say("close"));
    assert_eq!(super::moving::move_id_of(&world.device), None);
    assert!(!has_answer(&world.device, Answer::MoveStopped));
    person.reads("upgrade.title");
}

#[test]
fn a_move_that_was_stopped_while_it_ran_waits_for_the_person_after_an_unlock() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    let (go_on, is_reached) = hold_back(&world.server, |seen| seen.is(ITEMS));
    person.app(App::enable_background_sync);
    person.type_in(database_password()).press(KeyCode::Enter);
    until("the request arrives", || is_reached.try_recv().is_ok());
    person.choose(&say("move.stop")).reads("move.stopping");
    drop(go_on);
    person.wait_for_the_end();
    world.server.behave();
    person.app(|app| app.sync_in_background = false);
    person.reads("move.stopped").choose(&say("close")).lock().unlock().reads("move.unfinished_upgrade");
    assert!(!world.device.sealed().is_joined().unwrap(), "the person had stopped it");
}

/// Nobody presses a key meanwhile. That it may ask again is said before, and it does go on
#[test]
fn the_vault_still_locks_itself_during_a_move_which_the_next_unlock_goes_on_with() {
    let (old, new) = (old_world(), new_world());
    new.device.write(&id(1), "One");
    new.device.sync();
    for (device, server, done) in [(&old.device, &old.server, "move.upgrade_done"), (&new.device, &new.server, "move.replace_done")] {
        let person = Person::at(device);
        person.unlock();
        if done == "move.upgrade_done" {
            person.key('u').reads("move.lock_hint").type_in(database_password());
        } else {
            person.settings().key('K').reads("move.lock_hint").enter(database_password()).reads("replace.choose");
        }
        let (go_on, is_reached) = hold_back(server, |seen| seen.is(ITEMS));
        person.app(App::enable_background_sync);
        if done == "move.upgrade_done" {
            person.press(KeyCode::Enter);
        } else {
            person.choose(&say("replace.keep"));
        }
        until("the request arrives", || is_reached.try_recv().is_ok());
        person.tick().reads("move.keep_open").reads("move.lock_hint");
        person.app(|app| {
            app.key_manager.set_auto_lock(15);
            app.key_manager.pretend_idle_for(Duration::from_secs(16 * 60));
        });
        until("it locks itself", || person.tick().app(|app| !app.is_unlocked()));
        drop(go_on);
        until_it_lets_go(device);
        server.behave();
        person.app(|app| app.sync_in_background = false);
        person.unlock().reads(done);
    }
}

/// A move that waits says so too, and a command, which never locks, doesn't
#[test]
fn what_is_said_of_a_lock_is_said_where_there_is_one() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    are_down(&world.server, ITEMS);
    person.enter(database_password()).choose(&say("carry_on")).reads("move.lock_hint");
    world.server.behave();
    let mut typist = Typist::default();
    assert!(run_command(&world.device, MovePurpose::Upgrade, YES, &mut typist));
    assert!(!typist.said.contains(&say("move.lock_hint")) && !typist.warned.contains(&say("move.lock_hint")));
}

/// Only what the server can't do just now goes on by itself
#[test]
fn a_move_that_a_person_has_to_see_to_waits_for_them_and_not_for_the_next_sync() {
    type Meddle = fn(&OldWorld);
    let begins_again = |world: &OldWorld| lines(&world.server).iter().any(|line| line.contains("vault/next") && !line.starts_with("GET"));
    let cases: [(&str, Meddle, bool); 5] = [
        ("no room", |world| world.server.before(|seen| seen.is(ITEMS).then(|| Reply::coded(507, "storage_quota_exceeded"))), false),
        ("refused at the switch", |world| world.server.before(|seen| seen.is(COMMIT).then(|| Reply::refused(400))), false),
        ("offline", |world| are_down(&world.server, ITEMS), true),
        ("busy", |world| world.server.before(|seen| seen.is(ITEMS).then(|| Reply::refused(503))), true),
        ("timed out", |world| world.server.before(|seen| seen.is(ITEMS).then(|| Reply::refused(408))), true),
    ];
    for (name, meddle, goes_on) in cases {
        let world = old_world();
        let person = Person::at(&world.device);
        person.unlock().key('u');
        meddle(&world);
        person.enter(database_password()).choose(&say("close"));
        assert_eq!(has_answer(&world.device, Answer::MoveStopped), !goes_on, "{name}");
        if goes_on {
            world.server.behave();
            person.key('y').reads("move.upgrade_done");
            continue;
        }
        lines(&world.server);
        for _ in 0..3 {
            person.app(|app| app.sync_requested = Some(false));
            person.tick();
        }
        person.lock().unlock();
        assert!(!begins_again(&world), "{name}: nobody had said so");
        person.reads("move.unfinished_upgrade");
        // Told to, it goes on with what there is
        world.server.behave();
        person.key('u').enter(database_password()).reads("move.upgrade_done");
    }
}

/// A move that the server stopped, and that the person closed. It is to go on with the next sync
fn closed_halfway<'d>(device: &'d Device, server: &FakeServer, purpose: MovePurpose) -> Person<'d> {
    let person = Person::at(device);
    person.unlock();
    are_down(server, ITEMS);
    match purpose {
        MovePurpose::Upgrade => person.key('u').enter(database_password()),
        MovePurpose::ReplaceKey => person.settings().key('K').enter(database_password()).choose(&say("replace.keep")),
    };
    person.reads("stop.offline.title").choose(&say("close"));
    if purpose == MovePurpose::ReplaceKey {
        person.press(KeyCode::Esc);
    }
    server.behave();
    person
}

fn sync_by_itself(person: &Person) {
    person.app(|app| app.sync_requested = Some(false));
    person.tick().wait_for_the_end();
}

/// It went on by itself, with no dialogue, and the server was gone from the switch on, or a little later. The next
/// sync finds that it's done, and the person hears so, also if they are looking at what was known before
#[test]
fn a_hidden_move_that_had_switched_says_that_it_is_done_after_the_next_sync() {
    for (purpose, done) in [(MovePurpose::Upgrade, "move.upgrade_done"), (MovePurpose::ReplaceKey, "move.replace_done")] {
        let mut seen_switched = 0;
        for (nth, is_looked_at) in (0..5).flat_map(|nth| [(nth, false), (nth, true)]) {
            let (old, new) = (old_world(), new_world());
            let (device, server) = match purpose {
                MovePurpose::Upgrade => (&old.device, &old.server),
                MovePurpose::ReplaceKey => (&new.device, &new.server),
            };
            device.write(&id(5), "One");
            let person = closed_halfway(device, server, purpose);
            let mut since = None;
            server.after(move |seen, answer| {
                if since.is_some() || seen.is(COMMIT) {
                    since = Some(since.map_or(0, |count| count + 1));
                }
                if since.is_some_and(|count| count >= nth) { Reply::lost() } else { answer }
            });
            sync_by_itself(&person);
            person.reads_nothing_of("move.unfinished_upgrade").reads_nothing_of("move.unfinished_replace");
            if nth == 0 {
                person.reads("move.uncertain_title").reads_nothing_of(done);
            }
            let known = person.app(|app| match app.account.moving.as_ref().map(|moving| &moving.view) {
                Some(MoveView::Stopped { known, .. }) => *known,
                _ => None,
            });
            let has_switched = known == Some(Known::Done);
            let word = if has_switched { "move.switched" } else { "move.may_be_done" };
            seen_switched += usize::from(has_switched && is_looked_at);
            if is_looked_at && known.is_some() {
                person.key('u').reads(word);
            }
            server.behave();
            sync_by_itself(&person);
            if is_looked_at && has_switched {
                // It can be the answer to what they asked, so they close it themselves
                person.reads(word).press(KeyCode::Enter);
            }
            person.reads(done).reads_nothing_of("move.may_be_done").reads_nothing_of("move.switched").reads_nothing_of("move.uncertain_title");
            if is_looked_at && known.is_some() {
                // Its button is the one that Enter presses
                person.press(KeyCode::Enter);
                person.app(|app| assert!(app.account.dialog.is_none() && app.account.moving.is_none(), "{purpose:?}, {nth}"));
            }
        }
        assert!(seen_switched > 0, "{purpose:?}");
    }
}

/// Also after a sync that did reach the server: the card is what says that the move still waits
#[test]
fn a_hidden_move_that_waits_says_what_is_not_finished_and_why() {
    for (purpose, title) in [(MovePurpose::Upgrade, "move.unfinished_upgrade"), (MovePurpose::ReplaceKey, "move.unfinished_replace")] {
        let (old, new) = (old_world(), new_world());
        let (device, server) = match purpose {
            MovePurpose::Upgrade => (&old.device, &old.server),
            MovePurpose::ReplaceKey => (&new.device, &new.server),
        };
        device.write(&id(5), "One");
        let person = closed_halfway(device, server, purpose);
        are_down(server, ITEMS);
        sync_by_itself(&person);
        person.reads(title);
        server.behave();
        sync_by_itself(&person);
        person.reads(title);
        assert!(is_said(&person.drawn(80, 24), &say(title), false), "small screens have room for it:\n{}", person.drawn(80, 24));
        person.settings().reads(title).reads("stop.offline.title");
    }
}

/// Another device at it, and one that has taken over: whether to go on is the person's to say
#[test]
fn a_move_that_another_device_has_taken_over_does_not_take_it_back_by_itself() {
    let world = old_world();
    let other = world.another();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    person.enter(database_password()).choose(&say("close"));
    world.server.behave();
    world.server.store().minutes += 16;
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    Ask { take_over: true, ..world.ask() }.by(&other);
    world.server.behave();
    person.lock().unlock().key('u').reads("elsewhere.lost_title").choose(&say("close"));
    assert!(has_answer(&world.device, Answer::MoveStopped));
    lines(&world.server);
    person.key('y').key('y').lock().unlock();
    let lines = lines(&world.server);
    assert!(!lines.iter().any(|line| line.contains("vault/next") && !line.starts_with("GET")), "{lines:?}");
}

/// The answer to the commit was lost, and the person gives up what is done by then
#[test]
fn giving_up_what_is_done_already_says_that_it_is_done() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    let mut is_down = false;
    world.server.after(move |seen, answer| {
        is_down |= seen.is(COMMIT);
        if is_down { Reply::lost() } else { answer }
    });
    person.enter(database_password()).reads("move.may_be_done").choose(&say("close"));
    world.server.behave();
    person.key('u').choose(&say("move.give_up")).reads("move.switched").reads_nothing_of("move.gave_up").reads_nothing_of("move.stopped");
}

#[test]
fn another_device_that_is_at_it_is_named_and_taken_over_only_once_it_is_idle() {
    for is_idle in [false, true] {
        let world = old_world();
        // The server's times are long ago, or years ahead
        if !is_idle {
            world.server.store().minutes = 10_000_000;
        }
        world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
        world.ask().by(&world.device);
        world.server.behave();
        world.server.store().minutes += 16;
        let other = world.another();
        let person = Person::at(&other);
        person.unlock().key('u').reads("upgrade.begun_on").enter(database_password()).reads("elsewhere.title");
        if is_idle {
            person.enter(database_password()).reads("move.upgrade_done");
            assert!(other.sealed().is_joined().unwrap());
        } else {
            person.reads("elsewhere.wait").reads_nothing_of("elsewhere.take_over_hint");
            assert!(!person.screen().contains(&say("elsewhere.take_over")));
        }
    }
}

// ---------------------------------------------------------------- Joining

#[test]
fn a_device_gets_the_notes_with_the_account_s_password_and_says_so_only_if_that_is_another() {
    // With this vault's own password nobody is asked
    let (_, device) = upgraded(database_password());
    let person = Person::at(&device);
    person.unlock().reads_nothing_of("join.title");
    assert!(device.sealed().is_joined().unwrap());
    assert_eq!(person.app(|app| app.all_notes().len()), 1, "the list shows what came");

    let other = made_up();
    let (_, device) = upgraded(&other);
    let person = Person::at(&device);
    person.unlock().reads("join.title").key('u').reads("join.upgraded").reads("join.new_password");
    person.reads_nothing_of("join.unknown").enter(&made_up()).reads("join.wrong");
    assert!(!device.sealed().is_joined().unwrap());
    person.enter(&other);
    assert!(person.screen_is(None) && device.sealed().is_joined().unwrap());
    person.reads("join.done_differs").reads_nothing_of("join.title");
    person.settings().reads("password.differs_title");
}

#[test]
fn a_key_that_opened_a_dialogue_types_nothing_into_it() {
    let (_, device) = upgraded(&made_up());
    let person = Person::at(&device);
    person.unlock().key('u');
    for _ in 0..3 {
        person.press_at_once(KeyCode::Char('u'));
    }
    assert!(person.app(|app| app.account.dialog.as_ref().unwrap().inputs[0].is_empty()));
    person.type_in("uu");
    assert_eq!(person.app(|app| app.account.dialog.as_ref().unwrap().inputs[0].len()), 2);
}

#[test]
fn this_device_s_password_becomes_the_account_s_only_by_the_button_that_says_so() {
    let theirs = made_up();
    let world = new_world();
    wrap_for(&world.account, &theirs, 2);
    let person = Person::at(&world.device);
    person.unlock().settings().reads("password.cannot_open_title").reads("password.fix_hint");
    assert!(opens(&world.account, &theirs), "looking changes nothing");
    person.key('o').reads("join.use_own").enter(&made_up()).reads("join.wrong_here");
    assert!(opens(&world.account, &theirs));
    person.enter(database_password());
    assert!(opens(&world.account, database_password()));
    person.reads("password.fixed").reads_nothing_of("password.cannot_open_title");
}

// ---------------------------------------------------------------- A new key

#[test]
fn a_new_key_with_the_password_of_now_or_a_new_one() {
    for changes in [false, true] {
        let world = new_world();
        world.device.write(&id(1), "One");
        let person = Person::at(&world.device);
        person.unlock().settings().key('K').reads("replace.what").reads("replace.limits").reads("replace.devices");
        assert!(person.sees(&format!("{}/user", world.device.account.endpoint)));
        person.enter(&made_up()).reads("join.wrong_here").reads_nothing_of("replace.choose");
        person.enter(database_password()).reads("replace.choose").reads("replace.keep_hint");
        let before = world.account.sync_key();
        let new = made_up();
        if changes {
            person.choose(&say("replace.change")).enter("short").enter("short").reads_nothing_of("move.replace_done");
            person.enter(&new).enter(&new);
        } else {
            person.choose(&say("replace.keep"));
        }
        person.reads("move.replace_done").reads("move.replace_done_body").reads_nothing_of("move.password_changed");
        // By the password alone: the test's own connection can't read a database that SQLCipher has under another one now
        let (on_server, password) = (&world.device.account, if changes { &new } else { database_password() });
        let (wrapped, generation) = world.server.vault(on_server, |vault| (vault.wrapped_key.clone(), vault.generation));
        let key = crate::crypto::sealed::unwrap_sync_key(&wrapped, password, &on_server.user_id, generation).unwrap();
        let after = Account::existing(&world.server, on_server.clone(), *key);
        assert!(after.sync_key() != before);
        assert_eq!(texts_of(&after), set(["note One"]));
    }
}

#[test]
fn a_new_password_is_said_to_have_changed_although_the_key_was_not() {
    let world = new_world();
    let person = Person::at(&world.device);
    person.unlock().settings().key('K').enter(database_password()).choose(&say("replace.change"));
    world.server.before(|seen| seen.line().contains("vault/next").then(Reply::lost));
    let new = made_up();
    person.enter(&new).enter(&new).reads("stop.offline.title").reads("move.password_changed");
    person.choose(&say("close"));
    person.app(|app| assert!(auth::verify_password(app, &new).unwrap()));
}

#[test]
fn a_new_key_for_an_account_with_another_password_calls_a_wrong_one_wrong() {
    let theirs = made_up();
    let world = new_world();
    let person = Person::at(&world.device);
    person.unlock().settings().key('K').enter(database_password());
    // Another device has changed it meanwhile
    wrap_for(&world.account, &theirs, 2);
    person.choose(&say("replace.keep")).reads("move.account_password").reads_nothing_of("join.wrong");
    person.enter(&made_up()).reads("move.account_password").reads("join.wrong");
    person.press(KeyCode::Esc).key('u').reads("join.wrong");
    person.enter(&theirs).reads("move.replace_done");
    assert!(opens(&world.moved(), &theirs) || opens(&world.moved(), database_password()));
}

/// Nobody goes back to the old one in good faith, or is told that the change failed, if nothing is known of it
#[test]
fn a_password_that_may_have_changed_is_not_called_unchanged() {
    let new = made_up();
    let choose_a_new_one = |person: &Person<'_>| {
        person.unlock().settings().key('K').enter(database_password()).choose(&say("replace.change"));
        person.type_in(&new).press(KeyCode::Tab).type_in(&new);
    };
    // It can't be read or written
    let world = new_world();
    let person = Person::at(&world.device);
    choose_a_new_one(&person);
    world.device.conn().execute_batch("ALTER TABLE encryption_metadata RENAME TO away").unwrap();
    person.press(KeyCode::Enter).reads("password.uncertain_title").reads("password.uncertain");
    assert!(!person.sees(&t!("password.change_failed")));
    // The same again, as nothing had come of it
    world.device.conn().execute_batch("ALTER TABLE away RENAME TO encryption_metadata").unwrap();
    person.enter(&new).enter(&new).reads("move.replace_done");

    // It is written, and can't be read after
    let world = new_world();
    let person = Person::at(&world.device);
    choose_a_new_one(&person);
    world.device.conn().execute_batch("CREATE TRIGGER gone AFTER INSERT ON encryption_metadata BEGIN DELETE FROM encryption_metadata; END").unwrap();
    person.press(KeyCode::Enter).reads("move.password_changed");
    assert!(!person.sees(&t!("password.change_failed")));
    assert_eq!(world.server.vault(&world.account.on_server, |vault| vault.generation), world.account.on_server.generation, "nothing was replaced");
}

/// The one that unlocks this device, which is no answer to the question for the account's
#[test]
fn the_vault_s_own_password_is_called_wrong_where_the_account_s_is_asked_for() {
    let theirs = made_up();
    let world = new_world();
    let person = Person::at(&world.device);
    person.unlock().settings().key('K').enter(database_password());
    wrap_for(&world.account, &theirs, 2);
    person.choose(&say("replace.keep")).reads("move.account_password").reads_nothing_of("join.wrong");
    for _ in 0..2 {
        person.enter(database_password()).reads("move.account_password").reads("join.wrong");
    }
    person.enter(&theirs).reads("move.replace_done");

    let world = new_world();
    wrap_for(&world.account, &theirs, 2);
    let mut typist = Typist { passwords: vec![database_password().to_string(), theirs], ..Typist::default() };
    assert!(run_command(&world.device, MovePurpose::ReplaceKey, YES, &mut typist));
    assert_eq!(typist.warned.matches(&say("move.account_password")).count(), 2);
    assert_eq!(typist.warned.matches(&say("join.wrong")).count(), 1, "{}", typist.warned);
}

// ---------------------------------------------------------------- The server's state

#[test]
fn an_emptied_account_gets_nothing_until_the_person_says_so() {
    let world = new_world();
    world.device.write(&id(1), "One");
    world.device.sync();
    world.server.vault(&world.account.on_server, |vault| vault.empty(0));
    lines(&world.server);
    let person = Person::at(&world.device);
    person.unlock().reads("emptied.title").key('u').reads("emptied.body").reads("safe").choose(&say("emptied.keep_paused"));
    let is_on_top = || person.app(|app| cards::top(app).is_some());
    assert!(!is_on_top());
    person.lock().unlock();
    assert!(!is_on_top(), "it was answered");
    person.key('y').reads("emptied.title");
    assert!(!lines(&world.server).iter().any(|line| line.starts_with("POST sync/push") || line.starts_with("PUT")), "paused is paused");
    assert_eq!(world.device.text(&id(1)), "One");
    person.settings().reads("emptied.paused").key('u').enter(&made_up()).reads("join.wrong_here").enter(database_password());
    assert_eq!(texts_of(&account_of(&world.server, &world.device)), set(["note One"]));
    assert!(!person.app(|app| cards::all(app).iter().any(|card| card.title == say("emptied.title"))));
}

#[test]
fn a_server_that_was_put_back_stops_the_sync_and_names_the_way_out() {
    let world = new_world();
    world.server.vault(&world.account.on_server, |vault| vault.generation = 1);
    let person = Person::at(&world.device);
    person.unlock().reads("stop.restored.title").key('u').reads("stop.restored.body").reads("safe");
    assert!(person.screen().contains("jottery account delete-notes"));
}

// ---------------------------------------------------------------- Vault Health

#[test]
fn what_is_out_of_step_is_counted_and_can_be_settled() {
    let world = new_world();
    world.device.write(&id(1), "My list");
    world.device.sync();
    spoil(&world.account);
    let person = Person::at(&world.device);
    person.unlock().settings().reads("attention.title");
    assert!(person.sees(&t!("account_sync.attention.count", count = 1)));
    person.key('H').reads("health.unverified_title").reads("health.unverified.unreadable");
    assert!(person.sees("My list"));
    person.choose(&say("health.fetch_again")).reads("health.not_fetched");
    person.choose(&say("health.replace")).reads("health.replace_message").choose(&say("later")).reads("health.unverified_title");
    person.choose(&say("health.replace")).choose(&say("health.replace"));
    person.reads("health.replaced").reads("health.healthy").choose(&say("close")).key('y');
    assert_eq!(world.account.note(&id(1)).unwrap().content, "My list");
    person.reads_nothing_of("attention.title");
}

#[test]
fn a_note_whose_changes_do_not_go_says_so() {
    let world = new_world();
    world.device.write(&id(1), "My list");
    world.device.sync();
    spoil(&world.account);
    let person = Person::at(&world.device);
    person.unlock().reads("note.unsent").key('H').reads("health.unverified_title").press(KeyCode::Esc);
    person.key('t').press(KeyCode::Esc).reads("note.unsent").key('H').reads("health.unverified_title");
}

#[test]
fn what_the_server_refuses_has_lost_or_never_had_is_named_with_its_reason() {
    let world = new_world();
    world.device.write(&id(1), "Refused list");
    world.device.write(&id(2), "Lost list");
    world.device.write(&id(3), "List without its file");
    world.device.sync();
    let person = Person::at(&world.device);
    person.unlock().key('H').reads_nothing_of("health.title");

    world.server.store().is_bad = Box::new(|item| item.id == id(1));
    world.device.edit(&id(1), "Refused list, changed");
    // The server was put back, and another device went on from what it had then
    let before = world.device.token(&id(2));
    world.device.edit(&id(2), "Lost list, changed");
    world.device.sync();
    let mut chain: Vec<String> = (0..48).map(|number| token(&format!("s{number}"))).collect();
    chain.extend([before, token("older")]);
    world.account.put_note(note_body(&id(2), "Lost list of another branch", &chain.iter().map(String::as_str).collect::<Vec<_>>()));
    let file = world.account.put_file("photo.jpg");
    world.server.vault(&world.account.on_server, |vault| vault.blobs.remove(&file.id));
    world.account.change_there(&id(3), |body| body.attachments.push(file));

    person.key('y').settings().reads("attention.title").key('H');
    let screen = person.drawn(100, 60);
    for (title, name) in [("held_title", "Refused list, changed"), ("lost_title", "Lost list of another branch"), ("missing_title", "List without its file")] {
        let (_, below) = screen.split_once(&say(&format!("health.{title}"))).unwrap_or_else(|| panic!("{title}:\n{screen}"));
        assert!(below.contains(name), "{title}:\n{screen}");
    }
    assert!(screen.contains("photo.jpg") && !screen.contains(&say("health.healthy")), "{screen}");
    assert!(!screen.contains(&say("health.replace")), "nothing here can be replaced:\n{screen}");
}

// ---------------------------------------------------------------- The rest

#[test]
fn nothing_starts_while_a_note_is_open_and_the_screen_says_why() {
    let world = new_world();
    world.device.write(&id(1), "One");
    // Another window of the program
    let another = Database::open_another(&world.device.vault.borrow().path(), database_password()).unwrap();
    let open = while_a_note_is_open(another.connection());
    assert!(open.is_some());
    let person = Person::at(&world.device);
    lines(&world.server);
    person.unlock().settings().key('K').enter(database_password()).choose(&say("replace.keep")).reads("note_open.title").reads("note_open.body");
    assert!(!lines(&world.server).iter().any(|line| line.contains("vault/next")));
}

/// By what is open there, and not by a lock that the test takes itself
#[test]
fn nothing_starts_while_a_note_is_open_in_another_copy_of_the_program() {
    let world = new_world();
    world.device.write(&id(1), "One");
    world.device.sync();
    let person = Person::at(&world.device);
    person.unlock().settings();
    let path = world.device.vault.borrow().path();
    let mut other = App::headless(path.clone(), Database::open_another(&path, database_password()).unwrap(), world.device.key).unwrap();
    crate::ui::operations::notes::load_notes(&mut other).unwrap();
    other.editing_note_id = Some(id(1));
    other.remember_open_note();
    person.key('K').enter(database_password()).choose(&say("replace.keep")).reads("note_open.title");
    other.editing_note_id = None;
    other.remember_open_note();
    person.choose(&say("close")).key('K').enter(database_password()).choose(&say("replace.keep")).reads("move.replace_done");
}

#[test]
fn an_answer_that_cannot_be_stored_is_told_and_the_question_stays() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u');
    world.device.conn().execute_batch("CREATE TRIGGER no BEFORE INSERT ON account_answers BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    person.press(KeyCode::Esc).reads("stop.failed.title");
    assert!(person.screen_is(Some(&Screen::Upgrade)));
}

/// Point 1: what today's user of a server that doesn't offer it sees, asks for and stores
#[test]
fn with_a_server_that_does_not_offer_it_nothing_is_new() {
    let world = old_world();
    world.server.store().is_switched_off = true;
    let person = Person::at(&world.device);
    person.unlock();
    person.app(|app| assert!(cards::top(app).is_none() && cards::all(app).is_empty() && !holds_syncs(app)));
    lines(&world.server);
    person.key('y');
    assert!(lines(&world.server).iter().all(|line| line.contains(" v1/")), "a sync asks for nothing new");
    let section = include_str!("../../locales/en-GB.yml").split_once("\naccount_sync:").unwrap().1;
    let new: Vec<&str> = section.lines().filter_map(|line| line.split_once(": \"")).map(|(_, text)| text.trim_end_matches('"')).filter(|text| text.len() > 14).collect();
    assert!(new.len() > 150);
    for key in ['s', 'K', 'H', 'u', 'o', 'P'] {
        person.key(key);
        for (width, height) in [(80, 24), (160, 90)] {
            let screen = person.drawn(width, height);
            for text in &new {
                assert!(!screen.contains(text), "{key}: {text}:\n{screen}");
            }
        }
        if key == 'P' {
            person.press(KeyCode::Esc);
        }
    }
    person.app(|app| assert!(app.account.dialog.is_none() && matches!(app.state, AppState::Settings { .. })));
    for table in ["account_answers", "sealed_sync WHERE sync_key IS NOT NULL", "pending_key"] {
        assert_eq!(world.device.count(table), 0, "{table}");
    }

    // Beside the vault are the files that keep two copies of the program apart, and nothing is in them. An
    // open note has one too: what the server offers can change while it's open, and another copy hear of it first
    person.app(|app| {
        app.editing_note_id = Some(id(1));
        app.remember_open_note();
    });
    let path = world.device.vault.borrow().path();
    let name = path.file_name().unwrap().to_str().unwrap();
    let mut beside = Vec::new();
    for entry in std::fs::read_dir(path.parent().unwrap()).unwrap() {
        let entry = entry.unwrap();
        if let Some(suffix) = entry.file_name().to_str().unwrap().strip_prefix(name).filter(|suffix| !suffix.is_empty()) {
            beside.push((suffix.to_string(), entry.metadata().unwrap().len()));
        }
    }
    beside.retain(|(suffix, _)| !["-wal", "-shm", "-journal"].contains(&suffix.as_str()));
    beside.sort();
    assert_eq!(beside, [(NOTE_LOCK_SUFFIX.to_string(), 0), (LOCK_SUFFIX.to_string(), 0)]);
}

/// Let the next request of this kind wait until the sender is dropped. The receiver hears of it
fn hold_back(server: &FakeServer, is_it: impl Fn(&Seen) -> bool + Send + 'static) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
    let (reached, is_reached) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    server.before(move |seen| {
        if is_it(seen) {
            let _ = reached.send(());
            let _ = may_go_on.recv();
        }
        None
    });
    (go_on, is_reached)
}

/// A device whose joining is under way on a thread of its own, one of three notes in
fn halfway_in(password: &str) -> (Account, Device) {
    let (account, device) = upgraded(password);
    for number in 2..4 {
        account.put_note(note_body(&id(number), &format!("number {number}"), &[&token("a")]));
    }
    account.server.store().page_limit = 1;
    (account, device)
}

/// Point 41
#[test]
fn a_joining_whose_password_was_right_can_be_hidden_and_its_end_is_told() {
    let theirs = made_up();
    let (account, device) = halfway_in(&theirs);
    let person = Person::at(&device);
    person.unlock().key('u');
    let (go_on, is_reached) = hold_back(&account.server, |seen| seen.is("POST sync/pull") && seen.json()["cursor"] != "");
    person.app(App::enable_background_sync);
    person.type_in(&theirs).press(KeyCode::Enter);
    until("the request arrives", || is_reached.try_recv().is_ok());
    person.tick().reads("join.getting_title").reads("move.keep_open").press(KeyCode::Esc);
    assert!(person.screen_is(None));
    person.reads("join.getting_title").settings();
    assert!(person.sees(&t!("account_sync.move.read_of", read = 1, of = 3)), "{}", person.screen());
    person.key('u').reads("join.getting_title").press(KeyCode::Esc);
    drop(go_on);
    person.wait_for_the_end();
    person.reads("join.done_differs").reads_nothing_of("join.getting_title");
    assert_eq!(person.app(|app| app.all_notes().len()), 3);
}

/// This device made the key, and gives the account its own password once it's in. By then nobody looks at that
#[test]
fn what_keeps_a_hidden_joining_from_its_end_is_told_and_not_in_a_dialogue_about_something_else() {
    type Meddle = fn(&Device, &FakeServer);
    let cases: [(&str, Meddle); 2] = [
        ("password.differs_title", |device, _| set_local_password(device, &made_up())),
        ("stop.offline.title", |_, server| server.after(|seen, answer| if seen.is("PUT vault/key") { Reply::lost() } else { answer })),
    ];
    for (told, meddle) in cases {
        for is_another_open in [false, true] {
            let server = FakeServer::new();
            let device = apart(server.empty_account());
            stored(put_first_key(&device, database_password()).unwrap());
            let key = *device.sealed().pending_key(&device.account.user_id, &device.key).unwrap().unwrap().sync_key;
            let account = Account::existing(&server, device.account.clone(), key);
            for number in 1..4 {
                account.put_note(note_body(&id(number), &format!("number {number}"), &[&token("a")]));
            }
            server.store().page_limit = 1;
            wrap_for(&account, &made_up(), 1);
            let person = Person::at(&device);
            person.unlock().key('u').choose(&say("join.use_own"));
            let (go_on, is_reached) = hold_back(&server, |seen| seen.is("POST sync/pull") && seen.json()["cursor"] != "");
            person.app(App::enable_background_sync);
            person.type_in(database_password()).press(KeyCode::Enter);
            until("the request arrives", || is_reached.try_recv().is_ok());
            person.tick().reads("join.getting_title").press(KeyCode::Esc).settings();
            if is_another_open {
                assert!(person.key('H').screen_is(Some(&Screen::Health)));
            }
            meddle(&device, &server);
            drop(go_on);
            person.wait_for_the_end();
            if is_another_open {
                let dialog = |app: &mut App| app.account.dialog.as_ref().map(|dialog| (dialog.problem.is_some(), dialog.stop.is_some()));
                assert_eq!(person.app(dialog), Some((false, false)), "{told}:\n{}", person.screen());
                person.press(KeyCode::Esc);
            }
            assert!(device.sealed().is_joined().unwrap());
            assert_eq!(person.app(|app| app.account.told.clone()), Some(say(told)), "{}", person.screen());
            person.reads(told);
            until("the account is looked at again", || person.tick().app(|app| app.account.need == Need::Nothing));
        }
    }
}

/// Found with the real server: the second sync, which has no password to try, called it one that is
/// left, once more, of somebody who had typed none
#[test]
fn a_device_whose_key_was_replaced_elsewhere_is_told_that_however_often_it_syncs() {
    let world = new_world();
    world.device.sync();
    let person = Person::at(&world.device);
    person.unlock();
    let theirs = made_up();
    let wrapped = crate::crypto::sealed::wrap_sync_key(&world.account.sync_key(), &theirs, &world.account.on_server.user_id, 3).unwrap();
    world.server.vault(&world.account.on_server, |vault| {
        vault.generation = 3;
        vault.wrap(&wrapped);
    });
    person.key('y').key('y').key('y').key('u').reads("join.replaced").reads_nothing_of("join.almost");
    person.enter(&made_up()).reads("join.wrong").reads("join.replaced").reads_nothing_of("join.almost");
    person.press(KeyCode::Esc).key('y').key('u').reads("join.replaced").reads_nothing_of("join.almost");
    person.enter(&theirs).reads("join.done_differs");
    // In a narrow window too, as the key beside it puts it away
    for width in [80, 40] {
        let screen = person.drawn(width, 24);
        assert!(is_said(&screen, &say("join.done_differs"), false) && screen.contains(&format!("u: {}", say("close"))), "{screen}");
    }
}

/// Whether or not a page of the first had come
#[test]
fn a_right_password_is_not_called_wrong_if_the_key_is_another_by_then() {
    for after_pages in [0, 1] {
        let (first, second) = (made_up(), made_up());
        let (account, device) = halfway_in(&first);
        let person = Person::at(&device);
        person.unlock().key('u');
        let (server, on_server, pages) = (account.server.clone(), account.on_server.clone(), Cell::new(0));
        let wrapped = crate::crypto::sealed::wrap_sync_key(&account.sync_key(), &second, &on_server.user_id, 2).unwrap();
        account.server.before(move |seen| {
            if seen.is("POST sync/pull") {
                if pages.get() == after_pages {
                    server.vault(&on_server, |vault| {
                        vault.generation = 2;
                        vault.wrap(&wrapped);
                    });
                }
                pages.set(pages.get() + 1);
            }
            None
        });
        person.enter(&first).reads("join.almost").reads_nothing_of("join.wrong");
        account.server.behave();
        person.press(KeyCode::Esc).key('y').key('u').reads("join.almost");
        person.enter(&second).reads("join.done_differs");
    }
}

/// It can't be taken back, and its end would be told to nobody
#[test]
fn a_dialogue_stays_open_while_its_password_is_tried() {
    let theirs = made_up();
    let (account, device) = halfway_in(&theirs);
    let person = Person::at(&device);
    person.unlock().key('u');
    let (go_on, is_reached) = hold_back(&account.server, |_| true);
    person.app(App::enable_background_sync);
    person.type_in(&theirs).press(KeyCode::Enter);
    until("the request arrives", || is_reached.try_recv().is_ok());
    for key in [KeyCode::Esc, KeyCode::Enter, KeyCode::Tab] {
        person.press(key);
        assert!(person.screen_is(Some(&Screen::Password)), "{key:?}");
        person.reads("join.working");
    }
    drop((go_on, is_reached));
    account.server.behave();
    person.wait_for_the_end().reads("join.done_differs");
}

#[test]
fn a_joining_that_a_lock_ends_goes_on_with_the_next_unlock() {
    let theirs = made_up();
    let (account, device) = halfway_in(&theirs);
    let person = Person::at(&device);
    person.unlock().key('u');
    let (go_on, is_reached) = hold_back(&account.server, |seen| seen.is("POST sync/pull") && seen.json()["cursor"] != "");
    person.app(App::enable_background_sync);
    person.type_in(&theirs).press(KeyCode::Enter);
    until("the request arrives", || is_reached.try_recv().is_ok());
    person.lock();
    drop(go_on);
    until_it_lets_go(&device);
    account.server.behave();
    person.app(|app| app.sync_in_background = false);
    person.unlock().reads_nothing_of("join.title");
    assert_eq!(person.app(|app| app.all_notes().len()), 3, "{}", person.screen());
}

/// What the last unlock began can be at a request still, as the server is slow, and has the turn of a sync
/// until it's through. Nobody is asked for anything because of that, and it goes on by itself
#[test]
fn an_unlock_before_the_last_one_s_sync_has_let_go_asks_for_nothing_and_goes_on_soon() {
    type Begin = fn() -> (Account, Device);
    let cases: [(&str, Begin); 3] = [
        ("one page is in", || {
            let theirs = made_up();
            let (account, device) = halfway_in(&theirs);
            {
                let person = Person::at(&device);
                let mut pages = 0;
                account.server.before(move |seen| {
                    pages += usize::from(seen.is("POST sync/pull"));
                    (pages > 1).then(Reply::lost)
                });
                person.unlock().key('u').enter(&theirs);
            }
            assert!(device.sealed().is_joining().unwrap());
            account.server.behave();
            (account, device)
        }),
        ("the account's key is still to be opened, by this vault's password", || halfway_in(database_password())),
        ("the account is still to get its first key", || {
            let server = FakeServer::new();
            let device = apart(server.empty_account());
            for number in 1..4 {
                device.write(&id(number), &format!("number {number}"));
            }
            (Account::existing(&server, device.account.clone(), [0; 32]), device)
        }),
    ];
    for (name, begin) in cases {
        let (_account, device) = begin();
        let person = Person::at(&device);
        let turn = alone(device.conn()).unwrap();
        person.unlock().reads_nothing_of("join.title");
        assert!(!device.sealed().is_joined().unwrap() || device.sealed().is_joining().unwrap(), "{name}");
        drop(turn);
        // The seconds that it waits are over
        person.app(|app| assert!(app.sync_paused_until.take().is_some(), "{name}"));
        person.tick().reads_nothing_of("join.title");
        assert_eq!(person.app(|app| (app.all_notes().len(), app.account.need.clone())), (3, Need::Nothing), "{name}:\n{}", person.screen());
        assert!(device.sealed().is_joined().unwrap() && !device.sealed().is_joining().unwrap(), "{name}");
    }
}

#[test]
fn with_two_passwords_the_other_way_out_is_this_device_s() {
    let theirs = made_up();
    let world = new_world();
    world.device.sync();
    // Another device has given the account a new key, under a password that nobody here remembers
    wrap_for(&world.account, &theirs, 2);
    let person = Person::at(&world.device);
    person.unlock().settings().key('o').enter(database_password()).reads("password.fixed");
    assert!(opens(&world.account, database_password()) && !opens(&world.account, &theirs));
}

#[test]
fn an_upgrade_that_the_server_insists_on_is_offered_again_with_the_reason() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock().key('u').choose(&say("later"));
    world.server.before(|seen| seen.line().contains("v1/sync").then(|| Reply::coded(426, "upgrade_required")));
    person.key('y').reads("upgrade.title").settings().reads("upgrade.refused");
}

#[test]
fn changing_the_password_says_what_it_does_not_do() {
    let world = new_world();
    let person = Person::at(&world.device);
    person.unlock().settings().key('P').reads("password.limits_replace").press(KeyCode::Esc);
    wrap_for(&world.account, &made_up(), 2);
    person.key('q').lock().unlock().settings().key('P').reads("password.takes_over");

    let old = old_world();
    let person = Person::at(&old.device);
    person.unlock().settings().key('P').reads_nothing_of("password.limits_replace").reads_nothing_of("password.limits");

    // The new key is one that nobody has, so that isn't said where it gets a password of its own
    let world = new_world();
    let person = Person::at(&world.device);
    person.unlock().settings().key('K').enter(database_password()).choose(&say("replace.change"));
    person.reads("replace.change_hint").reads_nothing_of("password.limits");
}

#[test]
fn a_conflict_that_changes_on_the_screen_is_not_answered_by_a_key_for_the_one_before() {
    let world = new_world();
    world.device.write(&id(1), "base");
    world.device.sync();
    world.account.change_there(&id(1), |body| body.content = "theirs".to_string());
    world.device.edit(&id(1), "mine");
    let person = Person::at(&world.device);
    person.unlock().key('x');
    assert!(person.sees("theirs"));
    // Another copy of the program syncs
    world.account.change_there(&id(1), |body| body.content = "newer".to_string());
    world.device.sync();

    person.key('1').reads("conflict.changed");
    assert!(person.sees("newer"));
    assert_eq!(world.device.conflict_text(&id(1)).as_deref(), Some("newer"), "nothing was done");
    // Held down, it answers nothing
    person.press_at_once(KeyCode::Char('1'));
    person.press_at_once(KeyCode::Char('1'));
    assert!(world.device.conflict(&id(1)).is_some());
    person.key('1');
    assert!(world.device.conflict(&id(1)).is_none());
    assert_eq!(world.account.note(&id(1)).unwrap().content, "mine");
}

#[test]
fn a_conflict_with_a_deletion_offers_only_what_there_is() {
    let world = new_world();
    world.device.write(&id(1), "base");
    world.device.sync();
    let person = Person::at(&world.device);
    person.unlock().key('x');
    assert!(person.sees(&t!("conflict.no_conflict")), "{}", person.screen());
    world.account.change_there(&id(1), |body| body.content = "theirs".to_string());
    world.device.edit(&id(1), "mine");
    world.device.sync();
    world.account.delete_there(&id(1));
    world.device.sync();
    person.key('x').reads("conflict.deleted").reads("conflict.accept_deletion");
    assert!(!person.sees(&t!("status_bar.keep_both")) && !person.sees(&t!("status_bar.keep_server")), "{}", person.screen());
    person.key('3');
    assert!(world.device.conflict(&id(1)).is_some());
    person.key('2');
    assert!(world.device.find(&id(1)).is_none_or(|note| note.deleted));
}

#[test]
fn quitting_in_the_middle_asks_once_and_goes_on_the_next_time() {
    let world = old_world();
    let person = Person::at(&world.device);
    person.unlock();
    // On a thread of its own, which waits for the server until it's told to stop
    let (reached, is_reached) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    world.server.before(move |seen| {
        if seen.is(ITEMS) {
            let _ = reached.send(());
            let _ = may_go_on.recv();
        }
        None
    });
    person.app(App::enable_background_sync);
    person.key('u').type_in(database_password());
    person.press(KeyCode::Enter);
    until("the request arrives", || is_reached.try_recv().is_ok());
    person.tick().reads("move.upgrade_title").reads("move.keep_open").press(KeyCode::Esc).reads("move.show");
    person.key('q').reads("quit.title").reads("quit.body").press(KeyCode::Enter);
    assert!(!person.app(|app| app.should_quit()));
    person.key('q').choose(&say("quit.go"));
    assert!(person.app(|app| app.should_quit()));
    drop(go_on);
    person.app(|app| {
        app.wait_for_sync(Duration::from_secs(10));
        assert!(matches!(app.account.moving.as_ref().unwrap().view, MoveView::Running { .. }));
    });
}

// ---------------------------------------------------------------- The commands

/// Somebody at a terminal, or nobody at the end of a pipe
#[derive(Default)]
struct Typist {
    passwords: Vec<String>,
    /// None for nobody
    agrees: Option<bool>,
    said: String,
    warned: String,
}

impl command::Person for Typist {
    fn say(&mut self, line: &str) {
        self.said += &format!("{line}\n");
    }
    fn warn(&mut self, line: &str) {
        self.warned += &format!("{line}\n");
    }
    fn progress(&mut self, _: &str) {}
    fn password(&mut self, prompt: &str) -> anyhow::Result<Option<Password>> {
        self.warned += &format!("{prompt}\n");
        Ok((!self.passwords.is_empty()).then(|| Password::new(self.passwords.remove(0))))
    }
    fn agrees(&mut self, _: &str) -> anyhow::Result<Option<bool>> {
        Ok(self.agrees)
    }
    fn wait(&mut self) {}
}

fn run_command(device: &Device, purpose: MovePurpose, options: Options, typist: &mut Typist) -> bool {
    set_local_password(device, database_password());
    let (path, key) = (device.vault.borrow().path(), device.key);
    let db = Database::open_another(&path, database_password()).unwrap();
    let mut app = App::headless(path, db, key).unwrap();
    app.settings.sync_enabled = true;
    command::run(&mut app, purpose, Password::new(database_password().to_string()), options, typist).unwrap()
}

const YES: Options = Options { yes: true, leave_behind: false, keep_copies: false, take_over: false, new_password: false };

#[track_caller]
fn has(text: &str, key: &str) {
    let wanted = say(key);
    assert!(text.contains(wanted.split("%{").next().unwrap()), "{key} isn't there:\n{text}");
}

#[test]
fn upgrade_sync_says_what_it_does_and_begins_only_with_a_yes() {
    let world = old_world();
    for agrees in [None, Some(false)] {
        let mut typist = Typist { agrees, ..Typist::default() };
        assert!(!run_command(&world.device, MovePurpose::Upgrade, Options::default(), &mut typist));
        has(&typist.said, "upgrade.body");
        has(&typist.said, "upgrade.old_version");
        assert_eq!(typist.warned.contains(&say("cli.need_yes")), agrees.is_none());
        assert!(!lines(&world.server).iter().any(|line| line.contains("vault/next")));
    }
    let mut typist = Typist { agrees: Some(true), ..Typist::default() };
    assert!(run_command(&world.device, MovePurpose::Upgrade, Options::default(), &mut typist));
    has(&typist.said, "move.upgrade_done");
    assert_eq!(texts_of(&world.account()), set(["note groceries"]));

    let mut typist = Typist::default();
    assert!(run_command(&world.device, MovePurpose::Upgrade, Options::default(), &mut typist), "it is done already");
    has(&typist.said, "stop.already_moved.title");
}

#[test]
fn upgrade_sync_leaves_nothing_behind_without_its_own_flag() {
    let world = old_world();
    world.there("note", &id(2), "", json!({ "content": "nothing that opens" }));
    let mut typist = Typist::default();
    assert!(!run_command(&world.device, MovePurpose::Upgrade, YES, &mut typist));
    has(&typist.warned, "left.reason.unreadable");
    has(&typist.warned, "cli.leave_behind");
    assert!(!world.device.sealed().is_joined().unwrap() && has_answer(&world.device, Answer::MoveStopped));

    assert!(run_command(&world.device, MovePurpose::Upgrade, Options { leave_behind: true, ..YES }, &mut Typist::default()));
    assert_eq!(texts_of(&world.account()), set(["note groceries"]));
}

/// A note whose file has an id that no account can have
#[test]
fn a_command_keeps_copies_of_what_it_leaves_behind_if_it_is_told_to_and_only_then() {
    for keep_copies in [true, false] {
        let world = old_world();
        world.there("note", &id(2), "with a receipt", json!({ "attachments": [world.file("bad", "a receipt")] }));
        let options = Options { leave_behind: true, keep_copies, ..YES };
        assert!(run_command(&world.device, MovePurpose::Upgrade, options, &mut Typist::default()));
        assert_eq!(texts_of(&world.account()).contains("note with a receipt"), keep_copies, "--keep-copies: {keep_copies}");
    }
}

#[test]
fn a_command_takes_over_from_another_device_only_with_its_own_flag() {
    let world = old_world();
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    world.ask().by(&world.device);
    world.server.behave();
    world.server.store().minutes += 16;
    let other = world.another();
    let mut typist = Typist::default();
    assert!(!run_command(&other, MovePurpose::Upgrade, YES, &mut typist), "it took over, and nobody had said so");
    has(&typist.warned, "elsewhere.title");
    has(&typist.warned, "cli.take_over");
    assert!(!other.sealed().is_joined().unwrap());
    assert!(run_command(&other, MovePurpose::Upgrade, Options { take_over: true, ..YES }, &mut Typist::default()));
}

/// A yes that is given beforehand isn't one to what nobody was told
#[test]
fn a_command_warns_of_a_device_that_never_synced_also_if_it_is_not_to_ask() {
    let world = old_world();
    has_synced(&world.device, false);
    // So that the command's own first sync isn't what makes it one that has
    world.server.before(|seen| seen.is("POST v1/sync/push").then(Reply::lost));
    let mut typist = Typist::default();
    run_command(&world.device, MovePurpose::Upgrade, YES, &mut typist);
    has(&typist.said, "upgrade.never_synced");
}

#[test]
fn a_command_whose_commit_got_lost_says_so_and_finishes_the_next_time() {
    let world = old_world();
    are_down(&world.server, COMMIT);
    let mut typist = Typist::default();
    assert!(!run_command(&world.device, MovePurpose::Upgrade, YES, &mut typist));
    has(&typist.warned, "move.may_be_done");
    has(&typist.warned, "cli.again");
    assert!(!typist.warned.contains(&say("move.stopped")));
    world.server.behave();
    assert!(run_command(&world.device, MovePurpose::Upgrade, YES, &mut Typist::default()));
}

#[test]
fn replace_key_changes_the_password_only_if_it_was_typed_twice_and_asks_for_the_account_s_no_more_than_three_times() {
    let world = new_world();
    let (new, options) = (made_up(), Options { new_password: true, ..YES });
    let mut typist = Typist { passwords: vec![new.clone(), made_up()], ..Typist::default() };
    assert!(!run_command(&world.device, MovePurpose::ReplaceKey, options, &mut typist));
    assert!(typist.warned.contains(&*t!("password.change_mismatch")));
    assert!(opens(&world.account, database_password()));

    wrap_for(&world.account, &new, 2);
    let mut typist = Typist { passwords: (0..9).map(|_| made_up()).collect(), ..Typist::default() };
    assert!(!run_command(&world.device, MovePurpose::ReplaceKey, YES, &mut typist));
    has(&typist.warned, "join.wrong");
    assert_eq!(typist.passwords.len(), 6);
    assert!(opens(&world.account, &new), "nothing was replaced");

    let mut typist = Typist { passwords: vec![new.clone()], ..Typist::default() };
    assert!(run_command(&world.device, MovePurpose::ReplaceKey, YES, &mut typist));
    has(&typist.said, "move.replace_done");
}

#[test]
fn a_command_that_cannot_run_names_what_settles_it() {
    let (_, joining) = upgraded(&made_up());
    let old = old_world();
    let off = old_world();
    off.server.store().is_switched_off = true;
    let cases = [
        (&joining, MovePurpose::Upgrade, "join.title", "cli.settle"),
        (&old.device, MovePurpose::ReplaceKey, "cli.can_upgrade", "cli.can_upgrade"),
        (&off.device, MovePurpose::Upgrade, "stop.switched_off.title", "stop.switched_off.body"),
    ];
    for (device, purpose, why, way) in cases {
        let mut typist = Typist::default();
        assert!(!run_command(device, purpose, YES, &mut typist), "{why}");
        has(&typist.warned, why);
        has(&typist.warned, way);
    }
}

#[test]
fn a_command_that_gets_no_answer_says_so_in_one_sentence() {
    let world = new_world();
    world.device.sync();
    for purpose in [MovePurpose::Upgrade, MovePurpose::ReplaceKey] {
        world.server.before(|_| Some(Reply::lost()));
        let mut typist = Typist::default();
        run_command(&world.device, purpose, YES, &mut typist);
        assert!(!typist.warned.contains(": :"), "{}", typist.warned);
        let why = crate::ui::account::texts::stop_text(crate::sealed_sync::run::StopReason::Offline).title;
        assert!(typist.warned.contains(&why) || typist.said.contains(&say("stop.already_moved.title")), "{purpose:?}: {}{}", typist.said, typist.warned);
    }
}

/// What `jottery sync` does and says, and whether it has synced
fn sync_command(device: &Device) -> (bool, String) {
    set_local_password(device, database_password());
    let (path, key) = (device.vault.borrow().path(), device.key);
    let db = Database::open_another(&path, database_password()).unwrap();
    let mut app = App::headless(path, db, key).unwrap();
    command::prepare(&mut app, &Password::new(database_password().to_string()));
    let has_synced = perform_sync(&mut app, false).is_ok();
    (has_synced, command::after_sync(&app, has_synced).join("\n"))
}

#[test]
fn jottery_sync_syncs_as_before_and_names_the_upgrade_or_says_what_keeps_it_from_syncing() {
    let world = old_world();
    let (has_synced, said) = sync_command(&world.device);
    assert!(has_synced && !said.contains('\n') && said.contains("jottery upgrade-sync"), "{said}");
    assert_eq!(world.device.text(&id(1)), "groceries");

    // Begun and not finished, it's no business of a sync to go on with it
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    assert!(!run_command(&world.device, MovePurpose::Upgrade, YES, &mut Typist::default()));
    world.server.behave();
    lines(&world.server);
    let (_, said) = sync_command(&world.device);
    assert!(said.contains("jottery upgrade-sync"), "{said}");
    assert!(!lines(&world.server).iter().any(|line| line.contains(ITEMS)));

    // The password that opens the vault is tried on the account
    let (_, device) = upgraded(database_password());
    assert_eq!(sync_command(&device), (true, String::new()));
    assert_eq!(device.text(&id(1)), "from elsewhere");

    let (_, device) = upgraded(&made_up());
    let (has_synced, said) = sync_command(&device);
    assert!(!has_synced);
    has(&said, "join.title");
    has(&said, "cli.settle");

    let world = old_world();
    world.server.store().is_switched_off = true;
    assert_eq!(sync_command(&world.device), (true, String::new()));
}

/// The server was emptied, and the person chose to keep this device's notes to themselves for now
#[test]
fn a_sync_that_was_to_stay_paused_does_so_after_a_restart_that_finds_nobody_to_ask() {
    let world = new_world();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    world.device.sync();
    world.server.vault(&world.account.on_server, |vault| vault.empty(0));
    AccountAnswers::new(world.device.conn()).set(&world.device.account.user_id, Answer::KeepPaused, true).unwrap();
    // It's there again a moment later, so a sync that isn't held would reach it
    let mut is_lost = false;
    world.server.before(move |seen| (seen.is("GET vault") && !std::mem::replace(&mut is_lost, true)).then(Reply::lost));
    lines(&world.server);
    let synced = sync_command(&world.device);
    assert_eq!((synced.0, lines(&world.server)), (false, vec!["GET vault".to_string()]));
}

#[test]
fn deleting_the_server_s_notes_names_the_highest_generation_seen_if_the_account_takes_one() {
    let server = FakeServer::new();
    let account = server.account();
    for (seen_generation, is_taken) in [(0, true), (7, true), (7, false)] {
        server.before(move |seen| {
            if seen.line().contains("user/login") {
                return Some(Reply::json(json!({ "sessionId": "session", "expiresAt": "2031-01-01T00:00:00Z" })));
            }
            let is_refused = !is_taken && seen.json().get("atLeastGeneration").is_some();
            Some(if is_refused { Reply::refused(400) } else { Reply::bytes(204, Vec::new()) })
        });
        server.seen();
        let password = made_up();
        SessionClient::login(&account.endpoint, "someone@example.com", &password).unwrap().delete_all_notes(&password, seen_generation).unwrap();
        let bodies: Vec<_> = server.seen().iter().skip(1).map(Seen::json).collect();
        let named = json!({ "currentPassword": password, "atLeastGeneration": seen_generation });
        let bare = json!({ "currentPassword": password });
        let wanted = match (seen_generation, is_taken) {
            (0, _) => vec![bare],
            (_, true) => vec![named],
            (_, false) => vec![named, bare],
        };
        assert_eq!(bodies, wanted);
    }
}
