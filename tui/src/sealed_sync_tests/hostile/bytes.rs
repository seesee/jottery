//! Items and files with one bit changed

use base64::engine::general_purpose::STANDARD;
use serde_json::json;

use super::vault::*;
use super::*;
use crate::sealed_sync_tests::server::Answer;

const HEADER_AND_NONCE: usize = 13;
const TAG: usize = 16;

/// All of what isn't content, and one in nine bytes of the rest. `size` is that of the largest:
/// the others wrap round.
fn places(size: usize) -> Vec<usize> {
    let tag = size - TAG;
    (0..HEADER_AND_NONCE).chain((HEADER_AND_NONCE..tag).step_by(9)).chain(tag..size).collect()
}

fn spoil(data: &mut [u8], place: usize, from_end: usize) {
    // The tag is at the end of each, however long it is
    let at = if from_end <= TAG { data.len() - from_end } else { place % (data.len() - TAG) };
    data[at] ^= 1 << (place % 8);
}

#[test]
fn a_changed_byte_anywhere_keeps_an_item_or_file_from_opening() {
    let mut hostile = Hostile::new();
    // One of each kind that is here already, and that a good copy doesn't follow
    let items = [
        hostile.head("note", &id(CLEAN)), hostile.version(&id(CLEAN)), hostile.head("search", &hostile.search), hostile.head("note", &id(HELD)),
    ];
    let bytes = |item: &WireItem| STANDARD.decode(&item.data).unwrap();
    let file = hostile.file_of(&id(LACKS_FILE));
    let sealed_file = hostile.account.server.vault(&hostile.account.on_server, |vault| vault.blobs[&file].clone());
    let size = items.iter().map(|item| bytes(item).len()).max().unwrap().max(sealed_file.len());
    let path = format!("GET blobs/{file}");

    let places = places(size);
    assert!(places.len() > 40, "{places:?}");
    for place in places {
        hostile.again();
        let about = format!("byte {place} of {size}");
        let from_end = size - place;
        let spoiled: Vec<Value> = items.iter().map(|item| {
            let mut data = bytes(item);
            spoil(&mut data, place, from_end);
            json!(WireItem { data: STANDARD.encode(data), ..item.clone() })
        }).collect();
        let mut data = sealed_file.clone();
        spoil(&mut data, place, from_end);
        let path = path.clone();
        hostile.account.server.after(move |seen, mut answer| {
            if seen.is(&path) {
                return Answer::bytes(200, data.clone());
            }
            if seen.is("POST sync/pull") {
                let mut reply = answer.value();
                reply["items"].as_array_mut().unwrap().extend(spoiled.clone());
                answer.body = reply.to_string().into_bytes();
            }
            answer
        });
        let told = hostile.sync(false);
        assert_eq!(told.outcome.stopped, None, "{about}");
        assert_eq!(named(&told), ["bad file", "bad note 1", "bad note 20", "bad search", "bad version"], "{about}");
        let now = look(&hostile.device);
        assert_kept(&about, &hostile, &now, &[]);
        assert_nothing_made_up(&about, &hostile, &now);
        assert_says_no_secret(&about, &hostile, &told);
    }
}
