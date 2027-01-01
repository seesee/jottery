//! Encrypted backups, in the format the web app defines
//!
//! This writes v3.0: batches of records, each a JSON array that's compressed and
//! then encrypted as a JWE token. It reads v3.0, and v2.x with one JWE per record.
//! Web, iOS and the TUI each restore what the others write, so what's in a record
//! follows the web app's storage format, not this client's own.

use anyhow::{Context, Result, anyhow};
use tracing::warn;
use base64::{Engine as _, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}};
use chrono::{DateTime, Utc};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::{
    crypto::{update_hash_chain, CryptoService, EncryptedData},
    db::Database,
    models::{sync::{ConflictData, SyncSavedSearch}, Attachment, Note, SyntaxLanguage, UnknownFields, UserSettings},
    repository::{
        attachment::AttachmentRepository, joining::place_without_conflict, saved_search::SearchSyncState, sync::SyncRepository,
        EncryptionRepository, NoteRepository, NoteVersion, NoteVersionRepository, SavedSearchRepository,
        SettingsRepository, VersionReason,
    },
    chain::ChainItem,
    sealed_body::Extra,
    ui::operations::sync::filename_from_sync,
    vault,
};

const BACKUP_VERSION: &str = "3.0";
const BACKUP_TYPE: &str = "jottery-encrypted-backup";

// Batch sizes, as the web app uses them
const NOTE_BATCH_SIZE: usize = 250;
const ATTACHMENT_BATCH_SIZE: usize = 50;
const VERSION_BATCH_SIZE: usize = 250;
const SAVED_SEARCH_BATCH_SIZE: usize = 250;

/// The longest id an item can have in sealed sync (docs/sync-protocol.md)
const MAX_ID_BYTES: usize = 200;

/// Most a batch may inflate to. Far above any real batch, and it stops a damaged or
/// hostile file from filling memory.
const MAX_BATCH_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// JWE header for direct encryption with AES-256-GCM
#[derive(Debug, Serialize, Deserialize)]
struct JweHeader {
    alg: String,
    enc: String,
}

/// Backup file structure. `data` holds v2.x records and `batches` holds v3.0's.
#[derive(Debug, Serialize, Deserialize)]
pub struct BackupData {
    pub version: String,
    #[serde(rename = "type")]
    pub backup_type: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub encryption: BackupEncryption,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<String>, // JWE compact serialization strings
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batches: Vec<BackupBatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<BackupSummary>,
    /// Records this vault held but couldn't put in the backup. Not part of the file.
    #[serde(skip)]
    pub skipped: usize,
}

/// One batch of records in a v3.0 backup
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupBatch {
    #[serde(rename = "type")]
    pub batch_type: String,
    pub index: usize,
    pub count: usize,
    pub data: String, // JWE compact serialization
}

/// What a v3.0 backup holds
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary {
    pub notes: usize,
    pub attachments: usize,
    pub versions: usize,
    pub saved_searches: usize,
}

impl BackupData {
    /// How many records or batches the file holds
    pub fn record_count(&self) -> usize {
        self.data.len() + self.batches.len()
    }
}

/// How to get from the password to the key the records are encrypted with.
/// Web, iOS and the TUI all write and read this header, so keep them in step.
///
/// An envelope vault encrypts with a random master key, so the backup carries it
/// wrapped with the password, as the vault stores it. A legacy vault's key comes
/// straight from the password, salt and iterations.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BackupEncryption {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_salt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_wrapped_master: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapping_kdf_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations: Option<i64>,
    pub algorithm: String,
}

impl BackupEncryption {
    /// Whether the header leads from a password to the key. Backups of envelope
    /// vaults made before it carried the wrapped key have an empty salt, and
    /// only open with the vault's own master key.
    pub fn names_its_key(&self) -> bool {
        self.envelope_version.is_some()
            || self.salt.as_deref().is_some_and(|salt| !salt.is_empty())
    }
}

/// A note as a backup holds it, which is how the web app stores one. Its encrypted
/// fields are strings of JSON. iOS writes `tags` and `attachments` as one string of
/// JSON each, and older TUI backups leave attachments empty, so those stay loose.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupNote {
    id: String,
    created_at: String,
    modified_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    synced_at: Option<String>,
    content: String,
    #[serde(default)]
    tags: Value,
    #[serde(default)]
    attachments: Value,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync_hash: Option<String>,
    #[serde(default = "first_version")]
    version: i32,
    #[serde(default)]
    word_wrap: Option<bool>,
    #[serde(default)]
    syntax_language: Option<String>,
    #[serde(default)]
    show_preview: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archived_at: Option<String>,
    #[serde(default)]
    locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    locked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash_chain: Option<Vec<String>>,
    /// The note has something no server had accepted. Web and iOS write this too. Backups
    /// from TUIs before sealed sync don't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    needs_sync: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    only_binned: bool,
    /// The accepted token, by the web app's name for it. `sync_hash` is what the TUI has always
    /// written, and only sometimes the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_hash: Option<String>,
    /// It's unsent only because the server lacks the state with this token. Nobody has changed it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lacked_token: Option<String>,
    /// `deletedElsewhere`, by the name the web app has always written
    #[serde(default, rename = "deletionHeld", skip_serializing_if = "std::ops::Not::not")]
    deleted_elsewhere: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    extra: Value,
}

fn first_version() -> i32 {
    1
}

/// A note version as a backup holds it
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupVersion {
    /// `<noteId>:<version>`, which is what released clients look a version up by
    version_key: String,
    /// Its key in the vault, if that is another
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version_id: Option<String>,
    note_id: String,
    version: i32,
    created_at: String,
    synced_at: String,
    content: String,
    #[serde(default)]
    tags: Value,
    #[serde(default)]
    attachments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    syntax_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    word_wrap: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    show_preview: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(default = "sync_reason")]
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    extra: Value,
}

/// What a backup adds to a saved search's row, which is otherwise as today's sync sends it
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupSearchState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash_chain: Option<Vec<String>>,
    /// `sync_hash` here, by the web app's name for it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_hash: Option<String>,
    /// As in a note
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lacked_token: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    extra: Value,
}

fn sync_reason() -> String {
    "sync".to_string()
}

/// An attachment's data: the blob as the web app stores it, base64 encoded
#[derive(Debug, Serialize, Deserialize)]
struct BackupAttachment {
    id: String,
    blob: String,
}

/// An attachment reference, in a note or a version
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupAttachmentRef {
    id: String,
    filename: String,
    mime_type: String,
    size: i64,
    data: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    extra: Value,
}

/// Progress callback for backup operations
pub type ProgressCallback = Box<dyn Fn(usize, usize, &str)>;

/// Encrypt bytes as JWE compact serialization.
///
/// RFC 7516 authenticates the protected header: the additional data is the header's
/// base64url text. Web and iOS check it, so a token without it won't open there.
fn encrypt_as_jwe(plaintext: &[u8], key: &[u8; 32]) -> Result<String> {
    let crypto = CryptoService::new();

    let header = JweHeader {
        alg: "dir".to_string(),
        enc: "A256GCM".to_string(),
    };
    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_string(&header)?.as_bytes());

    let encrypted = crypto.encrypt_binary_with_aad(plaintext, header_b64.as_bytes(), key)?;

    // BASE64URL(header).BASE64URL(encrypted_key).BASE64URL(IV).BASE64URL(ciphertext).BASE64URL(tag)
    // For "dir" the encrypted key is empty. EncryptedData is standard base64 with the
    // GCM tag on the end of the ciphertext, where JWE wants them apart.
    let nonce_bytes = STANDARD.decode(&encrypted.nonce).context("Failed to decode nonce")?;
    let ciphertext_bytes = STANDARD.decode(&encrypted.ciphertext).context("Failed to decode ciphertext")?;
    let (ct, tag) = ciphertext_bytes.split_at(ciphertext_bytes.len().saturating_sub(16));

    Ok(format!(
        "{}..{}.{}.{}",
        header_b64,
        URL_SAFE_NO_PAD.encode(&nonce_bytes),
        URL_SAFE_NO_PAD.encode(ct),
        URL_SAFE_NO_PAD.encode(tag),
    ))
}

/// Decrypt a JWE compact serialization to its plaintext
fn decrypt_jwe(jwe: &str, key: &[u8; 32]) -> Result<Vec<u8>> {
    let crypto = CryptoService::new();

    // Parse JWE compact serialization
    let parts: Vec<&str> = jwe.split('.').collect();
    if parts.len() != 5 {
        return Err(anyhow!("Invalid JWE format: expected 5 parts, got {}", parts.len()));
    }

    // Decode header and verify algorithm
    let header_bytes = URL_SAFE_NO_PAD.decode(parts[0])
        .context("Failed to decode JWE header")?;
    let header: JweHeader = serde_json::from_slice(&header_bytes)
        .context("Failed to parse JWE header")?;

    if header.alg != "dir" || header.enc != "A256GCM" {
        return Err(anyhow!("Unsupported JWE algorithms: alg={}, enc={}", header.alg, header.enc));
    }

    // parts[1] is encrypted_key, should be empty for "dir"
    let nonce_bytes = URL_SAFE_NO_PAD.decode(parts[2]).context("Failed to decode IV")?;
    let ciphertext_bytes = URL_SAFE_NO_PAD.decode(parts[3]).context("Failed to decode ciphertext")?;
    let tag_bytes = URL_SAFE_NO_PAD.decode(parts[4]).context("Failed to decode tag")?;

    // Combine ciphertext and tag (GCM expects them together)
    let mut combined = ciphertext_bytes;
    combined.extend_from_slice(&tag_bytes);

    // Reconstruct EncryptedData with base64 STANDARD encoding (as expected by CryptoService)
    let encrypted = EncryptedData {
        nonce: STANDARD.encode(&nonce_bytes),
        ciphertext: STANDARD.encode(&combined),
        tag: String::new(), // Tag is included in ciphertext for GCM
    };

    // Older TUI backups left the header unauthenticated, and those must stay readable
    crypto.decrypt_binary_with_aad(&encrypted, parts[0].as_bytes(), key)
        .or_else(|_| crypto.decrypt_binary(&encrypted, key))
}

/// JSON array → compress → JWE, as a batch is stored
fn encrypt_batch(items: &[Value], key: &[u8; 32]) -> Result<String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    serde_json::to_writer(&mut encoder, items)?;
    encrypt_as_jwe(&encoder.finish()?, key)
}

/// JWE → inflate → JSON array
fn decrypt_batch(jwe: &str, key: &[u8; 32]) -> Result<Vec<Value>> {
    let compressed = decrypt_jwe(jwe, key)?;

    let mut json = Vec::new();
    ZlibDecoder::new(compressed.as_slice())
        .take(MAX_BATCH_BYTES + 1)
        .read_to_end(&mut json)
        .context("Failed to decompress batch")?;
    if json.len() as u64 > MAX_BATCH_BYTES {
        return Err(anyhow!("Batch is too large"));
    }

    serde_json::from_slice(&json).context("Failed to parse batch")
}

/// A field encrypted the way the web app stores it: EncryptedData as a string of JSON
fn encrypted_string(crypto: &CryptoService, text: &str, key: &[u8; 32]) -> Result<String> {
    Ok(serde_json::to_string(&crypto.encrypt_text(text, key)?)?)
}

/// Tags as the web app stores them: one blob holding the JSON array
fn tags_for_backup(crypto: &CryptoService, tags: &[String], key: &[u8; 32]) -> Result<Value> {
    if tags.is_empty() {
        return Ok(json!([]));
    }
    let blob = serde_json::to_string(&crypto.encrypt_json(&tags, key)?)?;
    Ok(json!([blob]))
}

/// Fields this version doesn't know, as one encrypted JSON object, or null if there are none
fn extra_for_backup(crypto: &CryptoService, extra: Option<&Extra>, key: &[u8; 32]) -> Result<Value> {
    match extra {
        Some(extra) if !extra.is_empty() => Ok(json!(serde_json::to_string(&crypto.encrypt_json(extra, key)?)?)),
        _ => Ok(Value::Null),
    }
}

/// The fields in `extra_for_backup`'s form. Whatever is there instead is no reason to lose
/// the item it came with.
fn read_extra(crypto: &CryptoService, extra: &Value, key: &[u8; 32]) -> Extra {
    if extra.is_null() {
        return Extra::default();
    }
    serde_json::from_str::<EncryptedData>(extra.as_str().unwrap_or_default())
        .map_err(anyhow::Error::from)
        .and_then(|encrypted| crypto.decrypt_json(&encrypted, key))
        .unwrap_or_else(|e| {
            warn!("[Backup] Skipping unknown fields that can't be read: {e}");
            Extra::default()
        })
}

/// Attachment references with encrypted filenames, as the web app stores them
fn attachments_for_backup(
    crypto: &CryptoService,
    attachments: &[Attachment],
    extra: &UnknownFields,
    key: &[u8; 32],
) -> Result<Value> {
    let refs = attachments.iter()
        .map(|attachment| Ok(BackupAttachmentRef {
            id: attachment.id.clone(),
            filename: encrypted_string(crypto, &attachment.filename, key)?,
            mime_type: attachment.mime_type.clone(),
            size: attachment.size,
            data: attachment.id.clone(),
            extra: extra_for_backup(crypto, extra.attachments.get(&attachment.id), key)?,
        }))
        .collect::<Result<Vec<_>>>()?;
    Ok(serde_json::to_value(refs)?)
}

/// A note as a backup is to have it that leaves out its conflict, if the other side's token is in its chain.
fn apart_from_other_side(note: &Note, conflict: &ConflictData) -> Option<Note> {
    let item = ChainItem {
        content_hash: note.content_hash.as_deref(), parent_hash: note.parent_hash.as_deref(), hash_chain: note.hash_chain.as_deref(),
        accepted_token: note.accepted_token.as_deref(),
    };
    place_without_conflict(&item, conflict).map(|revision| Note {
        content_hash: Some(revision.content_hash), parent_hash: revision.parent_hash, hash_chain: Some(revision.hash_chain), accepted_token: None, ..note.clone()
    })
}

