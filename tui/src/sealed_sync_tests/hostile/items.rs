//! Items that aren't what the server says

use serde_json::json;

use super::vault::*;
use super::*;
use crate::sealed_sync_tests::server::Answer;

fn items_of_others() -> Vec<Lie> {
    vec![
        lie("swaps the contents of two notes", |hostile| {
            let (one, other) = (hostile.head("note", &id(CLEAN)), hostile.head("note", &id(CHANGED)));
            let swapped = [WireItem { data: other.data.clone(), ..one.clone() }, WireItem { data: one.data, ..other }];
            on_pages(hostile, move |page| {
                page.retain(|item| item["id"] != id(CHANGED));
                page.extend(swapped.iter().map(|item| json!(item)));
            });
        }).names(&["bad note 1", "bad note 6"]).mends(Mends::FullPull),
        lie("gives a note under another's id", sends(|hostile| vec![WireItem { id: id(BINNED), ..hostile.head("note", &id(CLEAN)) }])).names(&["bad note 3"]).mends(Mends::FullPull),
        lie("gives a note under an id that nobody has", sends(|hostile| vec![WireItem { id: id(99), ..hostile.head("note", &id(CLEAN)) }])).names(&["bad note 99"]).mends(Mends::FullPull),
        lie("gives a note under another revision", sends(|hostile| {
            vec![WireItem { rev: hostile.head("note", &id(EDITED)).rev, ..hostile.head("note", &id(CLEAN)) }]
        })).names(&["bad note 1"]).mends(Mends::FullPull),
        lie("gives a version as a note", sends(|hostile| {
            vec![WireItem { kind: "note".to_string(), id: id(CLEAN), note_id: None, ..hostile.version(&id(CLEAN)) }]
        })).names(&["bad note 1"]).mends(Mends::FullPull),
        lie("gives a note as a version", sends(|hostile| {
            vec![WireItem { kind: "version".to_string(), note_id: Some(id(CLEAN)), ..hostile.head("note", &id(CLEAN)) }]
        })).names(&["bad version"]).mends(Mends::FullPull),
        lie("gives a search as a note", sends(|hostile| {
            vec![WireItem { kind: "note".to_string(), ..hostile.head("search", &hostile.search) }]
        })).names(&["bad note"]).mends(Mends::FullPull),
        lie("gives a note as a search", sends(|hostile| {
            vec![WireItem { kind: "search".to_string(), ..hostile.head("note", &id(CLEAN)) }]
        })).names(&["bad search"]).mends(Mends::FullPull),
        lie("gives a deletion under the id of another note", sends(|hostile| {
            vec![WireItem { id: id(CLEAN), ..hostile.old_deletion(&id(REVIVED)) }]
        })).names(&["bad note 1"]).mends(Mends::FullPull),
        lie("gives a deletion as that of a search", sends(|hostile| {
            vec![WireItem { kind: "search".to_string(), id: hostile.search.clone(), ..hostile.old_deletion(&id(REVIVED)) }]
        })).names(&["bad search"]).mends(Mends::FullPull),
    ]
}

fn what_is_no_item() -> Vec<Lie> {
    vec![
        lie("gives a kind that nobody knows", sends(|hostile| {
            vec![WireItem { kind: "sketch".to_string(), ..hostile.head("note", &id(CLEAN)) }]
        })),
        lie("gives fields that nobody knows", |hostile| on_replies(hostile, "POST sync/pull", |reply, _| {
            reply["hint"] = json!("take this");
            for item in reply["items"].as_array_mut().unwrap() {
                item["hint"] = json!({ "delete": true });
            }
        })),
        // Twice, as there is something to go up in another round
        lie("gives entries that are no items", |hostile| on_pages(hostile, |page| {
            page.splice(0..0, [json!(null), json!({}), json!("note"), json!([1])]);
        })).names(&["nameless"; 8]),
        lie("gives items that lack a field", |hostile| {
            let whole = json!(hostile.head("note", &id(CLEAN)));
            on_pages(hostile, move |page| {
                for field in ["rev", "data", "gone"] {
                    let mut item = whole.clone();
                    item.as_object_mut().unwrap().remove(field);
                    page.insert(0, item);
                }
            });
        }).names(&["bad note 1"]).mends(Mends::FullPull),
    ]
}

fn older_states() -> Vec<Lie> {
    let mut lies = vec![
        lie("gives everything twice", |hostile| on_pages(hostile, |page| {
            let again = page.clone();
            page.extend(again);
        })),
        lie("gives every old state that it had", sends(Hostile::old_states)),
        lie("gives every old state after the new ones", |hostile| {
            let old: Vec<Value> = hostile.old_states().into_iter().map(|item| json!(item)).collect();
            on_pages(hostile, move |page| page.extend(old.clone()));
        }),
        lie("gives a deletion that was undone since", sends(|hostile| vec![hostile.old_deletion(&id(REVIVED))])),
        lie("gives an old state of a search", sends(|hostile| vec![hostile.first_state("search", &hostile.search)])),
    ];
    for (name, note) in [
        ("gives an old state of a clean note", CLEAN), ("gives an old state of an edited note", EDITED),
        ("gives an old state of a note in the bin", BINNED), ("gives an old state of a note in a conflict", CONFLICT),
        ("gives an old state of a note deleted here", DELETED), ("gives an old state of a note that waits for the user", HELD),
        ("gives an old state of the open note", OPEN),
    ] {
        lies.push(lie(name, sends(move |hostile| vec![hostile.first_state("note", &id(note))])));
    }
    lies
}

