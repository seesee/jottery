//! The rules that sealed sync's clients share, run by web and iOS too: what the body
//! inside a sealed item may be (docs/sealed-body-fixture.json), and what happens to a
//! revision chain and to a version that arrives (docs/sealed-chain-fixture.json). If two
//! clients read a body differently, one of them locks a note out of sync or writes over
//! part of it.

use std::collections::{BTreeMap, BTreeSet};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::crypto::sealed::{RevisionKind, SyncKeys};
use crate::sealed_body::{read_body, write_body, AttachmentBody, Body, BodyItem, BodyKind, BodyRefusal};

/// Run every case, and name all that fail.
fn each<T>(cases: &[T], name: impl Fn(&T) -> &str, check: impl Fn(&T) -> Result<(), String>) {
    assert!(!cases.is_empty(), "no cases");
    let wrong: Vec<String> = cases.iter()
        .filter_map(|case| check(case).err().map(|why| format!("{}: {why}", name(case))))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn expect<T: PartialEq + std::fmt::Debug>(what: &str, found: &T, expected: &T) -> Result<(), String> {
    if found == expected { Ok(()) } else { Err(format!("{what} is {found:?}, not {expected:?}")) }
}

mod bodies {
    use super::*;

    // `deny_unknown_fields` throughout, so that what this file doesn't handle fails it

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Fixture {
        #[serde(rename = "description")]
        _description: Vec<String>,
        sync_key: String,
        types: BTreeMap<String, String>,
        fields: BTreeMap<String, BTreeMap<String, Field>>,
        read: Vec<ReadCase>,
        refused: Vec<RefusedCase>,
        unwritable: Vec<UnwritableCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Field {
        r#type: String,
        required: bool,
        default: Option<Value>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct ReadCase {
        name: String,
        kind: String,
        id: String,
        /// What the server says, which `read_body` has no use for
        #[serde(rename = "noteId")]
        _note_id: Option<String>,
        rev: String,
        body: Option<Map<String, Value>>,
        text: Option<String>,
        chain_length: Option<usize>,
        nested_lists: Option<usize>,
        gives: Map<String, Value>,
        #[serde(default)]
        extra: BTreeSet<String>,
        #[serde(default)]
        attachment_extra: BTreeSet<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct RefusedCase {
        name: String,
        like: String,
        id: Option<String>,
        #[serde(rename = "noteId")]
        _note_id: Option<String>,
        rev: Option<String>,
        rev_of: Option<RevOf>,
        #[serde(default)]
        set: Map<String, Value>,
        #[serde(default)]
        remove: Vec<String>,
        text: Option<String>,
        bytes: Option<String>,
        chain_length: Option<usize>,
        nested_lists: Option<usize>,
        reason: String,
        field: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct UnwritableCase {
        name: String,
        like: String,
        #[serde(default)]
        set: Map<String, Value>,
        chain_length: Option<usize>,
        nested_lists: Option<usize>,
        reason: String,
        field: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RevOf {
        kind: String,
        id: String,
        token: String,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(include_str!("../../docs/sealed-body-fixture.json"))
            .expect("the fixture is readable, with no field unknown here")
    }

    /// A case of each kind with a value in every field.
    const FULL: [(&str, &str); 4] = [
        ("note", "note: every field"),
        ("version", "version: every field, and an id from before UUIDs"),
        ("search", "search: every field"),
        ("deletion", "deletion of a note"),
    ];

    impl Fixture {
        fn case(&self, name: &str) -> &ReadCase {
            self.read.iter().find(|case| case.name == name).unwrap_or_else(|| panic!("no case called {name}"))
        }
    }

    fn keys(fixture: &Fixture) -> SyncKeys {
        let key: [u8; 32] = STANDARD.decode(&fixture.sync_key).unwrap().try_into().unwrap();
        SyncKeys::derive(&key)
    }

    fn body_kind(kind: &str) -> BodyKind {
        match kind {
            "note" => BodyKind::Note,
            "version" => BodyKind::Version,
            "search" => BodyKind::Search,
            other => panic!("unknown kind {other}"),
        }
    }

    fn revision_kind(kind: &str) -> RevisionKind {
        match kind {
            "note" => RevisionKind::Note,
            "search" => RevisionKind::Search,
            other => panic!("{other} has no revisions of its own"),
        }
    }

    /// Puts in what is too long to write out in the fixture.
    fn filled_in(mut body: Map<String, Value>, chain_length: Option<usize>, nested_lists: Option<usize>) -> Map<String, Value> {
        if let Some(length) = chain_length {
            let made = (1..length).map(|i| json!(format!("{i:022}")));
            let chain: Vec<Value> = std::iter::once(body["contentHash"].clone()).chain(made).collect();
            body.insert("hashChain".to_string(), Value::Array(chain));
        }
        if let Some(lists) = nested_lists {
            let nested = (1..lists).fold(json!([]), |inner, _| Value::Array(vec![inner]));
            body.insert("nested".to_string(), nested);
        }
        body
    }

    impl ReadCase {
        fn body(&self) -> Map<String, Value> {
            match (&self.body, &self.text) {
                (Some(body), None) => body.clone(),
                (None, Some(text)) => serde_json::from_str(text).unwrap(),
                _ => panic!("{}: either a body or a text", self.name),
            }
        }

        fn encoded(&self) -> Vec<u8> {
            match &self.text {
                Some(text) => text.clone().into_bytes(),
                None => to_bytes(filled_in(self.body(), self.chain_length, self.nested_lists)),
            }
        }

        fn item(&self) -> BodyItem<'_> {
            BodyItem { kind: body_kind(&self.kind), id: &self.id, rev: &self.rev }
        }

        fn read(&self, keys: &SyncKeys) -> Result<Body, String> {
            read_body(&self.item(), &self.encoded(), keys).map_err(|refusal| format!("refused: {refusal:?}"))
        }

        fn gives(&self) -> Value {
            comparable(filled_in(self.gives.clone(), self.chain_length, self.nested_lists))
        }
    }

    fn to_bytes(body: Map<String, Value>) -> Vec<u8> {
        Value::Object(body).to_string().into_bytes()
    }

    /// With dates as instants, and 3.0 as 3.
    fn comparable(mut body: Map<String, Value>) -> Value {
        for name in ["createdAt", "modifiedAt", "archivedAt", "lockedAt", "deletedAt", "syncedAt"] {
            if let Some(date) = body.get_mut(name) {
                let instant: DateTime<Utc> = date.as_str().unwrap().parse().unwrap();
                *date = json!(instant.timestamp_nanos_opt().map_or_else(|| instant.to_rfc3339(), |nanos| nanos.to_string()));
            }
        }
        plain_numbers(Value::Object(body))
    }

    fn plain_numbers(value: Value) -> Value {
        match value {
            Value::Number(number) => {
                let double = number.as_f64().unwrap();
                if double.fract() == 0.0 && double.abs() < 9e15 { json!(double as i64) } else { json!(double) }
            }
            Value::Array(entries) => entries.into_iter().map(plain_numbers).collect(),
            Value::Object(object) => object.into_iter().map(|(name, value)| (name, plain_numbers(value))).collect(),
            other => other,
        }
    }

    fn written(body: &Body) -> Value {
        comparable(serde_json::from_slice(&write_body(body).unwrap()).unwrap())
    }

    /// What was read, field by field, so that `write_body` can't hide a mistake in reading.
    fn seen(body: &Body) -> Map<String, Value> {
        let attachments = |list: &[AttachmentBody]| -> Value {
            list.iter()
                .map(|a| {
                    let mut seen = a.extra.clone();
                    for (name, value) in [
                        ("id", json!(a.id)), ("filename", json!(a.filename)),
                        ("mimeType", json!(a.mime_type)), ("size", json!(a.size)),
                    ] {
                        assert!(seen.insert(name.to_string(), value).is_none(), "{name} is known, but in extra");
                    }
                    Value::Object(seen)
                })
                .collect()
        };
        let (known, extra) = match body {
            Body::Note(n) => (json!({
                "id": n.id, "createdAt": n.created_at, "modifiedAt": n.modified_at,
                "content": n.content, "tags": n.tags, "attachments": attachments(&n.attachments),
                "pinned": n.pinned, "archived": n.archived, "archivedAt": n.archived_at,
                "locked": n.locked, "lockedAt": n.locked_at,
                "deleted": n.deleted, "deletedAt": n.deleted_at, "version": n.version,
                "wordWrap": n.word_wrap, "syntaxLanguage": n.syntax_language, "color": n.color,
                "contentHash": n.content_hash, "parentHash": n.parent_hash, "hashChain": n.hash_chain,
            }), &n.extra),
            Body::Version(v) => (json!({
                "versionKey": v.version_key, "noteId": v.note_id, "version": v.version,
                "createdAt": v.created_at, "syncedAt": v.synced_at, "content": v.content,
                "tags": v.tags, "attachments": attachments(&v.attachments),
                "syntaxLanguage": v.syntax_language, "wordWrap": v.word_wrap, "color": v.color,
                "reason": v.reason, "contentHash": v.content_hash, "parentHash": v.parent_hash,
            }), &v.extra),
            Body::Search(s) => (json!({
                "id": s.id, "name": s.name, "query": s.query, "order": s.order,
                "createdAt": s.created_at, "modifiedAt": s.modified_at,
                "deleted": s.deleted, "deletedAt": s.deleted_at, "version": s.version,
                "contentHash": s.content_hash, "hashChain": s.hash_chain,
            }), &s.extra),
            Body::Deletion(d) => (json!({
                "gone": true, "deletedAt": d.deleted_at,
                "contentHash": d.content_hash, "hashChain": d.hash_chain,
            }), &d.extra),
        };
        let Value::Object(mut seen) = known else { unreachable!() };
        seen.retain(|_, value| !value.is_null());
        for (name, value) in extra {
            assert!(seen.insert(name.clone(), value.clone()).is_none(), "{name} is known, but in extra");
        }
        seen
    }

    fn extra(body: &Body) -> &Map<String, Value> {
        match body {
            Body::Note(note) => &note.extra,
            Body::Version(version) => &version.extra,
            Body::Search(search) => &search.extra,
            Body::Deletion(deletion) => &deletion.extra,
        }
    }

    fn attachments(body: &Body) -> &[AttachmentBody] {
        match body {
            Body::Note(note) => &note.attachments,
            Body::Version(version) => &version.attachments,
            Body::Search(_) | Body::Deletion(_) => &[],
        }
    }

    fn names<'a>(maps: impl Iterator<Item = &'a Map<String, Value>>) -> BTreeSet<String> {
        maps.flat_map(|map| map.keys().cloned()).collect()
    }

    #[test]
    fn every_type_of_field_is_explained() {
        let fixture = fixture();
        for field in fixture.fields.values().flat_map(BTreeMap::values) {
            assert!(fixture.types.contains_key(&field.r#type), "{} isn't", field.r#type);
        }
    }

    /// A field that is missing or null is refused, or has its default from the table.
    #[test]
    fn the_table_of_fields_is_what_is_read() {
        let fixture = fixture();
        let keys = keys(&fixture);
        let kinds: BTreeSet<&str> = FULL.iter().map(|(kind, _)| *kind).chain(["attachment"]).collect();
        assert_eq!(fixture.fields.keys().map(String::as_str).collect::<BTreeSet<_>>(), kinds);

        let without = |object: &Map<String, Value>, name: &str| {
            let mut missing = object.clone();
            assert!(missing.remove(name).is_some(), "{name} has no value to take away");
            let mut null = object.clone();
            null.insert(name.to_string(), Value::Null);
            [missing, null]
        };
        let check = |case: &ReadCase, body: Map<String, Value>, name: &str, field: &Field, of_attachment: bool| {
            let refused = if of_attachment { "attachments" } else { name };
            // A date's default is the name of another date
            let stand_in = match &field.default {
                Some(Value::String(other)) if field.r#type == "date" => Some(body[other].clone()),
                other => other.clone(),
            };
            match read_body(&case.item(), &to_bytes(body), &keys) {
                Err(BodyRefusal::Field(found)) => assert!(field.required && found == refused, "{name}: {found} refused"),
                Err(other) => panic!("{name}: {other:?}"),
                Ok(body) => {
                    assert!(!field.required, "{name}: read without it");
                    let seen = seen(&body);
                    let found = if of_attachment { seen["attachments"][0].get(name) } else { seen.get(name) };
                    if field.r#type == "date" {
                        let instant = |date: &Value| date.as_str().unwrap().parse::<DateTime<Utc>>().unwrap();
                        assert_eq!(found.map(instant), stand_in.as_ref().map(instant), "{name}");
                    } else {
                        assert_eq!(found, stand_in.as_ref(), "{name}");
                    }
                }
            }
        };

        for (name, field) in fixture.fields.values().flatten() {
            assert!(!field.required || field.default.is_none(), "{name} is required, so nothing stands in for it");
        }
        for (kind, case) in FULL {
            let case = fixture.case(case);
            // Without 'gone' it is no deletion
            for (name, field) in fixture.fields[kind].iter().filter(|(name, _)| *name != "gone") {
                for body in without(&case.body(), name) {
                    check(case, body, name, field, false);
                }
            }
        }
        let case = fixture.case(FULL[0].1);
        for (name, field) in &fixture.fields["attachment"] {
            for attachment in without(case.body()["attachments"][0].as_object().unwrap(), name) {
                let mut body = case.body();
                body.insert("attachments".to_string(), json!([attachment]));
                check(case, body, name, field, true);
            }
        }
    }

    #[test]
    fn every_case_has_the_rev_its_body_gives() {
        let fixture = fixture();
        let keys = keys(&fixture);
        each(&fixture.read, |case| &case.name, |case| {
            let body = case.body();
            let text = |name: &str| body[name].as_str().unwrap();
            let rev = if case.kind == "version" {
                keys.revision_id(RevisionKind::Note, text("noteId"), text("contentHash"))
            } else {
                keys.revision_id(revision_kind(&case.kind), &case.id, text("contentHash"))
            };
            expect("rev", &case.rev, &rev.unwrap())
        });
    }

    #[test]
    fn reads_what_every_client_reads() {
        let fixture = fixture();
        let keys = keys(&fixture);
        each(&fixture.read, |case| &case.name, |case| {
            let body = case.read(&keys)?;
            expect("extra", &names(std::iter::once(extra(&body))), &case.extra)?;
            expect("extra in attachments", &names(attachments(&body).iter().map(|a| &a.extra)), &case.attachment_extra)?;
            expect("the body", &comparable(seen(&body)), &case.gives())
        });
    }

    #[test]
    fn writes_back_all_that_it_read() {
        let fixture = fixture();
        let keys = keys(&fixture);
        each(&fixture.read, |case| &case.name, |case| {
            let body = case.read(&keys)?;
            expect("the body written", &written(&body), &case.gives())?;
            expect("the body read again", &read_body(&case.item(), &write_body(&body).unwrap(), &keys), &Ok(body))
        });
    }

    #[test]
    fn an_unknown_field_never_passes_for_a_known_one() {
        let fixture = fixture();
        let keys = keys(&fixture);
        let wrong = |kind: &str| fixture.fields[kind].keys().map(|name| (name.clone(), json!("wrong")));
        each(&fixture.read, |case| &case.name, |case| {
            let mut body = case.read(&keys)?;
            let (kind, extra, attachments) = match &mut body {
                Body::Note(note) => ("note", &mut note.extra, note.attachments.as_mut_slice()),
                Body::Version(version) => ("version", &mut version.extra, version.attachments.as_mut_slice()),
                Body::Search(search) => ("search", &mut search.extra, Default::default()),
                Body::Deletion(deletion) => ("deletion", &mut deletion.extra, Default::default()),
            };
            extra.extend(wrong(kind));
            extra.insert("gone".to_string(), json!("wrong"));
            for attachment in attachments {
                attachment.extra.extend(wrong("attachment"));
            }
            expect("the body written", &written(&body), &case.gives())
        });
    }

    #[test]
    fn refuses_what_every_client_refuses() {
        let fixture = fixture();
        let keys = keys(&fixture);
        each(&fixture.refused, |case| &case.name, |case| {
            let like = fixture.case(&case.like);
            let rev = case.rev.as_ref().unwrap_or(&like.rev);
            if let Some(of) = &case.rev_of {
                expect("rev", rev, &keys.revision_id(revision_kind(&of.kind), &of.id, &of.token).unwrap())?;
            }

            let bytes = match (&case.bytes, &case.text) {
                (Some(bytes), _) => STANDARD.decode(bytes).unwrap(),
                (None, Some(text)) => text.clone().into_bytes(),
                (None, None) => {
                    let mut body = like.body();
                    body.retain(|name, _| !case.remove.contains(name));
                    body.extend(case.set.clone());
                    to_bytes(filled_in(body, case.chain_length, case.nested_lists))
                }
            };
            let item = BodyItem {
                kind: body_kind(&like.kind),
                id: case.id.as_ref().unwrap_or(&like.id),
                rev,
            };

            let refusal = read_body(&item, &bytes, &keys).err().ok_or("read")?;
            expect("the refusal", &reason(&refusal), &(case.reason.as_str(), case.field.as_deref()))
        });
    }

    fn reason(refusal: &BodyRefusal) -> (&str, Option<&str>) {
        match refusal {
            BodyRefusal::Unreadable => ("unreadable", None),
            BodyRefusal::Field(field) => ("field", Some(field)),
            BodyRefusal::WrongItem => ("wrongItem", None),
            BodyRefusal::WrongRevision => ("wrongRevision", None),
        }
    }

    /// Change a field of a body that was read. Only those that the fixture changes.
    fn set(body: &mut Body, name: &str, value: Value) {
        fn to<T: serde::de::DeserializeOwned>(value: Value) -> T {
            serde_json::from_value(value).unwrap()
        }
        let attachment = |value: &Value| AttachmentBody {
            id: to(value["id"].clone()),
            filename: to(value["filename"].clone()),
            mime_type: to(value["mimeType"].clone()),
            size: to(value["size"].clone()),
            extra: Map::new(),
        };
        // Its own parsing takes a year of five digits, as it writes one
        let date = |value: Value| value.as_str().unwrap().parse::<DateTime<Utc>>().unwrap();
        match (body, name) {
            (Body::Note(note), "id") => note.id = to(value),
            (Body::Note(note), "createdAt") => note.created_at = date(value),
            (Body::Note(note), "modifiedAt") => note.modified_at = date(value),
            (Body::Note(note), "archivedAt") => note.archived_at = Some(date(value)),
            (Body::Note(note), "lockedAt") => note.locked_at = Some(date(value)),
            (Body::Note(note), "deletedAt") => note.deleted_at = Some(date(value)),
            (Body::Note(note), "version") => note.version = to(value),
            (Body::Note(note), "contentHash") => note.content_hash = to(value),
            (Body::Note(note), "hashChain") => note.hash_chain = to(value),
            (Body::Note(note), "attachments") => {
                note.attachments = value.as_array().unwrap().iter().map(attachment).collect();
            }
            (Body::Note(note), "nested") => _ = note.extra.insert(name.to_string(), value),
            (Body::Version(version), "versionKey") => version.version_key = to(value),
            (Body::Version(version), "noteId") => version.note_id = to(value),
            (Body::Version(version), "version") => version.version = to(value),
            (Body::Version(version), "createdAt") => version.created_at = date(value),
            (Body::Version(version), "syncedAt") => version.synced_at = date(value),
            (Body::Version(version), "contentHash") => version.content_hash = to(value),
            (Body::Search(search), "id") => search.id = to(value),
            (Body::Search(search), "createdAt") => search.created_at = date(value),
            (Body::Search(search), "modifiedAt") => search.modified_at = date(value),
            (Body::Search(search), "deletedAt") => search.deleted_at = Some(date(value)),
            (Body::Search(search), "version") => search.version = to(value),
            (Body::Search(search), "contentHash") => search.content_hash = to(value),
            (Body::Search(search), "hashChain") => search.hash_chain = to(value),
            (Body::Deletion(deletion), "deletedAt") => deletion.deleted_at = date(value),
            (Body::Deletion(deletion), "contentHash") => deletion.content_hash = to(value),
            (Body::Deletion(deletion), "hashChain") => deletion.hash_chain = to(value),
            (_, other) => panic!("{other} can't be changed here yet"),
        }
    }

    #[test]
    fn does_not_write_what_no_client_would_read() {
        let fixture = fixture();
        let keys = keys(&fixture);
        each(&fixture.unwritable, |case| &case.name, |case| {
            let like = fixture.case(&case.like);
            let mut body = like.read(&keys)?;
            let mut changes = case.set.clone();
            let mut made = filled_in(like.body(), case.chain_length, case.nested_lists);
            made.retain(|name, _| name == "nested" || (name == "hashChain" && case.chain_length.is_some()));
            changes.extend(made);
            for (name, value) in changes {
                set(&mut body, &name, value);
            }

            let refusal = write_body(&body).err().ok_or("written")?;
            expect("the error", &reason(&refusal), &(case.reason.as_str(), case.field.as_deref()))?;
            // The reason and the field, and never the value
            let text = case.field.as_ref().map(|field| format!("{field} is missing or not allowed"));
            expect("its text", &refusal.to_string(), &text.unwrap_or("not a JSON object in UTF-8".to_string()))
        });
    }
}

mod chains {
    use super::*;
    use crate::chain::{
        extend_chain, place_on, repair_chain, resolve_version, ChainItem, HeldVersion, PulledVersion, Revision,
        VersionAction,
    };
    use crate::crypto::{sealed::new_token, MAX_HASH_CHAIN_LENGTH};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Fixture {
        #[serde(rename = "description")]
        _description: Vec<String>,
        repair: Vec<Repair>,
        extend: Vec<Extend>,
        place_on: Vec<PlaceOn>,
        versions: Vec<Version>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Repair {
        name: String,
        item: Item,
        chain: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Extend {
        name: String,
        item: Item,
        new_token: String,
        gives: Gives,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct PlaceOn {
        name: String,
        item: Item,
        remote_chain: Vec<String>,
        new_token: String,
        gives: Gives,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Item {
        content_hash: Option<String>,
        parent_hash: Option<String>,
        hash_chain: Option<Vec<String>>,
        accepted_token: Option<String>,
    }

    impl Item {
        fn state(&self) -> ChainItem<'_> {
            ChainItem {
                content_hash: self.content_hash.as_deref(),
                parent_hash: self.parent_hash.as_deref(),
                hash_chain: self.hash_chain.as_deref(),
                accepted_token: self.accepted_token.as_deref(),
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Gives {
        content_hash: String,
        parent_hash: Option<String>,
        hash_chain: Vec<String>,
    }

    impl Gives {
        fn revision(&self) -> Revision {
            Revision {
                content_hash: self.content_hash.clone(),
                parent_hash: self.parent_hash.clone(),
                hash_chain: self.hash_chain.clone(),
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Version {
        name: String,
        held: Option<Held>,
        pulled: Pulled,
        action: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Held {
        id: String,
        content_hash: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Pulled {
        id: String,
        content_hash: String,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(include_str!("../../docs/sealed-chain-fixture.json"))
            .expect("the fixture is readable, with no field unknown here")
    }

    #[test]
    fn repairs_a_chain() {
        each(&fixture().repair, |case| &case.name, |case| {
            expect("the chain", &repair_chain(&case.item.state()), &case.chain)?;
            let repaired = ChainItem { hash_chain: Some(&case.chain), ..case.item.state() };
            expect("the chain repaired again", &repair_chain(&repaired), &case.chain)
        });
    }

    #[test]
    fn puts_a_new_token_on_a_chain() {
        each(&fixture().extend, |case| &case.name, |case| {
            expect("the revision", &extend_chain(&case.item.state(), &case.new_token), &case.gives.revision())
        });
    }

    #[test]
    fn puts_a_new_token_on_the_servers_chain() {
        each(&fixture().place_on, |case| &case.name, |case| {
            let placed = place_on(&case.item.state(), &case.remote_chain, &case.new_token);
            expect("the revision", &placed, &case.gives.revision())
        });
    }

    #[test]
    fn never_lets_go_of_the_accepted_token_however_long_the_chain_grows() {
        let accepted = new_token();
        let mut hash = accepted.clone();
        let mut chain = vec![accepted.clone()];
        for _ in 0..3 * MAX_HASH_CHAIN_LENGTH {
            let item = ChainItem {
                content_hash: Some(&hash),
                parent_hash: None,
                hash_chain: Some(&chain),
                accepted_token: Some(&accepted),
            };
            let next = extend_chain(&item, &new_token());
            (hash, chain) = (next.content_hash, next.hash_chain);
        }
        assert_eq!(chain.len(), MAX_HASH_CHAIN_LENGTH);
        assert_eq!(chain.last(), Some(&accepted));
    }

    #[test]
    fn decides_what_becomes_of_a_version() {
        let cases = fixture().versions;
        let action = |case: &Version| match case.action.as_str() {
            "store" => VersionAction::Store,
            "ignore" => VersionAction::Ignore,
            "storeAndRename" => VersionAction::StoreAndRename,
            other => panic!("unknown action {other}"),
        };
        each(&cases, |case| &case.name, |case| {
            let held = case.held.as_ref().map(|held| HeldVersion { id: &held.id, content_hash: held.content_hash.as_deref() });
            let pulled = PulledVersion { id: &case.pulled.id, content_hash: &case.pulled.content_hash };
            expect("the action", &resolve_version(held, pulled), &action(case))
        });
        for wanted in [VersionAction::Store, VersionAction::Ignore, VersionAction::StoreAndRename] {
            assert!(cases.iter().any(|case| action(case) == wanted), "no case for {wanted:?}");
        }
    }
}