/// `in_conflict` is for a conflict that isn't settled. A backup leaves the conflict out, so
/// all it can say of this side is that it's unsent.
fn note_for_backup(crypto: &CryptoService, note: &Note, in_conflict: bool, lacked_token: Option<&String>, key: &[u8; 32]) -> Result<Value> {
    Ok(serde_json::to_value(BackupNote {
        id: note.id.clone(),
        created_at: note.created_at.to_rfc3339(),
        modified_at: note.modified_at.to_rfc3339(),
        synced_at: note.synced_at.map(|dt| dt.to_rfc3339()),
        content: encrypted_string(crypto, &note.content, key)?,
        tags: tags_for_backup(crypto, &note.tags, key)?,
        attachments: attachments_for_backup(crypto, &note.attachments, &note.extra, key)?,
        pinned: note.pinned,
        deleted: note.deleted,
        deleted_at: note.deleted_at.map(|dt| dt.to_rfc3339()),
        sync_hash: note.sync_hash.clone(),
        version: note.version,
        word_wrap: Some(note.word_wrap),
        syntax_language: Some(note.syntax_name()),
        show_preview: false,
        archived: note.archived,
        archived_at: note.archived_at.map(|dt| dt.to_rfc3339()),
        locked: note.locked,
        locked_at: note.locked_at.map(|dt| dt.to_rfc3339()),
        color: note.color.clone(),
        content_hash: note.content_hash.clone(),
        parent_hash: note.parent_hash.clone(),
        hash_chain: note.hash_chain.clone(),
        needs_sync: Some(note.needs_sync || in_conflict),
        only_binned: note.only_binned,
        server_hash: note.accepted_token.clone(),
        lacked_token: lacked_token.filter(|_| !in_conflict).cloned(),
        deleted_elsewhere: note.deleted_elsewhere,
        extra: extra_for_backup(crypto, Some(&note.extra.fields), key)?,
    })?)
}

fn version_for_backup(crypto: &CryptoService, version: &NoteVersion, number: i32, key: &[u8; 32]) -> Result<Value> {
    let version_key = format!("{}:{}", version.note_id, number);
    Ok(serde_json::to_value(BackupVersion {
        version_id: (version.version_key != version_key).then(|| version.version_key.clone()),
        version_key,
        note_id: version.note_id.clone(),
        version: number,
        created_at: version.created_at.to_rfc3339(),
        synced_at: version.synced_at.to_rfc3339(),
        content: encrypted_string(crypto, &version.content, key)?,
        tags: tags_for_backup(crypto, &version.tags, key)?,
        attachments: attachments_for_backup(crypto, &version.attachments, &version.extra, key)?,
        syntax_language: version.syntax_language.as_ref().map(|s| s.to_string()),
        word_wrap: version.word_wrap,
        show_preview: version.show_preview,
        color: version.color.clone(),
        reason: version.reason.to_string(),
        content_hash: version.content_hash.clone(),
        parent_hash: version.parent_hash.clone(),
        extra: extra_for_backup(crypto, Some(&version.extra.fields), key)?,
    })?)
}

/// The number each of a note's versions gets in a backup, where no two may share one: web up
/// to 1.6.2 would give up the whole restore, and the TUI would leave one out. Here two can.
///
/// `versions` is newest first. The oldest of those with one number keeps it, and the others
/// get the next free one, so they stay newer. The note's own number isn't free: released
/// clients take a version with it for a copy of the note as it is.
fn numbers_for_backup(versions: &[NoteVersion], current: i32) -> Vec<i32> {
    let mut taken: HashSet<i32> = versions.iter().map(|version| version.version).chain([current]).collect();
    let mut kept = HashSet::new();
    let mut numbers: Vec<i32> = versions.iter().rev()
        .map(|version| {
            let mut number = version.version;
            if !kept.insert(number) {
                while !taken.insert(number) {
                    number = number.wrapping_add(1);
                }
            }
            number
        })
        .collect();
    numbers.reverse();
    numbers
}

/// The ids to restore versions under, for those whose `versionKey` isn't their own. An id that
/// is malformed, another note's or not the only one of its kind is ignored.
fn own_version_ids(items: &[Value]) -> Vec<Option<String>> {
    fn text<'a>(item: &'a Value, field: &str) -> &'a str {
        item.get(field).and_then(Value::as_str).unwrap_or_default()
    }
    // What a sealed body can have for a version of that note, within the protocol's limits
    let is_id = |item: &Value, id: &str| {
        let is_of_note = || id.strip_prefix(text(item, "noteId")).is_some_and(|rest| rest.starts_with(':'));
        id.len() <= MAX_ID_BYTES && !id.chars().any(char::is_control)
            && (crate::models::validation::is_uuid(id) || is_of_note())
    };

    let mut holders: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        holders.entry(text(item, "versionId")).or_default().push(index);
    }
    let mut ids: Vec<Option<String>> = vec![None; items.len()];
    for (id, indices) in &holders {
        if let [index] = indices[..] {
            ids[index] = is_id(&items[index], id).then(|| id.to_string());
        }
    }

    // One that goes by its versionKey after all has that name to itself
    let mut by_key: Vec<usize> = (0..items.len()).filter(|index| ids[*index].is_none()).collect();
    while let Some(index) = by_key.pop() {
        for &other in holders.get(text(&items[index], "versionKey")).into_iter().flatten() {
            if ids[other].take().is_some() {
                by_key.push(other);
            }
        }
    }
    ids
}

fn saved_search_for_backup(
    crypto: &CryptoService,
    search: &SyncSavedSearch,
    state: SearchSyncState,
    lacked_token: Option<&String>,
    key: &[u8; 32],
) -> Result<Value> {
    let mut item = serde_json::to_value(search)?;
    let state = serde_json::to_value(BackupSearchState {
        content_hash: state.content_hash,
        parent_hash: state.parent_hash,
        hash_chain: state.hash_chain,
        server_hash: state.sync_hash,
        lacked_token: lacked_token.cloned(),
        extra: extra_for_backup(crypto, Some(&state.extra.fields), key)?,
    })?;
    if let (Some(item), Value::Object(state)) = (item.as_object_mut(), state) {
        item.extend(state);
    }
    Ok(item)
}

/// Settings under the names the web app reads. `theme` means something else there,
/// so this client's scheme goes alongside it. Nothing sync-related belongs in here:
/// a restored vault has to register as a device of its own.
fn settings_for_backup(settings: &UserSettings) -> Value {
    let scheme = settings.theme.scheme_name();
    let mut item = json!({
        // "auto" is this client's alone, and a backup goes to all of them
        "language": if settings.language == crate::models::AUTO_LANGUAGE { "en-GB" } else { settings.language.as_str() },
        "theme": if scheme.contains("light") { "light" } else { "dark" },
        "tuiTheme": scheme,
        "sortOrder": settings.sort_order,
        "autoLockTimeout": settings.auto_lock_timeout,
    });
    if let Some(palette) = &settings.color_palette {
        item["colorPalette"] = json!(palette);
    }
    if let Some(tag_colors) = &settings.tag_colors {
        item["tagColors"] = json!(tag_colors);
    }
    item
}

/// Group items into batches of `batch_type`
fn add_batches(
    batches: &mut Vec<BackupBatch>,
    batch_type: &str,
    items: &[Value],
    size: usize,
    key: &[u8; 32],
) -> Result<()> {
    for (index, chunk) in items.chunks(size).enumerate() {
        batches.push(BackupBatch {
            batch_type: batch_type.to_string(),
            index,
            count: chunk.len(),
            data: encrypt_batch(chunk, key)?,
        });
    }
    Ok(())
}

/// Create an encrypted backup of all data.
///
/// Anything the vault holds but can't read is counted in `skipped`, so the caller
/// can say the backup is incomplete.
pub fn create_backup(
    db: &Database,
    key: &[u8; 32],
    on_progress: Option<ProgressCallback>,
) -> Result<BackupData> {
    let note_repo = NoteRepository::new(db.connection());
    let version_repo = NoteVersionRepository::new(db.connection());
    let attachment_repo = AttachmentRepository::new(db.connection());
    let encryption_repo = EncryptionRepository::new(db.connection());
    let settings_repo = SettingsRepository::new(db.connection());
    let crypto = CryptoService::new();

    let report = |current: usize, total: usize, item: &str| {
        if let Some(callback) = &on_progress {
            callback(current, total, item);
        }
    };

    // Get encryption metadata
    let encryption_meta = encryption_repo.get()?
        .ok_or_else(|| anyhow!("No encryption metadata found"))?;

    let listed = note_repo.list_everything(key)?; // Include deleted notes
    let mut skipped = listed.unreadable;
    let notes = listed.notes;
    let conflicts = SyncRepository::new(db.connection()).open_conflicts()?;

    let sealed = SealedSyncRepository::new(db.connection());
    let lacked = sealed.lacked_tokens(ItemKind::Note)?;

    let mut note_items = Vec::with_capacity(notes.len());
    let mut version_items = Vec::new();
    for (i, note) in notes.iter().enumerate() {
        let conflict = conflicts.get(&note.id);
        let apart = conflict.and_then(Option::as_ref).and_then(|conflict| apart_from_other_side(note, conflict));
        note_items.push(note_for_backup(&crypto, apart.as_ref().unwrap_or(note), conflict.is_some(), lacked.get(&note.id), key)?);
        let mut versions = version_repo.get_versions_for_note(&note.id, key)?;
        versions.retain(|version| !version.is_device_only());
        for (version, number) in versions.iter().zip(numbers_for_backup(&versions, note.version)) {
            version_items.push(version_for_backup(&crypto, version, number, key)?);
        }
        report(i + 1, notes.len(), "notes");
    }

    let attachment_ids = attachment_repo.list_ids()?;
    let mut attachment_items = Vec::with_capacity(attachment_ids.len());
    for (i, id) in attachment_ids.iter().enumerate() {
        match attachment_repo.get(id, key) {
            Ok(Some((_filename, _mime_type, _size, data))) => {
                let blob = serde_json::to_vec(&crypto.encrypt_binary(&data, key)?)?;
                attachment_items.push(serde_json::to_value(BackupAttachment {
                    id: id.clone(),
                    blob: STANDARD.encode(blob),
                })?);
            }
            Ok(None) => {}
            Err(e) => {
                warn!("[Backup] Attachment {id} can't be read: {e}");
                skipped += 1;
            }
        }
        report(i + 1, attachment_ids.len(), "attachments");
    }

    let mut batches = Vec::new();
    add_batches(&mut batches, "notes", &note_items, NOTE_BATCH_SIZE, key)?;
    add_batches(&mut batches, "attachments", &attachment_items, ATTACHMENT_BATCH_SIZE, key)?;
    add_batches(&mut batches, "versions", &version_items, VERSION_BATCH_SIZE, key)?;

    let saved_search_repo = SavedSearchRepository::new(db.connection());
    let lacked = sealed.lacked_tokens(ItemKind::Search)?;
    let saved_search_items = saved_search_repo.list_stored()?
        .iter()
        .map(|search| {
            let state = saved_search_repo.sync_state(&search.id, key)?.unwrap_or_default();
            saved_search_for_backup(&crypto, search, state, lacked.get(&search.id), key)
        })
        .collect::<Result<Vec<_>>>()?;
    add_batches(&mut batches, "saved_searches", &saved_search_items, SAVED_SEARCH_BATCH_SIZE, key)?;

    let settings = settings_for_backup(&settings_repo.get()?);
    add_batches(&mut batches, "settings", &[settings], 1, key)?;
    report(1, 1, "settings");

    // Build backup data
    Ok(BackupData {
        version: BACKUP_VERSION.to_string(),
        backup_type: BACKUP_TYPE.to_string(),
        created_at: Utc::now().to_rfc3339(),
        encryption: if encryption_meta.envelope_version.is_some() {
            BackupEncryption {
                envelope_version: encryption_meta.envelope_version,
                device_salt: encryption_meta.device_salt.clone(),
                local_wrapped_master: encryption_meta.local_wrapped_master.clone(),
                wrapping_kdf_version: encryption_meta.wrapping_kdf_version,
                salt: None,
                iterations: None,
                algorithm: encryption_meta.algorithm.clone(),
            }
        } else {
            BackupEncryption {
                envelope_version: None,
                device_salt: None,
                local_wrapped_master: None,
                wrapping_kdf_version: None,
                salt: encryption_meta.salt.as_deref().map(|salt| STANDARD.encode(salt)),
                iterations: Some(encryption_meta.iterations.unwrap_or(600_000) as i64),
                algorithm: "PBKDF2".to_string(),
            }
        },
        data: Vec::new(),
        batches,
        summary: Some(BackupSummary {
            notes: note_items.len(),
            attachments: attachment_items.len(),
            versions: version_items.len(),
            saved_searches: saved_search_items.len(),
        }),
        skipped,
    })
}

/// Write backup to file, readable by this user alone.
///
/// A backup holds every encrypted note and what's needed to try passwords against them,
/// so it's as private as the database. It only appears under its name once it's complete,
/// and a file already there stays unless `overwrite` says otherwise.
pub fn write_backup<P: AsRef<Path>>(backup: &BackupData, path: P, overwrite: bool) -> Result<()> {
    crate::export::write_private_with(path.as_ref(), overwrite, |file| {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, backup)?;
        writer.flush()?;
        Ok(())
    })
}

/// Validate a backup file
pub fn validate_backup<P: AsRef<Path>>(path: P) -> Result<BackupData> {
    let file = File::open(path.as_ref())
        .context("Failed to open backup file")?;
    let reader = BufReader::new(file);

    let backup: BackupData = serde_json::from_reader(reader)
        .context("Failed to parse backup file")?;

    // Validate structure
    if backup.backup_type != BACKUP_TYPE {
        return Err(anyhow!("Invalid backup type: {}", backup.backup_type));
    }

    // Check version compatibility
    let version_parts: Vec<&str> = backup.version.split('.').collect();
    if version_parts.len() < 2 {
        return Err(anyhow!("Invalid version format: {}", backup.version));
    }
    let major: i32 = version_parts[0].parse().unwrap_or(0);
    let minor: i32 = version_parts[1].parse().unwrap_or(0);

    if major > 3 || (major == 3 && minor > 0) {
        return Err(anyhow!("Backup version {} is not supported. Please update Jottery.", backup.version));
    }

    // Validate JWE format (5 parts separated by dots)
    let tokens = backup.data.iter().chain(backup.batches.iter().map(|batch| &batch.data));
    for (i, jwe) in tokens.enumerate() {
        let parts = jwe.split('.').count();
        if parts != 5 {
            return Err(anyhow!("Invalid JWE token at index {}: expected 5 parts, got {}", i, parts));
        }
    }

    Ok(backup)
}

