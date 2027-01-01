//! The cases of docs/sync-rules-fixture.json through the store and a whole sync, wherever a
//! store can hold them: `decide_pull` is right in vain if what it's told isn't what is there.

use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::device::{id, note_body, Account, Device, LONG_AGO};
use super::joining::vault::{join, old, old_device};
use super::server::Answer;
use crate::chain::beside;
use crate::change_tests::vault::token;
use crate::crypto::sealed::RevisionKind;
use crate::crypto::CryptoService;
use crate::pull_rules::{LocalItem, PullAction, RemoteItem};
use crate::models::Note;
use crate::repository::sealed::{ItemKind, StoredDeletion};
use crate::repository::sync::SyncRepository;
use crate::repository::VersionReason;
use crate::sealed_body::{read_body, Body, BodyItem, BodyKind, NoteBody};
use crate::sealed_items::note_from;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    cases: Vec<Case>,
    cases_while_joining: Vec<Case>,
    same_note: Map<String, Value>,
    cases_of_same_note: Vec<SameNoteCase>,
    cases_of_open_conflict: Vec<OpenConflictCase>,
    cases_of_replaced_side: Vec<ReplacedSideCase>,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../../../docs/sync-rules-fixture.json")).unwrap()
}

#[derive(Deserialize)]
struct Case {
    name: String,
    local: LocalItem,
    remote: RemoteItem,
    action: PullAction,
}

/// Two notes that differ in no more than `differs` says: what this device has, and then what the server has
#[derive(Deserialize)]
struct SameNoteCase {
    name: String,
    local: LocalItem,
    remote: RemoteItem,
    differs: Map<String, Value>,
    action: PullAction,
}

/// The two sides of a conflict, which differ in what `differs` says, and the place that this side gets
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenConflictCase {
    name: String,
    local: LocalItem,
    other_side: Place,
    differs: Map<String, Value>,
    // Named so that a case without it is refused
    #[serde(deserialize_with = "Option::deserialize")]
    becomes: Option<Place>,
    is_over: bool,
}

/// What becomes of the other side of a conflict as the server's item takes its place
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplacedSideCase {
    name: String,
    other_side: String,
    stood_for_two: bool,
    remote: RemoteItem,
    contents_in: String,
    is_kept: bool,
}

#[derive(Deserialize)]
struct Place {
    token: String,
    chain: Vec<String>,
}

/// One of the two notes of a case: 0 is this device's, and 1 the other
fn side_of(same_note: &Map<String, Value>, differs: &Map<String, Value>, side: usize, chain: &[String], account: &Account) -> NoteBody {
    let chain = named(chain);
    let mut note = same_note.clone();
    note.extend(differs.iter().map(|(field, sides)| (field.clone(), sides[side].clone())));
    note.extend([("contentHash", json!(chain[0])), ("parentHash", json!(chain.get(1))), ("hashChain", json!(chain))].map(|(field, value)| (field.to_string(), value)));
    let id = note["id"].as_str().unwrap();
    let item = BodyItem { kind: BodyKind::Note, id, rev: &account.keys.revision_id(RevisionKind::Note, id, &chain[0]).unwrap() };
    match read_body(&item, Value::Object(note.clone()).to_string().as_bytes(), &account.keys) {
        Ok(Body::Note(body)) => body,
        other => panic!("no note can be like that: {other:?}"),
    }
}

fn named(chain: &[String]) -> Vec<String> {
    chain.iter().map(|name| token(name)).collect()
}

/// Store the local side. False if no store can hold it.
fn store(device: &Device, local: &LocalItem) -> bool {
    let note = id(1);
    match local {
        LocalItem::None => return true,
        LocalItem::Deleted { token: own, chain } => {
            let chain = named(chain);
            device.sealed().record_deletion(&StoredDeletion {
                kind: ItemKind::Note, id: note.clone(), deleted_at: super::device::long_ago(), token: Some(token(own)),
                hash_chain: Some(chain.clone()), accepted_token: chain.get(1).cloned(), sent: true,
            }).unwrap();
        }
        LocalItem::Live { token: own, chain, unsent, only_binned, deleted_elsewhere } => {
            let Some(own) = own else { return false };
            let chain = named(chain);
            device.write(&note, "Local");
            let accepted = if *unsent { chain.get(1).cloned() } else { Some(token(own)) };
            device.conn().execute(
                "UPDATE notes SET content_hash = ?1, hash_chain = ?2, parent_hash = NULL, accepted_token = ?3, needs_sync = ?4, only_binned = ?5,
                    deleted_elsewhere = ?6, deleted = ?5 OR ?6, synced_at = '2020-01-01T00:00:00+00:00'",
                rusqlite::params![token(own), serde_json::to_string(&chain).unwrap(), accepted, unsent, only_binned, deleted_elsewhere],
            ).unwrap();
        }
    }
    let held = device.notes().held(&note, &device.key).unwrap().local();
    let as_named = match local {
        LocalItem::Live { token: own, chain, unsent, only_binned, deleted_elsewhere } => LocalItem::Live {
            token: own.as_deref().map(token), chain: named(chain), unsent: *unsent, only_binned: *only_binned, deleted_elsewhere: *deleted_elsewhere,
        },
        LocalItem::Deleted { token: own, chain } => LocalItem::Deleted { token: token(own), chain: named(chain) },
        LocalItem::None => LocalItem::None,
    };
    held == as_named
}

