//! Answers to a push that aren't true, or make no sense

use serde_json::json;

use super::vault::*;
use super::*;
use crate::sealed_sync_tests::server::Answer;

fn is_note(number: u32) -> impl Fn(&WireItem) -> bool + Clone {
    move |item| item.kind == "note" && item.id == id(number)
}

fn is_version_of(number: u32) -> impl Fn(&WireItem) -> bool + Clone {
    move |item| item.note_id == Some(id(number))
}

/// Say that these were taken, and have what was there before instead.
fn drops(which: impl Fn(&WireItem) -> bool + Send + Clone + 'static) -> impl Fn(&Hostile) {
    move |hostile| {
        let (account, which) = (hostile.account.on_server.clone(), which.clone());
        let server = hostile.account.server.clone();
        let earlier = server.vault(&account, |vault| vault.clone());
        hostile.account.server.after(move |seen, answer| {
            for item in seen.items().iter().filter(|item| which(item)) {
                server.vault(&account, |vault| vault.undo(&earlier, &item.kind, &item.id));
            }
            answer
        });
    }
}

fn claims() -> Vec<Lie> {
    vec![
        lie("says that it took an edit", drops(is_note(EDITED))).mends(Mends::FullPull),
        lie("says that it took a new note", drops(is_note(NEW))).mends(Mends::Not),
        lie("says that it took a version", drops(is_version_of(EDITED))).mends(Mends::Not),
        lie("says that it took a deletion", drops(is_note(DELETED))).mends(Mends::FullPull),
        lie("says that it took a new search", drops(|item| item.kind == "search")).mends(Mends::Not),
        lie("says that it took a file, and then asks for it", |hostile| {
            let (server, account) = (hostile.account.server.clone(), hostile.account.on_server.clone());
            hostile.account.server.after(move |seen, answer| {
                if seen.is("PUT blobs") {
                    server.vault(&account, |vault| vault.blobs.remove(seen.path.rsplit('/').next().unwrap()));
                }
                answer
            });
        }),
        lie("says that it took a file, and never that it lacks it", |hostile| {
            let (server, account) = (hostile.account.server.clone(), hostile.account.on_server.clone());
            hostile.account.server.after(move |seen, mut answer| {
                if seen.is("PUT blobs") {
                    server.vault(&account, |vault| vault.blobs.remove(seen.path.rsplit('/').next().unwrap()));
                }
                if seen.is("POST sync/push") {
                    let mut reply = answer.value();
                    reply["missingBlobs"] = json!([]);
                    answer.body = reply.to_string().into_bytes();
                }
                answer
            });
        }).mends(Mends::Not),
        lie("says that it lacks a file that it has", |hostile| {
            let file = hostile.file_of(&id(CLEAN));
            on_replies(hostile, "POST sync/push", move |reply, _| reply["missingBlobs"].as_array_mut().unwrap().push(json!(file)));
        }),
        lie("says that it lacks files that nobody named", |hostile| {
            on_replies(hostile, "POST sync/push", |reply, _| reply["missingBlobs"] = json!([id(98), "../../vault.db"]));
        }),
        lie("passes over a version of a note that it has", |hostile| {
            on_replies(hostile, "POST sync/push", |reply, seen| {
                move_versions(reply, seen, "skipped");
            });
        }),
        lie("has a version under another revision", |hostile| {
            on_replies(hostile, "POST sync/push", |reply, _| {
                for entry in reply["accepted"].as_array_mut().unwrap().iter_mut().filter(|entry| entry["kind"] == "version") {
                    entry["rev"] = json!("B".repeat(22));
                }
            });
        }),
    ]
}

fn move_versions(reply: &mut Value, seen: &Seen, to: &str) {
    let versions: Vec<Value> = seen.items().iter().filter(|item| item.kind == "version")
        .map(|item| json!({ "kind": "version", "id": item.id })).collect();
    reply["accepted"].as_array_mut().unwrap().retain(|entry| entry["kind"] != "version");
    reply[to].as_array_mut().unwrap().extend(versions);
}

/// One of the pushes gets an answer that isn't about what was sent
fn without_sense() -> Vec<Lie> {
    fn answers(name: &'static str, change: fn(&mut Value, &Seen)) -> Lie {
        lie(name, move |hostile| on_replies(hostile, "POST sync/push", change)).stops(StopReason::UnreadableReply)
    }
    fn first(reply: &Value) -> Value {
        reply["accepted"][0].clone()
    }
    fn add(reply: &mut Value, to: &str, entry: Value) {
        reply[to].as_array_mut().unwrap().push(entry);
    }
    vec![
        answers("accepts what wasn't sent", |reply, _| add(reply, "accepted", json!({ "kind": "note", "id": id(BINNED), "rev": "A".repeat(22) }))),
        answers("accepts something twice", |reply, _| add(reply, "accepted", first(reply))),
        answers("accepts and rejects the same", |reply, _| add(reply, "rejected", first(reply))),
        answers("accepts another revision", |reply, _| reply["accepted"][0]["rev"] = json!("A".repeat(22))),
        answers("says nothing about an item", |reply, _| {
            reply["accepted"].as_array_mut().unwrap().remove(0);
        }),
        answers("says nothing at all", |reply, _| *reply = json!({ "accepted": [], "rejected": [], "skipped": [], "missingBlobs": [] })),
        answers("passes over a note", |reply, _| {
            let entry = reply["accepted"].as_array_mut().unwrap().remove(0);
            add(reply, "skipped", entry);
        }),
        answers("rejects a version", |reply, seen| move_versions(reply, seen, "rejected")),
        answers("rejects what wasn't sent", |reply, _| add(reply, "rejected", json!({ "kind": "note", "id": id(BINNED) }))),
        answers("lacks more files than it may name", |reply, _| reply["missingBlobs"] = json!(vec![id(98); 1001])),
        answers("gives no lists", |reply, _| *reply = json!({ "accepted": null, "rejected": {}, "skipped": 1, "missingBlobs": [] })),
    ]
}

