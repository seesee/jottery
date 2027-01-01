//! Two devices, and three in half of the runs, changed and synced at random, with everything that
//! the interface offers, with stops, lost answers and people at work during a sync. The server is
//! honest. In the end all of them and the server agree, and every text that somebody typed is
//! somewhere, but for what `texts` names and counts (`agree` has the checks).
//!
//! `RANDOM_SEEDS=from-to cargo test random_seeds -- --nocapture` runs others, and says what was
//! done and allowed. With `RANDOM_JOINING=1` too, those of an account that was synced with version 1
//! until somebody moved it. With `RANDOM_MOVING=1` the devices of either kind move it themselves (`moves`).

mod acts;
mod agree;
mod comebacks;
mod household;
mod moves;
mod texts;

use std::collections::BTreeMap;
use std::rc::Rc;

use self::household::Household;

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

/// A run that fails says what was done, in order.
struct Telling(Rc<Household>);

impl Drop for Telling {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}\n---", self.0.story());
        }
    }
}

/// `is_old`: the devices join an account that they have synced with version 1. `is_moving`: they move it themselves
fn runs(seeds: std::ops::Range<u64>, is_old: bool, is_moving: bool) -> Counts {
    let mut counts = Counts::new();
    for seed in seeds {
        let Telling(household) = &Telling(Household::new(seed, is_old, is_moving));
        for _ in 0..ACTS {
            household.go_on();
        }
        household.finish();
        for (what, count) in household.counts() {
            *counts.entry(what).or_default() += count;
        }
    }
    counts
}

/// Those of the suite, in parts that run beside each other
macro_rules! seeds {
    ($is_old:literal, $is_moving:literal, $($name:ident: $from:literal),*) => {
        $(#[test]
        fn $name() {
            runs($from..$from + if $is_moving { 8 } else { 25 }, $is_old, $is_moving);
        })*
    };
}

seeds! {
    false, false,
    devices_at_random_agree_in_the_end_1: 0, devices_at_random_agree_in_the_end_2: 25,
    devices_at_random_agree_in_the_end_3: 50, devices_at_random_agree_in_the_end_4: 75,
    devices_at_random_agree_in_the_end_5: 100, devices_at_random_agree_in_the_end_6: 125,
    devices_at_random_agree_in_the_end_7: 150, devices_at_random_agree_in_the_end_8: 175
}

seeds! {
    true, false,
    devices_that_join_at_random_agree_in_the_end_1: 0, devices_that_join_at_random_agree_in_the_end_2: 25,
    devices_that_join_at_random_agree_in_the_end_3: 50, devices_that_join_at_random_agree_in_the_end_4: 75
}

seeds! {
    true, true,
    devices_that_move_an_old_account_agree_in_the_end_1: 0, devices_that_move_an_old_account_agree_in_the_end_2: 8,
    devices_that_move_an_old_account_agree_in_the_end_3: 16
}

seeds! {
    false, true,
    devices_that_replace_the_key_agree_in_the_end_1: 0, devices_that_replace_the_key_agree_in_the_end_2: 8,
    devices_that_replace_the_key_agree_in_the_end_3: 16
}

/// Goes on after a seed that fails, and names all of those in the end.
#[test]
fn random_seeds() {
    let Ok(asked) = std::env::var("RANDOM_SEEDS") else { return };
    let (from, to) = asked.split_once('-').expect("RANDOM_SEEDS is from-to");
    let (from, to): (u64, u64) = (from.parse().unwrap(), to.parse().unwrap());
    let (is_old, is_moving) = (std::env::var("RANDOM_JOINING").is_ok(), std::env::var("RANDOM_MOVING").is_ok());
    let (mut counts, mut failed) = (Counts::new(), Vec::new());
    for seed in from..to {
        match std::panic::catch_unwind(|| runs(seed..seed + 1, is_old, is_moving)) {
            Ok(more) => more.into_iter().for_each(|(what, count)| *counts.entry(what).or_default() += count),
            Err(_) => failed.push(seed),
        }
    }
    println!("COUNTS {}", serde_json::to_string(&counts).unwrap());
    println!("FAILED {} of {}: {failed:?}", failed.len(), to - from);
    assert!(failed.is_empty(), "{failed:?}");
}
