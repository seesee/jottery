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
use crate::sealed_sync::run::{pass, Point, StopReason, SyncStopped};
use crate::ui::operations::sync::{credentials, SyncCancelled, SyncLink};

/// The highest that every client can hold, and that a server takes
pub const MAX_GENERATION: u64 = (1 << 53) - 1;

/// How many times to send a key that is owed, if it changes meanwhile
const KEY_WRITE_ATTEMPTS: usize = 3;

/// How many times to wrap a key for an account that this device keeps leaving and joining
const WRAP_ATTEMPTS: usize = 3;

// ---------------------------------------------------------------- What comes of it

/// What the server said of the vault, and what that is to this device
#[derive(Debug, Clone)]
pub struct Reading {
    pub situation: Situation,
    /// None from a server without version 2
    pub vault: Option<Vault>,
}

/// What unlocks this vault with its notes password. It's another after every change of that, also
/// one in another copy of the program.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Envelope([Option<String>; 2]);

impl Envelope {
    /// The one of now
    pub fn now(conn: &Connection) -> Result<Self> {
        Ok(EncryptionRepository::new(conn).get()?
            .map(|metadata| Self([metadata.local_wrapped_master, metadata.device_salt]))
            .unwrap_or_default())
    }

    /// The one that `password` opens. None if it isn't this vault's password.
    pub fn opened_by(conn: &Connection, password: &str, local_key: &[u8; 32]) -> Result<Option<Self>> {
        if EncryptionRepository::new(conn).get()?.is_none() {
            return Ok(None);
        }
        // First, so that a change during the check is noticed by whoever compares it
        let envelope = Self::now(conn)?;
        Ok(crate::vault::password_matches(conn, &CryptoService::new(), password, local_key)?.then_some(envelope))
    }
}

/// The password that a key was to be wrapped with isn't this vault's, or not any more. Nothing was
/// stored or sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this vault has another password")]
pub struct PasswordChanged;

/// Which password the server's wrapped key opens with
pub enum OpenedWith {
    /// This vault's, for as long as this is what unlocks it
    Own(Envelope),
    /// Another one, which opened it
    Another,
    /// None that is known here
    Unknown,
}

/// An account's key, for `sealed_sync::join`
pub struct AccountKey {
    pub sync_key: Zeroizing<[u8; 32]>,
    pub generation: u64,
    pub key_id: String,
    /// The server's time of the wrapped key that it is from
    pub key_updated_at: Option<String>,
    pub opened: OpenedWith,
}

impl AccountKey {
    pub fn of(sync_key: Zeroizing<[u8; 32]>, generation: u64, key_updated_at: Option<String>, opened: OpenedWith) -> Self {
        let key_id = SyncKeys::derive(&sync_key).key_id().to_string();
        Self { sync_key, generation, key_id, key_updated_at, opened }
    }
}

impl std::fmt::Debug for AccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AccountKey({}, generation {})", self.key_id, self.generation)
    }
}

/// What came of giving an account its first key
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
        Situation::ServerEmpty => StopReason::ServerEmpty,
        Situation::NewAccount => StopReason::NewAccount,
    })
}

// ---------------------------------------------------------------- The wrapped key

