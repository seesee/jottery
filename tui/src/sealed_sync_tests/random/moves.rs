//! The devices move the account themselves, and give it another key later, which is done as it is in life:
//! the network goes, the program is killed, somebody works on or changes the password meanwhile, gives
//! it up, or goes on at another device. All else of these runs has to hold of it too.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::LazyLock;

use serde_json::json;

use super::household::{Home, Household};
use crate::crypto::{CryptoService, EncryptedData, WRAPPING_ITERATIONS, WRAPPING_KDF_VERSION};
use crate::repository::sync::SyncRepository;
use crate::sealed_move::{GaveUp, MoveOutcome, MovePurpose, MoveResult, MoveStop};
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync::{join, JoinResult};
use crate::sealed_sync_tests::device::{Account, Device};
use crate::sealed_sync_tests::joining::vault::joiner;
use crate::sealed_sync_tests::keys::change_password_of;
use crate::sealed_sync_tests::moving::{give_up, move_id_of, Ask, Clockwork, COMMIT};
use crate::sealed_sync_tests::server::Answer;
use crate::sealed_vault::AccountVault;
use crate::test_support::made_up;

/// The same ones in each run, as it takes long to derive a key from one
static PASSWORDS: LazyLock<Vec<String>> = LazyLock::new(|| (0..8).map(|_| made_up()).collect());

pub fn first_password() -> String {
    PASSWORDS[0].clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Well,
    Killed,
    Offline,
    Meanwhile,
    Stopped,
    GivenUp,
    /// By the server at the commit, when all else is done and the copies are made
    Refused,
}

/// For what the account's key is under, and by whom
#[derive(Default)]
pub struct Named {
    /// Every password that this vault has had
    pub had: BTreeSet<String>,
    /// The key that the account had, and this device too, when this one's password was changed
    pub changed_for: Option<String>,
    /// It is moving the account at this moment
    pub is_moving: bool,
}

impl Household {
    fn a_password(&self) -> String {
        PASSWORDS[self.throw(PASSWORDS.len())].clone()
    }

    fn name_of(password: &str) -> String {
        PASSWORDS.iter().position(|known| known == password).map_or("none".to_string(), |at| format!("password {at}"))
    }

    pub fn wrap_old(&self, password: &str) {
        let (crypto, user_id) = (CryptoService::new(), &self.account().on_server.user_id);
        let wrapping_key = crypto.derive_wrapping_key(password, user_id).unwrap();
        let blob = serde_json::to_string(&crypto.wrap_master_key(&wrapping_key, &self.master_key()).unwrap()).unwrap();
        self.account().server.store().old.as_mut().unwrap().wrap(json!({ "blob": blob, "kdfVersion": WRAPPING_KDF_VERSION, "kdfIterations": WRAPPING_ITERATIONS }));
    }

    /// What opens the account's key as the server has it
    fn read_password(&self) -> (String, [u8; 32]) {
        let account = self.account();
        let user_id = &account.on_server.user_id;
        let (is_old, crypto) = (self.is_in_version_1(), CryptoService::new());
        let old = is_old.then(|| account.server.store().old.as_ref().unwrap().wrapped().unwrap());
        let (wrapped, generation) = account.server.vault(&account.on_server, |vault| (vault.wrapped_key.clone(), vault.generation));
        PASSWORDS.iter().find_map(|password| {
            let key = match &old {
                Some(key) => {
                    let blob: EncryptedData = serde_json::from_str(key["blob"].as_str().unwrap()).unwrap();
                    crypto.unwrap_master_key(&crypto.derive_wrapping_key(password, user_id).unwrap(), &blob).ok()?
                }
                None => *crate::crypto::sealed::unwrap_sync_key(&wrapped, password, user_id, generation).ok()?,
            };
            Some((password.clone(), key))
        }).expect("the account's key is under a password that nobody has")
    }

    fn key_id(&self) -> String {
        let account = self.account();
        account.server.vault(&account.on_server, |vault| vault.key_id.clone())
    }