/// The edited note is rejected, with this as the server's copy, and as the state that both were
/// built on.
fn rejects(name: &'static str, head: fn(&Hostile) -> Value, ancestor: fn(&Hostile) -> Value) -> Lie {
    lie(name, move |hostile| {
        let (head, ancestor) = (head(hostile), ancestor(hostile));
        let (server, account) = (hostile.account.server.clone(), hostile.account.on_server.clone());
        let earlier = server.vault(&account, |vault| vault.clone());
        on_replies(hostile, "POST sync/push", move |reply, seen| {
            let Some(sent) = seen.items().into_iter().find(is_note(EDITED)) else { return };
            server.vault(&account, |vault| vault.undo(&earlier, "note", &sent.id));
            reply["accepted"].as_array_mut().unwrap().retain(|entry| entry["id"] != json!(sent.id));
            let head = if head == json!("as sent") { json!(sent) } else { head.clone() };
            let rejection = json!({ "kind": "note", "id": sent.id, "head": head, "ancestor": ancestor });
            reply["rejected"].as_array_mut().unwrap().push(rejection);
        });
    })
    .names(&["bad note 2"])
}

/// An answer that has a state of another note as what both were built on is in `push`.
fn rejections() -> Vec<Lie> {
    let none = |_: &Hostile| Value::Null;
    vec![
        rejects("rejects without saying for what", none, none),
        rejects("rejects for what the edit was built on", |hostile| json!(hostile.head("note", &id(EDITED))), none),
        rejects("rejects for the very same state", |_| json!("as sent"), none),
        rejects("rejects for another note", |hostile| json!(hostile.head("note", &id(CLEAN))), none),
        rejects("rejects for another note under this one's id", |hostile| json!(WireItem { id: id(EDITED), ..hostile.head("note", &id(CLEAN)) }), none),
        rejects("rejects for what is no item", |_| json!({ "kind": "note", "id": id(EDITED) }), none),
    ]
}

/// It took the files, so what it calls bad may be
const EVERYTHING_HELD: [&str; 9] = [
    "held note 10", "held note 12", "held note 2", "held note 5", "held search", "held version", "held version", "held version",
    "held version",
];

fn refusals() -> Vec<Lie> {
    fn refuses(line: &'static str, answer: fn() -> Answer) -> impl Fn(&Hostile) {
        move |hostile| hostile.account.server.before(move |seen| seen.is(line).then(answer))
    }
    vec![
        lie("calls one note bad", |hostile| hostile.account.server.store().is_bad = Box::new(is_note(EDITED))).names(&["held note 2"]).mends(Mends::NextDay),
        lie("calls everything bad", refuses("POST sync/push", || Answer::refused(400))).names(&EVERYTHING_HELD).mends(Mends::NextDay),
        lie("calls everything too large", refuses("POST sync/push", || Answer::refused(413))).names(&EVERYTHING_HELD).mends(Mends::NextDay),
        lie("calls every file bad", refuses("PUT blobs", || Answer::refused(400))).names(&["held file"]).mends(Mends::NextDay),
        lie("calls every file too large", refuses("PUT blobs", || Answer::refused(413))).names(&["held file"]).mends(Mends::NextDay),
        lie("has no room", |hostile| hostile.account.server.store().is_full = true).stops(StopReason::OverQuota).names(&["held file"]).mends(Mends::NextDay),
        lie("has no room even for deletions", refuses("POST sync/push", || Answer::coded(507, "storage_quota_exceeded"))).stops(StopReason::OverQuota),
        lie("fails at every push", refuses("POST sync/push", || Answer::refused(500))).stops(StopReason::ServerError),
        lie("wants to be left alone for a year", refuses("POST sync/pull", || Answer { retry_after: Some(31_536_000), ..Answer::refused(429) })).stops(StopReason::Busy),
        lie("sends the device elsewhere", refuses("POST sync/push", || Answer::refused(307))).stops(StopReason::Redirected),
    ]
}

#[test]
fn a_push_that_was_not_what_it_said() {
    check_all(claims());
}

#[test]
fn an_answer_without_sense() {
    check_all(without_sense());
}

#[test]
fn a_rejection_for_no_reason() {
    check_all(rejections());
}

#[test]
fn a_refusal() {
    check_all(refusals());
}
