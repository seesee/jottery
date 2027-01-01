//! A server that says what isn't so. It can keep a move from ending, and no more than that: nothing is
//! joined, given away, left behind or forgotten on the strength of what it says.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::either::{Either, PURPOSES};
use super::*;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync_tests::device::id;
use crate::sealed_sync_tests::server::{Answer, Seen};

type Tells = Box<dyn FnMut(&Seen, Answer) -> Answer + Send>;

/// Move it with a server that changes its answers, which has an end, and give what came of it. After that
/// the server tells the truth, and the move comes to the end that it would have had.
#[track_caller]
fn told(world: &mut Either, about: &str, tells: Tells) -> MoveOutcome {
    world.start();
    let count = Arc::new(AtomicUsize::new(0));
    let (asked, mut tells) = (count.clone(), tells);
    world.server.after(move |seen, answer| {
        asked.fetch_add(1, Ordering::SeqCst);
        tells(seen, answer)
    });
    let outcome = world.run();
    assert!(count.load(Ordering::SeqCst) < 3_000, "{about}: {count:?} requests");
    world.restart();
    outcome
}

fn changed(answer: &Answer, change: impl FnOnce(&mut Value)) -> Answer {
    let mut value = answer.value();
    change(&mut value);
    Answer { body: value.to_string().into_bytes(), ..answer.clone() }
}

fn is_vault(seen: &Seen) -> bool {
    seen.line() == "GET vault"
}

#[test]
fn nothing_is_believed_of_a_commit_but_what_the_key_shows() {
    type Case = (&'static str, fn() -> Tells);
    let cases: [Case; 4] = [
        ("it was made, and wasn't", || Box::new(|seen, answer| {
            if seen.is(COMMIT) { Answer::json(json!({ "generation": 9, "keyUpdatedAt": "2027-01-01T00:00:00Z" })) } else { answer }
        })),
        ("under another key", || {
            let mut is_over = false;
            Box::new(move |seen, answer| {
                is_over |= seen.is(COMMIT);
                if is_over && is_vault(seen) { changed(&answer, |vault| vault["keyId"] = json!("AAAAAAAAAAAAAAAAAAAAAA")) } else { answer }
            })
        }),
        ("in a later generation", || {
            let mut is_over = false;
            Box::new(move |seen, answer| {
                is_over |= seen.is(COMMIT);
                if is_over && is_vault(seen) { changed(&answer, |vault| vault["generation"] = json!(77)) } else { answer }
            })
        }),
        ("with another wrapped key", || {
            let (mut is_over, other) = (false, crate::crypto::sealed::wrap_sync_key(&[9; 32], &made_up(), &id(1), 2).unwrap());
            Box::new(move |seen, answer| {
                is_over |= seen.is(COMMIT);
                if is_over && is_vault(seen) { changed(&answer, |vault| vault["wrappedKey"] = json!(other)) } else { answer }
            })
        }),
    ];
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        for (name, tells) in cases {
            let about = format!("{purpose:?}: {name}");
            // The first is before the commit, for which nothing has happened yet
            if name.starts_with("it was made") {
                world.start();
                world.server.before(|seen| seen.is(COMMIT).then(|| Answer::json(json!({ "generation": 9, "keyUpdatedAt": "2027-01-01T00:00:00Z" }))));
                assert_eq!(stop_of(&world.run()), (MoveStop::NotCommitted, false), "{about}");
                world.restart();
            } else {
                let outcome = told(&mut world, &about, tells());
                let is_known = move_id_of(&world.device).is_some() || world.is_in(&world.device);
                assert!(is_known, "{about}: its key is forgotten: {outcome:?}");
                let seen = world.device.sealed().seen_generation(&world.device.account.user_id).unwrap();
                assert!(seen <= 3, "{about}: {seen}");
                if let MoveResult::Done { join: JoinResult::Joined { .. }, .. } = &outcome.result {
                    assert!(world.is_in(&world.device), "{about}");
                }
            }
            assert_eq!(world.end(&about), end, "{about}");
        }
    }
}

/// What a commit is said to lack is looked for, and nobody is told that it's left behind.
#[test]
fn a_server_that_always_lacks_something_gets_no_commit_that_leaves_it() {
    type Names = fn(usize) -> Value;
    let cases: [(&str, Names, usize); 3] = [
        ("what there never was", |_| json!({ "items": [{ "kind": "note", "id": id(70) }], "blobs": [id(71)] }), 10),
        ("another each time", |nth| json!({ "items": [{ "kind": "note", "id": id(1000 + nth as u32) }], "blobs": [] }), 10),
        ("what is in the copy", |_| json!({ "items": [{ "kind": "note", "id": id(1) }], "blobs": [id(51)] }), 10),
    ];
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        for (name, absent, commits) in cases {
            let about = format!("{purpose:?}: {name}");
            world.start();
            let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
            let commits_sent = sent.clone();
            world.server.before(move |seen| seen.is(COMMIT).then(|| {
                let mut sent = commits_sent.lock().unwrap();
                sent.push(seen.json()["leftBehind"].clone());
                let refusal = json!({ "error": "refused", "code": "copy_incomplete", "absent": absent(sent.len()) });
                Answer::bytes(409, refusal.to_string().into_bytes())
            }));
            assert_eq!(stop_of(&world.run()), (MoveStop::CopyIncomplete, false), "{about}");
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), commits, "{about}");
            let left: BTreeSet<String> = sent.iter().flat_map(|left| left["items"].as_array().unwrap()).map(|name| name["id"].as_str().unwrap().to_string()).collect();
            assert!(left.iter().all(|left| *left == id(6) || left.starts_with("bad")), "{about}: {left:?}");
            assert!(sent.iter().all(|left| left["blobs"].as_array().unwrap().is_empty()), "{about}");
            drop(sent);
            world.restart();
            assert_eq!(world.end(&about), end, "{about}");
        }
    }
}

