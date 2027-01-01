//! What the app and the commands say about an account. Each reason for stopping has one text, whatever
//! finds it. The texts are the same as in the other apps, under `account_sync` in `locales/`, and this
//! folder names them without that. A test looks for each of them here (`tests/locales_test.rs`).

use rust_i18n::t;

use crate::repository::sealed::{NO_HEAD, CONTRADICTION};
use crate::repository::sealed_key::PasswordCase;
use crate::repository::sealed_move::LeftReason;
use crate::sealed_move::MoveStop;
use crate::sealed_replies::fit_to_show;
use crate::sealed_sync::run::StopReason;

/// The longest name of a device that is shown
const LONGEST_NAME: usize = 80;

/// What something says at its top, and the rest of it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub title: String,
    pub body: String,
}

/// A text by its key under `account_sync`
pub fn say(key: &str) -> String {
    t!(format!("account_sync.{key}")).to_string()
}

pub fn say_count(key: &str, count: usize) -> String {
    t!(format!("account_sync.{key}"), count = count).to_string()
}

/// A table of texts that the compiler wants complete, and whose keys a test can go through
macro_rules! keys {
    ($(#[$about:meta])* $name:ident($kind:ident), $all:ident: $($value:ident => $key:literal,)*) => {
        $(#[$about])*
        fn $name(value: $kind) -> &'static str {
            match value {
                $($kind::$value => $key,)*
            }
        }
        #[cfg(test)]
        const $all: &[&str] = &[$($key),*];
    };
}

keys! {
    stop_key(StopReason), STOPS:
    LowerGeneration => "stop.restored",
    NeedsKey => "stop.needs_key",
    NeedsUpgrade => "stop.needs_upgrade",
    ServerEmpty => "stop.emptied",
    NewAccount => "stop.no_key_yet",
    UnknownUser => "stop.unknown_user",
    UnreadableKey => "stop.unreadable_key",
    OldServer => "stop.old_server",
    Revoked => "stop.revoked",
    Disabled => "stop.disabled",
    SwitchedOff => "stop.switched_off",
    UpdateRequired => "stop.update_app",
    Moving => "stop.moving",
    Redirected => "stop.redirected",
    OverQuota => "stop.over_quota",
    Busy => "stop.busy",
    Offline => "stop.offline",
    TimedOut => "stop.timed_out",
    ServerError => "stop.server_error",
    UnreadableReply => "stop.unreadable_reply",
    ReplyTooLarge => "stop.reply_too_large",
    Locked => "stop.cancelled",
    Left => "stop.left",
    AlreadySyncing => "stop.already_syncing",
    Failed => "stop.failed",
}

/// Of a move. What it shares with a sync is above
fn move_key(reason: MoveStop) -> &'static str {
    match reason {
        MoveStop::Sync(reason) => stop_key(reason),
        MoveStop::AlreadyMoved => "stop.already_moved",
        MoveStop::NoKey => "stop.no_key",
        MoveStop::ForeignKey => "stop.foreign_key",
        MoveStop::NoGenerationLeft => "stop.no_generation_left",
        MoveStop::KeepsChanging => "stop.keeps_changing",
        MoveStop::CopyIncomplete => "stop.copy_incomplete",
        MoveStop::TooMuchLeft => "stop.too_much_left",
        MoveStop::NotCommitted => "stop.not_committed",
    }
}

keys! {
    password_key(PasswordCase), PASSWORDS:
    ChangedElsewhere => "password.differs",
    CannotOpen => "password.cannot_open",
    Damaged => "password.damaged",
}

keys! {
    left_key(LeftReason), LEFT:
    Unreadable => "left.reason.unreadable",
    BadId => "left.reason.bad_id",
    BadDate => "left.reason.bad_date",
    TooLarge => "left.reason.too_large",
    Refused => "left.reason.refused",
}

fn titled(key: &str) -> Text {
    Text { title: say(&format!("{key}.title")), body: say(&format!("{key}.body")) }
}

pub fn stop_text(reason: StopReason) -> Text {
    titled(stop_key(reason))
}

pub fn move_stop_text(reason: MoveStop) -> Text {
    titled(move_key(reason))
}

/// What is the matter with the password of the account
pub fn password_text(case: PasswordCase) -> Text {
    let key = password_key(case);
    Text { title: say(&format!("{key}_title")), body: say(key) }
}

