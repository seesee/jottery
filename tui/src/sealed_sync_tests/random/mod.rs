//! Two devices, and three in half of the runs, changed and synced at random, with everything that
//! the interface offers, with stops, lost answers and people at work during a sync. The server is
//! honest. In the end all of them and the server agree, and every text that somebody typed is
//! somewhere, but for what `texts` names and counts (`agree` has the checks).
//!
//! `SEEDS=200 cargo test agree_in_the_end` runs so many of each of the four kinds, as CI does.
//! `RANDOM_SEEDS=from-to cargo test random_seeds -- --nocapture` runs others, and says what was
//! done and allowed. With `RANDOM_JOINING=1` too, those of an account that was synced with version 1
//! until somebody moved it. With `RANDOM_MOVING=1` the devices of either kind move it themselves (`moves`).

mod acts;
mod agree;
mod comebacks;
mod copied;
mod household;
mod moves;
mod texts;

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use self::household::Household;
use super::device::{Account, Device};

/// The same numbers for the same seed, so that a failure can be looked at
pub struct Dice(u64);

impl Dice {
    pub fn throw(&mut self, sides: usize) -> usize {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((mixed ^ (mixed >> 31)) % sides as u64) as usize
    }
}

/// How often something was done, or allowed
type Counts = BTreeMap<String, usize>;

const ACTS: usize = 40;

/// `is_old`: the devices join an account that they have synced with version 1. `is_moving`: they move it themselves
fn runs(seeds: std::ops::Range<u64>, is_old: bool, is_moving: bool) {
    let (counts, failed) = lives(seeds, |seed, household| {
        let household = household.get_or_init(|| Household::new(seed, is_old, is_moving));
        for _ in 0..ACTS {
            household.go_on();
        }
        household.finish();
        household.counts()
    });
    println!("COUNTS {}", serde_json::to_string(&counts).unwrap());
    println!("FAILED {}: {failed:?}", failed.len());
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Each of them, whatever becomes of the one before. Gives the seed and the reason of those that fail, and
/// says what was done in them.
fn lives(seeds: std::ops::Range<u64>, live: impl Fn(u64, &OnceCell<Rc<Household>>) -> Counts) -> (Counts, Vec<String>) {
    let (mut counts, mut failed) = (Counts::new(), Vec::new());
    for seed in seeds {
        let household = OnceCell::new();
        match std::panic::catch_unwind(AssertUnwindSafe(|| live(seed, &household))) {
            Ok(more) => more.into_iter().for_each(|(what, count)| *counts.entry(what).or_default() += count),
            Err(panicked) => {
                // Whatever is to be done at the points of this life isn't for the next one
                Device::at_no_points();
                let reason = panicked.downcast_ref::<String>().map(String::as_str).or(panicked.downcast_ref::<&str>().copied());
                eprintln!("{}\n---", household.get().map_or("before the first act".to_string(), |household| household.story()));
                failed.push(format!("seed {seed}: {}", reason.unwrap_or("for no reason that can be read")));
            }
        }
    }
    (counts, failed)
}

/// Without this a fault shows as the end of the whole program, with the results of all other tests, and
/// nobody knows where to look.
#[test]
fn a_life_that_fails_inside_of_a_sync_is_named_with_its_reason_and_the_next_one_runs() {
    let on_a_thread_that_ends = std::thread::spawn(|| {
        lives(0..3, |seed, _| {
            let device = Rc::new(Account::new().device());
            if seed == 1 {
                // It holds the device, as each life does
                let at_point = device.clone();
                Device::at_points(move |_| panic!("{} found something", at_point.account.generation));
                device.sync();
            }
            Counts::from([("lived".to_string(), 1)])
        })
    });
    let (counts, failed) = on_a_thread_that_ends.join().unwrap();
    assert_eq!((counts["lived"], failed), (2, vec!["seed 1: 1 found something".to_string()]));

    // Nor does it matter if something is still to be done as a thread ends
    std::thread::spawn(|| {
        let device = Rc::new(Account::new().device());
        let at_point = device.clone();
        Device::at_points(move |_| drop(at_point.link.clone()));
    }).join().unwrap();
}

/// A few of each kind for the suite. CI runs 200 in a job of its own, with `SEEDS`. Whoever changes a rule
/// runs some hundred others with `RANDOM_SEEDS`
fn some() -> std::ops::Range<u64> {
    0..std::env::var("SEEDS").map_or(5, |count| count.parse().expect("SEEDS is how many"))
}

#[test]
fn devices_at_random_agree_in_the_end() {
    runs(some(), false, false);
}

#[test]
fn devices_that_join_at_random_agree_in_the_end() {
    runs(some(), true, false);
}

#[test]
fn devices_that_move_an_old_account_agree_in_the_end() {
    runs(some(), true, true);
}

#[test]
fn devices_that_replace_the_key_agree_in_the_end() {
    runs(some(), false, true);
}

#[test]
fn random_seeds() {
    let Ok(asked) = std::env::var("RANDOM_SEEDS") else { return };
    let (from, to) = asked.split_once('-').expect("RANDOM_SEEDS is from-to");
    runs(from.parse().unwrap()..to.parse().unwrap(), std::env::var("RANDOM_JOINING").is_ok(), std::env::var("RANDOM_MOVING").is_ok());
}