#[test]
fn a_copy_that_does_not_keep_what_it_is_sent_is_never_committed() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        let list = |seen: &Seen| seen.line() == "GET vault/next";
        type Case = (&'static str, fn(&mut Value));
        let cases: [Case; 3] = [
            ("it loses an item", |list| {
                if let Some(items) = list["items"].as_array_mut() { items.pop(); }
            }),
            ("it loses a file", |list| {
                if let Some(blobs) = list["blobs"].as_array_mut() { blobs.pop(); }
            }),
            ("it has another state", |list| {
                if let Some(item) = list["items"].as_array_mut().and_then(|items| items.first_mut()) { item["rev"] = json!("AAAAAAAAAAAAAAAAAAAAAA"); }
            }),
        ];
        for (name, change) in cases {
            let about = format!("{purpose:?}: {name}");
            let commits = Arc::new(AtomicUsize::new(0));
            let count = commits.clone();
            let outcome = told(&mut world, &about, Box::new(move |seen, answer| {
                count.fetch_add(usize::from(seen.is(COMMIT)), Ordering::SeqCst);
                if list(seen) && answer.status < 300 { changed(&answer, change) } else { answer }
            }));
            assert!(matches!(stop_of(&outcome), (MoveStop::CopyIncomplete | MoveStop::Sync(StopReason::UnreadableReply), false)), "{about}: {outcome:?}");
            assert_eq!(commits.load(Ordering::SeqCst), 0, "{about}");
            assert_eq!(world.end(&about), end, "{about}");
        }

        // Things that nobody sent: it's read again, and all of the account is in it
        let about = format!("{purpose:?}: it has more");
        let outcome = told(&mut world, &about, Box::new(move |seen, answer| {
            if !list(seen) || answer.value()["items"].as_array().is_none_or(Vec::is_empty) {
                return answer;
            }
            changed(&answer, |list| list["items"].as_array_mut().unwrap().push(json!({ "kind": "note", "id": id(80), "rev": "AAAAAAAAAAAAAAAAAAAAAA" })))
        }));
        assert!(matches!(stop_of(&outcome).0, MoveStop::CopyIncomplete), "{about}: {outcome:?}");
        assert_eq!(world.end(&about), end, "{about}");
    }
}

