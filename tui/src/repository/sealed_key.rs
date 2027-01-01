//! What a device keeps about the keys of sealed accounts beside the one it has joined: the
//! highest generation seen of each, a new wrapping that the server is owed after a change of
//! password, and a key that isn't the account's yet.
//!
//! None of it is in a backup or an export, and nothing here says a key in an error.

use anyhow::{Context, Result};
use rusqlite::{params, OptionalExtension};
use zeroize::Zeroizing;

use super::atomically;
use super::sealed::SealedSyncRepository;
use crate::crypto::sealed::SyncKeys;
use crate::crypto::{CryptoService, EncryptedData};
use crate::sealed_client::VaultRef;

/// What this device remembers of an account, whether or not it's in it now
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KnownAccount {
    /// 0 for none
    pub highest_generation: u64,
    pub has_joined: bool,
}

/// The sync key wrapped with a password that the server hasn't got yet
#[derive(Clone, PartialEq, Eq)]
pub struct OwedKey {
    pub vault: VaultRef,
    pub wrapped_key: String,
    /// The wrapped key that it may take the place of. None for whichever is there
    pub key_updated_at: Option<String>,
    /// Hashes of what was owed before it, and may have arrived without a reply
    earlier: Vec<String>,
}

impl OwedKey {
    /// Whether the server's wrapped key is one that this device owed it before this one
    pub fn follows(&self, wrapped_key: &str) -> bool {
        self.earlier.contains(&hash_of(wrapped_key))
    }
}

fn hash_of(wrapped_key: &str) -> String {
    CryptoService::new().hash(wrapped_key)
}

/// What a key was made for
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPurpose {
    /// An empty account's first key, which takes no move
    First,
    #[allow(dead_code)] // For moving an account
    Upgrade,
    #[allow(dead_code)] // The same
    Replace,
}

impl KeyPurpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Upgrade => "upgrade",
            Self::Replace => "replace",
        }
    }

    fn of(name: &str) -> Option<Self> {
        [Self::First, Self::Upgrade, Self::Replace].into_iter().find(|purpose| purpose.as_str() == name)
    }
}

/// A key that isn't known to be the account's yet
pub struct PendingKey {
    pub user_id: String,
    pub purpose: KeyPurpose,
    pub sync_key: Zeroizing<[u8; 32]>,
    /// The one it is, or was last, sent for
    pub generation: u64,
    /// None for a first key
    pub move_id: Option<String>,
}

impl PendingKey {
    pub fn key_id(&self) -> String {
        SyncKeys::derive(&self.sync_key).key_id().to_string()
    }
}

