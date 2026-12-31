//! A server that doesn't come to an end, says that the vault is another, or answers something else

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::vault::*;
use super::*;
use crate::sealed_sync_tests::server::{Answer, State, Vault};

// ---------------------------------------------------------------- Pages

fn page(items: Vec<Value>, cursor: &str, has_more: bool) -> Value {
    json!({ "items": items, "nextCursor": cursor, "hasMore": has_more, "remaining": 5, "inboxCount": 0 })
}

/// Pages that end nowhere, or that are none
fn pages() -> Vec<Lie> {
    fn gives(name: &'static str, page: impl Fn(&Hostile, usize) -> Value + 'static) -> Lie {
        let page = std::rc::Rc::new(page);
        lie(name, move |hostile| {
            // Made before, as a server thread can't look at the vault's tests
            let pages: Vec<Value> = (0..60).map(|nth| page(hostile, nth)).collect();
            let mut nth = 0;
            hostile.account.server.before(move |seen| {
                seen.is("POST sync/pull").then(|| {
                    nth += 1;
                    Answer::json(pages[(nth - 1) % pages.len()].clone())
                })
            });
        })
        .stops(StopReason::UnreadableReply)
    }
    fn with(name: &'static str, field: &'static str, value: Value) -> Lie {
        gives(name, move |_, _| {
            let mut page = page(vec![], "v2.2.1", false);
            page[field] = value.clone();
            page
        })
    }
    vec![
        gives("gives the same page for ever", |hostile, _| page(vec![json!(hostile.head("note", &id(CLEAN)))], "same", true)),
        gives("goes round in a circle", |hostile, nth| page(vec![json!(hostile.head("note", &id(CLEAN)))], &format!("c{}", nth % 3), true)),
        gives("gives empty pages under ever new cursors", |_, nth| page(vec![], &format!("c{nth}"), true)),
        gives("gives old items under ever new cursors", |hostile, nth| {
            let item = json!(hostile.first_state("note", &id(CLEAN)));
            page(vec![item; 500], &format!("c{nth}"), true)
        }),
        gives("gives more than was asked for", |hostile, _| page(vec![json!(hostile.head("note", &id(CLEAN))); 501], "c", false)),
        with("gives no cursor", "nextCursor", Value::Null),
        with("gives an empty cursor", "nextCursor", json!("")),
        with("gives a cursor of a megabyte", "nextCursor", json!("c".repeat(1 << 20))),
        with("gives a cursor with a line feed", "nextCursor", json!("a\nb")),
        with("has less than nothing left", "remaining", json!(-1)),
        with("has part of an item left", "remaining", json!(0.5)),
        with("has more left than there are numbers", "remaining", json!(1u64 << 60)),
        with("doesn't know whether there is more", "hasMore", json!("yes")),
        with("gives an inbox without a number", "inboxCount", json!(null)),
        with("gives no list of items", "items", json!({ "0": 1 })),
        lie("says that nothing is left when something is", |hostile| {
            on_replies(hostile, "POST sync/pull", |reply, _| reply["remaining"] = json!(0));
        }),
        lie("says that much is left when nothing is", |hostile| {
            on_replies(hostile, "POST sync/pull", |reply, _| reply["remaining"] = json!(1_000_000_000u64));
        }),
    ]
}

#[test]
fn a_pull_without_end_or_sense() {
    check_all(pages());
}

// ---------------------------------------------------------------- Another vault

type Turn = fn(&mut Vault);

const TURNS: [(&str, Turn, StopReason); 5] = [
    ("empty", |vault| vault.state = State::Empty, StopReason::ServerEmpty),
    ("of version 1", |vault| vault.state = State::Legacy, StopReason::NeedsUpgrade),
    ("before a move", |vault| vault.generation = 1, StopReason::LowerGeneration),
    ("after a move", |vault| vault.generation = 3, StopReason::NeedsKey),
    ("under another key", |vault| vault.key_id = "9zKDgsQSvjsn5iAmQCwYcQ".to_string(), StopReason::NeedsKey),
];

