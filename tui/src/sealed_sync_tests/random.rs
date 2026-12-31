//! Two devices and one note, changed and synced at random, with stops and lost answers. In the
//! end both and the server agree, no text that somebody typed is lost without their doing, and
//! a server that lost nothing is never said to have.

use std::sync::atomic::Ordering;

use serde_json::json;

use super::busy::assert_in_step;
use super::device::{id, Account, Device};
use super::server::Answer;
use crate::change_tests::vault::{Choice, Vault};
use crate::export::ImportStrategy;

/// The same numbers for the same seed, so that a failure can be looked at
struct Dice(u64);

impl Dice {
    fn throw(&mut self, sides: usize) -> usize {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((mixed ^ (mixed >> 31)) % sides as u64) as usize
    }
}

struct Run {
    account: Account,
    devices: [Device; 2],
    dice: Dice,
    said: Vec<String>,
    texts: usize,
}

impl Run {
    fn new(seed: u64) -> Self {
        let account = Account::new();
        let devices = [account.device(), account.device()];
        devices[0].write(&id(1), "The first text");
        for device in &devices {
            device.sync();
        }
        Self { account, devices, dice: Dice(seed), said: vec![format!("seed {seed}")], texts: 0 }
    }

    fn new_text(&mut self) -> String {
        self.texts += 1;
        format!("Text {}", self.texts)
    }

    fn sync(&mut self, which: usize, may_stop: bool) {
        let device = &self.devices[which];
        // What is unsent here is to be somewhere here afterwards
        // and so is what a deletion made elsewhere left in the bin
        let own = device.find(&id(1)).filter(|note| note.deleted_elsewhere || device.is_unsent(&id(1))).map(|note| note.content);
        let kind = if may_stop { self.dice.throw(6) } else { 0 };
        let nth = self.dice.throw(if kind == 5 { 4 } else { 14 });
        match kind {
            4 => {
                let cancelled = device.link.cancelled.clone();
                let mut passed = 0;
                Device::at_points(move |_| {
                    passed += 1;
                    if passed > nth {
                        cancelled.store(true, Ordering::SeqCst);
                    }
                });
            }
            5 => {
                let mut answered = 0;
                self.account.server.after(move |_, answer| {
                    answered += 1;
                    if answered > nth { Answer::lost() } else { answer }
                });
            }
            _ => {}
        }
        let outcome = device.try_sync();
        Device::at_no_points();
        self.account.server.behave();
        device.link.cancelled.store(false, Ordering::SeqCst);
        self.said.push(format!("device {which} syncs, stopped {:?}", outcome.stopped));
        assert!(kind >= 4 || outcome.stopped.is_none(), "{:?}\n{:#?}", outcome.error, self.said);
        assert!(outcome.lost_by_server.is_empty(), "the server lost nothing\n{:#?}", self.said);
        assert!(outcome.unverified.is_empty() && outcome.held_back.is_empty(), "{:#?}", self.said);
        if let Some(own) = own {
            assert!(device.all_texts().contains(&own), "{own:?} is lost\n{:#?}", self.said);
        }
    }

    fn settle(&mut self, which: usize) {
        let choice = [Choice::Mine, Choice::Servers, Choice::Both][self.dice.throw(3)];
        let device = &self.devices[which];
        let sides = [device.text(&id(1)), device.conflict_text(&id(1)).unwrap()];
        self.said.push(format!("device {which} keeps {choice:?} of {sides:?}"));
        self.devices[which].settle(&id(1), choice);
        if choice == Choice::Both {
            let all = self.devices[which].all_texts();
            assert!(sides.iter().all(|side| all.contains(side) || side == "(deleted)"), "{sides:?}\n{:#?}", self.said);
        }
    }

    fn act(&mut self) {
        let which = self.dice.throw(2);
        let note = id(1);
        let text = self.new_text();
        let device = &self.devices[which];
        let here = device.find(&note);
        if device.conflict(&note).is_some() && self.dice.throw(2) == 0 {
            return self.settle(which);
        }
        let device = &self.devices[which];
        let is_live = here.as_ref().is_some_and(|note| !note.deleted);
        let what = match (self.dice.throw(12), here.is_some()) {
            (0..=3, true) if is_live => {
                device.edit(&note, &text);
                format!("types {text}")
            }
            // A sitting, which other devices see as a chain that is cut
            (4, true) if is_live => {
                for save in 0..60 {
                    device.retype(&note, &format!("{text}, save {save}"));
                }
                format!("saves {text} 60 times")
            }
            (5, true) if is_live => {
                device.act(|vault| vault.press(&note, 'p'));
                "pins".to_string()
            }
            (6 | 7, true) if is_live => {
                device.bin(&note);
                "bins".to_string()
            }
            (6 | 7, true) => {
                device.restore(&note);
                "restores".to_string()
            }
            (8, true) => {
                device.purge(&note);
                "deletes for good".to_string()
            }
            (9, _) if here.is_none() || is_live => {
                device.act(|vault| vault.import(Vault::in_file(&note, json!({ "content": text, "pinned": false })), ImportStrategy::Replace));
                format!("imports {text}")
            }
            _ => return self.sync(which, true),
        };
        self.said.push(format!("device {which} {what}"));
    }

    fn finish(mut self) {
        // Whoever has a conflict settles it, until there is none
        for _ in 0..12 {
            for which in [0, 1] {
                self.sync(which, false);
                if self.devices[which].conflict(&id(1)).is_some() {
                    self.settle(which);
                    self.sync(which, false);
                }
            }
        }
        for device in &self.devices {
            assert!(device.conflict(&id(1)).is_none(), "{:#?}", self.said);
            assert_in_step(&self.account, device, &format!("{:#?}", self.said));
        }
        let texts = |device: &Device| -> Vec<(String, String, bool)> {
            let mut notes: Vec<_> = device.notes().list(true, &device.key).unwrap().into_iter()
                .filter(|note| !note.deleted_elsewhere)
                .map(|note| (note.id, note.content, note.deleted)).collect();
            notes.sort();
            notes
        };
        assert_eq!(texts(&self.devices[0]), texts(&self.devices[1]), "{:#?}", self.said);
    }
}

fn runs(seeds: std::ops::Range<u64>) {
    for seed in seeds {
        let mut run = Run::new(seed);
        for _ in 0..40 {
            run.act();
        }
        run.finish();
    }
}

#[test]
fn two_devices_at_random_agree_in_the_end_1() {
    runs(0..30);
}

#[test]
fn two_devices_at_random_agree_in_the_end_2() {
    runs(1000..1030);
}

#[test]
fn two_devices_at_random_agree_in_the_end_3() {
    runs(2000..2030);
}
