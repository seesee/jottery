//! An account's vault as this device finds it (docs/sync-protocol.md, "The account's state and
//! generation" and "The wrapped key"): the situation that the two are in, the account's first key,
//! and a new wrapping of the key it has.
//!
//! A password is only ever used to wrap or unwrap here. None is stored, and no error or outcome
//! says one, or a key.

use std::rc::Rc;

use anyhow::{Context, Result};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use zeroize::Zeroizing;

use crate::crypto::sealed::{generate_sync_key, unwrap_sync_key, wrap_sync_key, SealedDataError, SyncKeys};
use crate::crypto::CryptoService;
use crate::repository::{atomically, EncryptionRepository};
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sealed_key::{KeyPurpose, OwedKey, PendingKey};
use crate::repository::sync::{AccountConnection, SyncRepository};
use crate::sealed_client::{KeyCondition, SealedClient, SealedSyncError, VaultRef};
use crate::sealed_join_rules::{situation, DeviceState, Situation};
use crate::sealed_replies::{Vault, VaultState};
use crate::sealed_sync::run::{StopReason, SyncStopped};
use crate::ui::operations::sync::{credentials, SyncCancelled, SyncLink};

/// The highest that every client can hold, and that a server takes
const MAX_GENERATION: u64 = (1 << 53) - 1;

/// How many times to send a key that is owed, if it changes meanwhile
const KEY_WRITE_ATTEMPTS: usize = 3;

/// How many times to wrap a key for an account that this device keeps leaving and joining
const WRAP_ATTEMPTS: usize = 3;

// ---------------------------------------------------------------- What comes of it

/// What the server said of the vault, and what that is to this device
#[derive(Debug)]
pub struct Reading {
    pub situation: Situation,
    /// None from a server without version 2
    pub vault: Option<Vault>,
}

/// An account's key, for `sealed_sync::join_account`
#[allow(dead_code)] // Until something joins with one
pub struct AccountKey {
    pub sync_key: Zeroizing<[u8; 32]>,
    pub generation: u64,
    pub key_id: String,
    /// The server's time of the wrapped key that it is from
    pub key_updated_at: Option<String>,
}

impl AccountKey {
    #[allow(dead_code)] // The same
    pub fn of(sync_key: Zeroizing<[u8; 32]>, generation: u64, key_updated_at: Option<String>) -> Self {
        let key_id = SyncKeys::derive(&sync_key).key_id().to_string();
        Self { sync_key, generation, key_id, key_updated_at }
    }
}

impl std::fmt::Debug for AccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AccountKey({}, generation {})", self.key_id, self.generation)
    }
}

/// What came of giving an account its first key
#[allow(dead_code)] // The same
#[derive(Debug)]
pub enum FirstKey {
    /// The account has this device's key, which is still to be joined with
    Stored(AccountKey),
    /// The account has this device's key, but another device that has joined since has changed the
    /// password. That one is needed, so ask for it and call `own_key_or_not`
    NeedsPassword(Reading),
    /// It has another key, or none that this device could find. The reading says what it is
    NotEmpty(Reading),
}

/// What a change of password has come to for the keys that this device holds
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOwed {
    /// It hasn't joined. A key that is to be the account's may be owed all the same, and goes
    /// once this device has joined with it
    NotJoined,
    /// To be sent
    Owed,
    /// The sync key doesn't open here, so nothing could be wrapped
    Damaged,
}

/// What came of the wrapped key that the server was owed
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySent {
    /// It wasn't owed any
    Nothing,
    Stored,
    /// It's still to be sent, as it kept changing here or there
    StillOwed,
    /// Another device has wrapped the key since, so the server has that one's password
    PasswordElsewhere,
    /// The account isn't what this device joined any more
    VaultChanged(Situation),
}

/// Why a sync can't go on in a situation. None if it can.
pub fn reason_to_stop(situation: Situation) -> Option<StopReason> {
    Some(match situation {
        Situation::Current => return None,
        Situation::OldServer => StopReason::OldServer,
        Situation::LowerGeneration => StopReason::LowerGeneration,
        // A key that this device made is still to be joined with, like any other
        Situation::Committed | Situation::NeedsKey => StopReason::NeedsKey,
        Situation::NeedsUpgrade => StopReason::NeedsUpgrade,
        Situation::ServerEmpty | Situation::NewAccount => StopReason::ServerEmpty,
    })
}

// ---------------------------------------------------------------- The wrapped key