/// Open a wrapped key, which has to hold the key that the vault names.
pub fn open_wrapped(wrapped_key: &str, password: &str, user_id: &str, vault: &VaultRef) -> Result<Zeroizing<[u8; 32]>, SealedDataError> {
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
    Of(&'a str),
}

/// The keys that this device holds, the account's and one that is to be the account's, wrapped with
/// a password. That takes long, so it's done before the transaction that stores them.
pub struct WrappedKeys {
    joining: Option<String>,
    /// The key that is to be the account's, if there is one, whether or not it opens here
    to_come: Option<VaultRef>,
    own: Option<(VaultRef, String)>,
    later: Option<(VaultRef, String)>,
}

impl WrappedKeys {
    /// A key that doesn't open keeps nobody from changing a password.
    pub fn make(conn: &Connection, local_key: &[u8; 32], password: &str) -> Result<Self> {
        let sealed = SealedSyncRepository::new(conn);
        // Another copy of the program can leave the account, or join, while this one wraps
        let (joining, vault, user_id, to_come) = {
            let _transaction = match conn.is_autocommit() {
                true => Some(Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?),
                false => None,
            };
            let vault = sealed.device()?.map(|device| VaultRef { generation: device.generation, key_id: device.key_id });
            (sealed.joining()?, vault, sealed.user_id()?, sealed.vault_to_come()?)
        };
        let wrap = |sync_key: &[u8; 32], generation| {
            let user_id = user_id.as_deref().context("This device doesn't know which account it has joined")?;
            anyhow::Ok(wrap_sync_key(sync_key, password, user_id, generation)?)
        };
        let own = vault.and_then(|vault| {
            let sync_key = sealed.sync_key(local_key).ok().flatten()?;
            Some(wrap(&sync_key, vault.generation).map(|wrapped| (vault, wrapped)))
        }).transpose()?;
        let pending = user_id.as_deref().and_then(|id| sealed.pending_key(id, local_key).ok().flatten());
        let later = pending.map(|pending| {
            let vault = VaultRef { generation: pending.generation, key_id: pending.key_id() };
            wrap(&pending.sync_key, vault.generation).map(|wrapped| (vault, wrapped))
        }).transpose()?;
        Ok(Self { joining, to_come, own, later })
    }

    /// Store them as what the server is owed, in the transaction that changes the password. Nothing
    /// is sent, so nothing is lost if the program ends there. None, and nothing stored, if this
    /// device has other keys by now.
    pub fn owe(&self, conn: &Connection, over: Over<'_>) -> Result<Option<KeyOwed>> {
        let sealed = SealedSyncRepository::new(conn);
        if sealed.joining()? != self.joining || sealed.vault_to_come()? != self.to_come {
            return Ok(None);
        }
        if let Some((vault, wrapped)) = &self.own {
            let last_seen = sealed.key_updated_at()?;
            let over = match over {
                Over::LastSeen => last_seen.as_deref(),
                Over::Of(at) => Some(at),
            };
            sealed.owe_key(vault, wrapped, over)?;
        } else if self.joining.is_some() {
            sealed.mark_key_damaged()?;
        }
        if let Some((vault, wrapped)) = &self.later {
            sealed.owe_key(vault, wrapped, None)?;
        }
        Ok(Some(match (&self.joining, &self.own) {
            (None, _) => KeyOwed::NotJoined,
            (Some(_), Some(_)) => KeyOwed::Owed,
            (Some(_), None) => KeyOwed::Damaged,
        }))
    }
}

/// Wrap the keys that this device holds with a password, and store that as what the server is owed,
/// in one transaction with what `store` stores.
pub fn owe_key(
    conn: &Connection, local_key: &[u8; 32], password: &str, over: Over<'_>, store: impl Fn() -> Result<()>,
) -> Result<KeyOwed> {
    for _ in 0..WRAP_ATTEMPTS {
        let keys = WrappedKeys::make(conn, local_key, password)?;
        pass(Point::BeforeStoring);
        let owed = atomically(conn, || {
            let owed = keys.owe(conn, over)?;
            if owed.is_some() {
                store()?;
            }
            Ok(owed)
        })?;
        if let Some(owed) = owed {
            return Ok(owed);
        }
    }
    anyhow::bail!("This device keeps changing its account")
}

/// A key wrapped with this vault's password, for sending it as often as that takes
#[derive(Clone)]
pub struct Wrapping {
    pub vault: VaultRef,
    pub wrapped_key: String,
    pub envelope: Envelope,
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

    pub fn read<T>(&self, read: impl FnOnce() -> Result<T>) -> Result<T> {
        pass(Point::BeforeReading);
        if self.link.is_cancelled() {
            return Err(SyncCancelled.into());
        }
        let _transaction = Transaction::new_unchecked(self.conn, TransactionBehavior::Deferred).context("The vault can't be read")?;
        self.require_connection()?;
        read()
    }

    /// Nothing more is asked once syncing is switched off, or this device has left the account.
    pub fn require_sync_on(&self) -> Result<()> {
        let is_on = self.read(|| Ok(SyncRepository::new(self.conn).get_metadata()?.is_some_and(|metadata| metadata.sync_enabled)))?;
        if is_on { Ok(()) } else { Err(SyncStopped::from(StopReason::Left).into()) }
    }

    pub fn store<T>(&self, store: impl FnOnce() -> Result<T>) -> Result<T> {
        pass(Point::BeforeStoring);
        let stored = self.link.write(|| {
            atomically(self.conn, || {
                self.require_connection()?;
                store()
            })
        });
        pass(Point::Stored);
        stored
    }

    pub fn user_id(&self) -> Result<String> {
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
    pub fn open_account_key(&self, vault: &Vault, password: &str) -> Result<AccountKey> {
        let VaultState::Ready(key) = &vault.state else {
            return Err(SealedDataError::UnsupportedKey.into());
        };
        let user_id = self.read(|| self.user_id())?;
        let named = VaultRef { generation: vault.generation, key_id: key.key_id.clone() };
        let sync_key = open_wrapped(&key.wrapped_key, password, &user_id, &named)?;
        self.store(|| self.see_generation(vault.generation))?;
        self.forget_owed_if_settled(&named, &key.wrapped_key, password, &user_id)?;
        let opened = self.opened_with(password)?;
        if let OpenedWith::Own(envelope) = &opened {
            self.store(|| match Envelope::now(self.conn)? == *envelope {
                true => self.sealed().see_same_password(&named),
                false => Ok(()),
            })?;
        }
        Ok(AccountKey::of(sync_key, vault.generation, Some(key.updated_at.clone()), opened))
    }

    fn opened_with(&self, password: &str) -> Result<OpenedWith> {
        Ok(Envelope::opened_by(self.conn, password, self.local_key)?.map_or(OpenedWith::Another, OpenedWith::Own))
    }

    /// The server has this wrapped key, and `password` opens it. Before this device joins with it,
    /// also if it has joined with another, that settles what a change of password has owed it: the
    /// server has the new one already, or another device's, which goes first. What another copy of the
    /// program owes it since stays.
    fn forget_owed_if_settled(&self, vault: &VaultRef, wrapped_key: &str, password: &str, user_id: &str) -> Result<()> {
        let sealed = self.sealed();
        let (owed, is_own, has_joined) = self.read(|| {
            let has_joined = sealed.device()?.is_some_and(|device| (device.generation, &device.key_id) == (vault.generation, &vault.key_id));
            Ok((sealed.owed_key(vault)?, sealed.is_own_wrapping(wrapped_key)?, has_joined))
        })?;
        let Some(owed) = owed.filter(|_| !has_joined) else {
            return Ok(());
        };
        if is_own && open_wrapped(&owed.wrapped_key, password, user_id, vault).is_err() {
            return Ok(());
        }
        self.store(|| sealed.drop_owed_key(&owed, None))
    }

    // ------------------------------------------------------------ The first key

    /// Give an empty account a new key, wrapped with the notes password. That has to be this
    /// vault's, or it's `PasswordChanged`. The key is stored as pending before it's sent. After an error the server may hold
    /// it all the same: this can be called again, and finds out.
    pub fn put_first_key(&self, password: &str) -> Result<FirstKey> {
        let reading = self.read_situation()?;
        let Some(generation) = self.read(|| self.first_generation(&reading))? else {
            return self.own_key_or_not(reading, password);
        };
        let (pending, made) = self.pend_first_key(generation, password)?;
        match self.client.put_key(&made.vault, &made.wrapped_key, KeyCondition::First) {
            Ok(at) => {
                self.store(|| self.see_generation(generation))?;
                self.forget_owed_if_settled(&made.vault, &made.wrapped_key, password, &pending.user_id)?;
                Ok(FirstKey::Stored(AccountKey::of(pending.sync_key, generation, Some(at), OpenedWith::Own(made.envelope))))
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
                self.own_key_wrapped_once(reading, password, &mut Some(made))
            }
        }
    }

    /// Store a first key and the hash of its wrapping, for sending it after that. One whose reply
    /// was lost is sent again. A move's is over, as the account is empty.
    fn pend_first_key(&self, generation: u64, password: &str) -> Result<(PendingKey, Wrapping)> {
        let sealed = self.sealed();
        let envelope = Envelope::opened_by(self.conn, password, self.local_key)?.ok_or(PasswordChanged)?;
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
            let vault = VaultRef { generation, key_id: pending.key_id() };
            let is_stored = self.store(|| {
                if sealed.pending_key_id(&pending.user_id)? != id_before {
                    return Ok(false); // Another copy of the program is at it too
                }
                self.require_envelope(&envelope)?;
                sealed.save_pending_key(&pending, self.local_key)?;
                sealed.remember_wrapping(&vault, &wrapped)?;
                Ok(true)
            })?;
            if is_stored {
                return Ok((pending, Wrapping { vault, wrapped_key: wrapped, envelope }));
            }
        }
        anyhow::bail!("Another copy of the program keeps making a first key")
    }

    /// A password changed meanwhile, in another copy of the program too, goes before the one that
    /// something was wrapped with.
    fn require_envelope(&self, envelope: &Envelope) -> Result<()> {
        if Envelope::now(self.conn)? != *envelope {
            return Err(PasswordChanged.into());
        }
        Ok(())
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
    pub fn own_key_or_not(&self, reading: Reading, password: &str) -> Result<FirstKey> {
        self.own_key_wrapped_once(reading, password, &mut None)
    }

    /// `made` is what the caller has wrapped already, and is given back with what this wraps. However
    /// often that is sent, it's one text: each that is made takes the place of an earlier one among
    /// those that the device knows again.
    pub fn own_key_wrapped_once(&self, mut reading: Reading, password: &str, made: &mut Option<Wrapping>) -> Result<FirstKey> {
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
            let own_key = |at, opened| FirstKey::Stored(AccountKey::of(pending.sync_key.clone(), vault.generation, Some(at), opened));
            if open_wrapped(&key.wrapped_key, password, &user_id, &vault).is_ok() {
                self.forget_owed_if_settled(&vault, &key.wrapped_key, password, &user_id)?;
                return Ok(own_key(at, self.opened_with(password)?));
            }
            if !self.read(|| sealed.is_own_wrapping(&key.wrapped_key))? {
                return Ok(FirstKey::NeedsPassword(reading));
            }
            let wrapping = match made.take().filter(|made| made.vault == vault) {
                Some(wrapping) => wrapping,
                None => {
                    // Another copy of the program may have changed the password, and wrapped the key with it
                    let Some(envelope) = Envelope::opened_by(self.conn, password, self.local_key)? else {
                        return Ok(own_key(at, OpenedWith::Unknown));
                    };
                    let wrapped_key = wrap_sync_key(&pending.sync_key, password, &user_id, vault.generation)?;
                    Wrapping { vault: vault.clone(), wrapped_key, envelope }
                }
            };
            *made = Some(wrapping.clone());
            let is_current = self.store(|| {
                let is_current = Envelope::now(self.conn)? == wrapping.envelope;
                if is_current {
                    // The one that is there first, so that it isn't forgotten before this one
                    sealed.remember_wrapping(&vault, &key.wrapped_key)?;
                    sealed.remember_wrapping(&vault, &wrapping.wrapped_key)?;
                }
                Ok(is_current)
            })?;
            if !is_current {
                return Ok(own_key(at, OpenedWith::Unknown));
            }
            match self.client.put_key(&vault, &wrapping.wrapped_key, KeyCondition::Unchanged(&at)) {
                Ok(at) => {
                    self.forget_owed_if_settled(&vault, &wrapping.wrapped_key, password, &user_id)?;
                    return Ok(own_key(at, OpenedWith::Own(wrapping.envelope)));
                }
                Err(SealedSyncError::KeyChanged | SealedSyncError::VaultChanged) => reading = self.read_situation()?,
                Err(error) => return Err(error.into()),
            }
        }
        Err(SealedSyncError::KeyChanged.into())
    }

    /// The account's key without a password, if this device made it. The password that the server's
    /// wrapped key opens with is then taken for one that nobody here knows, unless that is the last
    /// one that this device wrapped: every change of password wraps it anew. If another device wrapped
    /// it, a change that is owed here isn't to go over it. None if the key isn't this device's, or
    /// can't be read any more.
    pub fn own_key(&self, reading: &Reading) -> Result<Option<AccountKey>> {
        let (Some(pending), Some(Vault { state: VaultState::Ready(key), generation, .. })) = (self.own_pending(reading)?, &reading.vault) else {
            return Ok(None);
        };
        let sealed = self.sealed();
        let vault = VaultRef { generation: *generation, key_id: key.key_id.clone() };
        let opened = self.store(|| {
            if !sealed.is_own_wrapping(&key.wrapped_key)? {
                sealed.drop_owed_to(&vault)?;
            }
            Ok(if sealed.is_last_wrapping(&vault, &key.wrapped_key)? { OpenedWith::Own(Envelope::now(self.conn)?) } else { OpenedWith::Unknown })
        })?;
        Ok(Some(AccountKey::of(pending.sync_key, *generation, Some(key.updated_at.clone()), opened)))
    }

    /// Whether `own_key` would find one
    pub fn has_own_key(&self, reading: &Reading) -> Result<bool> {
        Ok(self.own_pending(reading)?.is_some())
    }

    fn own_pending(&self, reading: &Reading) -> Result<Option<PendingKey>> {
        let (Situation::Committed, Some(vault)) = (reading.situation, &reading.vault) else {
            return Ok(None);
        };
        let pending = self.read(|| Ok(self.sealed().pending_key(&self.user_id()?, self.local_key).ok().flatten()))?;
        Ok(pending.filter(|pending| pending.generation == vault.generation))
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
    /// server hold that. What can't be sent now goes with the next sync. The password has to be
    /// this vault's, or it's `PasswordChanged`.
    pub fn rewrap_sync_key(&self, password: &str, over: Over<'_>) -> Result<KeySent> {
        anyhow::ensure!(self.sealed().is_joined()?, "This device hasn't joined the account");
        let envelope = Envelope::opened_by(self.conn, password, self.local_key)?.ok_or(PasswordChanged)?;
        let owed = owe_key(self.conn, self.local_key, password, over, || {
            self.require_connection()?;
            anyhow::ensure!(self.sealed().is_joined()?, "This device hasn't joined the account");
            self.require_envelope(&envelope)
        })?;
        anyhow::ensure!(owed == KeyOwed::Owed, "The sync key doesn't open with this vault's key");
        self.send_owed_key(Some(password))
    }

    /// For an unlock: is the password that was just typed the account's too? Whatever the server is owed
    /// goes first. A server that was put back to what this device had wrapped earlier gets that under the
    /// password of now, and else the answer is noted for the user to see (`password_case`).
    pub fn check_password(&self, password: &str) -> Result<()> {
        let sealed = self.sealed();
        let Some(envelope) = Envelope::opened_by(self.conn, password, self.local_key)? else {
            self.send_owed_key(None)?; // Another copy of the program has changed it since
            return Ok(());
        };
        self.send_owed_key(Some(password))?;
        let reading = self.read_situation()?;
        if let Some(reason) = reason_to_stop(reading.situation) {
            return Err(SyncStopped::from(reason).into());
        }
        let Some(Vault { state: VaultState::Ready(key), generation, .. }) = reading.vault else {
            return Err(SealedSyncError::UnreadableReply.into());
        };
        let vault = VaultRef { generation, key_id: key.key_id.clone() };
        let opened = open_wrapped(&key.wrapped_key, password, &self.read(|| self.user_id())?, &vault);
        let is_still = || anyhow::Ok(sealed.key_updated_at()?.as_ref() == Some(&key.updated_at) && Envelope::now(self.conn)? == envelope);
        if opened.is_err() && self.read(|| sealed.is_own_wrapping(&key.wrapped_key))? {
            owe_key(self.conn, self.local_key, password, Over::Of(&key.updated_at), || {
                self.require_connection()?;
                anyhow::ensure!(is_still()?, "The password has changed meanwhile");
                Ok(())
            })?;
            self.send_owed_key(Some(password))?;
            return Ok(());
        }
        self.store(|| match opened {
            // What is owed goes over it, and is this vault's
            _ if !is_still()? || sealed.owed_key(&vault)?.is_some() => Ok(()),
            Ok(_) => sealed.see_same_password(&vault),
            Err(error) => sealed.see_trouble(&vault, !matches!(error, SealedDataError::WrongPassword)),
        })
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
                self.store(|| sealed.drop_owed_key(owed, None))?;
                return Ok(KeySent::VaultChanged(situation));
            }
        };
        if key.wrapped_key == owed.wrapped_key {
            self.store(|| sealed.settle_owed_key(owed, Some(&key.updated_at), &key.updated_at))?;
            return Ok(KeySent::Stored);
        }
        if self.read(|| sealed.is_own_wrapping(&key.wrapped_key))? {
            self.store(|| {
                sealed.remember_wrapping(&owed.vault, &key.wrapped_key)?;
                sealed.owe_over_earlier(owed, &key.updated_at)
            })?;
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
        self.store(|| sealed.drop_owed_key(owed, Some(!is_same)))?;
        Ok(if is_same { KeySent::Stored } else { KeySent::PasswordElsewhere })
    }
}