fn untrue_fields() -> Vec<Lie> {
    fn with(note: u32, change: impl Fn(&mut WireItem, &Hostile) + 'static) -> impl Fn(&Hostile) {
        sends(move |hostile| {
            let mut item = hostile.head("note", &id(note));
            change(&mut item, hostile);
            vec![item]
        })
    }
    vec![
        lie("says that a new state has no ancestors", with(CHANGED, |item, _| item.ancestors.clear())),
        lie("says that a state was built on others", with(CLEAN, |item, hostile| {
            item.ancestors = vec![hostile.head("note", &id(CHANGED)).rev, "A".repeat(22)];
        })),
        lie("says that a live note is gone", with(CLEAN, |item, _| item.gone = true)),
        lie("says that a deletion is a live note", with(HELD, |item, _| item.gone = false)),
        lie("says that a note has no files", with(CLEAN, |item, _| item.blobs.clear())),
        lie("says that a note has other files", with(CLEAN, |item, hostile| item.blobs = vec![hostile.file_of(&id(ARRIVES))])),
        lie("says that a version is of another note", |hostile| {
            let to = id(EDITED);
            on_pages(hostile, move |page| {
                for item in page.iter_mut().filter(|item| item["kind"] == "version") {
                    item["noteId"] = json!(to);
                }
            });
        }),
        lie("says that a note belongs to another", with(CLEAN, |item, _| item.note_id = Some(id(EDITED)))),
    ]
}

fn withholds() -> Vec<Lie> {
    fn leaves_out(which: impl Fn(&Value) -> bool + Send + Clone + 'static) -> impl Fn(&Hostile) {
        move |hostile| {
            let which = which.clone();
            on_pages(hostile, move |page| page.retain(|item| !which(item)));
        }
    }
    vec![
        lie("leaves out a change", leaves_out(|item| item["id"] == id(CHANGED))).mends(Mends::FullPull),
        lie("leaves out a new note", leaves_out(|item| item["id"] == id(ARRIVES))).mends(Mends::FullPull),
        lie("leaves out the versions", leaves_out(|item| item["kind"] == "version")).mends(Mends::FullPull).lacks(&["Figs as they were"]),
        lie("leaves out everything", leaves_out(|_| true)).mends(Mends::FullPull),
        lie("says that it lacks a file", |hostile| {
            hostile.account.server.before(|seen| seen.is("GET blobs").then(|| Answer::refused(404)));
        }).mends(Mends::FullPull),
        lie("gives only old states", |hostile| {
            let old: Vec<Value> = hostile.old_states().into_iter().map(|item| json!(item)).collect();
            on_pages(hostile, move |page| *page = old.clone());
        }).mends(Mends::FullPull),
    ]
}

fn wrong_files() -> Vec<Lie> {
    fn gives(change: impl Fn(&Hostile, Vec<u8>) -> Vec<u8> + 'static) -> impl Fn(&Hostile) {
        move |hostile| {
            let file = hostile.file_of(&id(LACKS_FILE));
            let data = hostile.account.server.vault(&hostile.account.on_server, |vault| vault.blobs[&file].clone());
            let (changed, path) = (change(hostile, data), format!("GET blobs/{file}"));
            hostile.account.server.after(move |seen, answer| if seen.is(&path) { Answer::bytes(200, changed.clone()) } else { answer });
        }
    }
    vec![
        lie("gives another file", gives(|hostile, _| {
            let file = hostile.file_of(&id(CLEAN));
            hostile.account.server.vault(&hostile.account.on_server, |vault| vault.blobs[&file].clone())
        })).names(&["bad file"]).mends(Mends::FullPull),
        lie("gives a note as a file", gives(|hostile, _| {
            base64::engine::general_purpose::STANDARD.decode(hostile.head("note", &id(CLEAN)).data).unwrap()
        })).names(&["bad file"]).mends(Mends::FullPull),
        lie("gives part of a file", gives(|_, data| data[..data.len() - 1].to_vec())).names(&["bad file"]).mends(Mends::FullPull),
        lie("gives more than a file", gives(|_, data| [data, vec![0]].concat())).names(&["bad file"]).mends(Mends::FullPull),
        lie("gives an empty file", gives(|_, _| Vec::new())).names(&["bad file"]).mends(Mends::FullPull),
    ]
}

#[test]
fn an_item_that_is_another_or_none() {
    check_all(items_of_others().into_iter().chain(what_is_no_item()).collect());
}

#[test]
fn a_state_from_before() {
    check_all(older_states());
}

#[test]
fn what_is_said_of_an_item_or_left_out() {
    check_all(untrue_fields().into_iter().chain(withholds()).collect());
}

#[test]
fn a_file_that_is_another() {
    check_all(wrong_files());
}
