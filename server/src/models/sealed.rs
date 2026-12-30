//! Types for sealed sync, where the server stores what it can't read.

use serde::Serialize;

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
}