    /// The account stays under the password that somebody last named for it. A vault that gets another takes
    /// it along if that was the same one, or if the device is in the account by then, whatever it had.
    pub fn look_at_password(&self, home: &Home, named: Option<String>) {
        if self.is_another_moving(home) {
            return;
        }
        let (now, _) = self.read_password();
        let named = named.unwrap_or_else(|| self.password_of_the_account(home));
        let changed_for = home.named.borrow_mut().changed_for.take();
        let is_taken_along = home.named.borrow().had.contains(&named) || changed_for == Some(self.key_id());
        // Version 1 has other rules, and tests of its own
        let is_right = self.is_in_version_1() || now == named || is_taken_along && now == *home.password.borrow();
        assert!(is_right, "the account is under {} instead of {}", Self::name_of(&now), Self::name_of(&named));
        *self.account_password.borrow_mut() = now;
    }

    pub fn change_the_password(&self, home: &Home) {
        let new = self.a_password();
        if new == *home.password.borrow() {
            return;
        }
        self.say(format!("{} changes its password to {}", home.name, Self::name_of(&new)));
        let is_moving = move_id_of(&home.device).is_some();
        self.count(if is_moving { "passwords changed during a move" } else { "passwords changed" });
        if home.device.sealed().device().unwrap().is_some_and(|device| device.key_id == self.key_id()) {
            home.named.borrow_mut().changed_for = Some(self.key_id());
        }
        home.device.act(|vault| change_password_of(&mut vault.app, &new));
        home.named.borrow_mut().had.insert(new.clone());
        home.password.replace(new);
        if !home.is_syncing.get() {
            self.look_at_password(home, None);
        }
    }

    /// Nobody is told that the account has another password if it hasn't. That it has one is first looked at
    /// as the vault is unlocked, which here is by opening the account's key.
    pub fn check_passwords(&self) {
        for home in self.homes() {
            let Device { key, link, .. } = &home.device;
            let vault = AccountVault::connected(home.device.conn(), key, link).unwrap().unwrap();
            let there = vault.read_situation().unwrap().vault.unwrap();
            let opens = vault.open_account_key(&there, &home.password.borrow()).is_ok();
            self.look_at_password(&home, None);
            assert_eq!(opens, *home.password.borrow() == *self.account_password.borrow(), "{}", home.name);
            assert!(!opens || !home.device.sealed().has_other_password().unwrap(), "{} is told of another password", home.name);
        }
    }

    /// Then it can have given the account a new password that isn't noted yet. It is looked at when that one is done
    fn is_another_moving(&self, home: &Home) -> bool {
        self.homes().iter().any(|other| !std::ptr::eq(&**other, home) && other.named.borrow().is_moving)
    }

    /// The one that was noted last, or that of a device which is at work now and has just taken its own along
    fn password_of_the_account(&self, home: &Home) -> String {
        let (noted, (now, _)) = (self.account_password.borrow().clone(), self.read_password());
        let is_taken_along = self.homes().iter().filter(|other| !std::ptr::eq(&***other, home) && other.is_syncing.get()).any(|other| {
            let named = other.named.borrow();
            now == *other.password.borrow() && (named.had.contains(&noted) || named.changed_for == Some(self.key_id()))
        });
        if is_taken_along { now } else { noted }
    }

    /// By the password that the account has now
    pub fn join_by_password(&self, home: &Home) -> JoinResult {
        let password = if self.is_another_moving(home) { self.read_password().0 } else { self.password_of_the_account(home) };
        joiner(&home.device, |joiner| join(joiner, Some(&password), &mut |_, _| {}))
    }

    // ------------------------------------------------------------ The move

    /// It isn't done at once. In between all go about their day.
    pub fn move_themselves(self: &Rc<Self>) {
        let purpose = if self.is_in_version_1() { MovePurpose::Upgrade } else { MovePurpose::ReplaceKey };
        let before = self.key_id();
        self.count(&format!("moves: {purpose:?}"));
        let all = [How::Well, How::Well, How::Killed, How::Killed, How::Killed, How::Offline, How::Meanwhile, How::Meanwhile, How::GivenUp, How::Stopped];
        let mut mover = self.a_present_home();
        if purpose == MovePurpose::Upgrade {
            self.may_have_an_odd_note();
        }
        for tries in 1.. {
            assert!(tries <= 30, "the account can't be moved");
            self.see_changes(|| self.close(&mover));
            self.sync(&mover, false);
            let is_refused = self.odd.borrow().is_some() && tries <= 4 && self.throw(3) > 0;
            let how = if is_refused { How::Refused } else if tries > 5 { How::Well } else { all[self.throw(all.len())] };
            self.move_once(&mover, purpose, how);
            if self.key_id() != before {
                return;
            }
            self.go_on_with_odd(&mover);
            for _ in 0..self.throw(4) {
                let homes = self.homes();
                let home = &homes[self.throw(homes.len())];
                match self.throw(10) {
                    0..=4 => { self.sync(home, true); }
                    5 => self.change_the_password(home),
                    _ => self.act(home),
                }
            }
            let is_lost = !self.homes().iter().any(|home| Rc::ptr_eq(home, &mover));
            if is_lost || self.throw(4) == 0 {
                mover = self.a_present_home();
                self.count("moves taken to another device");
            }
        }
    }

