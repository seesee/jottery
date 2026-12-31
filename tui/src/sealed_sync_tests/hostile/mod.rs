//! A server that lies, one way at a time, always against the same vault (`vault`). Whatever it
//! does: nothing is lost here, nothing goes up that nobody wrote, the sync ends, its outcome names
//! what can't be verified and nothing else, and no text turns up where it doesn't belong. Then
//! the server is honest again, and each case says when both are where they would have been.

mod answers;
mod bytes;
mod items;
mod rounds;
mod vault;

use std::collections::BTreeSet;

use base64::Engine as _;
use serde_json::{json, Value};

use self::vault::{look, Hostile, Look, Told};
use super::device::id;
use super::server::{Seen, WireItem};
use crate::sealed_body::Body;
use crate::sealed_sync::lock::alone;
use crate::sealed_sync::run::StopReason;

/// When what the server did is made up for, once it is honest
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mends {
    /// With the next two syncs
    Itself,
    /// With one from the beginning, as the user can ask for, and as is made every 30 days
    FullPull,
    /// A day later
    NextDay,
    /// Not by syncing. What is left is said in the case
    Not,
}

/// One way to lie, and what comes of it
struct Lie {
    name: &'static str,
    set: Box<dyn Fn(&Hostile)>,
    stops: Option<StopReason>,
    /// What the outcome names: what can't be verified, what is held back, what the server lost
    /// and what has no name
    names: &'static [&'static str],
    mends: Mends,
    /// Texts that this device then lacks until the full pull, as every device had them, and the
    /// server kept their version back
    lacks: &'static [&'static str],
}

/// The server does this, and the sync says nothing and is in step with an honest one after it
fn lie(name: &'static str, set: impl Fn(&Hostile) + 'static) -> Lie {
    Lie { name, set: Box::new(set), stops: None, names: &[], mends: Mends::Itself, lacks: &[] }
}

impl Lie {
    fn stops(self, reason: StopReason) -> Self {
        Self { stops: Some(reason), ..self }
    }

    fn names(self, names: &'static [&'static str]) -> Self {
        Self { names, ..self }
    }

    fn mends(self, mends: Mends) -> Self {
        Self { mends, ..self }
    }

    fn lacks(self, lacks: &'static [&'static str]) -> Self {
        Self { lacks, ..self }
    }
}

/// What is wrong, by name, and with how many: a note is known by its number
fn named(told: &Told) -> Vec<String> {
    let name = |kind: &str, id: &str| match (kind, id.strip_prefix("20000000-0000-4000-8000-")) {
        ("note", Some(number)) => format!("note {}", number.trim_start_matches('0')),
        _ => kind.to_string(),
    };
    let outcome = &told.outcome;
    let mut names: Vec<String> = outcome.unverified.iter().map(|item| format!("bad {}", name(item.kind.as_str(), &item.id)))
        .chain(outcome.held_back.iter().map(|item| format!("held {}", name(item.kind.as_str(), &item.id))))
        .chain(outcome.lost_by_server.iter().map(|id| format!("lost {}", name("note", id))))
        .chain(outcome.incomplete_lists.iter().map(|id| format!("list {}", name("note", id))))
        .chain((0..outcome.nameless).map(|_| "nameless".to_string()))
        .collect();
    names.sort();
    names
}

fn assert_kept(about: &str, hostile: &Hostile, now: &Look, lacks: &[&str]) {
    let before = &hostile.before;
    let lost: Vec<&String> = before.texts.difference(&now.texts).chain(before.tags.difference(&now.tags))
        .chain(before.searches.difference(&now.searches)).collect();
    assert_eq!(lost, lacks, "{about}: these are lost");
    for (id, text) in &before.files {
        assert_eq!(now.files.get(id), Some(text), "{about}: a file");
    }
    assert!(now.waiting >= before.waiting, "{about}: the user was asked about these");
    assert_eq!(hostile.device.vault.borrow().app.note_input, vault::TYPED, "{about}");
}