/// Between any two requests. Nothing that this device has is for that vault.
#[test]
fn a_vault_that_is_another_all_of_a_sudden() {
    let mut hostile = Hostile::new();
    hostile.again();
    hostile.sync(false);
    let requests = hostile.account.server.seen().len();
    assert!(requests > 6, "{requests}");
    for (name, turn, reason) in TURNS {
        for nth in 0..requests {
            hostile.again();
            let about = format!("the vault is {name} from request {nth} on");
            let (server, account) = (hostile.account.server.clone(), hostile.account.on_server.clone());
            let mut asked = 0;
            hostile.account.server.before(move |_| {
                if asked == nth {
                    server.vault(&account, turn);
                }
                asked += 1;
                None
            });
            let told = hostile.sync(false);
            let seen = hostile.account.server.seen();
            assert_eq!(told.outcome.stopped.map(|stop| stop.reason), Some(reason), "{about}");
            assert_eq!(named(&told), Vec::<String>::new(), "{about}");
            // The request itself, and the question which vault it is
            assert!(seen.len() <= nth + 2, "{about}: {:?}", seen[nth..].iter().map(Seen::line).collect::<Vec<_>>());
            let now = look(&hostile.device);
            assert_kept(&about, &hostile, &now, &[]);
            assert_nothing_made_up(&about, &hostile, &now);
            assert_sent_was_written(&about, &hostile, &seen);
            assert_says_no_secret(&about, &hostile, &told);
            assert!(alone(hostile.device.conn()).is_some());

            let account = hostile.device.account.clone();
            hostile.be_honest();
            hostile.account.server.vault(&hostile.account.on_server, |vault| {
                (vault.state, vault.generation, vault.key_id) = (State::Ready, account.generation, account.key_id);
            });
            hostile.close_the_note();
            assert_eq!(mend(&hostile, false), Ok(()), "{about}");
        }
    }
}

// ---------------------------------------------------------------- Another answer

const ROUTES: [&str; 6] = ["GET vault", "POST sync/push", "POST sync/pull", "GET items", "GET blobs", "PUT blobs"];

/// An honest answer to each kind of request
fn answers(hostile: &mut Hostile) -> Vec<(&'static str, Answer)> {
    let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
    hostile.again();
    let hearing = heard.clone();
    hostile.account.server.after(move |seen, answer| {
        hearing.lock().unwrap().push((seen.line(), answer.clone()));
        answer
    });
    hostile.sync(false);
    let heard = heard.lock().unwrap();
    ROUTES.map(|route| (route, heard.iter().find(|(line, _)| line.starts_with(route)).unwrap_or_else(|| panic!("{route}")).1.clone())).to_vec()
}

#[test]
fn the_answer_to_another_request() {
    let mut hostile = Hostile::new();
    let mut given = answers(&mut hostile);
    for (name, body) in [("null", "null"), ("no JSON", "<html>"), ("a list", "[]"), ("nothing", "")] {
        given.push((name, Answer::bytes(200, body.as_bytes().to_vec())));
    }
    let mut lies = Vec::new();
    for route in ROUTES {
        for (other, answer) in given.iter().filter(|(other, _)| *other != route) {
            let name: &'static str = Box::leak(format!("answers {route} with {other}").into_boxed_str());
            let (route, answer, asked) = (route.to_string(), answer.clone(), route);
            let lied = lie(name, move |hostile| {
                let (route, answer) = (route.clone(), answer.clone());
                hostile.account.server.before(move |seen| seen.is(&route).then(|| answer.clone()));
            });
            lies.push(match (asked, other) {
                // It took the file, and whoever sends it a note that names it hears that it's missing
                ("PUT blobs", _) => lied,
                ("GET items", _) => lied.stops(StopReason::UnreadableReply).names(&["list note 12"]),
                // Anything can be a file until it's opened, but it doesn't come with a 201
                ("GET blobs", other) if *other != "PUT blobs" => lied.names(&["bad file", "bad file"]).mends(Mends::FullPull),
                _ => lied.stops(StopReason::UnreadableReply),
            });
        }
    }
    check_all(lies);
}