    fn a_present_home(&self) -> Rc<Home> {
        let present: Vec<_> = self.homes().into_iter().filter(|home| !self.is_away(home)).collect();
        self.pick(&present).unwrap()
    }

    fn move_once(self: &Rc<Self>, home: &Rc<Home>, purpose: MovePurpose, how: How) {
        let server = self.account().server.clone();
        let nth = self.throw(70);
        let (key_before, password_before) = (self.key_id(), home.password.borrow().clone());
        // A change that version 1's server lacks is finished with the vault's own
        let owes = purpose == MovePurpose::Upgrade && SyncRepository::new(home.device.conn()).get_metadata().unwrap().unwrap().server_key_stale;
        let mut password = if owes { password_before.clone() } else { self.account_password.borrow().clone() };
        let new_password = if purpose == MovePurpose::Upgrade { None } else {
            match self.throw(4) { 0 => Some(self.a_password()), 1 => Some(password_before.clone()), _ => None }
        };
        if new_password.is_some() {
            self.count("passwords chosen for a new key");
        }
        self.say(format!("{} moves the account: {purpose:?}, {how:?} at {nth}{}", home.name, new_password.as_ref().map(|new| format!(", to {}", Self::name_of(new))).unwrap_or_default()));
        server.store().minutes += 16;

        if how == How::Offline {
            let mut answered = 0;
            server.after(move |_, answer| {
                answered += 1;
                if answered > nth / 2 { Answer::lost() } else { answer }
            });
        }
        let (household, at_home) = (self.clone(), home.clone());
        let (is_over, mut passed) = (Rc::new(Cell::new(false)), 0);
        let over = is_over.clone();
        Device::at_points(move |_| {
            passed += 1;
            // It joins at the end, also for another key, and somebody can attach one before that and take it out again
            at_home.files_of_before.borrow_mut().extend(at_home.files());
            if passed <= nth || matches!(how, How::Well | How::Offline | How::Refused) || over.replace(true) {
                return;
            }
            match how {
                How::Meanwhile if household.throw(5) < 2 => household.change_the_password(&at_home),
                How::Meanwhile => household.act_during(&at_home),
                How::Stopped => at_home.device.link.cancelled.store(true, Ordering::SeqCst),
                _ => {
                    at_home.device.link.cancelled.store(true, Ordering::SeqCst);
                    household.kill(&at_home);
                }
            }
        });
        let texts = home.texts();
        home.is_syncing.set(true);
        let begun = self.comebacks.borrow_mut().now();
        let mut ask = Ask { purpose, password: password.clone(), new_password: new_password.clone(), take_over: true, agreed: Vec::new(), copy_notes: false };
        home.named.borrow_mut().is_moving = true;
        if self.odd.borrow().is_some() {
            let (on, account, mut is_over) = (server.clone(), self.account().on_server.clone(), false);
            server.before(move |seen| {
                if how == How::Refused && seen.is(COMMIT) {
                    return Some(Answer::coded(403, "sealed_sync_off"));
                }
                if !is_over && on.store().old.as_ref().is_some_and(|old| old.is_sealed) {
                    is_over = true;
                    Self::clear_away(&on, &account);
                }
                None
            });
        }
        let go = |ask: &Ask| ask.at(&home.device, &Clockwork::default(), &mut |_| {});
        let mut outcome = self.agree_to_copies(ask.clone(), go);
        // Another device has changed the account's since, so that one's is asked for
        let accounts = self.account_password.borrow().clone();
        if matches!(outcome.result, MoveResult::NeedsPassword) && owes && accounts != password && *home.password.borrow() == password_before {
            self.count("moves that asked for the password of another device");
            password = accounts;
            ask.password = password.clone();
            outcome = self.agree_to_copies(ask, go);
        }
        self.check_server_is_at_rest();
        home.named.borrow_mut().is_moving = false;
        home.is_syncing.set(false);
        Device::at_no_points();
        server.behave();
        home.device.link.cancelled.store(false, Ordering::SeqCst);

        let (has_moved, is_changed) = (self.key_id() != key_before, *home.password.borrow() != password_before);
        // Nobody named one for the new key, so it's the one that the account had at the end
        if has_moved && new_password.is_none() && home.named.borrow().changed_for.as_ref() == Some(&key_before) {
            home.named.borrow_mut().changed_for = Some(self.key_id());
        }
        self.look_at_password(home, has_moved.then(|| new_password.unwrap_or(password)));
        self.judge(home, &outcome, how, is_changed);
        if has_moved {
            self.odd_is_over();
        }
        if !self.is_in_version_1() {
            self.look_there(home);
        }
        self.look_at_gone(home);
        if matches!(&outcome.result, MoveResult::Done { join: JoinResult::Joined { .. }, .. }) {
            self.comebacks.borrow_mut().has_synced(home, begun);
        }
        if !has_moved && how != How::Meanwhile {
            self.check_copies(home, &texts);
        }
        self.check_nothing_went(home, &texts);

        if how == How::GivenUp || how == How::Refused && self.throw(2) == 0 {
            if let Some(move_id) = move_id_of(&home.device) {
                let ended = give_up(&home.device, &move_id);
                assert!(matches!(ended, GaveUp::Done | GaveUp::Committed), "{ended:?}");
                assert_eq!(matches!(ended, GaveUp::Committed), has_moved);
                self.count(&format!("given up: {ended:?}"));
            }
        }
    }