/// Verify password against a backup by trying to decrypt first record
pub fn verify_backup_password(backup: &BackupData, password: &str) -> Result<[u8; 32]> {
    let crypto = CryptoService::new();
    let encryption = &backup.encryption;

    let key = if encryption.envelope_version.is_some() {
        let device_salt = encryption.device_salt.as_deref()
            .ok_or_else(|| anyhow!("Backup is missing its device salt"))?;
        let device_salt = STANDARD.decode(device_salt)
            .context("Failed to decode device salt from backup")?;
        let wrapped = encryption.local_wrapped_master.as_deref()
            .ok_or_else(|| anyhow!("Backup is missing its wrapped key"))?;
        let wrapped: EncryptedData = serde_json::from_str(wrapped)
            .context("Failed to read wrapped key from backup")?;

        let device_key = crypto.derive_key(password, &device_salt, crate::crypto::DEFAULT_ITERATIONS)?;
        crypto.unwrap_master_key(&device_key, &wrapped)
            .context("Incorrect password")?
    } else {
        let salt = encryption.salt.as_deref()
            .ok_or_else(|| anyhow!("Backup is missing its salt"))?;
        let salt = STANDARD.decode(salt)
            .context("Failed to decode salt from backup")?;
        let iterations = encryption.iterations
            .ok_or_else(|| anyhow!("Backup is missing its iteration count"))?;
        crypto.derive_key(password, &salt, iterations as u32)?
    };

    verify_backup_key(backup, &key).context("Incorrect password")?;
    Ok(key)
}

/// Check a key against a backup by decrypting its first record.
pub fn verify_backup_key(backup: &BackupData, key: &[u8; 32]) -> Result<()> {
    if let Some(first) = backup.data.first().or(backup.batches.first().map(|batch| &batch.data)) {
        decrypt_jwe(first, key)?;
    }
    Ok(())
}

/// The keys a restore works with.
#[derive(Debug)]
pub struct RestoreKeys {
    /// What the backup's contents are encrypted with
    pub backup_key: [u8; 32],
    /// What they end up encrypted with
    pub vault_key: [u8; 32],
    /// The password for a vault this restore creates. Absent when there's one already.
    new_vault_password: Option<String>,
}

#[cfg(test)]
impl RestoreKeys {
    /// For a vault and a backup that was made of it
    pub fn within(key: [u8; 32]) -> Self {
        Self { backup_key: key, vault_key: key, new_vault_password: None }
    }
}

/// Work out where a backup's contents come from and where they're going.
///
/// A vault that already exists keeps its key, its metadata and its password, and the
/// backup moves into it, so its notes stay readable. With no vault, the backup's key
/// is wrapped with `local_password`, which unlocks the database from then on.
pub fn restore_keys(
    db: &Database,
    backup: &BackupData,
    password: &str,
    local_password: &str,
) -> Result<RestoreKeys> {
    let has_vault = EncryptionRepository::new(db.connection()).get()?.is_some();

    if !has_vault {
        if !backup.encryption.names_its_key() {
            anyhow::bail!("{}", rust_i18n::t!("backup.key_not_in_backup"));
        }
        if local_password != password {
            vault::check_new_password(local_password)?;
        }
        let backup_key = verify_backup_password(backup, password)?;
        return Ok(RestoreKeys {
            backup_key,
            vault_key: backup_key,
            new_vault_password: Some(local_password.to_string()),
        });
    }

    let vault_key = vault::unlock(db.connection(), &CryptoService::new(), local_password)?;

    // An older backup names no key, so only the vault it came from can open it
    let backup_key = if backup.encryption.names_its_key() {
        verify_backup_password(backup, password)?
    } else {
        verify_backup_key(backup, &vault_key)
            .map_err(|_| anyhow!("{}", rust_i18n::t!("backup.key_not_in_backup")))?;
        vault_key
    };

    Ok(RestoreKeys { backup_key, vault_key, new_vault_password: None })
}

/// What a restore did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestoreSummary {
    pub notes: usize,
    pub versions: usize,
    pub attachments: usize,
    pub saved_searches: usize,
    /// Records that were in the backup but couldn't be restored
    pub failed: usize,
}

/// A backup's contents, decrypted and sorted by type.
#[derive(Default)]
struct BackupContents {
    notes: Vec<Value>,
    versions: Vec<Value>,
    attachments: Vec<Value>,
    saved_searches: Vec<Value>,
    settings: Option<Value>,
    failed: usize,
}

impl BackupContents {
    /// Sort one item in. Sync metadata has nowhere to go here: a restored device
    /// registers for itself.
    fn add(&mut self, item_type: &str, item: Value) {
        match item_type {
            "note" | "notes" => self.notes.push(item),
            "version" | "versions" => self.versions.push(item),
            "attachment" | "attachments" => self.attachments.push(item),
            "saved_search" | "saved_searches" => self.saved_searches.push(item),
            "settings" => self.settings = Some(item),
            _ => {}
        }
    }
}

/// Decrypt every record, whichever version of the format the backup uses.
fn read_contents(backup: &BackupData, key: &[u8; 32]) -> BackupContents {
    #[derive(Deserialize)]
    struct Record {
        #[serde(rename = "type")]
        record_type: String,
        data: Value,
    }

    let mut contents = BackupContents::default();

    for (i, jwe) in backup.data.iter().enumerate() {
        let record = decrypt_jwe(jwe, key)
            .and_then(|plaintext| Ok(serde_json::from_slice::<Record>(&plaintext)?));
        match record {
            Ok(record) => contents.add(&record.record_type, record.data),
            Err(e) => {
                warn!("[Backup] Skipping unreadable record at index {i}: {e}");
                contents.failed += 1;
            }
        }
    }

    for batch in &backup.batches {
        match decrypt_batch(&batch.data, key) {
            Ok(items) => {
                for item in items {
                    contents.add(&batch.batch_type, item);
                }
            }
            Err(e) => {
                warn!("[Backup] Skipping unreadable {} batch {}: {e}", batch.batch_type, batch.index);
                contents.failed += batch.count.max(1);
            }
        }
    }

    contents
}