/// Open a wrapped key, which has to hold the key that the vault names.
fn open_wrapped(wrapped_key: &str, password: &str, user_id: &str, vault: &VaultRef) -> Result<Zeroizing<[u8; 32]>, SealedDataError> {
    let sync_key = unwrap_sync_key(wrapped_key, password, user_id, vault.generation)?;
    if SyncKeys::derive(&sync_key).key_id() != vault.key_id {
        return Err(SealedDataError::Unreadable);
    }
    Ok(sync_key)
}

/// Which wrapped key a new one is to take the place of
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over<'a> {
    /// The one this device heard of last, or any if it hasn't heard of one
    LastSeen,
    /// The one of this time, which the user was asked about
    #[allow(dead_code)] // For a repair
    Of(&'a str),
}

/// Wrap the keys that this device holds with a password, the account's and one that is to be the
/// account's, and store that as what the server is owed, in one transaction with what `store`
/// stores. Nothing is sent, so nothing is lost if the program ends there. A key that doesn't open
/// keeps nobody from changing a password.
pub fn owe_key(
    conn: &Connection, local_key: &[u8; 32], password: &str, over: Over<'_>, store: impl Fn() -> Result<()>,
) -> Result<KeyOwed> {
    let sealed = SealedSyncRepository::new(conn);
    for _ in 0..WRAP_ATTEMPTS {
        // Another copy of the program can leave the account, or join, while this one wraps
        let (joining, vault, user_id, pending_id) = {
            let _transaction = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let vault = sealed.device()?.map(|device| VaultRef { generation: device.generation, key_id: device.key_id });
            let user_id = sealed.user_id()?;
            let pending_id = user_id.as_deref().map(|id| sealed.pending_key_id(id)).transpose()?.flatten();
            (sealed.joining()?, vault, user_id, pending_id)
        };
        let wrap = |sync_key: &[u8; 32], generation| {
            let user_id = user_id.as_deref().context("This device doesn't know which account it has joined")?;
            anyhow::Ok(wrap_sync_key(sync_key, password, user_id, generation)?)
        };
        let owed = vault.and_then(|vault| {
            let sync_key = sealed.sync_key(local_key).ok().flatten()?;
            Some(wrap(&sync_key, vault.generation).map(|wrapped| (vault, wrapped)))
        }).transpose()?;
        let pending = user_id.as_deref().and_then(|id| sealed.pending_key(id, local_key).ok().flatten());
        let owed_later = pending.map(|pending| {
            let vault = VaultRef { generation: pending.generation, key_id: pending.key_id() };
            wrap(&pending.sync_key, vault.generation).map(|wrapped| (vault, wrapped))
        }).transpose()?;

        let is_stored = atomically(conn, || {
            let has_same_pending = user_id.as_deref().map(|id| sealed.pending_key_id(id)).transpose()?.flatten() == pending_id;
            if sealed.joining()? != joining || !has_same_pending {
                return Ok(false);
            }
            store()?;
            if let Some((vault, wrapped)) = &owed {
                let last_seen = sealed.key_updated_at()?;
                let over = match over {
                    Over::LastSeen => last_seen.as_deref(),
                    Over::Of(at) => Some(at),
                };
                sealed.owe_key(vault, wrapped, over)?;
            } else if joining.is_some() {
                sealed.mark_key_damaged()?;
            }
            if let Some((vault, wrapped)) = &owed_later {
                sealed.owe_key(vault, wrapped, None)?;
            }
            Ok(true)
        })?;
        if is_stored {
            return Ok(match (joining, owed) {
                (None, _) => KeyOwed::NotJoined,
                (Some(_), Some(_)) => KeyOwed::Owed,
                (Some(_), None) => KeyOwed::Damaged,
            });
        }
    }
    anyhow::bail!("This device keeps changing its account")
}

/// What unlocks this vault with the notes password, for telling whether that has been changed
fn local_envelope(conn: &Connection) -> Result<Option<String>> {
    Ok(EncryptionRepository::new(conn).get()?.and_then(|metadata| metadata.local_wrapped_master))
}

// ---------------------------------------------------------------- The account

/// An account that this device is connected to. Whatever it stores, it stores only while this
/// is still the connection.
pub struct AccountVault<'a> {
    pub conn: &'a Connection,
    pub local_key: &'a [u8; 32],
    pub link: &'a SyncLink,
    pub client: Rc<SealedClient>,
    pub connection: AccountConnection,
}