#[test]
fn whatever_goes_round_for_ever_has_an_end() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        let counter = || {
            let mut nth = 0;
            move || {
                nth += 1;
                nth
            }
        };
        let pull = if purpose == MovePurpose::Upgrade { "POST v1/sync/pull" } else { "POST sync/pull" };
        let is_page = move |seen: &Seen| seen.is(pull) && (purpose == MovePurpose::ReplaceKey || seen.format.is_some());
        let list = |seen: &Seen, answer: &Answer| seen.line() == "GET vault/next" && answer.status < 300;
        let more = |page: &mut Value, next: Value| (page["hasMore"], page["nextCursor"], page["remaining"]) = (json!(true), next, json!(1));
        let mut cases: Vec<(&str, Tells)> = Vec::new();
        cases.push(("the same page", Box::new(move |seen, answer| {
            if is_page(seen) { changed(&answer, |page| more(page, json!("v2.2.1"))) } else { answer }
        })));
        if purpose == MovePurpose::ReplaceKey {
            let mut nth = counter();
            cases.push(("the same items each time, as if they were further ones", Box::new(move |seen, answer| {
                if !is_page(seen) { return answer; }
                changed(&answer, |page| {
                    more(page, json!(format!("v2.2.{}", 1000 + nth())));
                    page["items"] = json!(vec![page["items"].as_array().unwrap().clone(); 50].concat());
                })
            })));
        }
        let mut nth = counter();
        cases.push(("another empty page each time", Box::new(move |seen, answer| {
            if !is_page(seen) { return answer; }
            changed(&answer, |page| {
                more(page, json!(format!("v2.2.{}", nth())));
                for field in ["items", "notes", "versions", "deletions", "savedSearches"] {
                    if page[field].is_array() { page[field] = json!([]); }
                }
            })
        })));
        cases.push(("the same place in the list", Box::new(move |seen, answer| {
            if list(seen, &answer) { changed(&answer, |list| list["after"] = json!("again")) } else { answer }
        })));
        // The same names under another place, which count as they are read
        let mut nth = counter();
        let many: Vec<Value> = (0..1000).map(|number| json!({ "kind": "note", "id": id(number), "rev": "AAAAAAAAAAAAAAAAAAAAAA" })).collect();
        cases.push(("the same list each time", Box::new(move |seen, answer| {
            if !list(seen, &answer) { return answer; }
            changed(&answer, |list| (list["items"], list["after"]) = (json!(many), json!(format!("place {}", nth()))))
        })));
        cases.push(("another move each time", {
            let mut nth = counter();
            Box::new(move |seen, answer| {
                if seen.line() != "POST vault/next" { return answer; }
                changed(&answer, |started| started["moveId"] = json!(format!("move {}", nth())))
            })
        }));
        cases.push(("a generation that there has been", Box::new(|seen, answer| {
            if seen.line() == "POST vault/next" { changed(&answer, |started| started["generation"] = json!(0)) } else { answer }
        })));
        cases.push(("the list of another move", Box::new(move |seen, answer| {
            if list(seen, &answer) { changed(&answer, |list| list["moveId"] = json!("another")) } else { answer }
        })));
        cases.push(("a reply without an end", Box::new(|seen, answer| {
            if seen.line() == "GET vault/next" { Answer::endless(b' ') } else { answer }
        })));
        for (name, tells) in cases {
            let about = format!("{purpose:?}: {name}");
            let outcome = told(&mut world, &about, tells);
            assert!(matches!(outcome.result, MoveResult::Stopped { may_be_done: false, .. }), "{about}: {outcome:?}");
            assert!(!world.is_moved(), "{about}");
            assert_eq!(world.end(&about), end, "{about}");
        }
    }
}

/// The key that is held here belongs to the move by its name, and doesn't fit it. Nor can another be kept for it.
#[test]
fn a_move_that_has_another_generation_each_time_has_an_end() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    world.server.before(|seen| seen.is(COMMIT).then(|| Answer::refused(503)));
    world.ask().by(&world.device);
    world.server.behave();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    world.server.after(move |seen, answer| {
        let nth = count.fetch_add(1, Ordering::SeqCst);
        if nth > 200 {
            return Answer::refused(400); // Or it would never end
        }
        match seen.line().as_str() {
            "POST vault/next" => changed(&answer, |started| started["generation"] = json!(100 + nth)),
            "GET vault/next" => changed(&answer, |list| (list["items"], list["blobs"]) = (json!([]), json!([]))),
            _ => answer,
        }
    });
    assert_eq!(stop_of(&world.ask().by(&world.device)), (MoveStop::Sync(StopReason::UnreadableReply), false));
    assert!(asked.load(Ordering::SeqCst) < 30, "{asked:?} requests");
}

/// The copy gets further each time, so that isn't what ends it.
#[test]
fn an_account_that_lacks_another_file_at_each_commit_ends_after_a_hundred() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    let sealed = CryptoService::new().encrypt_binary(b"x", &world.key).unwrap();
    let data = STANDARD.encode(serde_json::to_vec(&sealed).unwrap());
    let (commits, server) = (Arc::new(AtomicUsize::new(0)), world.server.clone());
    let count = commits.clone();
    world.server.before(move |seen| seen.is(COMMIT).then(|| {
        let file = id(1000 + count.fetch_add(1, Ordering::SeqCst) as u32);
        server.store().old.as_mut().unwrap().blobs.insert(file.clone(), data.clone());
        let refusal = json!({ "error": "refused", "code": "copy_incomplete", "absent": { "items": [], "blobs": [file] } });
        Answer::bytes(409, refusal.to_string().into_bytes())
    }));
    assert_eq!(stop_of(&world.ask().by(&world.device)), (MoveStop::CopyIncomplete, false));
    assert_eq!(commits.load(Ordering::SeqCst), 100);
}

/// It went through, and this is the only device with the key. The server says at first that the account is as it
/// was, and then that there is no such move.
#[test]
fn a_move_that_the_server_denies_keeps_its_key() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        world.start();
        let (mut is_over, before) = (false, Arc::new(std::sync::Mutex::new(None)));
        let kept = before.clone();
        world.server.after(move |seen, answer| {
            is_over |= seen.is(COMMIT);
            if is_over {
                return Answer::lost();
            }
            if is_vault(seen) {
                *kept.lock().unwrap() = Some(answer.clone());
            }
            answer
        });
        assert!(stop_of(&world.run()).1);
        world.server.behave();
        world.server.after(move |seen, answer| if is_vault(seen) { before.lock().unwrap().take().unwrap_or(answer) } else { answer });
        assert!(matches!(give_up(&world.device, &move_id_of(&world.device).unwrap()), GaveUp::Committed));
        world.restart();
        assert_eq!(world.end("after all"), end, "{purpose:?}");
    }
}