/// Read tags in any form a client has written them, returning them with how many
/// couldn't be decrypted.
///
/// The web app stores one blob holding a JSON array, iOS writes that blob as a bare
/// string, and older TUI backups have one entry per tag holding its plain text.
fn read_tags(crypto: &CryptoService, tags: &Value, key: &[u8; 32]) -> (Vec<String>, usize) {
    let entries: Vec<&str> = match tags {
        Value::String(blob) => vec![blob.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };

    let mut read = Vec::new();
    let mut failed = 0;
    for entry in entries {
        let decrypted = serde_json::from_str::<EncryptedData>(entry)
            .map_err(anyhow::Error::from)
            .and_then(|encrypted| crypto.decrypt_text(&encrypted, key));

        match decrypted {
            Ok(text) => match serde_json::from_str::<Vec<String>>(&text) {
                Ok(tags) => read.extend(tags),
                Err(_) => read.push(serde_json::from_str(&text).unwrap_or(text)),
            },
            Err(e) => {
                warn!("[Backup] Skipping undecryptable tag: {e}");
                failed += 1;
            }
        }
    }

    (read, failed)
}

/// Read attachment references, returning them with plain filenames and how many
/// couldn't be read. Fields this version doesn't know go in `extra`.
fn read_attachment_refs(
    crypto: &CryptoService,
    attachments: &Value,
    extra: &mut UnknownFields,
    key: &[u8; 32],
) -> (Vec<Attachment>, usize) {
    let refs: Vec<BackupAttachmentRef> = match attachments {
        Value::String(json) => serde_json::from_str(json).unwrap_or_default(),
        Value::Array(_) => serde_json::from_value(attachments.clone()).unwrap_or_default(),
        _ => Vec::new(),
    };

    let mut read = Vec::with_capacity(refs.len());
    let mut failed = 0;
    for attachment in refs {
        let unknown = read_extra(crypto, &attachment.extra, key);
        if !unknown.is_empty() {
            extra.attachments.insert(attachment.id.clone(), unknown);
        }
        match filename_from_sync(crypto, &attachment.filename, key) {
            Ok(filename) => read.push(Attachment {
                id: attachment.id,
                filename,
                mime_type: attachment.mime_type,
                size: attachment.size,
                data: attachment.data,
                thumbnail_data: None,
            }),
            Err(e) => {
                warn!("[Backup] Skipping attachment {} with an unreadable name: {e}", attachment.id);
                failed += 1;
            }
        }
    }

    (read, failed)
}

fn read_content(crypto: &CryptoService, content: &str, key: &[u8; 32]) -> Result<String> {
    let encrypted: EncryptedData = serde_json::from_str(content)?;
    crypto.decrypt_text(&encrypted, key)
}

fn optional_time(text: Option<String>) -> Option<DateTime<Utc>> {
    text.and_then(|t| t.parse().ok())
}

/// Turn a note from a backup into a Note, returning how many of its parts were lost.
/// A saved search from a backup, in this vault's key. A backup from an older web client
/// can hold plaintext, so text that isn't ciphertext is taken as that, and ciphertext that
/// won't open is an error. A deleted row is never shown, so it stays as it is.
fn read_saved_search(crypto: &CryptoService, item: Value, keys: &RestoreKeys) -> Result<SyncSavedSearch> {
    let mut search: SyncSavedSearch = serde_json::from_value(item)?;
    if !crate::models::validation::is_uuid(&search.id) {
        anyhow::bail!("Saved search has no usable id");
    }

    let moved = |stored: &str| -> Result<String> {
        let plain = match serde_json::from_str::<EncryptedData>(stored) {
            Ok(encrypted) => crypto.decrypt_text(&encrypted, &keys.backup_key)?,
            Err(_) => stored.to_string(),
        };
        Ok(serde_json::to_string(&crypto.encrypt_text(&plain, &keys.vault_key)?)?)
    };

    match (moved(&search.name), moved(&search.query)) {
        (Ok(name), Ok(query)) => {
            search.name = name;
            search.query = query;
        }
        _ if search.deleted => {}
        (Err(e), _) | (_, Err(e)) => return Err(e),
    }

    Ok(search)
}

/// What a backup says of a saved search's sync, and as unsent whether it had been changed. One that's
/// restored is unsent in any case, unless this device has joined a sealed account
/// (`SavedSearchRepository::restore_joined`).
fn read_search_state(crypto: &CryptoService, item: &Value, key: &[u8; 32]) -> SearchSyncState {
    let state = BackupSearchState::deserialize(item).unwrap_or_default();
    let is_only_missing = is_only_missing(state.lacked_token.as_ref(), state.content_hash.as_ref());
    SearchSyncState {
        content_hash: state.content_hash,
        parent_hash: state.parent_hash,
        hash_chain: state.hash_chain,
        sync_hash: state.server_hash,
        needs_sync: !is_only_missing,
        extra: UnknownFields { fields: read_extra(crypto, &state.extra, key), ..Default::default() },
    }
}

/// Mark a restored note in the bin so that the first sync sends it. That leaves out what
/// `remote_deleted_at` says came to the bin from elsewhere, and a restored note has that for
/// its 30 days. With the server's hash equal to its own, being in the bin is all that counts
/// as unsent, so a deletion made elsewhere still applies.
fn send_from_the_bin(crypto: &CryptoService, note: &mut Note, key: &[u8; 32]) {
    if note.content_hash.is_none() {
        let hash = crypto.compute_content_hash(note, key);
        note.hash_chain = Some(update_hash_chain(&hash, None));
        note.content_hash = Some(hash);
    }
    note.sync_hash = note.content_hash.clone();
    note.needs_sync = true;
    note.only_binned = true;
}

/// The last hash or token a server had accepted, as far as a backup tells. It isn't certain:
/// the web app can record a hash as `serverHash` that the server refused.
///
/// For a note that isn't unsent it can also be out of date, because the web app leaves it as
/// it was when the server accepts an edit. The note's own hash alone won't do either, as the
/// web app also stops calling a note unsent when the server refused it. So there it only
/// counts if the two are equal.
///
/// Released TUIs write only `syncHash`, which stays behind when a note moves on after it was
/// in the bin, so the same goes for that. Those since say whether the note is unsent.
fn accepted_token(note: &BackupNote) -> Option<String> {
    if note.needs_sync == Some(true) {
        return note.server_hash.clone();
    }
    let hash = match note.needs_sync {
        None => note.server_hash.as_ref().or(note.sync_hash.as_ref()),
        Some(_) => note.server_hash.as_ref(),
    };
    hash.filter(|hash| note.content_hash.as_ref() == Some(hash)).cloned()
}

/// Whether an item was unsent only because the server lacked it: until somebody changes it, it has
/// the token that it was marked under.
fn is_only_missing(lacked_token: Option<&String>, token: Option<&String>) -> bool {
    lacked_token.is_some() && lacked_token == token
}

fn read_note(crypto: &CryptoService, item: Value, key: &[u8; 32]) -> Result<(Note, usize)> {
    let mut note: BackupNote = serde_json::from_value(item)?;
    // What nobody had changed is restored like any note that was sent. If the server still lacks it,
    // the pull that follows finds that out again
    if is_only_missing(note.lacked_token.as_ref(), note.content_hash.as_ref()) {
        note.needs_sync = Some(false);
        note.server_hash = None;
    }

    let content = read_content(crypto, &note.content, key)?;
    let (tags, lost_tags) = read_tags(crypto, &note.tags, key);
    let mut extra = UnknownFields { fields: read_extra(crypto, &note.extra, key), ..Default::default() };
    let (attachments, lost_attachments) = read_attachment_refs(crypto, &note.attachments, &mut extra, key);

    let (syntax_language, syntax_unknown) = note.syntax_language.as_deref()
        .map(SyntaxLanguage::from_name)
        .unwrap_or_default();

    let accepted_token = accepted_token(&note);
    let synced_at = optional_time(note.synced_at);

    Ok((Note {
        created_at: note.created_at.parse()?,
        modified_at: note.modified_at.parse()?,
        synced_at,
        deleted_at: optional_time(note.deleted_at),
        archived_at: optional_time(note.archived_at),
        locked_at: optional_time(note.locked_at),
        id: note.id,
        content,
        tags,
        attachments,
        pinned: note.pinned,
        deleted: note.deleted,
        sync_hash: note.sync_hash,
        version: note.version,
        word_wrap: note.word_wrap.unwrap_or(true),
        syntax_language,
        syntax_unknown,
        archived: note.archived,
        locked: note.locked,
        color: note.color,
        content_hash: note.content_hash,
        parent_hash: note.parent_hash,
        hash_chain: note.hash_chain,
        show_preview: None,
        // An edit the backup says is unsent stays so, or a deletion made on another device
        // could take it. The rest is settled when the restore finishes, by comparing with the
        // last sync. That goes for a note no server had too: it can have been sent since, and
        // edited or deleted for good elsewhere
        needs_sync: note.needs_sync.unwrap_or(false) && synced_at.is_some(),
        // A backup from an older build can have lost a note's list
        attachments_complete: false,
        only_binned: note.only_binned,
        deleted_elsewhere: note.deleted_elsewhere,
        accepted_token,
        extra,
    }, lost_tags + lost_attachments))
}

/// Turn a version from a backup into a NoteVersion, returning how many of its parts
/// were lost.
fn read_version(crypto: &CryptoService, item: Value, key: &[u8; 32]) -> Result<(NoteVersion, usize)> {
    let version: BackupVersion = serde_json::from_value(item)?;

    let content = read_content(crypto, &version.content, key)?;
    let (tags, lost_tags) = read_tags(crypto, &version.tags, key);
    let mut extra = UnknownFields { fields: read_extra(crypto, &version.extra, key), ..Default::default() };
    let (attachments, lost_attachments) = read_attachment_refs(crypto, &version.attachments, &mut extra, key);

    Ok((NoteVersion {
        created_at: version.created_at.parse()?,
        synced_at: version.synced_at.parse()?,
        version_key: version.version_key,
        note_id: version.note_id,
        version: version.version,
        content,
        tags,
        attachments,
        syntax_language: version.syntax_language.and_then(|s| s.parse().ok()),
        word_wrap: version.word_wrap,
        show_preview: version.show_preview,
        color: version.color,
        reason: version.reason.parse().unwrap_or(VersionReason::Sync),
        content_hash: version.content_hash,
        parent_hash: version.parent_hash,
        extra,
    }, lost_tags + lost_attachments))
}

/// Apply settings from a backup, in either client's spelling. Only what describes
/// how the app looks and behaves: sync belongs to this device.
fn restore_settings(settings_repo: &SettingsRepository<'_>, item: &Value) -> Result<()> {
    let field = |camel: &str, snake: &str| item.get(camel).or_else(|| item.get(snake)).cloned();
    let mut settings = settings_repo.get()?;

    if let Some(language) = item.get("language").and_then(Value::as_str) {
        settings.language = language.to_string();
    }
    if let Some(sort_order) = field("sortOrder", "sort_order").and_then(|v| serde_json::from_value(v).ok()) {
        settings.sort_order = sort_order;
    }
    if let Some(timeout) = field("autoLockTimeout", "auto_lock_timeout").and_then(|v| v.as_i64()) {
        settings.auto_lock_timeout = timeout as i32;
    }
    // The web app's light, dark and auto aren't colour schemes
    let theme = item.get("tuiTheme").or_else(|| {
        item.get("theme").filter(|theme| !matches!(theme.as_str(), Some("light" | "dark" | "auto")))
    });
    if let Some(theme) = theme.and_then(|v| serde_json::from_value(v.clone()).ok()) {
        settings.theme = theme;
    }
    if let Some(palette) = field("colorPalette", "color_palette").and_then(|v| serde_json::from_value(v).ok()) {
        settings.color_palette = Some(palette);
    }
    if let Some(tag_colors) = field("tagColors", "tag_colors").and_then(|v| serde_json::from_value(v).ok()) {
        settings.tag_colors = Some(tag_colors);
    }

    settings_repo.update(&settings)
}

/// Restore data from a backup.
///
/// What can be read is restored, and what can't is counted in the summary for the
/// caller to report. A damaged backup still gives back what it can, in one
/// transaction, so a failure part-way through changes nothing.
pub fn restore_backup(
    db: &Database,
    backup: &BackupData,
    keys: &RestoreKeys,
    on_progress: Option<ProgressCallback>,
) -> Result<RestoreSummary> {
    let crypto = CryptoService::new();
    let transaction = db.connection().unchecked_transaction()?;

    let note_repo = NoteRepository::new(&transaction);
    let version_repo = NoteVersionRepository::new(&transaction);
    let attachment_repo = AttachmentRepository::new(&transaction);
    let settings_repo = SettingsRepository::new(&transaction);

    if let Some(password) = &keys.new_vault_password {
        vault::store_local_envelope(&transaction, &crypto, password, &keys.vault_key)?;
    }

    let never_synced = SyncRepository::new(&transaction).get_metadata()?
        .is_none_or(|metadata| metadata.last_sync_at.is_none());
    let contents = read_contents(backup, &keys.backup_key);
    let mut summary = RestoreSummary { failed: contents.failed, ..Default::default() };
    let is_joined = note_repo.is_joined()?;
    let mut restored_versions = Vec::new();
    let total = contents.notes.len() + contents.versions.len() + contents.attachments.len();
    let mut done = 0;
    let report = |done: usize, item: &str| {
        if let Some(callback) = &on_progress {
            callback(done, total, item);
        }
    };

    // Attachment records hold only data. Their names and types are on the references.
    let mut references: HashMap<String, Attachment> = HashMap::new();
    // Notes that stay deleted. Their versions have no note to belong to
    let mut passed_over = HashSet::new();

    for item in contents.notes {
        done += 1;
        report(done, "notes");

        match read_note(&crypto, item, &keys.backup_key) {
            Ok((mut note, lost)) => {
                summary.failed += lost;
                if !is_joined && never_synced && note.deleted && !note.needs_sync {
                    send_from_the_bin(&crypto, &mut note, &keys.vault_key);
                }
                references.extend(note.attachments.iter().map(|a| (a.id.clone(), a.clone())));

                let stored = if is_joined {
                    note_repo.restore_joined(&note, Utc::now(), &keys.vault_key)
                } else {
                    note_repo.get_if_readable(&note.id, &keys.vault_key)
                        .and_then(|here| match here {
                            Some(here) => version_repo.keep_replaced_by_backup(&here, &note, Utc::now(), &keys.vault_key),
                            None => Ok(()),
                        })
                        .and_then(|()| {
                            note_repo.create_as_given(&note, &keys.vault_key)
                                .or_else(|_| note_repo.store_as_given(&note, &keys.vault_key))
                        })
                        // A backup can be old, and a note in its bin shouldn't vanish at the next
                        // unlock, with a tombstone behind it, because of a date from back then
                        .and_then(|()| match note.deleted {
                            true => note_repo.mark_arrived_in_bin(&note.id),
                            false => Ok(()),
                        })
                        .map(|()| true)
                };
                match stored {
                    Ok(true) => summary.notes += 1,
                    Ok(false) => {
                        passed_over.insert(note.id);
                    }
                    Err(e) => {
                        warn!("[Backup] Could not store note {}: {e}", note.id);
                        summary.failed += 1;
                    }
                }
            }
            Err(e) => {
                warn!("[Backup] Skipping unreadable note: {e}");
                summary.failed += 1;
            }
        }
    }

    let own_ids = own_version_ids(&contents.versions);
    // Of the last note whose history was looked at, as its versions tend to come together
    let mut history: (String, Vec<NoteVersion>) = Default::default();
    for (item, own_id) in contents.versions.into_iter().zip(own_ids) {
        done += 1;
        report(done, "versions");

        match read_version(&crypto, item, &keys.backup_key) {
            Ok((version, _)) if passed_over.contains(&version.note_id) => {}
            Ok((mut version, lost)) => {
                if let Some(id) = own_id {
                    version.version_key = id;
                }
                summary.failed += lost;
                references.extend(version.attachments.iter().map(|a| (a.id.clone(), a.clone())));

                // Another state can have its id, as two histories can go on from one number. Before
                // joining, an id of what a device kept to itself is for this one's own versions, and
                // the next restore may drop those
                let is_only_for_here = !is_joined && version.is_device_only();
                if is_only_for_here || version_repo.get_version_by_key(&version.version_key)?.is_some() {
                    if history.0 != version.note_id {
                        history = (version.note_id.clone(), version_repo.get_versions_for_note(&version.note_id, &keys.vault_key)?);
                    }
                    // One that `keep_replaced_by_backup` made goes for the backup's
                    let counts = |held: &&NoteVersion| is_joined || !held.is_device_only();
                    if history.1.iter().filter(counts).any(|held| held.says_the_same(&version)) {
                        continue;
                    }
                    version.rename();
                    history.1.push(version.clone());
                }
                let stored = version_repo.insert_version_from_sync(&version, &keys.vault_key).and_then(|()| match is_joined {
                    true => Ok(()),
                    false => version_repo.drop_replaced_like(&version, &keys.vault_key),
                });
                match stored {
                    Ok(()) => {
                        summary.versions += 1;
                        restored_versions.push(version.version_key);
                    }
                    Err(e) => {
                        warn!("[Backup] Could not store version {}: {e}", version.version_key);
                        summary.failed += 1;
                    }
                }
            }
            Err(e) => {
                warn!("[Backup] Skipping unreadable version: {e}");
                summary.failed += 1;
            }
        }
    }

    for item in contents.attachments {
        done += 1;
        report(done, "attachments");

        let restored = (|| -> Result<bool> {
            let attachment: BackupAttachment = serde_json::from_value(item)?;

            // Nothing refers to it, so there's no name or type to store it under
            let Some(reference) = references.get(&attachment.id) else {
                return Ok(false);
            };
            // Of a note or version that stayed as it is here. An account's other devices don't keep
            // such a file either
            if is_joined && !note_repo.attachment_in_use(&attachment.id)? {
                return Ok(false);
            }

            let encrypted: EncryptedData = serde_json::from_slice(&STANDARD.decode(&attachment.blob)?)?;
            let data = crypto.decrypt_binary(&encrypted, &keys.backup_key)?;
            attachment_repo.store(
                &reference.id,
                &reference.filename,
                &reference.mime_type,
                reference.size,
                &data,
                &keys.vault_key,
            )?;
            Ok(true)
        })();

        match restored {
            Ok(stored) => summary.attachments += stored as usize,
            Err(e) => {
                warn!("[Backup] Skipping unreadable attachment: {e}");
                summary.failed += 1;
            }
        }
    }

    let saved_search_repo = SavedSearchRepository::new(&transaction);
    for item in contents.saved_searches {
        let state = read_search_state(&crypto, &item, &keys.backup_key);
        match read_saved_search(&crypto, item, keys) {
            // Pending, so that it reaches an account, and on a later time than a copy
            // already here it wins, as any restored change does
            Ok(search) if is_joined => match saved_search_repo.restore_joined(&search, &state, &keys.vault_key) {
                Ok(stored) => summary.saved_searches += stored as usize,
                Err(e) => {
                    warn!("[Backup] Could not store a saved search: {e}");
                    summary.failed += 1;
                }
            },
            Ok(search) => match saved_search_repo.apply_stored(&search, true, None).and_then(|stored| {
                if stored {
                    let state = SearchSyncState { needs_sync: true, ..state };
                    saved_search_repo.set_sync_state(&search.id, &state, &keys.vault_key)?;
                }
                Ok(stored)
            }) {
                Ok(stored) => summary.saved_searches += stored as usize,
                Err(e) => {
                    warn!("[Backup] Could not store a saved search: {e}");
                    summary.failed += 1;
                }
            },
            Err(e) => {
                warn!("[Backup] Skipping unreadable saved search: {e}");
                summary.failed += 1;
            }
        }
    }

    if let Some(settings) = &contents.settings {
        if let Err(e) = restore_settings(&settings_repo, settings) {
            warn!("[Backup] Could not restore settings: {e}");
        }
    }

    // The server may not have what came from the backup
    if is_joined {
        note_repo.compare_restored(&restored_versions)?;
    } else {
        note_repo.mark_changed_since_last_sync()?;
        version_repo.mark_all_unpushed()?;
    }

    transaction.commit()?;

    if summary.failed > 0 {
        warn!("[Backup] {} records could not be restored", summary.failed);
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::VersionReason;
    use tempfile::NamedTempFile;

    /// Get test password from environment variable or generate one.
    /// Set JOTTERY_TEST_PASSWORD env var to override.
    fn test_password() -> String {
        std::env::var("JOTTERY_TEST_PASSWORD").unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
    }

    fn random_password() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn empty_database() -> Database {
        Database::in_memory(&random_password()).unwrap()
    }

    /// A vault whose notes use a random master key, wrapped with the password.
    /// Returns it with that key and password, both generated at runtime.
    fn envelope_vault() -> (Database, [u8; 32], String) {
        let crypto = CryptoService::new();
        let master_key = crypto.generate_master_key();
        let password = random_password();
        let db = empty_database();
        vault::store_local_envelope(db.connection(), &crypto, &password, &master_key).unwrap();
        NoteRepository::new(db.connection())
            .create(&Note::new("Kept safe in a backup".to_string()), &master_key)
            .unwrap();
        (db, master_key, password)
    }

    /// Restore `backup` the way the CLI does, with one password for both.
    fn restore_with(db: &Database, backup: &BackupData, password: &str) -> RestoreSummary {
        let keys = restore_keys(db, backup, password, password).unwrap();
        restore_backup(db, backup, &keys, None).unwrap()
    }

    fn notes_in(db: &Database, key: &[u8; 32]) -> Vec<Note> {
        NoteRepository::new(db.connection()).list(false, key).unwrap()
    }

    /// A note with tags, an attachment and a version.
    fn add_full_note(db: &Database, key: &[u8; 32]) -> Note {
        let mut note = Note::new("Full note".to_string());
        note.tags = vec!["first".to_string(), "second".to_string()];
        note.attachments.push(Attachment {
            id: "attachment-1".to_string(),
            filename: "photo.png".to_string(),
            mime_type: "image/png".to_string(),
            size: 3,
            data: "attachment-1".to_string(),
            thumbnail_data: None,
        });
        NoteRepository::new(db.connection()).create(&note, key).unwrap();
        AttachmentRepository::new(db.connection())
            .store("attachment-1", "photo.png", "image/png", 3, b"png", key)
            .unwrap();
        NoteVersionRepository::new(db.connection())
            .create_version(&note, Utc::now(), VersionReason::Sync, key)
            .unwrap();
        note
    }

    #[test]
    fn an_envelope_backup_restores_onto_an_empty_database() {
        let (db, master_key, password) = envelope_vault();
        let backup = create_backup(&db, &master_key, None).unwrap();

        let key = verify_backup_password(&backup, &password).unwrap();
        assert_eq!(key, master_key);

        let restored = empty_database();
        assert_eq!(restore_with(&restored, &backup, &password).notes, 1);

        let notes = notes_in(&restored, &key);
        assert_eq!(notes[0].content, "Kept safe in a backup");

        // Unlocking from now on goes through the restored metadata.
        let crypto = CryptoService::new();
        assert_eq!(vault::unlock(restored.connection(), &crypto, &password).unwrap(), master_key);
    }

    #[test]
    fn an_envelope_backup_refuses_the_wrong_password() {
        let (db, master_key, _) = envelope_vault();
        let backup = create_backup(&db, &master_key, None).unwrap();
        let wrong_password = random_password();
        let error = verify_backup_password(&backup, &wrong_password).unwrap_err();
        assert_eq!(error.to_string(), "Incorrect password");
    }

    #[test]
    fn the_header_uses_the_fields_the_other_clients_read() {
        let (db, master_key, _) = envelope_vault();
        let backup = create_backup(&db, &master_key, None).unwrap();
        let header = serde_json::to_value(&backup.encryption).unwrap();
        assert_eq!(header["envelopeVersion"], 1);
        assert!(header["deviceSalt"].is_string());
        assert!(header["localWrappedMaster"].is_string());
        assert!(header.get("salt").is_none());
    }

    #[test]
    fn an_older_backup_opens_with_its_vaults_key_and_leaves_the_metadata_alone() {
        let (db, master_key, password) = envelope_vault();
        let mut backup = create_backup(&db, &master_key, None).unwrap();
        backup.encryption = serde_json::from_str(r#"{"salt":"","iterations":600000,"algorithm":"PBKDF2"}"#).unwrap();
        let before = EncryptionRepository::new(db.connection()).get().unwrap().unwrap();
        let other_key = CryptoService::new().generate_master_key();

        assert!(!backup.encryption.names_its_key());
        assert!(verify_backup_key(&backup, &master_key).is_ok());
        assert!(verify_backup_key(&backup, &other_key).is_err());

        restore_with(&db, &backup, &password);
        let after = EncryptionRepository::new(db.connection()).get().unwrap().unwrap();
        assert_eq!(after.local_wrapped_master, before.local_wrapped_master);
    }

    #[test]
    fn an_older_backup_will_not_start_a_vault() {
        let (db, master_key, password) = envelope_vault();
        let mut backup = create_backup(&db, &master_key, None).unwrap();
        backup.encryption = serde_json::from_str(r#"{"salt":"","iterations":600000,"algorithm":"PBKDF2"}"#).unwrap();

        assert!(restore_keys(&empty_database(), &backup, &password, &password).is_err());
    }

    #[test]
    fn test_backup_restore_roundtrip() {
        let password = test_password();
        let crypto = CryptoService::new();
        let salt = crypto.generate_salt();
        let key = crypto.derive_key(&password, &salt, 100_000).unwrap();

        // Create temporary database
        let db = empty_database();
        let note_repo = NoteRepository::new(db.connection());
        let encryption_repo = EncryptionRepository::new(db.connection());

        // Save encryption metadata
        encryption_repo.save(&salt, 100_000).unwrap();

        // Create test notes
        let note1 = Note::new("Test note 1".to_string());
        let note2 = Note::new("Test note 2".to_string());

        note_repo.create(&note1, &key).unwrap();
        note_repo.create(&note2, &key).unwrap();

        // Create backup
        let backup = create_backup(&db, &key, None).unwrap();
        assert_eq!(backup.version, "3.0");
        assert!(!backup.batches.is_empty());

        // Write to file
        let backup_file = NamedTempFile::new().unwrap();
        write_backup(&backup, backup_file.path(), true).unwrap();

        // Validate backup
        let validated = validate_backup(backup_file.path()).unwrap();
        assert_eq!(validated.version, "3.0");

        // Verify password
        let verified_key = verify_backup_password(&validated, &password).unwrap();
        assert_eq!(verified_key, key);

        // Create new database and restore
        let db2 = empty_database();
        assert_eq!(restore_with(&db2, &validated, &password).notes, 2);

        // Verify notes were restored
        assert_eq!(notes_in(&db2, &key).len(), 2);
    }

    #[test]
    fn attachments_and_versions_come_back() {
        let (db, key, password) = envelope_vault();
        let note = add_full_note(&db, &key);
        let backup = create_backup(&db, &key, None).unwrap();

        let summary = backup.summary.as_ref().unwrap();
        assert_eq!((summary.notes, summary.attachments, summary.versions), (2, 1, 1));

        let restored = empty_database();
        let result = restore_with(&restored, &backup, &password);
        assert_eq!(result, RestoreSummary { notes: 2, versions: 1, attachments: 1, saved_searches: 0, failed: 0 });

        let conn = restored.connection();
        let read = NoteRepository::new(conn).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(read.tags, vec!["first", "second"]);
        assert_eq!(read.attachments[0].filename, "photo.png");

        let (filename, mime_type, _, data) = AttachmentRepository::new(conn).get("attachment-1", &key).unwrap().unwrap();
        assert_eq!((filename.as_str(), mime_type.as_str(), data.as_slice()), ("photo.png", "image/png", b"png".as_slice()));

        let versions = NoteVersionRepository::new(conn).get_versions_for_note(&note.id, &key).unwrap();
        assert_eq!(versions[0].content, "Full note");
    }

    #[test]
    fn saved_searches_come_back_under_the_vaults_key() {
        use crate::repository::SavedSearchRepository;

        let (db, key, password) = envelope_vault();
        let repo = SavedSearchRepository::new(db.connection());
        repo.create("Work", "#work -done", &key).unwrap();
        let gone = repo.create("Gone", "old", &key).unwrap();
        repo.delete(&gone.id, &key).unwrap();

        let backup = create_backup(&db, &key, None).unwrap();
        assert_eq!(backup.summary.as_ref().unwrap().saved_searches, 2);

        let restored = empty_database();
        let result = restore_with(&restored, &backup, &password);
        assert_eq!(result.saved_searches, 2);

        let repo = SavedSearchRepository::new(restored.connection());
        let listed = repo.list(&key).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].name.as_str(), listed[0].query.as_str()), ("Work", "#work -done"));

        // Pending, so that an account gets it from a restored device
        assert_eq!(repo.pending().unwrap().len(), 2);
    }

    /// Rewrites the fixture in tests/fixtures with a version and a saved search on top of
    /// what it held, keeping its key and its notes.
    #[test]
    #[ignore = "rewrites a file in the repository, so it only runs when asked"]
    fn regenerate_the_backup_fixture() {
        let fixtures = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let path = fixtures.join("tui-v3.jottery-backup");
        let password = std::fs::read_to_string(fixtures.join("tui-v3.jottery-backup.password")).unwrap();

        let backup = validate_backup(&path).unwrap();
        let db = empty_database();
        let keys = restore_keys(&db, &backup, &password, &password).unwrap();
        restore_backup(&db, &backup, &keys, None).unwrap();

        let note = notes_in(&db, &keys.vault_key).into_iter()
            .find(|note| note.content.contains("A note from the TUI"))
            .unwrap();
        NoteVersionRepository::new(db.connection())
            .create_version(&note, Utc::now(), VersionReason::Sync, &keys.vault_key)
            .unwrap();
        crate::repository::SavedSearchRepository::new(db.connection())
            .create("Cross-client work", "#work", &keys.vault_key)
            .unwrap();

        write_backup(&create_backup(&db, &keys.vault_key, None).unwrap(), &path, false).unwrap();
    }

    #[test]
    fn a_restored_note_in_the_bin_gets_its_30_days_again() {
        let (db, key, password) = envelope_vault();
        let mut old = Note::new("Binned long ago".to_string());
        old.deleted = true;
        old.deleted_at = Some(Utc::now() - chrono::Duration::days(365));
        let repo = NoteRepository::new(db.connection());
        repo.create(&old, &key).unwrap();
        repo.store_as_given(&old, &key).unwrap();
        let backup = create_backup(&db, &key, None).unwrap();

        let restored = empty_database();
        restore_with(&restored, &backup, &password);

        let repo = NoteRepository::new(restored.connection());
        repo.purge_expired_bin(Utc::now() - chrono::Duration::days(30), &key).unwrap();
        repo.purge_remote_deletions(Utc::now() - chrono::Duration::days(30), &key).unwrap();
        assert!(repo.get(&old.id, &key).unwrap().is_some());
        assert!(repo.get_pending_deletions().unwrap().is_empty());
    }

    /// Older web clients kept these in plaintext, and a backup holds what they kept.
    #[test]
    fn a_plaintext_saved_search_from_an_older_web_backup_is_encrypted() {
        let crypto = CryptoService::new();
        let key = crypto.generate_master_key();
        let keys = RestoreKeys { backup_key: key, vault_key: key, new_vault_password: None };

        let search = read_saved_search(&crypto, serde_json::json!({
            "id": "0b9e4d6c-7a21-4f3e-8c55-1d2e3f4a5b6c",
            "name": "Plain",
            "query": "#plain",
            "order": 1,
            "createdAt": "2026-01-01T00:00:00Z",
            "modifiedAt": "2026-01-01T00:00:00Z",
            "deleted": false,
            "version": 1,
        }), &keys).unwrap();

        let name: EncryptedData = serde_json::from_str(&search.name).unwrap();
        assert_eq!(crypto.decrypt_text(&name, &key).unwrap(), "Plain");
    }

    /// Ciphertext that won't open isn't a name. It's an error, like any other.
    #[test]
    fn a_saved_search_that_will_not_open_is_counted_as_lost() {
        let crypto = CryptoService::new();
        let (key, other_key) = (crypto.generate_master_key(), crypto.generate_master_key());
        let keys = RestoreKeys { backup_key: key, vault_key: key, new_vault_password: None };
        let foreign = serde_json::to_string(&crypto.encrypt_text("Elsewhere", &other_key).unwrap()).unwrap();

        let result = read_saved_search(&crypto, serde_json::json!({
            "id": "0b9e4d6c-7a21-4f3e-8c55-1d2e3f4a5b6c",
            "name": foreign,
            "query": foreign,
            "order": 1,
            "createdAt": "2026-01-01T00:00:00Z",
            "modifiedAt": "2026-01-01T00:00:00Z",
            "deleted": false,
            "version": 1,
        }), &keys);

        assert!(result.is_err());
    }

    #[test]
    fn a_note_in_a_backup_is_stored_the_way_the_web_app_stores_it() {
        let (db, key, _) = envelope_vault();
        let note = add_full_note(&db, &key);
        let backup = create_backup(&db, &key, None).unwrap();
        let crypto = CryptoService::new();

        let batch = backup.batches.iter().find(|b| b.batch_type == "notes").unwrap();
        let items = decrypt_batch(&batch.data, &key).unwrap();
        let item = items.iter().find(|i| i["id"] == note.id.as_str()).unwrap();

        // Tags: one blob, holding the JSON array
        assert_eq!(item["tags"].as_array().unwrap().len(), 1);
        let blob: EncryptedData = serde_json::from_str(item["tags"][0].as_str().unwrap()).unwrap();
        let tags: Vec<String> = crypto.decrypt_json(&blob, &key).unwrap();
        assert_eq!(tags, vec!["first", "second"]);

        // Filenames: encrypted, as a string of JSON
        let filename = item["attachments"][0]["filename"].as_str().unwrap();
        assert!(!filename.contains("photo"));
        let encrypted: EncryptedData = serde_json::from_str(filename).unwrap();
        assert_eq!(crypto.decrypt_text(&encrypted, &key).unwrap(), "photo.png");

        assert_eq!(item["createdAt"], note.created_at.to_rfc3339());
    }

    #[test]
    fn the_jwe_header_is_authenticated() {
        let key = CryptoService::new().generate_master_key();
        let jwe = encrypt_as_jwe(b"secret", &key).unwrap();
        let parts: Vec<&str> = jwe.split('.').collect();

        assert_eq!(parts.len(), 5);
        assert_eq!(parts[1], "");
        assert_eq!(decrypt_jwe(&jwe, &key).unwrap(), b"secret");

        // Without the header as additional data the tag doesn't match, which is
        // what a reader following RFC 7516 relies on
        let mut combined = URL_SAFE_NO_PAD.decode(parts[3]).unwrap();
        combined.extend(URL_SAFE_NO_PAD.decode(parts[4]).unwrap());
        let encrypted = EncryptedData {
            nonce: STANDARD.encode(URL_SAFE_NO_PAD.decode(parts[2]).unwrap()),
            ciphertext: STANDARD.encode(combined),
            tag: String::new(),
        };
        assert!(CryptoService::new().decrypt_binary(&encrypted, &key).is_err());
    }

    /// A token as older TUI builds wrote them, without the header authenticated.
    fn jwe_without_aad(plaintext: &[u8], key: &[u8; 32]) -> String {
        let encrypted = CryptoService::new().encrypt_binary(plaintext, key).unwrap();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"dir","enc":"A256GCM"}"#);
        let ciphertext = STANDARD.decode(&encrypted.ciphertext).unwrap();
        let (ct, tag) = ciphertext.split_at(ciphertext.len() - 16);
        format!(
            "{}..{}.{}.{}",
            header,
            URL_SAFE_NO_PAD.encode(STANDARD.decode(&encrypted.nonce).unwrap()),
            URL_SAFE_NO_PAD.encode(ct),
            URL_SAFE_NO_PAD.encode(tag),
        )
    }

    #[test]
    fn a_backup_from_an_older_tui_still_restores() {
        let crypto = CryptoService::new();
        let password = random_password();
        let salt = crypto.generate_salt();
        let key = crypto.derive_key(&password, &salt, 100_000).unwrap();

        // v2.1: one token per record, each tag encrypted on its own as plain text
        let record = json!({
            "type": "note",
            "data": {
                "id": uuid::Uuid::new_v4().to_string(),
                "createdAt": "2025-01-01T10:00:00+00:00",
                "modifiedAt": "2025-01-02T10:00:00+00:00",
                "syncedAt": null,
                "content": encrypted_string(&crypto, "From an older TUI", &key).unwrap(),
                "tags": [encrypted_string(&crypto, "old-tag", &key).unwrap()],
                "attachments": [],
                "pinned": false,
                "deleted": false,
                "deletedAt": null,
                "syncHash": null,
                "version": 3,
                "wordWrap": true,
                "syntaxLanguage": "plain",
                "archived": false,
                "archivedAt": null,
                "locked": false,
                "lockedAt": null,
                "color": null,
                "contentHash": null,
                "parentHash": null,
                "hashChain": null,
            },
        });
        let backup = BackupData {
            version: "2.1".to_string(),
            backup_type: BACKUP_TYPE.to_string(),
            created_at: Utc::now().to_rfc3339(),
            encryption: serde_json::from_value(json!({
                "salt": STANDARD.encode(&salt),
                "iterations": 100_000,
                "algorithm": "PBKDF2",
            })).unwrap(),
            data: vec![jwe_without_aad(record.to_string().as_bytes(), &key)],
            batches: Vec::new(),
            summary: None,
            skipped: 0,
        };

        let db = empty_database();
        assert_eq!(restore_with(&db, &backup, &password).notes, 1);

        let notes = notes_in(&db, &key);
        assert_eq!(notes[0].content, "From an older TUI");
        assert_eq!(notes[0].tags, vec!["old-tag"]);
        assert_eq!(notes[0].version, 3);
    }

    #[test]
    fn a_web_note_with_fields_left_out_restores() {
        let crypto = CryptoService::new();
        let key = crypto.generate_master_key();
        let tags = serde_json::to_string(&crypto.encrypt_json(&vec!["a", "b"], &key).unwrap()).unwrap();
        let item = json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "createdAt": "2025-01-01T10:00:00Z",
            "modifiedAt": "2025-01-02T10:00:00Z",
            "content": encrypted_string(&crypto, "From the web", &key).unwrap(),
            "tags": [tags],
            "attachments": [],
        });

        let (note, lost) = read_note(&crypto, item, &key).unwrap();

        assert_eq!(note.tags, vec!["a", "b"]);
        assert_eq!(note.version, 1);
        assert!(note.word_wrap);
        assert_eq!(lost, 0);
    }

    #[test]
    fn tags_and_attachments_written_as_strings_by_ios_restore() {
        let crypto = CryptoService::new();
        let key = crypto.generate_master_key();
        let tags = serde_json::to_string(&crypto.encrypt_json(&vec!["ios"], &key).unwrap()).unwrap();
        let attachments = json!([{
            "id": "a",
            "filename": encrypted_string(&crypto, "photo.heic", &key).unwrap(),
            "mimeType": "image/heic",
            "size": 3,
            "data": "a",
        }]).to_string();
        let item = json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "createdAt": "2025-01-01T10:00:00Z",
            "modifiedAt": "2025-01-02T10:00:00Z",
            "content": encrypted_string(&crypto, "From iOS", &key).unwrap(),
            "tags": tags,
            "attachments": attachments,
        });

        let (note, _) = read_note(&crypto, item, &key).unwrap();

        assert_eq!(note.tags, vec!["ios"]);
        assert_eq!(note.attachments[0].filename, "photo.heic");
    }

    #[test]
    fn restoring_into_a_vault_keeps_its_key_and_its_notes() {
        let (source, source_key, source_password) = envelope_vault();
        let backup = create_backup(&source, &source_key, None).unwrap();

        let (target, target_key, target_password) = envelope_vault();
        let existing = Note::new("Already here".to_string());
        NoteRepository::new(target.connection()).create(&existing, &target_key).unwrap();
        let before = EncryptionRepository::new(target.connection()).get().unwrap().unwrap();

        let keys = restore_keys(&target, &backup, &source_password, &target_password).unwrap();
        let result = restore_backup(&target, &backup, &keys, None).unwrap();

        assert_eq!(result.notes, 1);
        assert_eq!(result.failed, 0);

        // The metadata is untouched, and everything opens with the vault's own key
        let after = EncryptionRepository::new(target.connection()).get().unwrap().unwrap();
        assert_eq!(after.local_wrapped_master, before.local_wrapped_master);
        let crypto = CryptoService::new();
        assert_eq!(vault::unlock(target.connection(), &crypto, &target_password).unwrap(), target_key);

        let list = NoteRepository::new(target.connection()).list_everything(&target_key).unwrap();
        assert_eq!(list.unreadable, 0);
        assert_eq!(list.notes.len(), 3);
    }

    #[test]
    fn the_wrong_vault_password_stops_a_restore_before_it_starts() {
        let (source, source_key, source_password) = envelope_vault();
        let backup = create_backup(&source, &source_key, None).unwrap();
        let (target, target_key, _) = envelope_vault();

        assert!(restore_keys(&target, &backup, &source_password, &random_password()).is_err());

        assert_eq!(notes_in(&target, &target_key).len(), 1);
    }

    #[test]
    fn a_separate_local_password_opens_the_restored_vault() {
        let (source, key, backup_password) = envelope_vault();
        let backup = create_backup(&source, &key, None).unwrap();
        let (db, local_password) = (empty_database(), random_password());

        let keys = restore_keys(&db, &backup, &backup_password, &local_password).unwrap();
        restore_backup(&db, &backup, &keys, None).unwrap();

        let crypto = CryptoService::new();
        assert_eq!(vault::unlock(db.connection(), &crypto, &local_password).unwrap(), key);
        assert_eq!(notes_in(&db, &key)[0].content, "Kept safe in a backup");
    }

    #[test]
    fn a_short_local_password_is_refused_for_a_new_vault() {
        let (source, key, backup_password) = envelope_vault();
        let backup = create_backup(&source, &key, None).unwrap();

        assert!(restore_keys(&empty_database(), &backup, &backup_password, &"x".repeat(5)).is_err());
    }

    #[test]
    fn a_damaged_batch_is_counted_and_the_rest_restores() {
        let (db, key, password) = envelope_vault();
        add_full_note(&db, &key);
        let mut backup = create_backup(&db, &key, None).unwrap();

        // Corrupt the versions, keeping the notes that verify_backup_password reads
        let versions = backup.batches.iter_mut().find(|b| b.batch_type == "versions").unwrap();
        versions.data = encrypt_as_jwe(b"not compressed json", &key).unwrap();

        let restored = empty_database();
        let result = restore_with(&restored, &backup, &password);

        assert_eq!(result.notes, 2);
        assert_eq!(result.versions, 0);
        assert_eq!(result.failed, 1);
    }

    #[test]
    fn a_note_that_cannot_be_read_makes_the_backup_say_so() {
        let (db, key, _) = envelope_vault();
        let other_key = CryptoService::new().generate_master_key();
        NoteRepository::new(db.connection()).create(&Note::new("Lost".to_string()), &other_key).unwrap();

        let backup = create_backup(&db, &key, None).unwrap();

        assert_eq!(backup.skipped, 1);
    }

    #[test]
    fn settings_leave_secrets_and_sync_behind() {
        let mut settings = UserSettings::default();
        settings.sync_endpoint = Some("https://example.com".to_string());

        let item = settings_for_backup(&settings).to_string();

        assert!(!item.contains("example.com"));
    }

    #[test]
    fn settings_from_the_web_do_not_take_over_the_theme() {
        let db = empty_database();
        let repo = SettingsRepository::new(db.connection());
        let before = repo.get().unwrap().theme;

        let web = json!({ "language": "fr", "theme": "auto", "sortOrder": "oldest", "autoLockTimeout": 30 });
        restore_settings(&repo, &web).unwrap();

        let settings = repo.get().unwrap();
        assert_eq!(settings.language, "fr");
        assert_eq!(settings.auto_lock_timeout, 30);
        assert_eq!(settings.sort_order, crate::models::SortOrder::Oldest);
        assert_eq!(settings.theme.to_string(), before.to_string());
    }

    #[test]
    fn a_v2_record_token_still_decrypts() {
        let key = CryptoService::new().generate_master_key();
        let jwe = encrypt_as_jwe(json!({"type": "settings", "data": {"test": "value"}}).to_string().as_bytes(), &key).unwrap();

        let parts: Vec<&str> = jwe.split('.').collect();
        assert_eq!(parts.len(), 5);

        let plaintext = decrypt_jwe(&jwe, &key).unwrap();
        let record: Value = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(record["data"]["test"], "value");
    }

    /// A vault that has joined, with one of everything that says so, and the sync key.
    fn joined_vault() -> (Database, [u8; 32], String, zeroize::Zeroizing<[u8; 32]>) {
        use crate::crypto::sealed::{generate_sync_key, SyncKeys};
        use crate::repository::sealed::SealedSyncRepository;

        let (db, key, password) = envelope_vault();
        add_full_note(&db, &key);
        let sync_key = generate_sync_key();
        let sealed = SealedSyncRepository::new(db.connection());
        sealed.join(&sync_key, 1, SyncKeys::derive(&sync_key).key_id(), None, &key).unwrap();
        (db, key, password, sync_key)
    }

    /// Everything a backup file says, in the clear: the file itself, and each batch opened.
    fn all_text_of(backup: &BackupData, key: &[u8; 32]) -> String {
        let mut text = serde_json::to_string(backup).unwrap();
        for batch in &backup.batches {
            text.push_str(&serde_json::to_string(&decrypt_batch(&batch.data, key).unwrap()).unwrap());
        }
        text
    }

    #[test]
    fn the_sync_key_is_in_no_backup_and_no_export() {
        let (db, key, _, sync_key) = joined_vault();
        let stored: String = db.connection()
            .query_row("SELECT sync_key FROM sealed_sync", [], |row| row.get(0)).unwrap();
        let stored: EncryptedData = serde_json::from_str(&stored).unwrap();
        let export = NamedTempFile::new().unwrap();
        crate::export::export_notes(&db, &key, export.path(), true).unwrap();

        for text in [
            all_text_of(&create_backup(&db, &key, None).unwrap(), &key),
            std::fs::read_to_string(export.path()).unwrap(),
        ] {
            assert!(text.contains("photo.png") || text.contains("attachment-1"), "the text should be the vault's");
            for form in [
                stored.ciphertext.clone(), STANDARD.encode(*sync_key), URL_SAFE_NO_PAD.encode(*sync_key), hex::encode(*sync_key),
            ] {
                assert!(!text.contains(&form));
            }
        }
    }

    /// Nor what the server is owed, a key that is still to be the account's with the record of its
    /// move, or what was seen of an account.
    #[test]
    fn nothing_about_an_account_s_keys_is_in_a_backup_or_an_export() {
        use crate::crypto::sealed::generate_sync_key;
        use crate::repository::sealed::SealedSyncRepository;
        use crate::repository::sealed_key::{KeyPurpose, PendingKey};
        use crate::sealed_client::VaultRef;

        let (db, key, password, _) = joined_vault();
        let (sealed, made_up) = (SealedSyncRepository::new(db.connection()), crate::test_support::made_up);
        let (user, wrapped, time, key_id, move_id, item) = (made_up(), made_up(), made_up(), made_up(), made_up(), made_up());
        sealed.see_generation(&user, 4_711).unwrap();
        sealed.owe_key(&VaultRef { generation: 1, key_id: key_id.clone() }, &wrapped, Some(&time)).unwrap();
        let pending = PendingKey {
            user_id: user.clone(), purpose: KeyPurpose::Replace, sync_key: generate_sync_key(), generation: 2, move_id: Some(move_id.clone()),
        };
        sealed.save_pending_key(&pending, &key).unwrap();
        db.connection().execute("INSERT INTO move_items (kind, id, state) VALUES ('note', ?1, 'taken')", [&item]).unwrap();
        let stored: String = db.connection().query_row("SELECT sync_key FROM pending_key", [], |row| row.get(0)).unwrap();
        let stored: EncryptedData = serde_json::from_str(&stored).unwrap();

        let backup = create_backup(&db, &key, None).unwrap();
        let export = NamedTempFile::new().unwrap();
        crate::export::export_notes(&db, &key, export.path(), true).unwrap();
        let secret = STANDARD.encode(*pending.sync_key);
        for text in [all_text_of(&backup, &key), std::fs::read_to_string(export.path()).unwrap()] {
            for form in [&user, &wrapped, &time, &key_id, &move_id, &item, &stored.ciphertext, &secret, &pending.key_id()] {
                assert!(!text.contains(form.as_str()));
            }
        }

        // Nor does a restore change what is known
        let restored = empty_database();
        SealedSyncRepository::new(restored.connection()).see_generation(&user, 7).unwrap();
        restore_with(&restored, &backup, &password);
        assert_eq!(SealedSyncRepository::new(restored.connection()).seen_generation(&user).unwrap(), 7);
    }

    #[test]
    fn a_vault_made_from_a_backup_starts_not_joined() {
        use crate::repository::sealed::SealedSyncRepository;

        let (db, key, password, _) = joined_vault();
        let backup = create_backup(&db, &key, None).unwrap();

        let restored = empty_database();
        restore_with(&restored, &backup, &password);
        assert!(!SealedSyncRepository::new(restored.connection()).is_joined().unwrap());
    }

    #[test]
    fn merging_a_backup_leaves_the_device_joined_and_has_it_pull_everything() {
        use crate::repository::sealed::{SealedDevice, SealedSyncRepository};

        let (db, key, password, sync_key) = joined_vault();
        let repo = SealedSyncRepository::new(db.connection());
        repo.set_cursor(Some("v2.3.40")).unwrap();
        let device = repo.device().unwrap().unwrap();
        let backup = create_backup(&db, &key, None).unwrap();

        restore_with(&db, &backup, &password);

        let expected = SealedDevice { cursor: None, is_pulling_all: true, full_pulls: 1, ..device };
        assert_eq!(repo.device().unwrap(), Some(expected));
        assert_eq!(repo.sync_key(&key).unwrap().unwrap(), sync_key);
    }

    /// The items of one kind in a backup, opened.
    fn items_of(backup: &BackupData, kind: &str, key: &[u8; 32]) -> Vec<Value> {
        backup.batches.iter()
            .filter(|batch| batch.batch_type == kind)
            .flat_map(|batch| decrypt_batch(&batch.data, key).unwrap())
            .collect()
    }

    /// The backup with its notes changed, as another client or release would write them.
    fn with_notes(backup: BackupData, key: &[u8; 32], change: impl Fn(&mut Value)) -> BackupData {
        with_items(backup, "notes", key, change)
    }

    fn with_items(mut backup: BackupData, kind: &str, key: &[u8; 32], change: impl Fn(&mut Value)) -> BackupData {
        for batch in backup.batches.iter_mut().filter(|batch| batch.batch_type == kind) {
            let mut items = decrypt_batch(&batch.data, key).unwrap();
            items.iter_mut().for_each(&change);
            batch.data = encrypt_batch(&items, key).unwrap();
        }
        backup
    }

    /// The notes of a vault that has synced: one the server has, one edited since, and one
    /// that was edited and then put in the bin.
    fn synced_vault() -> (Database, [u8; 32], String) {
        let (db, key, password) = envelope_vault();
        let repo = NoteRepository::new(db.connection());
        for name in ["edited", "edited, then binned"] {
            repo.create(&Note::new(name.to_string()), &key).unwrap();
        }
        for note in repo.get_pending(&key).unwrap().notes {
            repo.mark_pushed(&note, Utc::now()).unwrap();
        }
        for mut note in repo.list(false, &key).unwrap() {
            if note.content.starts_with("edited") {
                note.tags.push("new".to_string());
                repo.update(&note, &key).unwrap();
            }
            if note.content.ends_with("binned") {
                repo.delete(&note.id, &key).unwrap();
            }
        }
        (db, key, password)
    }

    /// The notes of a vault with something the server hasn't got, by their text.
    fn unsent_in(db: &Database, key: &[u8; 32]) -> Vec<String> {
        let repo = NoteRepository::new(db.connection());
        let mut unsent: Vec<String> = repo.list(true, key).unwrap().into_iter()
            .filter(|note| repo.has_unsent_change(&note.id).unwrap())
            .map(|note| note.content)
            .collect();
        unsent.sort();
        unsent
    }

    /// Without the mark, a deletion made on another device would take the edit with it.
    #[test]
    fn a_note_the_backup_records_as_unsent_stays_unsent() {
        let (db, key, password) = synced_vault();
        let backup = create_backup(&db, &key, None).unwrap();
        for item in items_of(&backup, "notes", &key) {
            assert!(item["needsSync"].is_boolean());
        }

        let restored = empty_database();
        restore_with(&restored, &backup, &password);

        assert_eq!(unsent_in(&restored, &key), ["edited", "edited, then binned"]);
    }

    #[test]
    fn a_backup_without_the_mark_restores_as_it_always_has() {
        let (db, key, password) = synced_vault();
        let backup = with_notes(create_backup(&db, &key, None).unwrap(), &key, |note| {
            note.as_object_mut().unwrap().remove("needsSync").unwrap();
        });

        let restored = empty_database();
        restore_with(&restored, &backup, &password);

        assert!(unsent_in(&restored, &key).is_empty());
        // The one in the bin is to be sent all the same, for being in the bin
        let pending = NoteRepository::new(restored.connection()).get_pending(&key).unwrap().notes;
        assert_eq!(pending.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["edited, then binned"]);
        assert!(pending[0].only_binned);
    }

    /// Two histories can go on from one number, and the backup's is somebody's only copy.
    #[test]
    fn a_version_whose_id_is_taken_by_another_gets_one_of_its_own() {
        let vaults = [
            { let (db, key, password, _) = joined_vault(); (db, key, password) },
            synced_vault(),
        ];
        for (db, key, password) in vaults {
            let id = notes_in(&db, &key).remove(0).id;
            let versions = NoteVersionRepository::new(db.connection());
            db.connection().execute("DELETE FROM note_versions", []).unwrap();
            let version = |number: i32, content: &str| NoteVersion {
                version_key: format!("{id}:{number}"), note_id: id.clone(), version: number, content: content.to_string(),
                created_at: Utc::now(), synced_at: Utc::now(), tags: vec!["Tag".to_string()], attachments: vec![],
                syntax_language: None, word_wrap: Some(true), show_preview: None, color: None, reason: VersionReason::Sync,
                content_hash: None, parent_hash: None, extra: Default::default(),
            };
            for (number, content) in [(1, "Both"), (2, "The backup's"), (3, "Moved")] {
                versions.insert_version_from_sync(&version(number, content), &key).unwrap();
            }
            let backup = create_backup(&db, &key, None).unwrap();
            db.connection().execute("DELETE FROM note_versions", []).unwrap();
            // The third is there under another number
            for (number, content) in [(1, "Both"), (2, "From here"), (3, "Another"), (4, "Moved")] {
                versions.insert_version_from_sync(&version(number, content), &key).unwrap();
            }

            for _ in 0..2 {
                assert_eq!(restore_with(&db, &backup, &password).failed, 0);
                let kept = history_in(&db, &id, &key);
                assert_eq!(kept.iter().map(|(content, _)| content.as_str()).collect::<Vec<_>>(), ["Another", "Both", "From here", "Moved", "The backup's"]);
                assert_eq!(kept[2].1, format!("{id}:2"), "what is here keeps its id");
                assert_is_uuid(&kept[4].1);
            }
        }
    }

    fn assert_is_uuid(id: &str) {
        assert!(uuid::Uuid::parse_str(id).is_ok(), "{id}");
    }

    /// The history's texts, each with the id of its version, sorted
    fn history_in(db: &Database, note_id: &str, key: &[u8; 32]) -> Vec<(String, String)> {
        let mut history: Vec<(String, String)> = NoteVersionRepository::new(db.connection())
            .get_versions_for_note(note_id, key).unwrap()
            .into_iter().map(|version| (version.content, version.version_key)).collect();
        history.sort();
        history
    }

    /// The web client names so what it keeps to itself, and its backup has it. Here that name says
    /// that nobody else has it, which a restore may then take for what it kept itself.
    #[test]
    fn a_version_that_the_backups_device_kept_to_itself_gets_an_id_like_the_others() {
        let (there, key, _) = envelope_vault();
        let mut note = notes_in(&there, &key).remove(0);
        let own_id = format!("{}:local:{}", note.id, uuid::Uuid::new_v4());
        note.content = "Kept to itself".to_string();
        NoteVersionRepository::new(there.connection()).create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap().unwrap();
        let backup = with_items(create_backup(&there, &key, None).unwrap(), "versions", &key, |item| item["versionId"] = json!(own_id));

        // The vault that it comes from, one that has never seen the note, and one where the restore
        // replaces the same state
        let (replaced, ..) = envelope_vault();
        NoteRepository::new(replaced.connection()).create(&note, &key).unwrap();
        for db in [there, empty_database(), replaced] {
            db.connection().execute("DELETE FROM note_versions", []).unwrap();
            assert_eq!(restore_backup(&db, &backup, &RestoreKeys::within(key), None).unwrap().failed, 0);
            let history = history_in(&db, &note.id, &key);
            assert_eq!(history.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>(), ["Kept to itself"]);
            assert_is_uuid(&history[0].1);
            for _ in 0..3 {
                restore_backup(&db, &backup, &RestoreKeys::within(key), None).unwrap();
                assert_eq!(history_in(&db, &note.id, &key), history);
            }
        }

        // Once joined, a version has the id that every device knows it by
        let (joined, joined_key, ..) = joined_vault();
        let keys = RestoreKeys { vault_key: joined_key, ..RestoreKeys::within(key) };
        restore_backup(&joined, &backup, &keys, None).unwrap();
        assert_eq!(history_in(&joined, &note.id, &joined_key), [("Kept to itself".to_string(), own_id)]);
    }

    /// Or its text would be on this device only, and gone with it.
    #[test]
    fn a_version_that_was_given_an_id_of_its_own_is_in_the_next_backup() {
        for (db, key) in [{ let (db, key, ..) = joined_vault(); (db, key) }, { let (db, key, _) = envelope_vault(); (db, key) }] {
            let versions = NoteVersionRepository::new(db.connection());
            let keys = RestoreKeys::within(key);
            let mut note = add_full_note(&db, &key);
            // Named by its number, as today's sync names them
            let have_only = |note: &Note| {
                db.connection().execute("DELETE FROM note_versions", []).unwrap();
                versions.create_version(note, Utc::now(), VersionReason::Sync, &key).unwrap();
                db.connection().execute("UPDATE note_versions SET version_key = note_id || ':1'", []).unwrap();
            };
            have_only(&note);
            let first = create_backup(&db, &key, None).unwrap();
            note.content = "From here".to_string();
            have_only(&note);
            restore_backup(&db, &first, &keys, None).unwrap();
            let history = history_in(&db, &note.id, &key);
            let texts: Vec<&str> = history.iter().map(|(text, _)| text.as_str()).collect();
            assert_eq!(texts, ["From here", "Full note"]);
            assert_is_uuid(&history[1].1);

            let second = create_backup(&db, &key, None).unwrap();
            let items = decrypt_batch(&second.batches.iter().find(|batch| batch.batch_type == "versions").unwrap().data, &key).unwrap();
            let item = items.iter().find(|item| item["versionId"] == history[1].1.as_str()).unwrap();
            let number = item["version"].as_i64().unwrap();
            assert_eq!(item["versionKey"], format!("{}:{number}", note.id));
            assert_eq!(items.iter().filter(|item| item["version"] == number).count(), 1, "released clients know it by its number");

            let new = empty_database();
            for (db, backup) in [(&db, &second), (&new, &second), (&db, &first), (&new, &first), (&new, &second)] {
                assert_eq!(restore_backup(db, backup, &keys, None).unwrap().failed, 0);
                assert_eq!(history_in(db, &note.id, &key), history);
            }
        }
    }

    /// A version can lack what the vault stores of every one, and have what this client doesn't
    /// know. It's the same version the next time all the same.
    #[test]
    fn a_backup_restored_again_adds_no_version_that_is_there() {
        type Change<'a> = &'a dyn Fn(&mut Value);
        for (db, key) in [{ let (db, key, ..) = joined_vault(); (db, key) }, { let (db, key, _) = envelope_vault(); (db, key) }] {
            let unknown = json!({ "caption": "Unknown here", "sizes": [1, 2.5] }).as_object().unwrap().clone().into_iter().collect();
            let unknown = extra_for_backup(&CryptoService::new(), Some(&unknown), &key).unwrap();
            let as_others_write_it: [(&str, Change); 7] = [
                ("as it is", &|_| {}),
                ("no type", &|item| { item.as_object_mut().unwrap().remove("syntaxLanguage"); }),
                ("an unknown type", &|item| item["syntaxLanguage"] = "rust".into()),
                ("another name of a type", &|item| item["syntaxLanguage"] = "js".into()),
                ("no word wrap", &|item| { item.as_object_mut().unwrap().remove("wordWrap"); }),
                ("an unknown colour", &|item| item["color"] = "ultraviolet".into()),
                ("unknown fields", &|item| {
                    item["extra"] = unknown.clone();
                    item["attachments"][0]["extra"] = unknown.clone();
                }),
            ];
            let versions = NoteVersionRepository::new(db.connection());
            let note = add_full_note(&db, &key);
            for (name, change) in as_others_write_it {
                db.connection().execute("DELETE FROM note_versions", []).unwrap();
                versions.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();
                let backup = with_items(create_backup(&db, &key, None).unwrap(), "versions", &key, change);
                db.connection().execute("DELETE FROM note_versions", []).unwrap();
                let counts = [(); 3].map(|()| {
                    assert_eq!(restore_backup(&db, &backup, &RestoreKeys::within(key), None).unwrap().failed, 0);
                    versions.get_versions_for_note(&note.id, &key).unwrap().len()
                });
                assert_eq!(counts, [1, 1, 1], "{name}");
            }
        }
    }

    /// A backup carries no conflict, so all it can say of the local side is that it's unsent.
    #[test]
    fn a_note_in_conflict_is_unsent_in_the_backup() {
        let (db, key, password) = synced_vault();
        db.connection().execute(
            "INSERT INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, last_sync_status)
             SELECT id, '', '', 0, 'conflict' FROM notes WHERE needs_sync = 0",
            [],
        ).unwrap();
        let backup = create_backup(&db, &key, None).unwrap();

        let restored = empty_database();
        restore_with(&restored, &backup, &password);

        assert_eq!(unsent_in(&restored, &key).len(), 3);
    }

    /// It can have been sent since the backup, and then edited or deleted for good on another
    /// device. A mark would bring it back, or start a conflict.
    #[test]
    fn a_note_no_server_had_is_restored_without_the_mark() {
        let (db, key, password) = envelope_vault();
        let backup = create_backup(&db, &key, None).unwrap();
        assert_eq!(items_of(&backup, "notes", &key)[0]["needsSync"], json!(true));

        for last_sync_at in [None, Some("2099-01-01T00:00:00Z".parse().unwrap())] {
            let restored = empty_database();
            SyncRepository::new(restored.connection())
                .update_metadata(&crate::models::sync::SyncMetadata { last_sync_at, ..Default::default() })
                .unwrap();
            restore_with(&restored, &backup, &password);

            assert!(!notes_in(&restored, &key)[0].needs_sync, "last synced {last_sync_at:?}");
        }
    }

    /// The accepted token of the one note in `backup`, once it's restored.
    fn restored_token(backup: &BackupData, key: &[u8; 32], password: &str) -> Option<String> {
        let restored = empty_database();
        restore_with(&restored, backup, password);
        let id = notes_in(&restored, key).remove(0).id;
        NoteRepository::new(restored.connection()).accepted_token(&id).unwrap()
    }

    #[test]
    fn the_accepted_token_comes_back_from_a_backup() {
        let (db, key, password) = envelope_vault();
        let repo = NoteRepository::new(db.connection());
        let sent = repo.list(false, &key).unwrap().remove(0);
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        let token = repo.accepted_token(&sent.id).unwrap();
        assert!(token.is_some());
        let mut edited = repo.get(&sent.id, &key).unwrap().unwrap();
        edited.content.push_str(", edited");
        repo.update(&edited, &key).unwrap();

        let backup = create_backup(&db, &key, None).unwrap();

        assert_eq!(items_of(&backup, "notes", &key)[0]["serverHash"], json!(token));
        assert_eq!(restored_token(&backup, &key, &password), token);
    }

    /// The token restored from a backup of a note whose own hash is "h2", where another client
    /// or release wrote `state`.
    fn token_from(state: Value) -> Option<String> {
        let (db, key, password) = envelope_vault();
        let repo = NoteRepository::new(db.connection());
        let sent = repo.list(false, &key).unwrap().remove(0);
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        let backup = with_notes(create_backup(&db, &key, None).unwrap(), &key, |note| {
            let note = note.as_object_mut().unwrap();
            for field in ["needsSync", "serverHash", "syncHash"] {
                note.remove(field);
            }
            note.insert("contentHash".to_string(), json!("h2"));
            note.extend(state.as_object().unwrap().clone());
        });
        restored_token(&backup, &key, &password)
    }

    #[test]
    fn a_web_backups_server_hash_is_the_accepted_token_while_the_note_is_unsent() {
        let h1 = Some("h1".to_string());
        assert_eq!(token_from(json!({ "needsSync": true, "serverHash": "h1" })), h1);
        assert_eq!(token_from(json!({ "needsSync": true })), None);
    }

    /// The web app sets it when a note with nothing unsent is edited, and leaves it there when
    /// the server accepts the edit. h1 was accepted, then the edit to h2.
    #[test]
    fn a_web_backups_server_hash_from_before_the_last_push_is_not_the_accepted_token() {
        assert_eq!(token_from(json!({ "needsSync": false, "serverHash": "h1" })), None);
        assert_eq!(token_from(json!({ "serverHash": "h1" })), None);
    }

    /// Nor is the note's own hash: the web app also stops calling a note unsent when the
    /// server has refused it.
    #[test]
    fn a_settled_note_in_a_web_backup_vouches_for_its_hash_only_with_the_server_hash() {
        assert_eq!(token_from(json!({ "needsSync": false })), None);
        assert_eq!(token_from(json!({ "needsSync": false, "serverHash": "h2" })), Some("h2".to_string()));
    }

    /// All that released TUIs write. It's set by putting a note in the bin, and can be older
    /// than what the server has.
    #[test]
    fn a_released_tuis_sync_hash_is_the_accepted_token_only_if_it_is_the_notes_own() {
        assert_eq!(token_from(json!({ "syncHash": "h2" })), Some("h2".to_string()));
        assert_eq!(token_from(json!({ "syncHash": "h1" })), None);
        assert_eq!(token_from(json!({})), None);
    }

    /// Whatever is known of the accepted token here is known after a restore, and no more.
    #[test]
    fn a_notes_sync_state_comes_back_exactly_from_this_clients_backup() {
        let (db, key, password) = envelope_vault();
        let conn = db.connection();
        let own = |note: &Note| note.content_hash.clone();
        let first = NoteRepository::new(conn).list(false, &key).unwrap().remove(0);
        let synced_at = Some("2026-01-01T00:00:00Z".parse().unwrap());
        for (needs_sync, token, sync_hash) in [
            (false, own(&first), None),
            (false, own(&first), Some("older".to_string())),
            (false, None, own(&first)),
            (false, None, None),
            (true, Some("taken".to_string()), Some("older".to_string())),
            (true, Some("taken".to_string()), own(&first)),
            (true, None, own(&first)),
            (true, own(&first), own(&first)),
        ] {
            let note = Note { needs_sync, synced_at, accepted_token: token.clone(), sync_hash: sync_hash.clone(), ..first.clone() };
            NoteRepository::new(conn).store_as_given(&note, &key).unwrap();

            let restored = empty_database();
            restore_with(&restored, &create_backup(&db, &key, None).unwrap(), &password);

            let read = notes_in(&restored, &key).remove(0);
            assert_eq!((read.needs_sync, read.accepted_token, read.sync_hash), (needs_sync, token, sync_hash));
        }
    }

    const OTHER_ID: &str = "0b9e4d6c-7a21-4f3e-8c55-1d2e3f4a5b6c";

    fn unknown(field: &str) -> serde_json::Map<String, Value> {
        json!({ field: "a secret" }).as_object().unwrap().clone()
    }

    #[test]
    fn what_sealed_sync_adds_to_items_comes_back_from_a_backup() {
        use crate::models::UnknownFields;
        use crate::repository::{saved_search::SearchSyncState, SavedSearchRepository};

        let (db, key, password) = envelope_vault();
        let note = add_full_note(&db, &key);
        let extra = UnknownFields {
            fields: unknown("later"),
            attachments: [("attachment-1".to_string(), unknown("width"))].into(),
        };
        let conn = db.connection();
        let notes = NoteRepository::new(conn);
        let stored = notes.get(&note.id, &key).unwrap().unwrap();
        notes.store_as_given(&Note { deleted: true, only_binned: true, deleted_elsewhere: true, extra: extra.clone(), ..stored }, &key).unwrap();

        let versions = NoteVersionRepository::new(conn);
        let mut version = versions.get_versions_for_note(&note.id, &key).unwrap().remove(0);
        version.version_key = OTHER_ID.to_string();
        version.extra = extra.clone();
        version.content_hash = Some("token".to_string());
        version.parent_hash = Some("before".to_string());
        versions.insert_version_from_sync(&version, &key).unwrap();

        let searches = SavedSearchRepository::new(conn);
        let search = searches.create("Work", "#work", &key).unwrap();
        let state = SearchSyncState {
            content_hash: Some("token".to_string()),
            parent_hash: Some("before".to_string()),
            hash_chain: Some(vec!["token".to_string(), "before".to_string()]),
            sync_hash: Some("before".to_string()),
            needs_sync: true,
            extra: UnknownFields { fields: unknown("later"), ..Default::default() },
        };
        searches.set_sync_state(&search.id, &state, &key).unwrap();

        let backup = create_backup(&db, &key, None).unwrap();
        assert!(!all_text_of(&backup, &key).contains("a secret"));
        // Under the names the web app uses, the unknown fields of a file with the file
        let item = &items_of(&backup, "notes", &key)[0];
        assert_eq!((&item["onlyBinned"], &item["deletionHeld"]), (&json!(true), &json!(true)));
        assert!(item["extra"].is_string() && item["attachments"][0]["extra"].is_string());
        assert!(items_of(&backup, "versions", &key).iter().any(|version| version["attachments"][0]["extra"].is_string()));

        let restored = empty_database();
        assert_eq!(restore_with(&restored, &backup, &password).failed, 0);
        let conn = restored.connection();
        let read = NoteRepository::new(conn).get(&note.id, &key).unwrap().unwrap();
        assert_eq!((read.only_binned, read.deleted_elsewhere, read.extra), (true, true, extra.clone()));
        let read = NoteVersionRepository::new(conn).get_version_with_key(OTHER_ID, &key).unwrap().unwrap();
        assert_eq!((read.content_hash, read.parent_hash, read.extra), (version.content_hash, version.parent_hash, extra));
        assert_eq!(SavedSearchRepository::new(conn).sync_state(&search.id, &key).unwrap().unwrap(), state);
    }

    /// Unknown fields that won't open are no reason to lose the note.
    #[test]
    fn a_damaged_extra_costs_only_itself() {
        let (db, key, password) = envelope_vault();
        add_full_note(&db, &key);
        for damaged in [json!("damaged"), json!({ "not": "text" })] {
            let backup = with_notes(create_backup(&db, &key, None).unwrap(), &key, |note| {
                note["extra"] = damaged.clone();
                for attachment in note["attachments"].as_array_mut().unwrap() {
                    attachment["extra"] = damaged.clone();
                }
            });

            let restored = empty_database();
            restore_with(&restored, &backup, &password);

            let notes = notes_in(&restored, &key);
            assert_eq!(notes.len(), 2);
            assert!(notes.iter().all(|note| note.extra.is_empty()));
            assert_eq!(notes.iter().map(|note| note.attachments.len()).sum::<usize>(), 1);
        }
    }

    /// Nothing is added for a vault that hasn't joined, but the mark.
    #[test]
    fn a_backup_says_nothing_of_sealed_sync_where_there_is_nothing_to_say() {
        let (db, key, _) = envelope_vault();
        add_full_note(&db, &key);
        crate::repository::SavedSearchRepository::new(db.connection()).create("Work", "#work", &key).unwrap();
        let backup = create_backup(&db, &key, None).unwrap();

        for item in ["notes", "versions", "saved_searches"].iter().flat_map(|kind| items_of(&backup, kind, &key)) {
            for field in ["extra", "onlyBinned", "deletionHeld", "lackedToken"] {
                assert!(item.get(field).is_none(), "{field}");
            }
        }
        let search = &items_of(&backup, "saved_searches", &key)[0];
        assert!(["contentHash", "parentHash", "hashChain", "serverHash"].iter().all(|field| search.get(field).is_none()));
    }

    /// A note at version 3 with four versions, newest first: three share the number 3, the
    /// oldest of them from before sealed sync, and one has 1.
    fn vault_with_shared_numbers() -> (Database, [u8; 32], String, Note, Vec<NoteVersion>) {
        let (db, key, password) = envelope_vault();
        let note = Note { version: 3, ..Note::new("Now".to_string()) };
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let repo = NoteVersionRepository::new(db.connection());
        repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();
        let made = repo.get_version(&note.id, 3, &key).unwrap().unwrap();
        db.connection().execute("DELETE FROM note_versions", []).unwrap();

        let uuid = || uuid::Uuid::new_v4().to_string();
        for (version_key, version, day) in [
            (format!("{}:1", note.id), 1, 1), (format!("{}:3", note.id), 3, 2), (uuid(), 3, 3), (uuid(), 3, 4),
        ] {
            repo.insert_version_from_sync(&NoteVersion {
                version_key,
                version,
                created_at: format!("2026-01-0{day}T00:00:00Z").parse().unwrap(),
                content: format!("Day {day}"),
                content_hash: Some(format!("token-{day}")),
                ..made.clone()
            }, &key).unwrap();
        }
        let versions = repo.get_versions_for_note(&note.id, &key).unwrap();
        (db, key, password, note, versions)
    }

    /// Another client restoring it would send it under a number.
    #[test]
    fn a_version_only_this_device_has_is_not_in_a_backup() {
        let (db, key, _, mut note, _) = vault_with_shared_numbers();
        let before = items_of(&create_backup(&db, &key, None).unwrap(), "versions", &key);
        let versions = NoteVersionRepository::new(db.connection());
        // The oldest with its number, had it been counted
        note.content = "Only here".to_string();
        let made = versions.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap().unwrap();
        db.connection().execute(
            "UPDATE note_versions SET created_at = '2025-01-01T00:00:00Z' WHERE version_key = ?1", [&made],
        ).unwrap();

        let after = items_of(&create_backup(&db, &key, None).unwrap(), "versions", &key);

        let named = |items: &[Value]| -> Vec<(Value, Value)> {
            items.iter().map(|item| (item["versionKey"].clone(), item["versionId"].clone())).collect()
        };
        assert_eq!(named(&after), named(&before));
        assert_eq!(versions.get_versions_for_note(&note.id, &key).unwrap().len(), before.len() + 1);
    }

    /// Released clients look a version up by its number.
    #[test]
    fn versions_in_a_backup_go_by_a_number_of_their_own() {
        let (db, key, _, note, versions) = vault_with_shared_numbers();

        let backup = create_backup(&db, &key, None).unwrap();

        let items = items_of(&backup, "versions", &key);
        let written: Vec<(i64, Option<&str>)> = items.iter()
            .map(|item| {
                let number = item["version"].as_i64().unwrap();
                assert_eq!(item["versionKey"], format!("{}:{number}", note.id));
                (number, item.get("versionId").and_then(Value::as_str))
            })
            .collect();
        assert_eq!(written, [
            (5, Some(versions[0].version_key.as_str())), (4, Some(versions[1].version_key.as_str())), (3, None), (1, None),
        ]);
        // The vault is as it was
        let numbers: Vec<i32> = NoteVersionRepository::new(db.connection()).get_versions_for_note(&note.id, &key).unwrap()
            .iter().map(|version| version.version).collect();
        assert_eq!(numbers, [3, 3, 3, 1]);
    }

    #[test]
    fn versions_come_back_with_their_ids_hashes_and_order() {
        let (db, key, password, note, versions) = vault_with_shared_numbers();
        let backup = create_backup(&db, &key, None).unwrap();

        let restored = empty_database();
        assert_eq!(restore_with(&restored, &backup, &password).versions, 4);

        let read = NoteVersionRepository::new(restored.connection()).get_versions_for_note(&note.id, &key).unwrap();
        let history = |versions: &[NoteVersion]| -> Vec<(String, Option<String>, String)> {
            versions.iter()
                .map(|version| (version.version_key.clone(), version.content_hash.clone(), version.content.clone()))
                .collect()
        };
        assert_eq!(history(&read), history(&versions));

        // Again, into a vault that has them, adds nothing
        assert_eq!(restore_with(&restored, &backup, &password).versions, 0);
    }

    /// Released clients take a version with the note's number for a copy of the note as it is.
    #[test]
    fn a_version_is_not_moved_to_the_notes_own_number() {
        let (db, _, _, _, versions) = vault_with_shared_numbers();
        drop(db);
        let numbered = |numbers: &[i32]| -> Vec<NoteVersion> {
            numbers.iter().map(|&version| NoteVersion { version, ..versions[0].clone() }).collect()
        };

        assert_eq!(numbers_for_backup(&numbered(&[2, 2]), 3), [4, 2]);
        assert_eq!(numbers_for_backup(&numbered(&[2, 2]), 2), [3, 2]);
        assert_eq!(numbers_for_backup(&numbered(&[3, 2, 1]), 3), [3, 2, 1]);
    }

    /// Only what shares a number moves, whatever that does to the order.
    #[test]
    fn a_version_with_a_number_to_itself_keeps_it() {
        let (_, _, _, _, versions) = vault_with_shared_numbers();
        let numbered = |numbers: &[i32]| -> Vec<NoteVersion> {
            numbers.iter().map(|&version| NoteVersion { version, ..versions[0].clone() }).collect()
        };

        assert_eq!(numbers_for_backup(&numbered(&[5, 3, 2, 2, 1]), 5), [5, 3, 4, 2, 1]);
    }

    /// Neither gets it, though it would only do for one of them.
    #[test]
    fn a_version_id_on_versions_of_two_notes_is_ignored() {
        let (one, two) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let item = |note: &str, number: i32| json!({
            "versionKey": format!("{note}:{number}"), "noteId": note, "version": number, "versionId": format!("{one}:9"),
        });

        assert_eq!(own_version_ids(&[item(&one, 1), item(&two, 1)]), [None, None]);
    }

    #[test]
    fn a_version_id_that_makes_no_sense_is_ignored() {
        let (note, other) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let (good, twice) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let item = |number: i32, id: Value| json!({
            "versionKey": format!("{note}:{number}"), "noteId": note, "version": number, "versionId": id,
        });

        let ids = own_version_ids(&[
            item(1, json!(good)),
            item(2, json!("nonsense")),
            item(3, json!(7)),
            item(4, json!(format!("{other}:1"))),
            item(5, json!(twice)),
            item(6, json!(twice)),
            // Its id is that of one that has to go by its versionKey
            item(7, json!(format!("{note}:2"))),
            // And its id in turn is that of the one above
            item(8, json!(format!("{note}:7"))),
            // Free, as the first goes by its id
            item(9, json!(format!("{note}:1"))),
            item(10, Value::Null),
            // As iOS names a version it keeps to itself
            item(11, json!(format!("{note}:local:{other}"))),
            item(12, json!(format!("{note}:{}", "9".repeat(200)))),
            item(13, json!(format!("{note}:line\nbreak"))),
        ]);

        let mut expected = vec![None; 13];
        expected[0] = Some(good);
        expected[8] = Some(format!("{note}:1"));
        expected[10] = Some(format!("{note}:local:{other}"));
        assert_eq!(ids, expected);
    }
}
