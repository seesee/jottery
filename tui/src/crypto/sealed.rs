//! The sealed sync format: keys, items, files, revision ids and the wrapped sync
//! key, as docs/superpowers/specs/2026-12-30-sealed-sync-design.md sets it out.
//! docs/sealed-item-fixture.json is the contract with the other clients.
//!
//! Everything here is pure: no storage, network or clock. Much of what it reads
//! is chosen by the server, so every failure is a `SealedDataError`, never a panic.

use aes_gcm::{
    aead::{Aead, Generate, KeyInit, Payload},
    Aes256Gcm,
};
use base64::{engine::general_purpose, Engine as _};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

const FORMAT: &str = "jottery/2";
const ENVELOPE_VERSION: u8 = 0x02;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const SHORT_ID_BYTES: usize = 16; // key ids, revision ids and tokens
const SALT_BYTES: usize = 32;
const WRAP_ITERATIONS: u32 = 1_000_000;
const MIN_ITERATIONS: u32 = 100_000;
const MAX_ITERATIONS: u32 = 10_000_000;
// The web client holds no larger whole number exactly
const MAX_GENERATION: u64 = (1 << 53) - 1;

/// No variant carries anything, so no message can hold a key, a password or what was sealed.
#[derive(Debug, thiserror::Error)]
pub enum SealedDataError {
    #[error("a name holds a line feed, or a key generation is too large")]
    InvalidName,
    #[error("the sealed data could not be read")]
    Unreadable,
    #[error("not a wrapped sync key this version can read")]
    UnsupportedKey,
    #[error("wrong password, or the wrapped sync key is damaged or belongs elsewhere")]
    WrongPassword,
}

/// The keys derived from a sync key. No `Debug`, so that they can't be printed.
pub struct SyncKeys {
    seal: Zeroizing<[u8; KEY_BYTES]>,
    rev: Zeroizing<[u8; KEY_BYTES]>,
    key_id: String,
}

/// The kinds of item that have revision ids.
#[derive(Clone, Copy)]
pub enum RevisionKind {
    Note,
    Search,
}

/// What an item is sealed as. It opens under the same three and no others.
pub struct ItemName<'a> {
    pub kind: &'a str,
    pub id: &'a str,
    pub rev: &'a str,
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Zeroizing<[u8; KEY_BYTES]> {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data);
    let mut tag = mac.finalize().into_bytes();
    let mut out = Zeroizing::new([0; KEY_BYTES]);
    out.copy_from_slice(&tag);
    tag.as_mut_slice().zeroize();
    out
}

/// A line feed inside a part would let one set of names pass for another.
fn joined(parts: &[&str]) -> Result<Vec<u8>, SealedDataError> {
    if parts.iter().any(|part| part.contains('\n')) {
        return Err(SealedDataError::InvalidName);
    }
    Ok(parts.join("\n").into_bytes())
}

fn item_data(name: &ItemName<'_>) -> Result<Vec<u8>, SealedDataError> {
    joined(&[FORMAT, name.kind, name.id, name.rev])
}

fn blob_data(id: &str) -> Result<Vec<u8>, SealedDataError> {
    joined(&[FORMAT, "blob", id])
}

fn short_id(bytes: &[u8; KEY_BYTES]) -> String {
    let (short, _) = bytes.split_at(SHORT_ID_BYTES);
    general_purpose::URL_SAFE_NO_PAD.encode(short)
}