/// It's cut off at the limit of what that route can answer.
#[test]
fn an_answer_without_end() {
    let mut lies = Vec::new();
    for route in ROUTES {
        let name: &'static str = Box::leak(format!("answers {route} without end").into_boxed_str());
        let lied = lie(name, move |hostile| {
            hostile.account.server.before(move |seen| seen.is(route).then(|| Answer::endless(b'[')));
        });
        lies.push(match route {
            "GET blobs" => lied.names(&["bad file", "bad file"]).mends(Mends::FullPull),
            "GET items" => lied.stops(StopReason::ReplyTooLarge).names(&["list note 12"]),
            // Its status says all, and the rest isn't read
            "PUT blobs" => lied,
            _ => lied.stops(StopReason::ReplyTooLarge),
        });
    }
    check_all(lies);
}

// ---------------------------------------------------------------- Ten thousand deletions

const MANY: usize = 10_000;

/// Whatever it's under, there is one deletion, of another note.
#[test]
fn one_deletion_under_ten_thousand_ids() {
    let mut hostile = Hostile::new();
    hostile.again();
    let deletion = hostile.old_deletion(&id(REVIVED));
    let ids: Vec<String> = hostile.before.notes.keys().cloned().chain((0..).map(|number| id(1_000_000 + number)))
        .filter(|other| *other != deletion.id).take(MANY).collect();
    let asked = Arc::new(AtomicUsize::new(0));
    let nth = asked.clone();
    hostile.account.server.before(move |seen| {
        seen.is("POST sync/pull").then(|| {
            let from = nth.fetch_add(500, Ordering::SeqCst) % MANY;
            let items = ids[from..from + 500].iter().map(|id| json!(WireItem { id: id.clone(), ..deletion.clone() })).collect();
            page(items, &format!("c{from}"), from + 500 < MANY)
        }).map(Answer::json)
    });
    let told = hostile.sync(false);
    let now = look(&hostile.device);
    assert_eq!(told.outcome.stopped, None);
    assert_eq!(told.outcome.unverified.len(), 1_000, "nobody reads ten thousand");
    // This server sends them again in the second round, which counts them again
    assert_eq!(told.outcome.unrecorded, 2 * (MANY - 1_000));
    assert_kept("one deletion", &hostile, &now, &[]);
    assert_nothing_made_up("one deletion", &hostile, &now);
    assert_says_no_secret("one deletion", &hostile, &told);
    hostile.be_honest();
    hostile.close_the_note();
    assert_eq!(mend(&hostile, true), Ok(()));
}

/// A device of the account that somebody else has now deletes everything, and more. The user is
/// asked, and nothing goes until then, nor for good after it.
#[test]
fn ten_thousand_genuine_deletions() {
    let mut hostile = Hostile::new();
    hostile.again();
    for note in hostile.before.notes.keys() {
        if hostile.account.note(note).is_some() {
            hostile.account.delete_there(note);
        }
    }
    let known = hostile.before.notes.len();
    for number in 0..MANY - known {
        hostile.account.put_deletion(crate::repository::sealed::ItemKind::Note, &id(1_000_000 + number as u32), &[&crate::crypto::sealed::new_token()]);
    }
    let told = hostile.sync(false);
    assert_eq!((told.outcome.stopped, named(&told)), (None, vec![]));
    let now = look(&hostile.device);
    // The other side of a conflict is what the account had, and has no more
    assert_kept("many deletions", &hostile, &now, &["Cherries, theirs"]);
    assert_eq!(told.outcome.held_deletions, now.waiting);
    assert!(now.waiting > hostile.before.waiting);
    // Those that have something unsent stay, whatever the user says
    hostile.close_the_note();
    hostile.device.act(|vault| crate::ui::operations::sync::apply_held_deletions(&mut vault.app).unwrap());
    hostile.sync(false);
    let after = look(&hostile.device);
    assert_eq!(hostile.before.texts.difference(&after.texts).collect::<Vec<_>>(), ["Cherries, theirs"]);
    assert!(after.texts.contains(TYPED));
    for number in [EDITED, OPEN, NEW] {
        assert!(!hostile.device.note(&id(number)).deleted, "note {number}");
        assert!(!hostile.device.is_unsent(&id(number)), "note {number}");
    }
    assert!(hostile.device.note(&id(CLEAN)).deleted_elsewhere);
}
