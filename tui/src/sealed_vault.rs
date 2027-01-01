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
use crate::repository::atomically;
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
    /// It isn't empty, or not any more: another device was quicker
    NotEmpty(Reading),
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

/// Wrap the sync key of a device that has joined with a password, and store that as what the
/// server is owed, in one transaction with what `store` stores. Nothing is sent, so nothing is
/// lost if the program ends there. False if this device hasn't joined: then only `store` is run.
pub fn owe_key(conn: &Connection, local_key: &[u8; 32], password: &str, over: Over<'_>, store: impl Fn() -> Result<()>) -> Result<bool> {
    let sealed = SealedSyncRepository::new(conn);
    for _ in 0..WRAP_ATTEMPTS {
        // Another copy of the program can leave the account, or join, while this one wraps
        let (joining, sync_key, vault, user_id) = {
            let _transaction = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let vault = sealed.device()?.map(|device| VaultRef { generation: device.generation, key_id: device.key_id });
            (sealed.joining()?, sealed.sync_key(local_key)?, vault, sealed.user_id()?)
        };
        let wrapped = match (&sync_key, &vault) {
            (Some(sync_key), Some(vault)) => {
                let user_id = user_id.context("This device doesn't know which account it has joined")?;
                Some((vault, wrap_sync_key(sync_key, password, &user_id, vault.generation)?))
            }
            _ => None,
        };
        let is_stored = atomically(conn, || {
            if sealed.joining()? != joining {
                return Ok(false);
            }
            store()?;
            if let Some((vault, wrapped)) = &wrapped {
                let last_seen = sealed.key_updated_at()?;
                let over = match over {
                    Over::LastSeen => last_seen.as_deref(),
                    Over::Of(at) => Some(at),
                };
                sealed.owe_key(vault, wrapped, over)?;
            }
            Ok(true)
        })?;
        if is_stored {
            return Ok(wrapped.is_some());
        }
    }
    anyhow::bail!("This device keeps changing its account")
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
        Ok(AccountKey::of(sync_key, vault.generation, Some(key.updated_at.clone())))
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
        let pending = self.store(|| {
            let (sealed, user_id) = (self.sealed(), self.user_id()?);
            // One whose reply was lost is sent again. A move's is over, as the account is empty
            let before = sealed.pending_key(&user_id, self.local_key)?.filter(|pending| pending.purpose == KeyPurpose::First);
            let sync_key = before.map_or_else(generate_sync_key, |pending| pending.sync_key);
            let pending = PendingKey { user_id, purpose: KeyPurpose::First, sync_key, generation, move_id: None };
            sealed.save_pending_key(&pending, self.local_key)?;
            Ok(pending)
        })?;
        let vault = VaultRef { generation, key_id: pending.key_id() };
        let wrapped = wrap_sync_key(&pending.sync_key, password, &pending.user_id, generation)?;

        match self.client.put_key(&vault, &wrapped, KeyCondition::First) {
            Ok(at) => {
                self.store(|| self.see_generation(generation))?;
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

    /// The account has a key: this device's own, sent before, or another's. Its own may have been
    /// wrapped with a password that has been changed since, so if this one doesn't open what the
    /// server has, it's wrapped anew.
    #[allow(dead_code)] // The same, and for a move whose last reply was lost
    pub fn own_key_or_not(&self, mut reading: Reading, password: &str) -> Result<FirstKey> {
        for _ in 0..KEY_WRITE_ATTEMPTS {
            let (Situation::Committed, Some(Vault { state: VaultState::Ready(key), generation, .. })) = (reading.situation, &reading.vault) else {
                // A first key that isn't the account's by now never will be. A move has a record of its own
                self.store(|| match self.sealed().pending_key(&self.user_id()?, self.local_key)? {
                    Some(pending) if pending.purpose == KeyPurpose::First => self.sealed().forget_pending_key(),
                    _ => Ok(()),
                })?;
                return Ok(FirstKey::NotEmpty(reading));
            };
            let pending = self.read(|| self.sealed().pending_key(&self.user_id()?, self.local_key))?.context("The pending key is gone")?;
            if pending.generation != *generation {
                return Err(SealedSyncError::UnreadableReply.into()); // It was never sent for that one
            }
            self.store(|| self.see_generation(*generation))?;
            let vault = VaultRef { generation: *generation, key_id: key.key_id.clone() };
            if open_wrapped(&key.wrapped_key, password, &pending.user_id, &vault).is_ok() {
                return Ok(FirstKey::Stored(AccountKey::of(pending.sync_key, *generation, Some(key.updated_at.clone()))));
            }
            let wrapped = wrap_sync_key(&pending.sync_key, password, &pending.user_id, *generation)?;
            match self.client.put_key(&vault, &wrapped, KeyCondition::Unchanged(&key.updated_at)) {
                Ok(at) => return Ok(FirstKey::Stored(AccountKey::of(pending.sync_key, *generation, Some(at)))),
                Err(SealedSyncError::KeyChanged | SealedSyncError::VaultChanged) => reading = self.read_situation()?,
                Err(error) => return Err(error.into()),
            }
        }
        Err(SealedSyncError::KeyChanged.into())
    }

    // ------------------------------------------------------------ Another password

    /// Wrap the account's key, which this device holds, with the notes password, and have the
    /// server hold that. What can't be sent now goes with the next sync.
    #[allow(dead_code)] // For the repair of a wrapped key that the password doesn't open
    pub fn rewrap_sync_key(&self, password: &str, over: Over<'_>) -> Result<KeySent> {
        let is_owed = owe_key(self.conn, self.local_key, password, over, || self.require_connection())?;
        anyhow::ensure!(is_owed, "This device hasn't joined the account");
        self.send_owed_key(Some(password))
    }

    /// Send the wrapped key that the server is owed, if there is one. After an error it still is.
    /// With the password that it was wrapped with, if that is at hand, it can be told that another
    /// device has set the same one.
    pub fn send_owed_key(&self, password: Option<&str>) -> Result<KeySent> {
        let sealed = self.sealed();
        let mut done = KeySent::Nothing;
        for _ in 0..KEY_WRITE_ATTEMPTS {
            let (owed, before) = self.read(|| Ok((sealed.owed_key()?, sealed.key_updated_at()?)))?;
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
        Ok(if self.read(|| sealed.owed_key())?.is_some() { KeySent::StillOwed } else { done })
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
        if owed.follows(&key.wrapped_key) || self.read(|| sealed.is_own_wrapped_key(&key.wrapped_key))? {
            self.store(|| sealed.owe_over_earlier(owed, &key.updated_at))?;
            return Ok(KeySent::StillOwed);
        }
        if refusal == SealedSyncError::VaultChanged {
            return Ok(KeySent::StillOwed); // It's what this device joined all the same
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
