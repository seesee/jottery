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

/// Why a device's notes password isn't the account's
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordCase {
    /// Another device has changed it
    ChangedElsewhere,
    /// It doesn't open the server's wrapped key, and nobody knows why
    CannotOpen,
    /// No password opens that
    Damaged,
}

/// How many of its own wrappings a device knows again
const OWN_WRAPPINGS: u32 = 20;

/// A sync key wrapped with a password that the server hasn't got yet
#[derive(Clone, PartialEq, Eq)]
pub struct OwedKey {
    pub vault: VaultRef,
    pub wrapped_key: String,
    /// The wrapped key that it may take the place of. None for whichever is there
    pub key_updated_at: Option<String>,
}

fn hash_of(wrapped_key: &str) -> String {
    CryptoService::new().hash(wrapped_key)
}

/// What a key was made for
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPurpose {
    /// An empty account's first key, which takes no move
    First,
    /// For an account from before sealed sync
    Upgrade,
    /// For a sealed account, in place of the key that it has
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

    pub(super) fn of(name: &str) -> Option<Self> {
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

    /// Remember a key of a vault that this device has wrapped with its own password. This goes before
    /// sending it, in one transaction with what it is sent for. One that it knows already is the last
    /// one again.
    ///
    /// Never one that was wrapped with any other password: what is remembered and doesn't open is
    /// taken for an older one of this device's, and wrapped again with the password of now.
    pub fn remember_wrapping(&self, vault: &VaultRef, wrapped_key: &str) -> Result<()> {
        let hash = hash_of(wrapped_key);
        self.conn.execute("DELETE FROM own_wrappings WHERE hash = ?1", params![hash])?;
        self.conn.execute(
            "INSERT INTO own_wrappings (generation, key_id, hash) VALUES (?1, ?2, ?3)",
            params![i64::try_from(vault.generation)?, vault.key_id, hash],
        )?;
        self.conn.execute(
            "DELETE FROM own_wrappings WHERE number NOT IN (SELECT number FROM own_wrappings ORDER BY number DESC LIMIT ?1)",
            params![OWN_WRAPPINGS],
        )?;
        Ok(())
    }

    /// Whether a wrapped key is one of the last that this device made. Another is another device's.
    pub fn is_own_wrapping(&self, wrapped_key: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM own_wrappings WHERE hash = ?1)", params![hash_of(wrapped_key)], |row| row.get(0),
        )?)
    }

    /// Whether it's the very last one that this device made for that vault
    pub fn is_last_wrapping(&self, vault: &VaultRef, wrapped_key: &str) -> Result<bool> {
        let last: Option<String> = self.conn
            .query_row(
                "SELECT hash FROM own_wrappings WHERE generation = ?1 AND key_id = ?2 ORDER BY number DESC LIMIT 1",
                params![i64::try_from(vault.generation)?, vault.key_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(last.is_some_and(|last| last == hash_of(wrapped_key)))
    }

    /// Store what the server is to hold from now on for a vault, in place of what it was owed before.
    pub fn owe_key(&self, vault: &VaultRef, wrapped_key: &str, key_updated_at: Option<&str>) -> Result<()> {
        self.remember_wrapping(vault, wrapped_key)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO owed_keys (generation, key_id, wrapped_key, key_updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![i64::try_from(vault.generation)?, vault.key_id, wrapped_key, key_updated_at],
        )?;
        Ok(())
    }

    pub fn owed_key(&self, vault: &VaultRef) -> Result<Option<OwedKey>> {
        Ok(self.conn
            .query_row(
                "SELECT wrapped_key, key_updated_at FROM owed_keys WHERE generation = ?1 AND key_id = ?2",
                params![i64::try_from(vault.generation)?, vault.key_id],
                |row| Ok(OwedKey { vault: vault.clone(), wrapped_key: row.get(0)?, key_updated_at: row.get(1)? }),
            )
            .optional()?)
    }

    /// The same for the vault that this device has joined.
    pub fn owed_to_own_vault(&self) -> Result<Option<OwedKey>> {
        let vault = self.device()?.map(|device| VaultRef { generation: device.generation, key_id: device.key_id });
        vault.map(|vault| self.owed_key(&vault)).transpose().map(Option::flatten)
    }

    /// Whether any is owed, also for a key that is to be the account's
    pub fn owes_keys(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM owed_keys)", [], |row| row.get(0))?)
    }

    /// The server took this wrapped key, and holds it since `at`. One that has come to be owed
    /// meanwhile goes over it. `before` is the time that was stored when it was sent: if another
    /// answer came first, no older one is put back.
    pub fn settle_owed_key(&self, taken: &OwedKey, before: Option<&str>, at: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sealed_sync SET key_updated_at = ?1, password_elsewhere = 0, password_told = 0, key_trouble = NULL, key_damaged = 0
             WHERE generation = ?2 AND key_id = ?3 AND (key_updated_at IS ?4 OR key_updated_at = ?1)",
            params![at, i64::try_from(taken.vault.generation)?, taken.vault.key_id, before],
        )?;
        self.conn.execute("DELETE FROM owed_keys WHERE wrapped_key = ?1", params![taken.wrapped_key])?;
        self.conn.execute(
            "UPDATE owed_keys SET key_updated_at = ?1 WHERE generation = ?2 AND key_id = ?3 AND key_updated_at IS ?4",
            params![at, i64::try_from(taken.vault.generation)?, taken.vault.key_id, taken.key_updated_at],
        )?;
        Ok(())
    }

    /// The server holds one that this device made earlier, since `at`, so this one may go over it.
    pub fn owe_over_earlier(&self, owed: &OwedKey, at: &str) -> Result<()> {
        self.conn.execute("UPDATE owed_keys SET key_updated_at = ?1 WHERE wrapped_key = ?2", params![at, owed.wrapped_key])?;
        Ok(())
    }

    /// Nothing is to be sent any more. If that is because another device changed the password,
    /// `is_password_elsewhere` says whether to another one, of which the user is still to hear.
    pub fn drop_owed_key(&self, owed: &OwedKey, is_password_elsewhere: Option<bool>) -> Result<()> {
        let dropped = self.conn.execute("DELETE FROM owed_keys WHERE wrapped_key = ?1", params![owed.wrapped_key])?;
        match is_password_elsewhere {
            Some(is_elsewhere) if dropped > 0 => self.set_password_elsewhere(is_elsewhere),
            _ => Ok(()),
        }
    }

    /// Whether the account has another password than this vault. If so, that is news.
    fn set_password_elsewhere(&self, is_elsewhere: bool) -> Result<()> {
        self.conn.execute("UPDATE sealed_sync SET password_elsewhere = ?1, password_told = 0, key_trouble = NULL", params![is_elsewhere])?;
        Ok(())
    }

    /// The server's wrapped key of a vault has opened with this vault's password, so they're the same.
    pub fn see_same_password(&self, vault: &VaultRef) -> Result<()> {
        self.conn.execute(
            "UPDATE sealed_sync SET password_elsewhere = 0, password_told = 0, key_trouble = NULL
             WHERE generation = ?1 AND key_id = ?2",
            params![i64::try_from(vault.generation)?, vault.key_id],
        )?;
        Ok(())
    }

    /// The server's wrapped key of a vault doesn't open with this vault's password, and nobody has said
    /// before that another device had changed that: this is known only once, and says more.
    pub fn see_trouble(&self, vault: &VaultRef, is_damaged: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE sealed_sync
             SET key_trouble = CASE WHEN ?3 THEN 'damaged' WHEN password_elsewhere = 1 AND key_trouble IS NULL THEN NULL ELSE 'cannotOpen' END,
                 password_elsewhere = 1
             WHERE generation = ?1 AND key_id = ?2",
            params![i64::try_from(vault.generation)?, vault.key_id, is_damaged],
        )?;
        Ok(())
    }

    /// Why this vault's password isn't the account's, for as long as it isn't
    pub fn password_case(&self) -> Result<Option<PasswordCase>> {
        let trouble: Option<Option<String>> = self.conn
            .query_row("SELECT key_trouble FROM sealed_sync WHERE password_elsewhere = 1", [], |row| row.get(0))
            .optional()?;
        Ok(trouble.map(|trouble| match trouble.as_deref() {
            None => PasswordCase::ChangedElsewhere,
            Some("damaged") => PasswordCase::Damaged,
            Some(_) => PasswordCase::CannotOpen,
        }))
    }

    /// Nothing is to be sent to a vault any more, whatever that is by now.
    pub fn drop_owed_to(&self, vault: &VaultRef) -> Result<()> {
        self.conn.execute(
            "DELETE FROM owed_keys WHERE generation = ?1 AND key_id = ?2", params![i64::try_from(vault.generation)?, vault.key_id],
        )?;
        Ok(())
    }

    /// This device has joined a vault. `is_own_password` says whether the server's wrapped key opens
    /// with this vault's password. Otherwise the two differ, unless a change is still to be sent.
    pub fn settle_password(&self, vault: &VaultRef, is_own_password: bool) -> Result<()> {
        if is_own_password {
            return self.drop_owed_to(vault);
        }
        if self.owed_key(vault)?.is_none() {
            self.set_password_elsewhere(true)?;
        }
        Ok(())
    }

    /// Whether the account has another password than this vault, as far as is known. It stays so once
    /// the user has been told.
    pub fn has_other_password(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM sealed_sync WHERE password_elsewhere = 1)", [], |row| row.get(0))?)
    }

    /// Whether the user is still to be told that another device has changed the password. This is
    /// for telling them: it's said once.
    pub fn take_password_elsewhere(&self) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE sealed_sync SET password_told = 1 WHERE password_elsewhere = 1 AND password_told = 0 AND key_trouble IS NULL", [],
        )? > 0)
    }

    /// The password has been changed, and the sync key couldn't be wrapped with it. One wrapped with
    /// a password from between isn't to be sent any more.
    pub fn mark_key_damaged(&self) -> Result<()> {
        self.conn.execute("UPDATE sealed_sync SET key_damaged = 1", [])?;
        self.conn.execute("DELETE FROM owed_keys WHERE (generation, key_id) IN (SELECT generation, key_id FROM sealed_sync)", [])?;
        Ok(())
    }

    /// Whether the server's wrapped key still opens only with a password from before, as this
    /// device's copy of the key is damaged. Joining anew mends that.
    #[allow(dead_code)] // For that repair
    pub fn is_key_damaged(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM sealed_sync WHERE key_damaged = 1)", [], |row| row.get(0))?)
    }

    // ------------------------------------------------------------ A key that is to be

    /// Store a key before anything is sent under it, in place of any before it. The record of what
    /// that one's move had read goes with it. `remember_wrapping` goes in the same transaction.
    ///
    /// False if there is one for the same move: another copy of the program can have got it where a disk knows
    /// no locks, and may have sent something under it.
    pub fn save_pending_key(&self, pending: &PendingKey, local_key: &[u8; 32]) -> Result<bool> {
        let crypto = CryptoService::new();
        let stored = serde_json::to_string(&crypto.wrap_master_key(local_key, pending.sync_key.as_slice())?)?;
        atomically(self.conn, || {
            let is_taken: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM pending_key WHERE user_id = ?1 AND move_id = ?2)", params![pending.user_id, pending.move_id], |row| row.get(0),
            )?;
            if is_taken {
                return Ok(false);
            }
            self.forget_move()?;
            self.conn.execute(
                "INSERT INTO pending_key (id, user_id, purpose, sync_key, key_id, generation, move_id) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    pending.user_id, pending.purpose.as_str(), stored, pending.key_id(), i64::try_from(pending.generation)?, pending.move_id,
                ],
            )?;
            self.forget_keys_owed_to_nobody()?;
            Ok(true)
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

    /// The vault that the pending key is for, of this device's account. That it's stored doesn't say
    /// that it opens.
    pub fn vault_to_come(&self) -> Result<Option<VaultRef>> {
        Ok(self.conn
            .query_row(
                "SELECT generation, key_id FROM pending_key WHERE user_id = (SELECT user_id FROM sync_metadata WHERE id = 1)",
                [],
                |row| Ok(VaultRef { generation: row.get::<_, i64>(0)?.try_into().map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, 0))?, key_id: row.get(1)? }),
            )
            .optional()?)
    }

    pub fn forget_pending_key(&self) -> Result<()> {
        self.forget_move()?;
        self.forget_keys_owed_to_nobody()
    }

    fn forget_move(&self) -> Result<()> {
        self.conn.execute("DELETE FROM pending_key", [])?;
        self.conn.execute("DELETE FROM move_items", [])?;
        Ok(())
    }

    /// What is owed is for the key that this device has joined with, or for the pending one.
    fn forget_keys_owed_to_nobody(&self) -> Result<()> {
        self.conn.execute(
            "DELETE FROM owed_keys WHERE (generation, key_id) NOT IN (
                 SELECT generation, key_id FROM sealed_sync UNION SELECT generation, key_id FROM pending_key
             )",
            [],
        )?;
        Ok(())
    }

    /// The pending key has become the account's, or lost its purpose. A change of password that
    /// the server hasn't heard of is still owed to the key that this device joins with, over the
    /// wrapped key that it came from.
    pub(super) fn turn_to_joined_key(&self, key_updated_at: Option<&str>) -> Result<()> {
        self.forget_pending_key()?;
        self.conn.execute("UPDATE owed_keys SET key_updated_at = ?1 WHERE key_updated_at IS NULL", params![key_updated_at])?;
        Ok(())
    }

    /// Everything here that is only good for the connection, which ends, once the joining is gone
    pub(super) fn forget_keys(&self) -> Result<()> {
        self.conn.execute("DELETE FROM own_wrappings", [])?;
        self.forget_pending_key()
    }
}