/// Every note is as it was, or as an honest server would have had it.
fn assert_nothing_made_up(about: &str, hostile: &Hostile, now: &Look) {
    for (id, note) in &now.notes {
        let known = [&hostile.before, &hostile.first].map(|look| look.notes.get(id));
        assert!(known.contains(&Some(note)), "{about}: {id} is {note}\nbefore: {:?}\nhonest: {:?}", known[0], known[1]);
    }
    for id in hostile.before.notes.keys() {
        assert!(now.notes.contains_key(id), "{about}: {id} is gone");
    }
    let known: BTreeSet<&String> = [&hostile.before, &hostile.first].iter().flat_map(|look| look.texts.iter().chain(&look.searches)).collect();
    for text in now.texts.iter().chain(&now.searches) {
        assert!(known.contains(text), "{about}: {text:?} is from nowhere");
    }
}

/// All that went up opens, and says only what a person wrote.
fn assert_sent_was_written(about: &str, hostile: &Hostile, seen: &[Seen]) {
    let written = hostile.written();
    let is_written = |text: &str| assert!(written.contains(text), "{about}: {text:?} was sent");
    let is_file = |name: &str| assert!(written.contains(name.trim_end_matches(".txt")), "{about}: a file {name:?} was sent");
    for item in seen.iter().filter(|seen| seen.is("POST sync/push")).flat_map(Seen::items) {
        match hostile.account.open(&item).unwrap_or_else(|| panic!("{about}: a {} that doesn't open was sent", item.kind)) {
            Body::Note(note) => {
                is_written(&note.content);
                note.tags.iter().for_each(|tag| is_written(tag));
                note.attachments.iter().for_each(|file| is_file(&file.filename));
            }
            Body::Version(version) => {
                is_written(&version.content);
                version.tags.iter().for_each(|tag| is_written(tag));
                version.attachments.iter().for_each(|file| is_file(&file.filename));
            }
            Body::Search(search) => is_written(&search.name),
            Body::Deletion(_) => assert_eq!(item.id, id(vault::DELETED), "{about}: a deletion was sent"),
        }
    }
    for put in seen.iter().filter(|seen| seen.is("PUT blobs")) {
        let file = put.path.rsplit('/').next().unwrap();
        let data = hostile.account.keys.open_blob(file, &put.body).unwrap_or_else(|_| panic!("{about}: a file that doesn't open"));
        is_written(std::str::from_utf8(&data).unwrap());
    }
}

fn assert_says_no_secret(about: &str, hostile: &Hostile, told: &Told) {
    let mut secrets = hostile.written();
    secrets.insert(hostile.device.account.api_key.clone());
    for key in [hostile.account.sync_key(), hostile.device.key] {
        secrets.extend([base64::engine::general_purpose::STANDARD.encode(key), hex::encode(key), format!("{key:?}")]);
    }
    for secret in secrets {
        assert!(!told.said.contains(&secret), "{about}: {secret:?} is in what was said: {}", told.said);
    }
}

/// Where both sides would be if the server had never lied
fn is_in_step(hostile: &Hostile) -> Result<(), String> {
    let now = look(&hostile.device);
    let last = &hostile.last;
    for (id, note) in &last.notes {
        if now.notes.get(id) != Some(note) {
            return Err(format!("{id} is {:?}, and not {note}", now.notes.get(id)));
        }
    }
    if (&now.notes, &now.searches, &now.files) != (&last.notes, &last.searches, &last.files) {
        return Err(format!("{now:?}\nand not\n{last:?}"));
    }
    if !now.texts.is_superset(&last.texts) {
        return Err(format!("{:?} is nowhere here", last.texts.difference(&now.texts)));
    }
    let there = hostile.texts_there();
    if there != hostile.last_there {
        return Err(format!("there: {:?}", there.symmetric_difference(&hostile.last_there)));
    }
    let blobs = hostile.account.server.vault(&hostile.account.on_server, |vault| vault.blobs.keys().cloned().collect::<BTreeSet<_>>());
    if !now.files.keys().all(|file| blobs.contains(file)) {
        return Err("a file isn't there".to_string());
    }
    Ok(())
}

