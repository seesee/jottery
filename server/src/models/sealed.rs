//! Types for sealed sync, where the server stores what it can't read.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Where an account stands on sealed sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(rename_all = "lowercase")]
pub enum VaultState {
    /// It holds notes or a key in the old format, which have to be converted.
    Legacy,
    /// It holds nothing, and has no key yet.
    Empty,
    /// It has a key, and syncs sealed items.
    Ready,
}

/// An account's sealed vault. The key fields are all `None` until it is ready.
///
/// Deliberately not `Debug`, so that a `{:?}` can't log the wrapped key or key id.
#[derive(Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Vault {
    pub state: VaultState,
    pub generation: i64,
    pub key_id: Option<String>,
    pub wrapped_key: Option<String>,
    pub key_updated_at: Option<String>,
}

/// A move in progress, as told to each of the account's devices.
#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct MoveInfo {
    /// The name of the device doing it; `None` if that device has been removed.
    pub device: Option<String>,
    pub started_at: String,
    pub last_activity: String,
    /// Whether the device asking is the one doing it.
    pub mine: bool,
}

/// The reply to `GET /api/v2/vault`.
#[derive(Serialize)]
pub struct VaultResponse {
    #[serde(flatten)]
    pub vault: Vault,
    #[serde(rename = "move")]
    pub in_progress: Option<MoveInfo>,
    /// Whether an account may get a sealed vault here, or a new key for the one it has.
    #[serde(rename = "sealedSync")]
    pub sealed_sync: bool,
}

/// Anything synced, as it is pushed, stored and pulled. All but `data` is for the
/// server's own use: a client believes only what is sealed.
///
/// Deliberately not `Debug`, so that a `{:?}` can't log the sealed data.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedItem {
    /// `note`, `version`, `search`, or a kind this server has never heard of.
    pub kind: String,
    pub id: String,
    /// The note a version belongs to.
    pub note_id: Option<String>,
    pub rev: String,
    /// Earlier revisions, newest first.
    pub ancestors: Vec<String>,
    /// Ids of the files it refers to.
    pub blobs: Vec<String>,
    /// Deleted for good.
    pub gone: bool,
    /// Base64.
    pub data: String,
}

/// An item in a copy being prepared, for the device to see that it has arrived.
#[derive(Serialize, sqlx::FromRow)]
pub struct PreparedItem {
    pub kind: String,
    pub id: String,
    pub rev: String,
}

/// What an item is known by. No two of an account's have the same kind and id.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::FromRow)]
pub struct ItemName {
    pub kind: String,
    pub id: String,
}

/// What a move leaves out of its copy on purpose. Neither list is checked against what
/// there is, nor against the rules for ids: those of the old format can break them, and
/// could then never be named.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct LeftBehind {
    pub items: HashSet<ItemName>,
    /// Ids of files.
    pub blobs: HashSet<String>,
}

impl LeftBehind {
    /// The bytes that the longer of the two lists takes.
    pub fn longest_list(&self) -> usize {
        let items: usize = self.items.iter().map(|item| item.kind.len() + item.id.len()).sum();
        let blobs: usize = self.blobs.iter().map(String::len).sum();
        items.max(blobs)
    }
}

/// What a copy lacks, and wasn't said to be left behind.
#[derive(Serialize)]
pub struct Absent {
    pub items: Vec<ItemName>,
    pub blobs: Vec<String>,
}

impl Absent {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.blobs.is_empty()
    }
}

/// Which vault a request means. It is refused unless both are the account's.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultQuery {
    pub generation: i64,
    pub key_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedPushRequest {
    pub generation: i64,
    pub key_id: String,
    pub items: Vec<SealedItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedPushResponse {
    /// Stored, or held already.
    pub accepted: Vec<AcceptedItem>,
    /// Not built on the server's copy.
    pub rejected: Vec<RejectedItem>,
    /// Versions of a note that the server lacks or that is deleted.
    pub skipped: Vec<SkippedItem>,
    /// Files that the accepted items name and the server doesn't hold.
    pub missing_blobs: Vec<String>,
}

#[derive(Serialize)]
pub struct AcceptedItem {
    pub kind: String,
    pub id: String,
    pub rev: String,
}

#[derive(Serialize)]
pub struct RejectedItem {
    pub kind: String,
    pub id: String,
    /// The server's copy. Absent, as is `ancestor`, once the reply holds as much as
    /// it may: the client then asks for the item, or pushes this one again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<SealedItem>,
    /// The newest stored version that both sides are built on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ancestor: Option<SealedItem>,
}

#[derive(Serialize)]
pub struct SkippedItem {
    pub kind: String,
    pub id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedPullRequest {
    pub generation: i64,
    pub key_id: String,
    /// The last page's `nextCursor`, or an empty one to start from the beginning.
    pub cursor: String,
    pub limit: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedPullResponse {
    pub items: Vec<SealedItem>,
    pub next_cursor: String,
    pub has_more: bool,
    /// How many items are left after this page.
    pub remaining: i64,
    pub inbox_count: i64,
}