    /// An honest server and one key for all leave nothing behind, and nothing without a reason.
    fn judge(&self, home: &Home, outcome: &MoveOutcome, how: How, is_changed: bool) {
        let said = match &outcome.result {
            MoveResult::Done { left_behind, .. } if !self.is_of_odd(*left_behind) => panic!("{left_behind} items were left behind"),
            MoveResult::Done { join: JoinResult::Joined { .. }, may_hold_old_copies: false, .. } => "done",
            MoveResult::Done { join: JoinResult::Stopped { .. }, .. } if how != How::Well => "done, and not joined",
            // What was typed when it began isn't the password any more
            MoveResult::NeedsPassword | MoveResult::WrongPassword if is_changed => "another password is wanted",
            MoveResult::Done { join: JoinResult::NeedsPassword { .. } | JoinResult::WrongPassword { .. }, .. } if is_changed => "done, and another password is wanted",
            MoveResult::Stopped { reason: MoveStop::Sync(StopReason::Offline), .. } if how == How::Offline => "offline",
            MoveResult::SwitchedOff if how == How::Refused => "refused",
            MoveResult::Stopped { reason: MoveStop::Sync(StopReason::Locked), .. } if matches!(how, How::Killed | How::GivenUp | How::Stopped) => "stopped",
            _ => panic!("{} {how:?}: {outcome:?}", home.name),
        };
        self.say(format!("  {said}"));
        self.count(&format!("move {how:?}: {said}"));
    }

    /// The key that the account has now, as everybody gets it who knows the password
    pub fn take_new_key(&self) {
        if self.account().keys.key_id() == self.key_id() {
            return;
        }
        let (before, (_, key)) = (self.account(), self.read_password());
        let account = Account::existing(&before.server, before.on_server.clone(), key);
        assert_eq!(account.keys.key_id(), self.key_id());
        let (items, blobs) = before.server.vault(&before.on_server, |vault| (vault.all(), vault.blobs.clone()));
        for item in &items {
            assert!(account.open(item).is_some() && before.open(item).is_none(), "{} {}", item.kind, item.id);
        }
        assert!(blobs.iter().all(|(id, sealed)| account.keys.open_blob(id, sealed).is_ok()));
        self.set_account(account);
    }
}