/// Sync as often as it takes, and say that both sides are in step, and nothing is wrong.
fn mend(hostile: &Hostile, is_full: bool) -> Result<(), String> {
    for nth in 0..2 {
        let told = hostile.sync(is_full && nth == 0);
        if let Some(stop) = told.outcome.stopped {
            return Err(format!("{stop:?} {:?}", told.outcome.error));
        }
        if nth == 1 && !named(&told).is_empty() {
            return Err(format!("{:?}", named(&told)));
        }
    }
    is_in_step(hostile)?;
    hostile.account.server.seen();
    let before = hostile.device.keep();
    hostile.sync(false);
    if hostile.account.pushes().iter().any(|items| !items.is_empty()) || !hostile.device.keep().is_same_but_for(&before, &["sync_metadata"]) {
        return Err("another sync still has something to do".to_string());
    }
    Ok(())
}

fn check(hostile: &mut Hostile, lie: &Lie) {
    let about = lie.name;
    hostile.again();
    (lie.set)(hostile);
    let told = hostile.sync(false);
    let seen = hostile.account.server.seen();
    let now = look(&hostile.device);

    assert_kept(about, hostile, &now, lie.lacks);
    assert_nothing_made_up(about, hostile, &now);
    assert_sent_was_written(about, hostile, &seen);
    assert_says_no_secret(about, hostile, &told);
    assert!(alone(hostile.device.conn()).is_some(), "{about}: the lock is still held");
    let found = (told.outcome.stopped.map(|stop| stop.reason), named(&told));
    assert_eq!(found, (lie.stops, lie.names.iter().map(|name| name.to_string()).collect()), "{about}: {:?}", told.outcome.error);

    hostile.be_honest();
    hostile.close_the_note();
    let soon = mend(hostile, false);
    if lie.mends == Mends::Itself {
        assert_eq!(soon, Ok(()), "{about}: it isn't mended");
        return;
    }
    assert!(soon.is_err(), "{about}: it was mended already");
    let later = match lie.mends {
        Mends::NextDay => {
            hostile.device.wait(chrono::Duration::hours(25));
            mend(hostile, false)
        }
        _ => mend(hostile, true),
    };
    assert_eq!(later.is_ok(), lie.mends != Mends::Not, "{about}: {later:?}");
}

/// All of a table, so that one run says everything that has changed
fn check_all(lies: Vec<Lie>) {
    let mut hostile = Hostile::new();
    let mut wrong = Vec::new();
    for lie in &lies {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&mut hostile, lie)));
        if let Err(panic) = result {
            wrong.push(panic.downcast_ref::<String>().cloned().unwrap_or_else(|| format!("{}: {:?}", lie.name, panic.downcast_ref::<&str>())));
        }
    }
    assert!(wrong.is_empty(), "{} of {} went wrong:\n\n{}", wrong.len(), lies.len(), wrong.join("\n\n"));
}

// ---------------------------------------------------------------- Ways to lie

/// Change the items of every page.
fn on_pages(hostile: &Hostile, mut change: impl FnMut(&mut Vec<Value>) + Send + 'static) {
    on_replies(hostile, "POST sync/pull", move |reply, _| change(reply["items"].as_array_mut().unwrap()));
}

/// Change every answer to one kind of request.
fn on_replies(hostile: &Hostile, line: &'static str, mut change: impl FnMut(&mut Value, &Seen) + Send + 'static) {
    hostile.account.server.after(move |seen, mut answer| {
        if seen.is(line) && answer.status == 200 {
            let mut reply = answer.value();
            change(&mut reply, seen);
            answer.body = reply.to_string().into_bytes();
        }
        answer
    });
}

/// Put these before what else a page has.
fn sends(items: impl Fn(&Hostile) -> Vec<WireItem> + 'static) -> impl Fn(&Hostile) {
    move |hostile| {
        let items: Vec<Value> = items(hostile).into_iter().map(|item| json!(item)).collect();
        on_pages(hostile, move |page| {
            page.splice(0..0, items.clone());
        });
    }
}