impl SealedSyncRepository<'_> {
    // ------------------------------------------------------------ Accounts

    pub fn known_account(&self, user_id: &str) -> Result<KnownAccount> {
        let known = self.conn
            .query_row("SELECT generation, joined FROM sealed_accounts WHERE user_id = ?1", params![user_id], |row| {
                Ok(KnownAccount {
                    highest_generation: row.get::<_, i64>(0)?.try_into().map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, 0))?,
                    has_joined: row.get::<_, i32>(1)? != 0,
                })
            })
            .optional()?;
        Ok(known.unwrap_or_default())
    }

    /// The highest generation this device has ever seen of an account, 0 for none.
    #[allow(dead_code)] // For deleting the server's notes, which names it
    pub fn seen_generation(&self, user_id: &str) -> Result<u64> {
        Ok(self.known_account(user_id)?.highest_generation)
    }

    /// Remember a generation that this device has checked itself, unless a higher one was seen
    /// before. What a server only says it is doesn't count: the highest is never lowered.
    pub fn see_generation(&self, user_id: &str, generation: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sealed_accounts (user_id, generation) VALUES (?1, ?2)
             ON CONFLICT (user_id) DO UPDATE SET generation = MAX(generation, excluded.generation)",
            params![user_id, i64::try_from(generation)?],
        )?;
        Ok(())
    }

    /// The same of one that this device joins.
    pub(super) fn see_joined(&self, user_id: &str, generation: u64) -> Result<()> {
        self.see_generation(user_id, generation)?;
        self.conn.execute("UPDATE sealed_accounts SET joined = 1 WHERE user_id = ?1", params![user_id])?;
        Ok(())
    }

    /// The account that this device is connected to. None for an old connection, which didn't say.
    pub fn user_id(&self) -> Result<Option<String>> {
        let id: Option<Option<String>> = self.conn
            .query_row("SELECT user_id FROM sync_metadata WHERE id = 1", [], |row| row.get(0))
            .optional()?;
        Ok(id.flatten())
    }

    // ------------------------------------------------------------ The wrapped key of the account

    /// The server's time of the wrapped key, as it last gave it. None if it hasn't yet.
    pub fn key_updated_at(&self) -> Result<Option<String>> {
        let at: Option<Option<String>> = self.conn
            .query_row("SELECT key_updated_at FROM sealed_sync", [], |row| row.get(0))
            .optional()?;
        Ok(at.flatten())
    }

    /// Remember it, if it's of the key that this device holds. `before` is what was stored when the
    /// server was asked: if that has changed since, the answer is late and may be the older one.
    pub fn set_key_updated_at(&self, vault: &VaultRef, before: Option<&str>, at: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sealed_sync SET key_updated_at = ?1 WHERE generation = ?2 AND key_id = ?3 AND key_updated_at IS ?4",
            params![at, i64::try_from(vault.generation)?, vault.key_id, before],
        )?;
        Ok(())
    }

    /// Whether the server's wrapped key is the last one that it took from this device.
    pub fn is_own_wrapped_key(&self, wrapped_key: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sealed_sync WHERE key_taken = ?1)", params![hash_of(wrapped_key)], |row| row.get(0),
        )?)
    }

    /// Store what the server is to hold from now on, in place of what it was owed before.
    pub fn owe_key(&self, vault: &VaultRef, wrapped_key: &str, key_updated_at: Option<&str>) -> Result<()> {
        let mut earlier = Vec::new();
        if let Some(before) = self.owed_key()?.filter(|before| before.vault == *vault) {
            earlier = before.earlier;
            earlier.push(hash_of(&before.wrapped_key));
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO owed_key (id, generation, key_id, wrapped_key, key_updated_at, earlier) VALUES (1, ?1, ?2, ?3, ?4, ?5)",
            params![i64::try_from(vault.generation)?, vault.key_id, wrapped_key, key_updated_at, serde_json::to_string(&earlier)?],
        )?;
        Ok(())
    }

    pub fn owed_key(&self) -> Result<Option<OwedKey>> {
        Ok(self.conn
            .query_row("SELECT generation, key_id, wrapped_key, key_updated_at, earlier FROM owed_key", [], |row| {
                Ok(OwedKey {
                    vault: VaultRef {
                        generation: row.get::<_, i64>(0)?.try_into().map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, 0))?,
                        key_id: row.get(1)?,
                    },
                    wrapped_key: row.get(2)?,
                    key_updated_at: row.get(3)?,
                    earlier: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
                })
            })
            .optional()?)
    }

    /// The server took this wrapped key, and holds it since `at`. One that has come to be owed
    /// meanwhile goes over it. `before` is the time that was stored when it was sent: if another
    /// answer came first, no older one is put back.
    pub fn settle_owed_key(&self, taken: &OwedKey, before: Option<&str>, at: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sealed_sync SET key_updated_at = ?1, key_taken = ?2, password_elsewhere = 0
             WHERE generation = ?3 AND key_id = ?4 AND (key_updated_at IS ?5 OR key_updated_at = ?1)",
            params![at, hash_of(&taken.wrapped_key), i64::try_from(taken.vault.generation)?, taken.vault.key_id, before],
        )?;
        self.conn.execute("DELETE FROM owed_key WHERE wrapped_key = ?1", params![taken.wrapped_key])?;
        self.conn.execute("UPDATE owed_key SET key_updated_at = ?1 WHERE key_updated_at IS ?2", params![at, taken.key_updated_at])?;
        Ok(())
    }

    /// The server holds one that this device owed it earlier, since `at`, so this one may go over it.
    pub fn owe_over_earlier(&self, owed: &OwedKey, at: &str) -> Result<()> {
        self.conn.execute("UPDATE owed_key SET key_updated_at = ?1 WHERE wrapped_key = ?2", params![at, owed.wrapped_key])?;
        Ok(())
    }

    /// Nothing is to be sent any more. If that is because another device changed the password,
    /// the user is still to hear of it.
    pub fn drop_owed_key(&self, owed: &OwedKey, is_password_elsewhere: bool) -> Result<()> {
        let dropped = self.conn.execute("DELETE FROM owed_key WHERE wrapped_key = ?1", params![owed.wrapped_key])?;
        if dropped > 0 && is_password_elsewhere {
            self.conn.execute("UPDATE sealed_sync SET password_elsewhere = 1", [])?;
        }
        Ok(())
    }

    /// Whether the user is still to be told that another device has changed the password.
    pub fn is_password_elsewhere(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM sealed_sync WHERE password_elsewhere = 1)", [], |row| row.get(0))?)
    }

    /// The same, for telling them: it's said once.
    pub fn take_password_elsewhere(&self) -> Result<bool> {
        Ok(self.conn.execute("UPDATE sealed_sync SET password_elsewhere = 0 WHERE password_elsewhere = 1", [])? > 0)
    }

    // ------------------------------------------------------------ A key that is to be

    /// Store a key before anything is sent under it, in place of any before it. The record of what
    /// that one's move had read goes with it.
    pub fn save_pending_key(&self, pending: &PendingKey, local_key: &[u8; 32]) -> Result<()> {
        let crypto = CryptoService::new();
        let stored = serde_json::to_string(&crypto.wrap_master_key(local_key, pending.sync_key.as_slice())?)?;
        atomically(self.conn, || {
            self.forget_pending_key()?;
            self.conn.execute(
                "INSERT INTO pending_key (id, user_id, purpose, sync_key, key_id, generation, move_id) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    pending.user_id, pending.purpose.as_str(), stored, pending.key_id(), i64::try_from(pending.generation)?, pending.move_id,
                ],
            )?;
            Ok(())
        })
    }

    /// The one for this account, if there is one.
    pub fn pending_key(&self, user_id: &str, local_key: &[u8; 32]) -> Result<Option<PendingKey>> {
        type Row = (String, String, i64, Option<String>);
        let row: Option<Row> = self.conn
            .query_row(
                "SELECT purpose, sync_key, generation, move_id FROM pending_key WHERE user_id = ?1",
                params![user_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((purpose, stored, generation, move_id)) = row else {
            return Ok(None);
        };
        let sync_key = serde_json::from_str::<EncryptedData>(&stored).map_err(anyhow::Error::from)
            .and_then(|wrapped| CryptoService::new().unwrap_master_key(local_key, &wrapped))
            .context("The pending key doesn't open with this vault's key")?;
        Ok(Some(PendingKey {
            user_id: user_id.to_string(),
            purpose: KeyPurpose::of(&purpose).context("The pending key is for something unknown")?,
            sync_key: Zeroizing::new(sync_key),
            generation: generation.try_into()?,
            move_id,
        }))
    }

    pub fn pending_key_id(&self, user_id: &str) -> Result<Option<String>> {
        Ok(self.conn
            .query_row("SELECT key_id FROM pending_key WHERE user_id = ?1", params![user_id], |row| row.get(0))
            .optional()?)
    }

    pub fn forget_pending_key(&self) -> Result<()> {
        self.conn.execute("DELETE FROM pending_key", [])?;
        self.conn.execute("DELETE FROM move_items", [])?;
        Ok(())
    }

    /// Everything here that is only good for the joining, or the connection, that ends
    pub(super) fn forget_keys(&self) -> Result<()> {
        self.conn.execute("DELETE FROM owed_key", [])?;
        self.forget_pending_key()
    }
}