/// Why something can't be converted
pub fn left_text(reason: LeftReason) -> String {
    say(left_key(reason))
}

/// Why something isn't uploaded. Besides these, `reason` can name a field that can't be written down
pub fn held_text(reason: &str) -> String {
    match reason {
        "too_large" => say("health.held.too_large"),
        "bad_request" => say("health.held.refused"),
        "unreadable" => say("health.held.unreadable"),
        crate::sealed_sync::STORAGE_QUOTA => say("stop.over_quota.title"),
        _ => say("health.held.value"),
    }
}

/// The rest are all ways of not opening as what it says it is
pub fn unverified_text(reason: &str) -> String {
    say(match reason {
        NO_HEAD => "health.unverified.missing",
        CONTRADICTION => "health.unverified.contradiction",
        _ => "health.unverified.unreadable",
    })
}

/// So many bytes, in megabytes
pub fn size_text(bytes: u64) -> String {
    format!("{:.1} MB", (bytes as f64 / 1_000_000.0).max(0.1))
}

/// A device's name, which the server could have changed: one line, and nothing that turns the text around it
pub fn device_name(name: Option<&str>) -> Option<String> {
    name.map(|name| fit_to_show(name.trim(), LONGEST_NAME).trim().to_string()).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCALES: [&str; 14] = ["en-GB", "de", "el", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "ru", "tr", "zh"];

    fn is_known(key: &str, locale: &str) -> bool {
        let text = t!(key, locale = locale);
        // Without a text there is the key, or the English one
        !text.contains(key) && (locale == "en-GB" || text != t!(key, locale = "en-GB"))
    }

    #[test]
    fn every_reason_says_something_in_every_language() {
        let moves = [
            MoveStop::AlreadyMoved, MoveStop::NoKey, MoveStop::ForeignKey, MoveStop::NoGenerationLeft, MoveStop::KeepsChanging, MoveStop::CopyIncomplete,
            MoveStop::TooMuchLeft, MoveStop::NotCommitted,
        ];
        let stops = STOPS.iter().copied().chain(moves.map(move_key));
        let mut keys: Vec<String> = stops.flat_map(|key| [format!("{key}.title"), format!("{key}.body")]).collect();
        keys.extend(PASSWORDS.iter().flat_map(|key| [key.to_string(), format!("{key}_title")]));
        keys.extend(LEFT.iter().map(|key| key.to_string()));
        assert_eq!(keys.len(), 2 * (25 + 8) + 6 + 5);
        for locale in LOCALES {
            for key in &keys {
                assert!(is_known(&format!("account_sync.{key}"), locale), "{key} in {locale}");
            }
        }
    }

    #[test]
    fn no_two_reasons_say_the_same() {
        let titles: std::collections::BTreeSet<String> = STOPS.iter().map(|key| t!(format!("account_sync.{key}.title"), locale = "en-GB").to_string()).collect();
        assert_eq!(titles.len(), STOPS.len());
    }

    /// Words of the protocol and of the code. Nobody can know what they mean
    #[test]
    fn no_text_speaks_of_what_only_the_programs_know() {
        let source = include_str!("../../../locales/en-GB.yml");
        let section = &source[source.find("\naccount_sync:").unwrap()..];
        let words: std::collections::BTreeSet<String> = section.lines().filter_map(|line| line.split_once(": \""))
            .flat_map(|(_, text)| text.split(|letter: char| !letter.is_alphabetic()).map(str::to_lowercase).collect::<Vec<_>>()).collect();
        for word in ["sealed", "generation", "legacy", "token", "rev", "revision", "join", "joined", "joining", "envelope", "wrapped"] {
            assert!(!words.contains(word), "{word}");
        }
    }

    #[test]
    fn the_name_of_a_device_cannot_say_more_than_a_name() {
        let name = device_name(Some("Chris\u{202e}s\nphone\u{7}"));
        assert!(name.as_ref().is_some_and(|name| !name.chars().any(|letter| letter.is_control() || letter == '\u{202e}')), "{name:?}");
        assert_eq!(device_name(Some(" \n")), None);
        assert!(device_name(Some(&"long ".repeat(100))).unwrap().chars().count() <= LONGEST_NAME + 1);
    }
}