fn plant(account: &Account, remote: &RemoteItem, content: &str) {
    match remote {
        RemoteItem::Absent => {}
        RemoteItem::Unverified => {
            let other = account.put_note(note_body(&id(2), "Remote", &[&token("u")]));
            account.server.vault(&account.on_server, |vault| vault.lose("note", &id(2)));
            account.plant(super::server::WireItem { id: id(1), ..other });
        }
        RemoteItem::Live { chain, .. } | RemoteItem::Gone { chain, .. } => {
            let chain = named(chain);
            let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
            if matches!(remote, RemoteItem::Live { .. }) {
                account.put_note(note_body(&id(1), content, &chain));
            } else {
                account.put_deletion(ItemKind::Note, &id(1), &chain);
            }
        }
    }
}

#[test]
fn the_shared_rules_hold_through_the_store() {
    let fixture = fixture();
    let mut run = 0;
    for Case { name, local, remote, action } in &fixture.cases {
        let account = Account::new();
        let device = account.device();
        if !store(&device, local) {
            continue;
        }
        let is_unsent = matches!(local, LocalItem::Live { unsent: true, .. });
        // A server that has nothing says nothing, so there is nothing to decide
        if *remote == RemoteItem::Absent && !is_unsent {
            continue;
        }
        // The same revision is the same text, or a server lost some
        let is_same = match (local, remote) {
            (LocalItem::Live { token: own, .. }, RemoteItem::Live { token, .. }) => own.as_ref() == Some(token),
            _ => false,
        };
        let content = if is_same { "Local" } else { "Remote" };
        plant(&account, remote, content);
        run += 1;
        // The pull alone decides, which a push before it could forestall
        account.server.before(|seen| seen.is("POST sync/push").then(|| Answer::refused(503)));
        let outcome = device.try_sync();
        account.server.behave();
        device.sync();
        let note = id(1);
        let text = device.find(&note).map(|note| note.content);
        let is_in_conflict = device.conflict(&note).is_some();
        let own = match local {
            LocalItem::Live { .. } => Some("Local".to_string()),
            _ => None,
        };
        assert_eq!(is_in_conflict, *action == PullAction::Conflict, "{name}");
        match action {
            PullAction::Report => {
                assert_eq!(outcome.unverified.iter().map(|item| &item.id).collect::<Vec<_>>(), [&note], "{name}");
                assert_eq!(text, own, "{name}");
            }
            PullAction::Ignore => assert_eq!(text, own, "{name}"),
            PullAction::Take => {
                assert_eq!(text.as_deref(), Some(content), "{name}");
                assert!(!device.is_unsent(&note), "{name}");
            }
            PullAction::Push => {
                assert_eq!(text, own, "{name}");
                assert_eq!(account.note(&note).unwrap().content, "Local", "{name}");
                assert!(!device.is_unsent(&note), "{name}");
            }
            PullAction::Conflict => {
                assert_eq!((text, device.conflict_text(&note)), (own, Some("Remote".to_string())), "{name}");
            }
            PullAction::Delete => {
                assert!(device.note(&note).deleted && device.note(&note).deleted_elsewhere, "{name}");
                assert!(account.is_gone("note", &note), "{name}");
            }
            PullAction::Rebase => {
                assert_eq!(text, own, "{name}");
                let there = account.note(&note).unwrap();
                assert_eq!(there.content, "Local", "{name}");
                let RemoteItem::Gone { token: gone, .. } = remote else { panic!("{name}") };
                assert!(there.hash_chain.contains(&token(gone)), "{name}");
            }
            PullAction::ResendDeletion => {
                assert!(text.is_none() && account.is_gone("note", &note), "{name}");
            }
        }
    }
    println!("{run} of {} cases", fixture.cases.len());
    assert!(run >= 60, "only {run} cases could be stored");
}