impl SyncKeys {
    pub fn derive(sync_key: &[u8; KEY_BYTES]) -> Self {
        // HKDF-SHA256 with an empty salt. Nothing wanted is longer than one block,
        // so expanding is a single HMAC over the info and the counter.
        let prk = hmac_sha256(&[0; KEY_BYTES], sync_key);
        let expand =
            |label: &str| hmac_sha256(prk.as_slice(), format!("{FORMAT}/{label}\u{1}").as_bytes());
        Self {
            seal: expand("seal"),
            rev: expand("rev"),
            key_id: short_id(&expand("id")),
        }
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    fn short_hmac(&self, parts: &[&str]) -> Result<String, SealedDataError> {
        Ok(short_id(&hmac_sha256(self.rev.as_slice(), &joined(parts)?)))
    }

    pub fn revision_id(
        &self,
        kind: RevisionKind,
        id: &str,
        token: &str,
    ) -> Result<String, SealedDataError> {
        let kind = match kind {
            RevisionKind::Note => "note",
            RevisionKind::Search => "search",
        };
        self.short_hmac(&[kind, id, token])
    }

    /// The token of an item from before sealed sync that has no hash of its own.
    pub fn legacy_token(
        &self,
        kind: &str,
        id: &str,
        date: &str,
    ) -> Result<String, SealedDataError> {
        self.short_hmac(&["legacy", kind, id, date])
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new((&*self.seal).into())
    }

    /// Only tests may choose the nonce: using one twice under a key gives the text away.
    fn seal_with_nonce(
        &self,
        aad: &[u8],
        plaintext: &[u8],
        nonce: &[u8; NONCE_BYTES],
    ) -> Result<Vec<u8>, SealedDataError> {
        let ciphertext = self
            .cipher()
            .encrypt(
                &(*nonce).into(),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            // Only a text too long for AES-GCM fails here
            .map_err(|_| SealedDataError::Unreadable)?;
        Ok([&[ENVELOPE_VERSION][..], nonce, &ciphertext].concat())
    }

    fn open_envelope(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, SealedDataError> {
        let Some((&ENVELOPE_VERSION, rest)) = sealed.split_first() else {
            return Err(SealedDataError::Unreadable);
        };
        // A ciphertext too short to hold its tag is refused by the decryption
        let (nonce, ciphertext) = rest
            .split_first_chunk::<NONCE_BYTES>()
            .ok_or(SealedDataError::Unreadable)?;
        self.cipher()
            .decrypt(
                &(*nonce).into(),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| SealedDataError::Unreadable)
    }

    pub fn seal_item(&self, name: &ItemName<'_>, body: &str) -> Result<Vec<u8>, SealedDataError> {
        self.seal_with_nonce(
            &item_data(name)?,
            body.as_bytes(),
            &<[u8; NONCE_BYTES]>::generate(),
        )
    }

    /// The text exactly as it was sealed: a byte order mark stays.
    pub fn open_item(&self, name: &ItemName<'_>, sealed: &[u8]) -> Result<String, SealedDataError> {
        let body = self.open_envelope(&item_data(name)?, sealed)?;
        String::from_utf8(body).map_err(|_| SealedDataError::Unreadable)
    }

    pub fn seal_blob(&self, id: &str, bytes: &[u8]) -> Result<Vec<u8>, SealedDataError> {
        self.seal_with_nonce(&blob_data(id)?, bytes, &<[u8; NONCE_BYTES]>::generate())
    }

    pub fn open_blob(&self, id: &str, sealed: &[u8]) -> Result<Vec<u8>, SealedDataError> {
        self.open_envelope(&blob_data(id)?, sealed)
    }
}

/// An id for a copy of something whose own id no sealed account can have. It follows from that and the
/// notes key from before, so it's the same on every device that has those.
pub fn id_from(old_key: &[u8; KEY_BYTES], kind: &str, id: &str) -> String {
    let mac = hmac_sha256(old_key, format!("jottery/copy\n{kind}\n{id}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&mac[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid().to_string()
}

pub fn generate_sync_key() -> Zeroizing<[u8; KEY_BYTES]> {
    Zeroizing::new(<[u8; KEY_BYTES]>::generate())
}

/// 16 random bytes in the letters that both kinds of base64 have. Version 1 of the web client drops a hash with
/// any other, and a token can get there after a disconnect.
pub fn new_token() -> String {
    loop {
        let token = general_purpose::URL_SAFE_NO_PAD.encode(<[u8; SHORT_ID_BYTES]>::generate());
        if !token.contains(['-', '_']) {
            return token;
        }
    }
}

fn wrap_data(user_id: &str, generation: u64) -> Result<Vec<u8>, SealedDataError> {
    if generation > MAX_GENERATION {
        return Err(SealedDataError::InvalidName);
    }
    joined(&[&format!("{FORMAT}/key"), user_id, &generation.to_string()])
}

/// The password is used exactly as typed: normalising it would lock out the other clients.
fn wrapping_key(password: &str, salt: &[u8], iterations: u32) -> Zeroizing<[u8; KEY_BYTES]> {
    super::derived(password, salt, iterations)
}

pub fn wrap_sync_key(
    sync_key: &[u8; KEY_BYTES],
    password: &str,
    user_id: &str,
    generation: u64,
) -> Result<String, SealedDataError> {
    let aad = wrap_data(user_id, generation)?;
    let salt = <[u8; SALT_BYTES]>::generate();
    let iv = <[u8; NONCE_BYTES]>::generate();
    let key = wrapping_key(password, &salt, WRAP_ITERATIONS);
    let ciphertext = Aes256Gcm::new((&*key).into())
        .encrypt(
            &iv.into(),
            Payload {
                msg: sync_key,
                aad: &aad,
            },
        )
        .map_err(|_| SealedDataError::UnsupportedKey)?;

    Ok(wrapped_text(WRAP_ITERATIONS, &salt, &iv, &ciphertext))
}

/// The one accepted text of a wrapped key. Written by hand, as `json!` sorts the
/// fields; nothing in it needs escaping.
fn wrapped_text(iterations: u32, salt: &[u8], iv: &[u8], ciphertext: &[u8]) -> String {
    let base64 = |bytes: &[u8]| general_purpose::STANDARD.encode(bytes);
    format!(
        r#"{{"v":2,"kdf":"pbkdf2-sha256","iterations":{iterations},"salt":"{}","iv":"{}","ciphertext":"{}"}}"#,
        base64(salt),
        base64(iv),
        base64(ciphertext)
    )
}

pub fn unwrap_sync_key(
    blob: &str,
    password: &str,
    user_id: &str,
    generation: u64,
) -> Result<Zeroizing<[u8; KEY_BYTES]>, SealedDataError> {
    unwrap_with(blob, user_id, generation, |salt, iterations| {
        wrapping_key(password, salt, iterations)
    })
}

/// `unwrap_sync_key` with the derivation handed in, so that a test can see that a
/// blob is refused before it starts. The server chose the whole blob: a huge
/// iteration count would otherwise freeze the client.
fn unwrap_with(
    blob: &str,
    user_id: &str,
    generation: u64,
    derive: impl FnOnce(&[u8], u32) -> Zeroizing<[u8; KEY_BYTES]>,
) -> Result<Zeroizing<[u8; KEY_BYTES]>, SealedDataError> {
    let unsupported = || SealedDataError::UnsupportedKey;
    let wrapped: Value = serde_json::from_str(blob).map_err(|_| unsupported())?;

    let iterations = wrapped["iterations"]
        .as_f64()
        .filter(|n| (f64::from(MIN_ITERATIONS)..=f64::from(MAX_ITERATIONS)).contains(n))
        .ok_or_else(unsupported)? as u32;
    let aad = wrap_data(user_id, generation)?;

    let field = |name: &str| {
        let text = wrapped[name].as_str().ok_or_else(unsupported)?;
        general_purpose::STANDARD
            .decode(text)
            .map_err(|_| unsupported())
    };
    let salt = field("salt")?;
    let iv: [u8; NONCE_BYTES] = field("iv")?.try_into().map_err(|_| unsupported())?;
    let ciphertext = field("ciphertext")?;
    // Readers differ on duplicate fields, number spellings and malformed text, so
    // only the one text is taken. `v`, `kdf` and a whole count are checked by this
    if blob != wrapped_text(iterations, &salt, &iv, &ciphertext) {
        return Err(unsupported());
    }

    let key = derive(&salt, iterations);
    let opened = Aes256Gcm::new((&*key).into())
        .decrypt(
            &iv.into(),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| SealedDataError::WrongPassword)?;

    if opened.len() != KEY_BYTES {
        return Err(unsupported());
    }
    let mut sync_key = Zeroizing::new([0; KEY_BYTES]);
    sync_key.copy_from_slice(&opened);
    Ok(sync_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const FIXTURE: &str = include_str!("../../../docs/sealed-item-fixture.json");

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("the fixture is JSON")
    }

    fn cases(list: &str) -> Vec<Value> {
        let cases = fixture()[list].as_array().expect("a list of cases").clone();
        assert!(!cases.is_empty(), "no cases in {list}");
        cases
    }

    fn text<'a>(case: &'a Value, field: &str) -> &'a str {
        case[field]
            .as_str()
            .unwrap_or_else(|| panic!("{}: {field} is not text", case["name"]))
    }

    fn bytes(case: &Value, field: &str) -> Vec<u8> {
        general_purpose::STANDARD
            .decode(text(case, field))
            .expect("base64 in the fixture")
    }

    fn sync_key() -> [u8; 32] {
        bytes(&fixture(), "syncKey")
            .try_into()
            .expect("a 32-byte sync key")
    }

    fn keys() -> SyncKeys {
        SyncKeys::derive(&sync_key())
    }

    fn item_name(case: &Value) -> ItemName<'_> {
        ItemName {
            kind: text(case, "kind"),
            id: text(case, "id"),
            rev: text(case, "rev"),
        }
    }

    fn unwrap_case(case: &Value) -> Result<Zeroizing<[u8; 32]>, SealedDataError> {
        let generation = case["generation"].as_u64().expect("a generation");
        unwrap_sync_key(
            text(case, "blob"),
            text(case, "password"),
            text(case, "userId"),
            generation,
        )
    }

    const NAME: ItemName<'static> = ItemName {
        kind: "note",
        id: "an-id",
        rev: "a-rev",
    };

    #[test]
    fn derives_the_fixture_keys() {
        let keys = keys();
        let fixture = fixture();
        assert_eq!(keys.seal.to_vec(), bytes(&fixture, "sealKey"));
        assert_eq!(keys.rev.to_vec(), bytes(&fixture, "revKey"));
        assert_eq!(keys.key_id(), fixture["keyId"].as_str().expect("keyId"));
    }

    #[test]
    fn seals_and_opens_items() {
        let keys = keys();
        for case in cases("items") {
            let name = &case["name"];
            let nonce: [u8; 12] = bytes(&case, "nonce").try_into().expect("a nonce");
            let aad = item_data(&item_name(&case)).expect("item data");
            let sealed = keys
                .seal_with_nonce(&aad, text(&case, "body").as_bytes(), &nonce)
                .expect("seals");
            assert_eq!(sealed, bytes(&case, "sealed"), "{name}");
            let body = keys.open_item(&item_name(&case), &sealed);
            assert_eq!(body.expect("opens"), text(&case, "body"), "{name}");
        }
    }

    #[test]
    fn seals_and_opens_files() {
        let keys = keys();
        for case in cases("blobs") {
            let name = &case["name"];
            let nonce: [u8; 12] = bytes(&case, "nonce").try_into().expect("a nonce");
            let aad = blob_data(text(&case, "id")).expect("blob data");
            let sealed = keys
                .seal_with_nonce(&aad, &bytes(&case, "bytes"), &nonce)
                .expect("seals");
            assert_eq!(sealed, bytes(&case, "sealed"), "{name}");
            let opened = keys.open_blob(text(&case, "id"), &sealed);
            assert_eq!(opened.expect("opens"), bytes(&case, "bytes"), "{name}");
        }
    }

    #[test]
    fn makes_revision_ids() {
        let keys = keys();
        for case in cases("revs") {
            let kind = match text(&case, "kind") {
                "note" => RevisionKind::Note,
                "search" => RevisionKind::Search,
                other => panic!("unknown kind {other}"),
            };
            let rev = keys.revision_id(kind, text(&case, "id"), text(&case, "token"));
            assert_eq!(
                rev.expect("a revision id"),
                text(&case, "rev"),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn gives_each_item_the_rev_of_its_token() {
        let keys = keys();
        for case in cases("items") {
            // A version's rev is that of the note state it holds, not of its own name
            let (kind, id) = match text(&case, "kind") {
                "version" => {
                    let body: Value =
                        serde_json::from_str(text(&case, "body")).expect("a JSON body");
                    (RevisionKind::Note, text(&body, "noteId").to_owned())
                }
                "note" => (RevisionKind::Note, text(&case, "id").to_owned()),
                "search" => (RevisionKind::Search, text(&case, "id").to_owned()),
                other => panic!("unknown kind {other}"),
            };
            let rev = keys.revision_id(kind, &id, text(&case, "token"));
            assert_eq!(
                rev.expect("a revision id"),
                text(&case, "rev"),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn makes_legacy_tokens() {
        let keys = keys();
        for case in cases("legacyTokens") {
            let token =
                keys.legacy_token(text(&case, "kind"), text(&case, "id"), text(&case, "date"));
            assert_eq!(
                token.expect("a token"),
                text(&case, "token"),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn unwraps_wrapped_keys() {
        for case in cases("wrapped") {
            let unwrapped = unwrap_case(&case).unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
            assert_eq!(*unwrapped, sync_key(), "{}", case["name"]);
        }
    }

    #[test]
    fn writes_the_one_accepted_text() {
        for case in cases("wrapped") {
            let blob = text(&case, "blob");
            let value: Value = serde_json::from_str(blob).expect("a JSON blob");
            let field = |name: &str| bytes(&value, name);
            let count = value["iterations"].as_u64().expect("a count") as u32;
            assert_eq!(
                wrapped_text(count, &field("salt"), &field("iv"), &field("ciphertext")),
                blob
            );
        }
    }

    #[test]
    fn wraps_and_unwraps_a_password_holding_a_nul() {
        let key = sync_key();
        let blob = wrap_sync_key(&key, "a\0b", "user", 1).expect("wraps");
        assert_eq!(
            *unwrap_sync_key(&blob, "a\0b", "user", 1).expect("unwraps"),
            key
        );
        let result = unwrap_sync_key(&blob, "a", "user", 1).map(drop);
        assert!(
            matches!(result, Err(SealedDataError::WrongPassword)),
            "{result:?}"
        );
    }

    #[test]
    fn refuses_a_wrapped_key_that_is_not_32_bytes() {
        let key = [7; 32];
        // Sealed properly, so that only the length can refuse it
        let wrapped = |length: usize| {
            let aad = wrap_data("user", 1).expect("wrap data");
            let payload = Payload {
                msg: &vec![1; length],
                aad: &aad,
            };
            let ciphertext = Aes256Gcm::new(&key.into())
                .encrypt(&[0; 12].into(), payload)
                .expect("seals");
            wrapped_text(100_000, &[], &[0; 12], &ciphertext)
        };
        let unwrap = |length| unwrap_with(&wrapped(length), "user", 1, |_, _| Zeroizing::new(key));

        assert!(unwrap(32).is_ok());
        for length in [31, 33] {
            let result = unwrap(length).map(drop);
            assert!(
                matches!(result, Err(SealedDataError::UnsupportedKey)),
                "{length}: {result:?}"
            );
        }
    }

    #[test]
    fn takes_no_generation_above_what_the_web_client_can_hold() {
        const LIMIT: u64 = (1 << 53) - 1;
        let key = sync_key();
        let blob = wrap_sync_key(&key, "password", "user", LIMIT).expect("wraps at the limit");
        assert_eq!(
            *unwrap_sync_key(&blob, "password", "user", LIMIT).expect("opens at the limit"),
            key
        );

        let wrapped = wrap_sync_key(&key, "password", "user", LIMIT + 1).map(drop);
        assert!(
            matches!(wrapped, Err(SealedDataError::InvalidName)),
            "{wrapped:?}"
        );
        let unwrapped = unwrap_with(&blob, "user", LIMIT + 1, |_, _| {
            panic!("derived above the limit")
        })
        .map(drop);
        assert!(
            matches!(unwrapped, Err(SealedDataError::InvalidName)),
            "{unwrapped:?}"
        );
    }

    #[test]
    fn refuses_what_it_must_not_open() {
        let keys = keys();
        for case in cases("refused") {
            let sealed = bytes(&case, "sealed");
            let refused = if text(&case, "kind") == "blob" {
                keys.open_blob(text(&case, "id"), &sealed).map(drop)
            } else {
                keys.open_item(&item_name(&case), &sealed).map(drop)
            };
            assert!(
                matches!(refused, Err(SealedDataError::Unreadable)),
                "{}: {refused:?}",
                case["name"]
            );
        }
    }

    #[test]
    fn refuses_wrapped_keys_it_must_not_take() {
        // AES-GCM can't tell a wrong password from a key wrapped for someone or something else
        let wrong_password = [
            "wrong password",
            "the same password, decomposed",
            "another user id",
            "generation 2 for a key wrapped at 1",
        ];
        for case in cases("wrappedRefused") {
            let name = text(&case, "name");
            let result = unwrap_case(&case).map(drop);
            if wrong_password.contains(&name) {
                assert!(
                    matches!(result, Err(SealedDataError::WrongPassword)),
                    "{name}: {result:?}"
                );
            } else {
                assert!(
                    matches!(result, Err(SealedDataError::UnsupportedKey)),
                    "{name}: {result:?}"
                );
            }
        }
    }

    #[test]
    fn refuses_a_bad_iteration_count_without_deriving() {
        let case = cases("wrapped").remove(0);
        let counts = [
            "0",
            "-1",
            "1.5",
            "99999",
            "10000001",
            "4000000000",
            "1e400",
            "\"100000\"",
            "null",
        ];
        for count in counts {
            let blob = text(&case, "blob")
                .replace("\"iterations\":100000", &format!("\"iterations\":{count}"));
            assert_ne!(blob, text(&case, "blob"), "{count}");
            let result = unwrap_with(&blob, text(&case, "userId"), 1, |_, _| {
                panic!("derived with {count}")
            });
            assert!(
                matches!(result, Err(SealedDataError::UnsupportedKey)),
                "{count}"
            );
        }
    }

    #[test]
    fn takes_the_highest_and_lowest_iteration_counts() {
        let case = cases("wrapped").remove(0);
        for count in [100_000, 10_000_000] {
            let blob = text(&case, "blob")
                .replace("\"iterations\":100000", &format!("\"iterations\":{count}"));
            let mut derived_with = 0;
            // A key of zeros opens nothing: only the count that reached the derivation matters
            let result = unwrap_with(&blob, text(&case, "userId"), 1, |_, iterations| {
                derived_with = iterations;
                Zeroizing::new([0; 32])
            });
            assert_eq!(derived_with, count);
            assert!(
                matches!(result, Err(SealedDataError::WrongPassword)),
                "{count}"
            );
        }
    }

    #[test]
    fn takes_one_spelling_of_base64() {
        let case = cases("wrapped").remove(0);
        let blob = text(&case, "blob");
        for (from, to) in [
            ("Wlo=\"", "Wlo==\""),
            ("Wlo=\"", "Wlo= \""),
            ("\"iv\":\"", "\"iv\":\" "),
            ("\"ciphertext\":\"gKsi", "\"ciphertext\":\"gK_i"),
        ] {
            let changed = blob.replace(from, to);
            assert_ne!(changed, blob, "{to}");
            let result = unwrap_with(&changed, text(&case, "userId"), 1, |_, _| {
                panic!("derived with {to}")
            });
            assert!(
                matches!(result, Err(SealedDataError::UnsupportedKey)),
                "{to}"
            );
        }
    }

    #[test]
    fn uses_a_new_nonce_each_time() {
        let keys = keys();
        assert_ne!(
            keys.seal_item(&NAME, "x").unwrap(),
            keys.seal_item(&NAME, "x").unwrap()
        );
        assert_ne!(
            keys.seal_blob("an-id", b"x").unwrap(),
            keys.seal_blob("an-id", b"x").unwrap()
        );
    }

    #[test]
    fn refuses_a_line_feed_in_a_name() {
        let keys = keys();
        let sealed = keys.seal_item(&NAME, "x").unwrap();
        for name in [
            ItemName {
                kind: "no\nte",
                ..NAME
            },
            ItemName { id: "a\nb", ..NAME },
            ItemName {
                rev: "a\nb",
                ..NAME
            },
        ] {
            assert!(matches!(
                keys.seal_item(&name, "x"),
                Err(SealedDataError::InvalidName)
            ));
            assert!(matches!(
                keys.open_item(&name, &sealed),
                Err(SealedDataError::InvalidName)
            ));
        }
        let results = [
            keys.seal_blob("a\nb", b"x").map(drop),
            keys.open_blob("a\nb", &sealed).map(drop),
            keys.revision_id(RevisionKind::Note, "a\nb", "t").map(drop),
            keys.revision_id(RevisionKind::Note, "i", "a\nb").map(drop),
            keys.legacy_token("a\nb", "i", "d").map(drop),
            keys.legacy_token("note", "a\nb", "d").map(drop),
            keys.legacy_token("note", "i", "a\nb").map(drop),
            wrap_sync_key(&sync_key(), "password", "a\nb", 1).map(drop),
            unwrap_sync_key(text(&cases("wrapped")[0], "blob"), "password", "a\nb", 1).map(drop),
        ];
        for result in results {
            assert!(
                matches!(result, Err(SealedDataError::InvalidName)),
                "{result:?}"
            );
        }
    }

    #[test]
    fn keeps_a_byte_order_mark() {
        let keys = keys();
        let sealed = keys.seal_item(&NAME, "\u{feff}text").unwrap();
        assert_eq!(keys.open_item(&NAME, &sealed).unwrap(), "\u{feff}text");
    }

    #[test]
    fn refuses_a_body_that_is_not_utf8() {
        let keys = keys();
        let sealed = keys
            .seal_with_nonce(&item_data(&NAME).unwrap(), &[0xff, 0xfe], &[0; 12])
            .unwrap();
        assert!(matches!(
            keys.open_item(&NAME, &sealed),
            Err(SealedDataError::Unreadable)
        ));
    }

    #[test]
    fn refuses_every_truncation_of_an_envelope() {
        let keys = keys();
        let sealed = keys.seal_item(&NAME, "text").unwrap();
        for length in 0..sealed.len() {
            let result = keys.open_item(&NAME, &sealed[..length]);
            assert!(
                matches!(result, Err(SealedDataError::Unreadable)),
                "{length}"
            );
        }
    }

    #[test]
    fn wraps_so_that_it_can_be_unwrapped_with_a_new_salt_each_time() {
        let key = generate_sync_key();
        let first = wrap_sync_key(&key, "password", "user", 3).unwrap();
        let second = wrap_sync_key(&key, "password", "user", 3).unwrap();
        let [a, b] = [&first, &second].map(|blob| serde_json::from_str::<Value>(blob).unwrap());

        let text = regex::Regex::new(
            r#"^\{"v":2,"kdf":"pbkdf2-sha256","iterations":1000000,"salt":"[A-Za-z0-9+/]{43}=","iv":"[A-Za-z0-9+/]{16}","ciphertext":"[A-Za-z0-9+/]{64}"\}$"#,
        )
        .expect("a pattern");
        assert!(text.is_match(&first), "{first}");
        assert_eq!(a["v"], 2);
        assert_eq!(a["kdf"], "pbkdf2-sha256");
        assert_eq!(a["iterations"], 1_000_000);
        assert_eq!(
            general_purpose::STANDARD
                .decode(a["salt"].as_str().unwrap())
                .unwrap()
                .len(),
            32
        );
        assert_ne!(a["salt"], b["salt"]);
        assert_ne!(a["iv"], b["iv"]);
        for blob in [&first, &second] {
            assert_eq!(*unwrap_sync_key(blob, "password", "user", 3).unwrap(), *key);
        }
    }

    /// Web's version 1 takes only the letters that both kinds of base64 have, and drops the hash of a note that
    /// comes with another. A token can get there after a disconnect
    #[test]
    fn no_token_has_a_letter_that_web_drops_a_hash_for() {
        let tokens: Vec<String> = (0..200).map(|_| new_token()).collect();
        assert!(tokens.iter().all(|token| token.len() == 22 && token.chars().all(|c| c.is_ascii_alphanumeric())), "{tokens:?}");
    }

    #[test]
    fn makes_new_keys_and_tokens() {
        assert_ne!(*generate_sync_key(), *generate_sync_key());
        assert_ne!(new_token(), new_token());
        assert_eq!(
            general_purpose::URL_SAFE_NO_PAD
                .decode(new_token())
                .unwrap()
                .len(),
            16
        );
    }

    #[test]
    fn round_trips_10_mb() {
        let keys = keys();
        let bytes: Vec<u8> = (0..10 * 1024 * 1024).map(|i| i as u8).collect();
        let sealed = keys.seal_blob("an-id", &bytes).unwrap();
        assert!(keys.open_blob("an-id", &sealed).unwrap() == bytes);
    }
}