impl<'a> AccountVault<'a> {
    /// The one in the settings, whether or not this device has joined it. This asks the server
    /// nothing. None if there is none, or syncing is off.
    pub fn connected(conn: &'a Connection, local_key: &'a [u8; 32], link: &'a SyncLink) -> Result<Option<Self>> {
        let connected = {
            let _transaction = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let sync = SyncRepository::new(conn);
            let Some(metadata) = sync.get_metadata()?.filter(|metadata| {
                metadata.sync_enabled && metadata.api_key.is_some() && !metadata.sync_endpoint.is_empty()
            }) else {
                return Ok(None);
            };
            drop(metadata);
            (credentials(conn, &CryptoService::new(), local_key)?, sync.connection()?)
        };
        let ((endpoint, api_key), connection) = connected;
        let client = Rc::new(SealedClient::new(&endpoint, &api_key, link.cancelled.clone())?);
        Ok(Some(Self { conn, local_key, link, client, connection }))
    }

    fn sealed(&self) -> SealedSyncRepository<'a> {
        SealedSyncRepository::new(self.conn)
    }

    fn require_connection(&self) -> Result<()> {
        if SyncRepository::new(self.conn).connection()? != self.connection {
            return Err(SyncStopped::from(StopReason::Left).into());
        }
        Ok(())
    }

    fn read<T>(&self, read: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.link.is_cancelled() {
            return Err(SyncCancelled.into());
        }
        let _transaction = Transaction::new_unchecked(self.conn, TransactionBehavior::Deferred).context("The vault can't be read")?;
        self.require_connection()?;
        read()
    }

    fn store<T>(&self, store: impl FnOnce() -> Result<T>) -> Result<T> {
        self.link.write(|| {
            atomically(self.conn, || {
                self.require_connection()?;
                store()
            })
        })
    }

    fn user_id(&self) -> Result<String> {
        self.sealed().user_id()?.context("This device doesn't know which account it's connected to")
    }

    // ------------------------------------------------------------ Where it stands

    /// Ask for the vault, and say what it is to this device. The only place that decides that.
    /// The time of the wrapped key is remembered, and that the account has been sealed. The
    /// generation isn't: one wrong reply would have every later sync refused.
    pub fn read_situation(&self) -> Result<Reading> {
        let before = self.read(|| self.sealed().key_updated_at())?;
        let vault = match self.client.vault() {
            Ok(vault) => Some(vault),
            Err(SealedSyncError::OldServer) => None,
            Err(error) => return Err(error.into()),
        };
        let device = self.read(|| {
            let sealed = self.sealed();
            let joined = sealed.device()?;
            let user_id = sealed.user_id()?;
            let known = user_id.as_deref().map(|id| sealed.known_account(id)).transpose()?.unwrap_or_default();
            let has_synced = SyncRepository::new(self.conn).get_metadata()?.is_some_and(|metadata| metadata.last_sync_at.is_some());
            Ok(DeviceState {
                has_synced: has_synced || known.has_joined || joined.is_some(),
                highest_generation: known.highest_generation,
                pending_key_id: user_id.as_deref().map(|id| sealed.pending_key_id(id)).transpose()?.flatten(),
                generation: joined.as_ref().map(|device| device.generation),
                key_id: joined.map(|device| device.key_id),
            })
        })?;
        if let Some(vault) = &vault {
            self.remember(vault, &device, before.as_deref())?;
        }
        Ok(Reading { situation: situation(vault.as_ref(), &device), vault })
    }

    /// Most syncs find what the last one did, and store nothing.
    fn remember(&self, vault: &Vault, device: &DeviceState, before: Option<&str>) -> Result<()> {
        let VaultState::Ready(key) = &vault.state else {
            return Ok(());
        };
        let sealed = self.sealed();
        let named = VaultRef { generation: vault.generation, key_id: key.key_id.clone() };
        let is_own = device.generation == Some(named.generation) && device.key_id.as_ref() == Some(&named.key_id);
        let is_new_time = is_own && before != Some(key.updated_at.as_str());
        let is_first_seen = device.highest_generation == 0;
        if !is_new_time && !is_first_seen {
            return Ok(());
        }
        self.store(|| {
            self.see_generation(1)?;
            sealed.set_key_updated_at(&named, before, &key.updated_at)
        })
    }

    /// Only for a generation that this device has checked: a key opened for it, or the server took
    /// this device's own for it. 1 says no more than that the account has been sealed.
    fn see_generation(&self, generation: u64) -> Result<()> {
        match self.sealed().user_id()? {
            Some(user_id) => self.sealed().see_generation(&user_id, generation),
            None => Ok(()),
        }
    }

    // ------------------------------------------------------------ The key it has

    /// The key of a vault that is `ready`, by the password that its wrapped key was made with. It
    /// is the key that the vault names, or an error, which is a `SealedDataError` if it's the
    /// wrapped key or the password that is wrong. The wrapped key says itself which generation it
    /// is for, so that is remembered.
    #[allow(dead_code)] // For joining
    pub fn open_account_key(&self, vault: &Vault, password: &str) -> Result<AccountKey> {
        let VaultState::Ready(key) = &vault.state else {
            return Err(SealedDataError::UnsupportedKey.into());
        };
        let user_id = self.read(|| self.user_id())?;
        let named = VaultRef { generation: vault.generation, key_id: key.key_id.clone() };
        let sync_key = open_wrapped(&key.wrapped_key, password, &user_id, &named)?;
        self.store(|| self.see_generation(vault.generation))?;
        self.forget_owed_if_settled(&named, &key.wrapped_key, password, &user_id)?;
        Ok(AccountKey::of(sync_key, vault.generation, Some(key.updated_at.clone())))
    }

    /// The server has this wrapped key, and `password` opens it. Before this device joins with it,
    /// that settles what a change of password has owed it: the server has the new one already, or
    /// another device's, which goes first. What another copy of the program owes it since stays.
    fn forget_owed_if_settled(&self, vault: &VaultRef, wrapped_key: &str, password: &str, user_id: &str) -> Result<()> {
        let sealed = self.sealed();
        let (owed, is_own, has_joined) =
            self.read(|| Ok((sealed.owed_key(vault)?, sealed.is_own_wrapping(wrapped_key)?, sealed.is_joined()?)))?;
        let Some(owed) = owed.filter(|_| !has_joined) else {
            return Ok(());
        };
        if is_own && open_wrapped(&owed.wrapped_key, password, user_id, vault).is_err() {
            return Ok(());
        }
        self.store(|| sealed.drop_owed_key(&owed, false))
    }

    // ------------------------------------------------------------ The first key

    /// Give an empty account a new key, wrapped with the notes password, which the caller has
    /// checked. The key is stored as pending before it's sent. After an error the server may hold
    /// it all the same: this can be called again, and finds out.
    #[allow(dead_code)] // Until a new account is sealed from the start
    pub fn put_first_key(&self, password: &str) -> Result<FirstKey> {
        let reading = self.read_situation()?;
        let Some(generation) = self.read(|| self.first_generation(&reading))? else {
            return self.own_key_or_not(reading, password);
        };
        let (pending, wrapped) = self.pend_first_key(generation, password)?;
        let vault = VaultRef { generation, key_id: pending.key_id() };
        match self.client.put_key(&vault, &wrapped, KeyCondition::First) {
            Ok(at) => {
                self.store(|| self.see_generation(generation))?;
                self.forget_owed_if_settled(&vault, &wrapped, password, &pending.user_id)?;
                Ok(FirstKey::Stored(AccountKey::of(pending.sync_key, generation, Some(at))))
            }
            Err(error) => {
                let is_taken = matches!(error, SealedSyncError::KeyChanged | SealedSyncError::VaultChanged);
                if !is_taken && !error.may_have_taken_effect() {
                    return Err(error.into());
                }
                let Ok(reading) = self.read_situation() else {
                    return Err(error.into()); // The next call finds out
                };
                if matches!(&reading.vault, Some(vault) if vault.state == VaultState::Empty) {
                    return Err(error.into());
                }
                self.own_key_or_not(reading, password)
            }
        }
    }

    /// Store a first key and the hash of its wrapping, for sending it after that. One whose reply
    /// was lost is sent again. A move's is over, as the account is empty.
    fn pend_first_key(&self, generation: u64, password: &str) -> Result<(PendingKey, String)> {
        let sealed = self.sealed();
        for _ in 0..WRAP_ATTEMPTS {
            let (user_id, before) = self.read(|| {
                let user_id = self.user_id()?;
                let before = sealed.pending_key(&user_id, self.local_key)?;
                Ok((user_id, before))
            })?;
            let id_before = before.as_ref().map(PendingKey::key_id);
            let sync_key = before.filter(|pending| pending.purpose == KeyPurpose::First)
                .map_or_else(generate_sync_key, |pending| pending.sync_key);
            let wrapped = wrap_sync_key(&sync_key, password, &user_id, generation)?;
            let pending = PendingKey { user_id, purpose: KeyPurpose::First, sync_key, generation, move_id: None };
            let is_stored = self.store(|| {
                if sealed.pending_key_id(&pending.user_id)? != id_before {
                    return Ok(false); // Another copy of the program is at it too
                }
                sealed.save_pending_key(&pending, self.local_key)?;
                sealed.remember_wrapping(&wrapped)?;
                Ok(true)
            })?;
            if is_stored {
                return Ok((pending, wrapped));
            }
        }
        anyhow::bail!("Another copy of the program keeps making a first key")
    }

    /// The generation for a first key. None if the account isn't empty.
    fn first_generation(&self, reading: &Reading) -> Result<Option<u64>> {
        let Some(vault) = reading.vault.as_ref().filter(|vault| vault.state == VaultState::Empty) else {
            return Ok(None);
        };
        let highest = self.sealed().known_account(&self.user_id()?)?.highest_generation;
        let generation = if highest > vault.generation { highest + 1 } else { vault.generation.max(1) };
        anyhow::ensure!(generation <= MAX_GENERATION, "The account has no generation left");
        Ok(Some(generation))
    }

    /// The account has a key: this device's own, sent before, or another's. That it's its own doesn't
    /// say that the password opens it. What this device wrapped with a password that has been changed
    /// since is wrapped anew. What another device wrapped is left alone: that one changed the
    /// password, and the vault's is needed.
    #[allow(dead_code)] // The same, and for a move whose last reply was lost
    pub fn own_key_or_not(&self, mut reading: Reading, password: &str) -> Result<FirstKey> {
        let sealed = self.sealed();
        for _ in 0..KEY_WRITE_ATTEMPTS {
            let (Situation::Committed, Some(Vault { state: VaultState::Ready(key), generation, .. })) = (reading.situation, &reading.vault) else {
                self.forget_first_key_if_over(reading.situation)?;
                return Ok(FirstKey::NotEmpty(reading));
            };
            let pending = self.read(|| sealed.pending_key(&self.user_id()?, self.local_key))?.context("The pending key is gone")?;
            if pending.generation != *generation {
                return Err(SealedSyncError::UnreadableReply.into()); // It was never sent for that one
            }
            self.store(|| self.see_generation(*generation))?;
            let vault = VaultRef { generation: *generation, key_id: key.key_id.clone() };
            let (at, user_id) = (key.updated_at.clone(), pending.user_id.clone());
            let own_key = |at| FirstKey::Stored(AccountKey::of(pending.sync_key.clone(), vault.generation, Some(at)));
            if open_wrapped(&key.wrapped_key, password, &user_id, &vault).is_ok() {
                self.forget_owed_if_settled(&vault, &key.wrapped_key, password, &user_id)?;
                return Ok(own_key(at));
            }
            let (is_own, envelope) = self.read(|| Ok((sealed.is_own_wrapping(&key.wrapped_key)?, local_envelope(self.conn)?)))?;
            if !is_own {
                return Ok(FirstKey::NeedsPassword(reading));
            }
            // Another copy of the program may have changed the password, and wrapped the key with it
            if !crate::vault::password_matches(self.conn, &CryptoService::new(), password, self.local_key)? {
                return Ok(own_key(at));
            }
            let wrapped = wrap_sync_key(&pending.sync_key, password, &user_id, vault.generation)?;
            let is_current = self.store(|| {
                let is_current = local_envelope(self.conn)? == envelope;
                if is_current {
                    sealed.remember_wrapping(&wrapped)?;
                }
                Ok(is_current)
            })?;
            if !is_current {
                return Ok(own_key(at));
            }
            match self.client.put_key(&vault, &wrapped, KeyCondition::Unchanged(&at)) {
                Ok(at) => {
                    self.forget_owed_if_settled(&vault, &wrapped, password, &user_id)?;
                    return Ok(own_key(at));
                }
                Err(SealedSyncError::KeyChanged | SealedSyncError::VaultChanged) => reading = self.read_situation()?,
                Err(error) => return Err(error.into()),
            }
        }
        Err(SealedSyncError::KeyChanged.into())
    }

    /// A first key never will be the account's once that has another, or none. A server that is old
    /// or behind may have it all the same, and a move has a record of its own.
    fn forget_first_key_if_over(&self, situation: Situation) -> Result<()> {
        match situation {
            Situation::NeedsKey | Situation::NeedsUpgrade | Situation::ServerEmpty | Situation::NewAccount => {}
            Situation::Committed | Situation::Current | Situation::LowerGeneration | Situation::OldServer => return Ok(()),
        }
        self.store(|| match self.sealed().pending_key(&self.user_id()?, self.local_key)? {
            Some(pending) if pending.purpose == KeyPurpose::First => self.sealed().forget_pending_key(),
            _ => Ok(()),
        })
    }

    // ------------------------------------------------------------ Another password

    /// Wrap the account's key, which this device holds, with the notes password, and have the
    /// server hold that. What can't be sent now goes with the next sync.
    #[allow(dead_code)] // For the repair of a wrapped key that the password doesn't open
    pub fn rewrap_sync_key(&self, password: &str, over: Over<'_>) -> Result<KeySent> {
        let owed = owe_key(self.conn, self.local_key, password, over, || {
            self.require_connection()?;
            anyhow::ensure!(self.sealed().is_joined()?, "This device hasn't joined the account");
            Ok(())
        })?;
        anyhow::ensure!(owed == KeyOwed::Owed, "The sync key doesn't open with this vault's key");
        self.send_owed_key(Some(password))
    }

    /// Send the wrapped key that the server is owed, if there is one. After an error it still is.
    /// With the password that it was wrapped with, if that is at hand, it can be told that another
    /// device has set the same one.
    pub fn send_owed_key(&self, password: Option<&str>) -> Result<KeySent> {
        let sealed = self.sealed();
        let mut done = KeySent::Nothing;
        for _ in 0..KEY_WRITE_ATTEMPTS {
            let (owed, before) = self.read(|| Ok((sealed.owed_to_own_vault()?, sealed.key_updated_at()?)))?;
            let Some(owed) = owed else {
                return Ok(done);
            };
            let condition = owed.key_updated_at.as_deref().map_or(KeyCondition::Replace, KeyCondition::Unchanged);
            match self.client.put_key(&owed.vault, &owed.wrapped_key, condition) {
                Ok(at) => {
                    self.store(|| sealed.settle_owed_key(&owed, before.as_deref(), &at))?;
                    done = KeySent::Stored;
                }
                Err(refusal @ (SealedSyncError::KeyChanged | SealedSyncError::VaultChanged)) => {
                    match self.after_refusal(&owed, refusal, password)? {
                        KeySent::Stored => done = KeySent::Stored,
                        KeySent::StillOwed => {}
                        refused => return Ok(refused),
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        // The rest goes with the next sync
        Ok(if self.read(|| sealed.owed_to_own_vault())?.is_some() { KeySent::StillOwed } else { done })
    }

    /// The server didn't take it. That can be because it has it, from a request whose reply was
    /// lost. `StillOwed` if it's to be sent again.
    fn after_refusal(&self, owed: &OwedKey, refusal: SealedSyncError, password: Option<&str>) -> Result<KeySent> {
        let sealed = self.sealed();
        let reading = self.read_situation()?;
        let key = match (reading.situation, reading.vault.map(|vault| vault.state)) {
            (Situation::Current, Some(VaultState::Ready(key))) => key,
            // The server may yet come back to what it was
            (situation @ (Situation::LowerGeneration | Situation::OldServer), _) => return Ok(KeySent::VaultChanged(situation)),
            (situation, _) => {
                self.store(|| sealed.drop_owed_key(owed, false))?;
                return Ok(KeySent::VaultChanged(situation));
            }
        };
        if key.wrapped_key == owed.wrapped_key {
            self.store(|| sealed.settle_owed_key(owed, Some(&key.updated_at), &key.updated_at))?;
            return Ok(KeySent::Stored);
        }
        if self.read(|| sealed.is_own_wrapping(&key.wrapped_key))? {
            self.store(|| sealed.owe_over_earlier(owed, &key.updated_at))?;
            return Ok(KeySent::StillOwed);
        }
        // It's what this device joined all the same, or the key that it asked to go over
        if refusal == SealedSyncError::VaultChanged || owed.key_updated_at.as_ref() == Some(&key.updated_at) {
            return Ok(KeySent::StillOwed);
        }
        // What is owed may be from another copy of the program by now, with yet another password
        let user_id = self.read(|| self.user_id())?;
        let is_same = password.is_some_and(|password| {
            [&key.wrapped_key, &owed.wrapped_key].iter().all(|wrapped| open_wrapped(wrapped, password, &user_id, &owed.vault).is_ok())
        });
        self.store(|| sealed.drop_owed_key(owed, !is_same))?;
        Ok(if is_same { KeySent::Stored } else { KeySent::PasswordElsewhere })
    }
}