/// An account of version 1 had settled who has which deletion, so a device that joins doesn't wait for one.
#[test]
fn the_shared_rules_for_a_device_that_joins_hold_through_the_store() {
    let cases = fixture().cases_while_joining;
    assert!(cases.len() >= 4);
    for Case { name, local, remote, action } in &cases {
        let account = Account::new();
        let device = old_device(&account);
        assert!(store(&device, local), "{name}");
        plant(&account, remote, "Remote");
        join(&account, &device);
        let (note, there) = (device.note(&id(1)), account.note(&id(1)));
        assert!(device.conflict(&id(1)).is_none(), "{name}");
        // Each of these is in the bin here, for the deletion that was carried out
        let (text, is_binned) = match action {
            PullAction::Take => ("Remote", false),
            PullAction::Ignore | PullAction::Push => ("Local", true),
            other => panic!("{name}: there is no check of {other:?}"),
        };
        assert_eq!((note.content.as_str(), note.deleted), (text, is_binned), "{name}");
        // That the person put it in the bin here goes up with the rest that is unsent, though the pull left it alone
        let is_sent = matches!(local, LocalItem::Live { unsent: true, .. });
        let expected = (!matches!(remote, RemoteItem::Gone { .. })).then(|| if is_sent { ("Local".to_string(), is_binned) } else { ("Remote".to_string(), false) });
        assert_eq!(there.map(|note| (note.content, note.deleted)), expected, "{name}");
        assert!(!device.is_unsent(&id(1)), "{name}");
    }
}

/// Both are read as a server's copy is.
#[test]
fn two_sides_that_differ_in_nothing_that_counts_are_one_note() {
    let Fixture { same_note, cases_of_same_note, .. } = fixture();
    assert!(cases_of_same_note.len() >= 20);
    for SameNoteCase { name, local, remote, differs, action } in &cases_of_same_note {
        let account = Account::new();
        let device = account.device();
        let (LocalItem::Live { chain, unsent: true, only_binned, deleted_elsewhere, .. }, RemoteItem::Live { chain: their_chain, .. }) = (local, remote) else {
            panic!("{name}");
        };
        let side = |side: usize, chain: &[String]| side_of(&same_note, differs, side, chain, &account);
        let (own, theirs) = (side(0, chain), side(1, their_chain));
        let id = own.id.clone();
        let note = Note { needs_sync: true, ..note_from(&own, None, super::device::long_ago()) };
        device.notes().create_as_given(&note, &device.key).unwrap();
        device.conn().execute(
            "UPDATE notes SET accepted_token = ?1, only_binned = ?2, deleted_elsewhere = ?3",
            rusqlite::params![chain.get(1).map(|name| token(name)), only_binned, deleted_elsewhere],
        ).unwrap();
        account.put_note(theirs.clone());
        let outcome = device.sync();
        let is_taken = *action == PullAction::Take;
        assert!(is_taken || *action == PullAction::Conflict, "{name}");
        assert_eq!((device.conflict(&id).is_none(), outcome.conflicts.is_empty(), !device.is_unsent(&id)), (is_taken, is_taken, is_taken), "{name}");
        if is_taken {
            let note = device.note(&id);
            let dates = (note.created_at, note.modified_at, note.archived_at, note.locked_at, note.deleted_at);
            assert_eq!(dates, (theirs.created_at, theirs.modified_at, theirs.archived_at, theirs.locked_at, theirs.deleted_at), "{name}");
            assert_eq!((note.content_hash.as_deref(), note.deleted), (Some(theirs.content_hash.as_str()), theirs.deleted), "{name}");
        }
    }
}

/// As version 1 left the conflict, which is brought along as the device joins. How one is stored that a sync of a
/// sealed account finds is in `alike`.
#[test]
fn this_side_of_an_open_conflict_gets_the_place_that_the_fixture_gives_it() {
    let Fixture { same_note, cases_of_open_conflict, .. } = fixture();
    assert!(cases_of_open_conflict.len() >= 12);
    for OpenConflictCase { name, local, other_side, differs, becomes, is_over } in &cases_of_open_conflict {
        let LocalItem::Live { chain, .. } = local else { panic!("{name}") };
        assert_eq!(other_side.chain.first(), Some(&other_side.token), "{name}");
        let place = beside(chain, &other_side.chain, "new").map(|revision| (revision.content_hash, revision.hash_chain));
        let expected = becomes.as_ref().map(|place| (place.token.clone(), place.chain.clone()));
        // Whoever compares the two first doesn't ask for a place if they are the same
        assert!(place == expected || *is_over, "{name}: {place:?}");

        let old = old();
        let own = side_of(&same_note, differs, 0, chain, &old.account);
        let theirs = side_of(&same_note, differs, 1, &other_side.chain, &old.account);
        let note = Note { needs_sync: true, ..note_from(&own, None, super::device::long_ago()) };
        old.device.notes().create_as_given(&note, &old.device.key).unwrap();
        let encrypted = |text: &str| old.encrypted(text);
        let conflict = json!({
            "noteId": theirs.id, "serverContent": encrypted(&theirs.content), "serverTags": theirs.tags.iter().map(|tag| encrypted(tag)).collect::<Vec<_>>(),
            "serverModifiedAt": theirs.modified_at, "serverVersion": theirs.version,
            "serverAttachments": theirs.attachments.iter().map(|file| json!({
                "id": file.id, "filename": encrypted(&file.filename), "mimeType": file.mime_type, "size": file.size, "data": file.id,
            })).collect::<Vec<_>>(),
            "serverPinned": theirs.pinned, "serverArchived": theirs.archived, "serverArchivedAt": theirs.archived_at, "serverLocked": theirs.locked,
            "serverLockedAt": theirs.locked_at, "serverSyntaxLanguage": theirs.syntax_language, "serverWordWrap": theirs.word_wrap, "serverColor": theirs.color,
            "detectedAt": LONG_AGO, "serverContentHash": theirs.content_hash, "serverParentHash": theirs.parent_hash, "serverHashChain": theirs.hash_chain,
        });
        SyncRepository::new(old.device.conn()).set_conflict(&own.id, &serde_json::from_value(conflict).unwrap()).unwrap();
        old.account.put_note(theirs.clone());
        join(&old.account, &old.device);

        let note = old.device.note(&own.id);
        assert_eq!((old.device.conflict(&own.id).is_none(), !old.device.is_unsent(&own.id)), (*is_over, *is_over), "{name}");
        let chain = note.hash_chain.unwrap();
        if *is_over {
            assert_eq!(note.content_hash, Some(theirs.content_hash), "{name}");
            continue;
        }
        let rest = match becomes {
            Some(place) => named(&place.chain[1..]),
            // Joining gives every unsent note a token
            None => named(match local { LocalItem::Live { chain, .. } => chain, _ => unreachable!() }),
        };
        assert_eq!((chain.first(), &chain[1..]), (note.content_hash.as_ref(), &rest[..]), "{name}");
        assert!(!chain.contains(&theirs.content_hash), "{name}");
        assert_eq!(note.content, own.content, "{name}");
    }
}

#[test]
fn the_other_side_that_is_replaced_goes_into_the_history_as_the_fixture_says() {
    let cases = fixture().cases_of_replaced_side;
    assert!(cases.len() >= 7);
    for ReplacedSideCase { name, other_side, stood_for_two, remote, contents_in, is_kept } in &cases {
        let account = Account::new();
        let device = account.device();
        let chain = ["new", "t1"].map(str::to_string).to_vec();
        assert!(store(&device, &LocalItem::Live { token: Some("new".to_string()), chain, unsent: true, only_binned: false, deleted_elsewhere: false }));
        let (side, newer) = match contents_in.as_str() {
            "note" => ("Local", "Newer"),
            "remote" => ("The other side", "The other side"),
            "history" | "nowhere" => ("The other side", "Newer"),
            other => panic!("{name}: {other}"),
        };
        if contents_in == "history" {
            let version = Note { content: side.to_string(), content_hash: Some(token("v")), ..device.note(&id(1)) };
            device.versions().create_version(&version, super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
        }
        let encrypted = |text: &str| serde_json::to_string(&CryptoService::new().encrypt_text(text, &device.key).unwrap()).unwrap();
        // It differs in a mark at least, or there would be no conflict
        let conflict = json!({
            "noteId": id(1), "serverContent": encrypted(side), "serverTags": [], "serverModifiedAt": LONG_AGO, "serverVersion": 1, "serverAttachments": [],
            "serverPinned": true, "serverArchived": false, "serverArchivedAt": null, "serverLocked": false, "serverLockedAt": null,
            "serverSyntaxLanguage": null, "serverWordWrap": null, "serverColor": null, "detectedAt": LONG_AGO, "serverCreatedAt": LONG_AGO, "serverInBin": false,
            "serverKeyId": account.keys.key_id(), "serverGeneration": account.server.vault(&account.on_server, |vault| vault.generation),
            "serverContentHash": token(other_side), "serverParentHash": token("t1"), "serverHashChain": [token(other_side), token("t1")],
        });
        SyncRepository::new(device.conn()).set_conflict(&id(1), &serde_json::from_value(conflict).unwrap()).unwrap();
        if *stood_for_two {
            device.conn().execute("UPDATE notes SET twofold_token = ?1", [token(other_side)]).unwrap();
        }
        let before = device.history(&id(1)).len();
        plant(&account, remote, newer);
        device.sync();
        let RemoteItem::Live { token: theirs, chain } = remote else { panic!("{name}") };
        assert_eq!(device.conflict(&id(1)).and_then(|conflict| conflict.server_content_hash), Some(token(theirs)), "{name}");
        let history = device.history(&id(1));
        assert_eq!(history.len(), before + usize::from(*is_kept), "{name}");
        if *is_kept {
            let kept = history.iter().find(|version| version.content == side).unwrap();
            assert_eq!(kept.content_hash == Some(token(other_side)), !chain.contains(other_side), "{name}");
        }
    }
}
