//! Envelope encryption operations
//!
//! Handles a device joining an account, keeping the server's wrapped copy of the
//! master key usable, and changing the notes password.
//!
//! The server holds the master key wrapped with the notes password and the userId.
//! It also receives the account password in plaintext, so a blob opened by that
//! password proves nothing: the server could have wrapped a key of its own choosing.
//! Only the notes password may unwrap a key this device adopts.
//!
//! Each device remembers whether it has ever opened or uploaded that blob, which is how
//! it tells an old-format blob it may repair from one another device has re-wrapped
//! after a password change, which it must leave alone.

use anyhow::{Context, Result};
use rusqlite::Connection;
use rust_i18n::t;
use zeroize::Zeroizing;

use crate::{
    api::{AuthClient, KeyWrite, KeyWriteResult, PutWrappedKeyRequest},
    crypto::{CryptoService, WRAPPING_ITERATIONS, WRAPPING_KDF_VERSION},
    db::Database,
    models::{encryption::EncryptedData, sync::SyncMetadata},
    repository::{
        rekey::rekey_vault, sealed::SealedSyncRepository,
        sync::{AccountConnection, SyncRepository}, EncryptionRepository,
    },
    sealed_sync::run::{pass, Point},
    sealed_client::{SealedClient, VaultRef},
    sealed_replies::VaultState,
    sealed_vault::{open_wrapped, AccountVault, KeyOwed, KeySent, Over, WrappedKeys},
    vault,
};

use super::super::account::texts::{stop_text, Text};
use super::super::app::App;
use super::sync::{write_for, SyncCancelled, SyncLink};
use crate::crypto::sealed::SealedDataError;
use crate::sealed_sync::{lock::beside_others, run::StopReason};

/// How many times to read the key again after losing a race for it. Each loss means
/// another device has just written, so a few rounds is plenty.
const KEY_WRITE_ATTEMPTS: usize = 3;

/// An account this device can talk to.
pub struct ServerLink<'a> {
    pub client: &'a AuthClient,
    pub api_key: &'a str,
    pub user_id: &'a str,
}

/// What the server's wrapped key turned out to be, for a device that already has a key.
#[derive(Debug, PartialEq, Eq)]
enum ServerKey {
    /// The server has no wrapped key
    Missing,
    /// It unwraps with the notes password, to this device's key
    Matches,
    /// It unwraps with the notes password, to a different key
    Differs,
    /// It doesn't unwrap with the notes password
    Unreadable,
    /// It's wrapped in a way this version doesn't know
    Unknown,
}

/// Unwrap a blob from the server. This is the only way a server blob becomes a key.
fn unwrap_server_key(
    crypto: &CryptoService,
    notes_password: &str,
    user_id: &str,
    blob: &str,
) -> Result<[u8; 32]> {
    let wrapped: EncryptedData = serde_json::from_str(blob).context("Invalid wrapped key blob JSON")?;
    let wrapping_key = crypto.derive_wrapping_key(notes_password, user_id)?;
    crypto.unwrap_master_key(&wrapping_key, &wrapped)
}

/// How a blob the server sent relates to this device's key, under this password.
fn compare_with_master_key(
    crypto: &CryptoService,
    notes_password: &str,
    user_id: &str,
    blob: &str,
    master_key: &[u8; 32],
) -> ServerKey {
    match unwrap_server_key(crypto, notes_password, user_id, blob) {
        Ok(key) if key == *master_key => ServerKey::Matches,
        Ok(_) => ServerKey::Differs,
        Err(_) => ServerKey::Unreadable,
    }
}

/// The server's wrapped key as this device found it.
struct FoundKey {
    state: ServerKey,
    /// Identifies the blob, if there is one
    fingerprint: Option<String>,
    /// What a conditional write has to quote, if the server offers those
    updated_at: Option<String>,
}

/// Look at the server's wrapped key without changing anything.
fn inspect_server_key(
    crypto: &CryptoService,
    server: &ServerLink<'_>,
    notes_password: &str,
    master_key: &[u8; 32],
) -> Result<FoundKey> {
    let Some(wrapped) = server.client.get_wrapped_key(server.api_key)? else {
        return Ok(FoundKey { state: ServerKey::Missing, fingerprint: None, updated_at: None });
    };

    let state = if wrapped.kdf_version == WRAPPING_KDF_VERSION {
        compare_with_master_key(crypto, notes_password, server.user_id, &wrapped.blob, master_key)
    } else {
        ServerKey::Unknown
    };

    Ok(FoundKey {
        state,
        fingerprint: Some(crypto.hash(&wrapped.blob)),
        updated_at: wrapped.updated_at,
    })
}

/// How giving the server a wrapped key went.
#[derive(Debug, PartialEq, Eq)]
enum Upload {
    /// It's there, and this is its fingerprint
    Stored(String),
    /// Another device wrote first and nothing changed. Read the key again and decide
    /// again: never send the same thing back.
    Lost,
}

/// Wrap `master_key` with the notes password and give it to the server.
fn upload_wrapped_key(
    crypto: &CryptoService,
    server: &ServerLink<'_>,
    notes_password: &str,
    master_key: &[u8; 32],
    purpose: KeyWrite<'_>,
) -> Result<Upload> {
    let wrapping_key = crypto.derive_wrapping_key(notes_password, server.user_id)?;
    let wrapped = crypto.wrap_master_key(&wrapping_key, master_key)?;
    let blob = serde_json::to_string(&wrapped)?;

    let request = PutWrappedKeyRequest {
        blob: blob.clone(),
        kdf_version: WRAPPING_KDF_VERSION,
        kdf_iterations: WRAPPING_ITERATIONS,
    };

    Ok(match server.client.put_wrapped_key(server.api_key, &request, purpose)? {
        KeyWriteResult::Stored => Upload::Stored(crypto.hash(&blob)),
        KeyWriteResult::Lost => Upload::Lost,
    })
}

/// Record what this device knows about the server's wrapped key. `seen` being set is
/// the proof that stops this device overwriting the blob later.
fn remember_server_key(conn: &Connection, seen: Option<String>, stale: bool) -> Result<()> {
    let repo = SyncRepository::new(conn);
    let mut metadata = repo.get_metadata()?.unwrap_or_default();
    metadata.server_key_seen = seen;
    metadata.server_key_stale = stale;
    repo.update_metadata(&metadata)
}

/// What is stored as seen for a server key that turned out not to be this device's. It's no
/// fingerprint, so what this device may owe later is never owed to that one.
///
/// Releases up to 1.6.2 stored its fingerprint, which looks like any other. So that key can still
/// be replaced if the password is changed before this release's first check has reached the server.
const ANOTHER_KEY: &str = "another key";

/// The envelope that the vault has now. Each change of password makes a new one, so this tells
/// whether there has been one since, also by another copy of the program.
fn present_envelope(conn: &Connection) -> Result<Option<String>> {
    Ok(EncryptionRepository::new(conn).get()?.and_then(|metadata| metadata.local_wrapped_master))
}

/// Record that the server's key is `seen`, and that nothing is owed to it, as found or done with
/// the password of `envelope`. This belongs in the transaction of `write_for`.
///
/// If the vault has another envelope by now, it has another password too, and the mark is that
/// change's: it stays. Then only a copy that is this device's own (`is_ours`) is recorded, which
/// the change may replace. Returns whether the envelope is still the same.
fn settle_server_key(conn: &Connection, envelope: &Option<String>, seen: Option<String>, is_ours: bool) -> Result<bool> {
    let is_present = present_envelope(conn)? == *envelope;
    if is_present {
        remember_server_key(conn, seen, false)?;
    } else if is_ours {
        let is_owed = SyncRepository::new(conn).get_metadata()?.is_some_and(|metadata| metadata.server_key_stale);
        remember_server_key(conn, seen, is_owed)?;
    }
    Ok(is_present)
}

/// Settle which master key this device uses now it's connected to `account`,
/// returning that key.
///
/// A sealed account has a key of its own, and this device keeps its master key: see `keeps_own_key`.
///
/// If another account has a key, the notes password must open it. Local notes move to
/// that key in the same transaction that stores it, so they stay readable, and a
/// failure leaves the vault untouched. If the account has no key yet, this device's
/// key becomes the account's.
pub fn adopt_account_key(
    db: &Database,
    crypto: &CryptoService,
    server: &ServerLink<'_>,
    notes_password: &str,
    local_key: &[u8; 32],
) -> Result<[u8; 32]> {
    if keeps_own_key(server, notes_password)? {
        vault::store_local_envelope(db.connection(), crypto, notes_password, local_key)?;
        remember_server_key(db.connection(), None, false)?;
        return Ok(*local_key);
    }
    for _ in 0..KEY_WRITE_ATTEMPTS {
        let Some(wrapped) = server.client.get_wrapped_key(server.api_key)? else {
            // Older servers can't store a key. Sync still works there, so this isn't fatal.
            let seen = match upload_wrapped_key(crypto, server, notes_password, local_key, KeyWrite::First) {
                Ok(Upload::Stored(fingerprint)) => Some(fingerprint),
                // Another device gave the account its key first, so that's the one to use
                Ok(Upload::Lost) => continue,
                Err(e) => {
                    tracing::warn!("Could not upload the wrapped key: {e}");
                    None
                }
            };
            vault::store_local_envelope(db.connection(), crypto, notes_password, local_key)?;
            remember_server_key(db.connection(), seen, false)?;
            return Ok(*local_key);
        };

        let account_key = unwrap_server_key(crypto, notes_password, server.user_id, &wrapped.blob)
            .map_err(|_| anyhow::anyhow!("{}", t!("envelope.unwrap_failed")))?;

        let transaction = db.connection().unchecked_transaction()?;
        if account_key != *local_key {
            rekey_vault(&transaction, crypto, local_key, &account_key)
                .map_err(|e| anyhow::anyhow!("{}", t!("envelope.rekey_failed", error = format!("{e:#}"))))?;
        }
        vault::store_local_envelope(&transaction, crypto, notes_password, &account_key)?;
        remember_server_key(&transaction, Some(crypto.hash(&wrapped.blob)), false)?;
        transaction.commit()?;

        return Ok(account_key);
    }

    anyhow::bail!("{}", t!("envelope.key_keeps_changing"))
}

/// Whether the account is sealed, or is to be from the start, so that the first look at it after connecting
/// joins it, or gives it its first key. Nothing is stored for that yet. An error if the notes password
/// doesn't open the key that it has, or none does.
///
/// Whatever keeps the server from saying so, the old way is taken: a sealed account refuses that, and
/// nothing is stored then either.
fn keeps_own_key(server: &ServerLink<'_>, notes_password: &str) -> Result<bool> {
    let Ok(vault) = SealedClient::new(server.client.base_url(), server.api_key, Default::default()).and_then(|client| client.vault()) else {
        return Ok(false);
    };
    match &vault.state {
        VaultState::Empty => Ok(vault.sealed_sync),
        VaultState::Legacy => Ok(false),
        VaultState::Ready(key) => {
            let named = VaultRef { generation: vault.generation, key_id: key.key_id.clone() };
            open_wrapped(&key.wrapped_key, notes_password, server.user_id, &named).map_err(|error| match error {
                SealedDataError::WrongPassword => anyhow::anyhow!("{}", t!("envelope.unwrap_failed")),
                _ => {
                    let Text { title, body } = stop_text(StopReason::UnreadableKey);
                    anyhow::anyhow!("{title}. {body}")
                }
            })?;
            Ok(true)
        }
    }
}

/// This device's connection to its account, if it has one: endpoint, API key, userId.
fn connection_details(
    conn: &Connection,
    crypto: &CryptoService,
    master_key: &[u8; 32],
) -> Result<Option<(String, String, String)>> {
    let Some(metadata) = SyncRepository::new(conn).get_metadata()? else {
        return Ok(None);
    };

    let (true, Some(user_id), Some(api_key), false) = (
        metadata.sync_enabled,
        metadata.user_id,
        metadata.api_key,
        metadata.sync_endpoint.is_empty(),
    ) else {
        return Ok(None);
    };

    let api_key: EncryptedData = serde_json::from_str(&api_key)
        .context("Failed to parse encrypted API key JSON")?;
    let api_key = crypto.decrypt_text(&api_key, master_key)?;

    Ok(Some((metadata.sync_endpoint, api_key, user_id)))
}

/// Whether this device may replace a blob its password can't open.
///
/// Older clients wrote the blob with the account password, so a device that has never
/// opened or uploaded it can't tell that from a password change, and may heal it, once.
/// A device that has done either knows the blob isn't in the old format, so failing to
/// open it now means another device changed the password, and overwriting it would take
/// that change back. The one exception is a re-wrap this device still owes after its own
/// password change, as long as the blob is the very one it last knew.
pub(crate) fn may_replace_unreadable(metadata: &SyncMetadata, fingerprint: Option<&str>) -> bool {
    match metadata.server_key_seen.as_deref() {
        None => true,
        Some(seen) => metadata.server_key_stale && Some(seen) == fingerprint,
    }
}

/// What to tell about a blob that the password can't open and that mustn't be replaced. If it was
/// known to hold another key, changing the password here to match wouldn't help.
fn why_left_alone(metadata: &SyncMetadata) -> String {
    if metadata.server_key_seen.as_deref() == Some(ANOTHER_KEY) {
        t!("envelope.diverged").to_string()
    } else {
        t!("envelope.password_changed_elsewhere").to_string()
    }
}

/// Repair the server's wrapped key if the notes password can't open it, and upload any
/// re-wrap a failed password change left owing.
///
/// A device that has synced holds the account's real key, so it can replace a blob
/// that's missing or in the old format safely. A blob that does open is never replaced,
/// even when it holds another key: that means this device has diverged, and overwriting
/// would damage the account.
pub fn repair_server_key(app: &mut App, notes_password: &str) -> Result<()> {
    let master_key = app.key.ok_or_else(|| anyhow::anyhow!("Vault is locked"))?;
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not unlocked"))?;

    let debug_log = app.debug_log.clone();
    let log = move |message: &str| crate::ui::app::write_debug_log(&debug_log, message);

    let notice = check_server_key(db.connection(), &app.crypto, &master_key, notes_password, &SyncLink::default(), &log)?;
    if let Some(notice) = notice {
        app.error = Some(notice);
    }
    Ok(())
}

/// The work of `repair_server_key`, which needs nothing but the database, so a background
/// sync can do it. Returns anything the user has to be told.
pub(crate) fn check_server_key(
    conn: &Connection,
    crypto: &CryptoService,
    master_key: &[u8; 32],
    notes_password: &str,
    link: &SyncLink,
    log: &dyn Fn(&str),
) -> Result<Option<String>> {
    // A sealed account's key isn't the vault's, and has a route of its own. Nor does the device join
    // one until this is over
    let Some(_lock) = link.beside_others(conn) else {
        return Ok(None);
    };
    if SealedSyncRepository::new(conn).is_joined()? {
        return Ok(None);
    }

    let account = SyncRepository::new(conn).connection()?;
    let metadata = SyncRepository::new(conn).get_metadata()?.unwrap_or_default();
    if metadata.last_sync_at.is_none() {
        return Ok(None);
    }

    let Some((endpoint, api_key, user_id)) = connection_details(conn, crypto, master_key)? else {
        return Ok(None);
    };

    // Another copy of the program may have changed the password, and owe the server the key
    // wrapped with that. This one's old password has nothing to say about it. The envelope is
    // read after the metadata, so a change in between is noticed
    let envelope = present_envelope(conn)?;
    if envelope.is_some() && !vault::password_matches(conn, crypto, notes_password, master_key)? {
        log("[Envelope] The password was changed by another copy of the program");
        return Ok(None);
    }
    let settle = |seen, is_ours| write_for(conn, link, &account, || settle_server_key(conn, &envelope, seen, is_ours));

    let client = AuthClient::new(endpoint);
    let server = ServerLink { client: &client, api_key: &api_key, user_id: &user_id };

    // Losing a race means another device has just written the key. What it wrote is
    // judged afresh, except that a blob that still won't open is then known not to be
    // in the old format, so it's left alone.
    let mut lost_a_race = false;

    for _ in 0..KEY_WRITE_ATTEMPTS {
        let found = inspect_server_key(crypto, &server, notes_password, master_key)?;

        let purpose = match found.state {
            ServerKey::Matches => {
                settle(found.fingerprint, true)?;
                return Ok(None);
            }
            ServerKey::Differs => {
                let is_settled = settle(Some(ANOTHER_KEY.to_string()), false)?;
                return Ok(is_settled.then(|| t!("envelope.diverged").to_string()));
            }
            ServerKey::Unknown => return Ok(None),
            ServerKey::Missing => KeyWrite::First,
            ServerKey::Unreadable if !lost_a_race && may_replace_unreadable(&metadata, found.fingerprint.as_deref()) => {
                KeyWrite::Repair { updated_at: found.updated_at.as_deref() }
            }
            ServerKey::Unreadable => {
                let seen = if lost_a_race { found.fingerprint } else { metadata.server_key_seen.clone() };
                let is_settled = settle(seen, false)?;
                return Ok(is_settled.then(|| why_left_alone(&metadata)));
            }
        };

        match upload_wrapped_key(crypto, &server, notes_password, master_key, purpose)? {
            Upload::Stored(fingerprint) => {
                settle(Some(fingerprint), true)?;
                log("[Envelope] Gave the server a wrapped key the notes password can open");
                return Ok(None);
            }
            Upload::Lost => lost_a_race = true,
        }
    }

    Ok(None)
}

/// Why a device left the server's wrapped key alone after a password change.
#[derive(Debug, PartialEq, Eq)]
enum Rewrap {
    /// The server's copy now opens with the new password, or there's no account
    Done,
    /// The server's copy must not be replaced, for the reason given
    Refused(String),
}

/// Give the server the key wrapped with the new notes password, if that's safe.
fn rewrap_on_server(
    app: &App,
    current_password: &str,
    new_password: &str,
    master_key: &[u8; 32],
    owed: &Owed,
) -> Result<Rewrap> {
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not unlocked"))?;
    let _lock = beside_others(db.connection()).context("This device is joining an account")?;
    // The old password still opens the sealed account's key there, so that is to be said
    anyhow::ensure!(!SealedSyncRepository::new(db.connection()).is_joined()?, "A sealed account's key isn't wrapped here");
    let Some((endpoint, api_key, user_id)) = connection_details(db.connection(), &app.crypto, master_key)? else {
        return Ok(Rewrap::Done);
    };
    let account = AccountConnection::of(&owed.before);
    let settle = |seen| {
        write_for(db.connection(), &SyncLink::default(), &account, || {
            settle_server_key(db.connection(), &owed.envelope, seen, true)
        })
    };

    let client = AuthClient::new(endpoint);
    let server = ServerLink { client: &client, api_key: &api_key, user_id: &user_id };

    let mut lost_a_race = false;

    for _ in 0..KEY_WRITE_ATTEMPTS {
        let found = inspect_server_key(&app.crypto, &server, current_password, master_key)?;

        let purpose = match found.state {
            ServerKey::Differs | ServerKey::Unknown => {
                return Ok(Rewrap::Refused(t!("envelope.diverged").to_string()));
            }
            ServerKey::Matches => KeyWrite::PasswordChange,
            ServerKey::Missing => KeyWrite::First,
            ServerKey::Unreadable => {
                // Another device may already have set this very password
                let with_new = inspect_server_key(&app.crypto, &server, new_password, master_key)?;
                if with_new.state == ServerKey::Matches {
                    settle(with_new.fingerprint)?;
                    return Ok(Rewrap::Done);
                }
                if lost_a_race || !may_replace_unreadable(&owed.before, found.fingerprint.as_deref()) {
                    return Ok(Rewrap::Refused(why_left_alone(&owed.before)));
                }
                KeyWrite::Repair { updated_at: found.updated_at.as_deref() }
            }
        };

        match upload_wrapped_key(&app.crypto, &server, new_password, master_key, purpose)? {
            Upload::Stored(fingerprint) => {
                settle(Some(fingerprint))?;
                return Ok(Rewrap::Done);
            }
            Upload::Lost => lost_a_race = true,
        }
    }

    Ok(Rewrap::Refused(t!("envelope.key_keeps_changing").to_string()))
}

/// What a change of password left to do on the server.
pub(crate) struct Owed {
    /// What this device knew of the server's copy before the change marked it as owed
    before: SyncMetadata,
    /// The envelope that the change stored, so that only what is owed for it gets settled
    envelope: Option<String>,
}

/// What a change of password has stored
pub(crate) struct Changed {
    /// For the vault's own key, if this device has an account of version 1
    pub(crate) owed: Option<Owed>,
    /// For a sealed account's
    key: KeyOwed,
}

/// Note that the server's copy of the key has to be wrapped again, for a device with an
/// account. This goes in the transaction that changes the password, so that the copy is
/// still renewed if the program ends before the server has answered. Returns what was known
/// before, if there's an account.
///
/// That is lost if the program ends, or the request fails. The next check then goes by the mark
/// alone, and there's one copy that it replaces though another device wrapped it: the one that a
/// check lost a race to, and so knows, if it's still there. Nothing is lost by that. It holds
/// the same key as what replaces it, which this vault and the other device's each have a
/// wrapping of too. The other device hears that the password was changed elsewhere, and goes on
/// with its own. One that a check has found to hold another key is never replaced (`ANOTHER_KEY`).
fn owe_server_key(conn: &Connection, crypto: &CryptoService, master_key: &[u8; 32]) -> Result<Option<SyncMetadata>> {
    // One whose details can't be read is an account too
    if let Ok(None) = connection_details(conn, crypto, master_key) {
        return Ok(None);
    }
    let before = SyncRepository::new(conn).get_metadata()?.unwrap_or_default();
    remember_server_key(conn, before.server_key_seen.clone(), true)?;
    Ok(Some(before))
}

/// Give this device's vault the password `new`, in place of `current`.
///
/// A sealed account's key is wrapped anew as well, and so is one that is to be the account's. That
/// is stored with the vault's own, so the password needn't be kept to send it later.
///
/// All of it is stored or none. After a failure the app has the vault open as it was, or has no
/// database any more if it couldn't be opened again.
pub(crate) fn change_local_password(
    app: &mut App,
    current: &str,
    new: &str,
    master_key: &[u8; 32],
) -> Result<Changed> {
    let keys = {
        let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not unlocked"))?;
        WrappedKeys::make(db.connection(), master_key, new)?
    };
    pass(Point::BeforeStoring);
    let db = app.db.take().ok_or_else(|| anyhow::anyhow!("Database not unlocked"))?;
    let crypto = &app.crypto;
    let (mut before, mut stored, mut key) = (None, None, KeyOwed::NotJoined);
    let (db, changed) = db.change_password(current, new, |conn| {
        vault::store_local_envelope(conn, crypto, new, master_key)?;
        stored = present_envelope(conn)?;
        key = match keys.owe(conn, Over::LastSeen)? {
            Some(key) => key,
            // Another copy of the program has joined or left meanwhile. It can't from here on
            None => WrappedKeys::make(conn, master_key, new)?.owe(conn, Over::LastSeen)?.context("The account's key has changed")?,
        };
        // A sealed account has no use for the vault's own key
        if key == KeyOwed::NotJoined {
            before = owe_server_key(conn, crypto, master_key)?;
        }
        // What is stored for the next start is the old password. The setting comes back with
        // the new one
        conn.execute("UPDATE settings SET remember_password = 0", [])?;
        Ok(())
    });
    let changed = match &db {
        // A commit can report a failure and have been done all the same. That the new password
        // opens the envelope doesn't show it: it did before, if this finishes a change
        Some(db) if changed.is_err() && stored.is_some()
            && present_envelope(db.connection()).is_ok_and(|present| present == stored) => Ok(()),
        _ => changed,
    };
    app.db = db;
    changed.map(|()| Changed { owed: before.map(|before| Owed { before, envelope: stored }), key })
}

/// Take back what `owe_server_key` noted, unless there has been another change since.
fn forget_debt(app: &App, owed: &Owed) -> Result<()> {
    let conn = app.db.as_ref().context("Database not unlocked")?.connection();
    let before = &owed.before;
    write_for(conn, &SyncLink::default(), &AccountConnection::of(before), || {
        if present_envelope(conn)? != owed.envelope {
            return Ok(());
        }
        remember_server_key(conn, before.server_key_seen.clone(), before.server_key_stale)
    })
}

/// Change the notes password.
///
/// Only the wrapping changes, so no note needs re-encrypting. First everything on this
/// device: the vault, all at once, and then the password stored for the next start. The
/// server comes last, as it can take its time or never answer, and the program can be ended
/// meanwhile. If its copy can't be updated, the device remembers that it owes the server a
/// new wrapping, retries at the next unlock and sync, and says so, because until then a new
/// device can't join with the new password.
pub fn change_password(
    app: &mut App,
    current_password: &str,
    new_password: &str,
    master_key: &[u8; 32],
) -> Result<()> {
    // A running sync holds the old password, and it may be about to use it on the server
    super::sync::cancel_background_sync(app);

    let changed = change_local_password(app, current_password, new_password, master_key)?;
    app.debug_log("[ChangePassword] This device's vault has the new password");
    app.unlock_password = Some(Zeroizing::new(new_password.to_string()));
    super::auth::renew_stored_password(app, new_password);

    match changed.key {
        KeyOwed::Owed => return send_sealed_key(app, new_password, master_key),
        KeyOwed::Damaged => {
            app.error = Some(t!("envelope.key_damaged").to_string());
            return Ok(());
        }
        KeyOwed::NotJoined => {}
    }
    // Without an account there's nobody to tell
    let Some(owed) = changed.owed else {
        return Ok(());
    };
    match rewrap_on_server(app, current_password, new_password, master_key, &owed) {
        Ok(Rewrap::Done) => {}
        Ok(Rewrap::Refused(reason)) => {
            app.error = Some(reason);
            // Nothing is owed to a copy that has to be left alone
            if let Err(e) = forget_debt(app, &owed) {
                app.debug_log(&format!("[ChangePassword] Could not take the mark away: {e}"));
            }
        }
        // The account that it was for isn't this device's any more
        Err(e) if e.is::<SyncCancelled>() => {}
        Err(e) => {
            app.debug_log(&format!("[ChangePassword] Server wrapped key not updated: {}", e));
            let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not unlocked"))?;
            // Another copy of the program may have left the account meanwhile, and the debt with it
            if SyncRepository::new(db.connection()).get_metadata()?.is_some_and(|metadata| metadata.server_key_stale) {
                app.error = Some(t!("envelope.server_update_pending").to_string());
            }
        }
    }

    Ok(())
}

/// Send a sealed account's key as the change of password has wrapped it, or say that it's still owed.
fn send_sealed_key(app: &mut App, password: &str, master_key: &[u8; 32]) -> Result<()> {
    let db = app.db.as_ref().ok_or_else(|| anyhow::anyhow!("Database not unlocked"))?;
    let link = SyncLink::default();
    let sent = AccountVault::connected(db.connection(), master_key, &link)
        .and_then(|account| account.context("Syncing is off")?.send_owed_key(Some(password)));
    match sent {
        Ok(KeySent::PasswordElsewhere) => app.error = super::sealed::take_password_notice(app),
        // The next sync says what else there is to it. A server that is old or behind is still owed it
        Ok(sent) => {
            // What is owed to a key that is to be the account's goes up with the move, unless the
            // account has that key by now
            let sealed = SealedSyncRepository::new(db.connection());
            let has_moved = matches!(sent, KeySent::VaultChanged(_));
            if sealed.owed_to_own_vault()?.is_some() || has_moved && sealed.owes_keys()? {
                app.error = Some(t!("envelope.server_update_pending").to_string());
            }
        }
        Err(e) => {
            app.debug_log(&format!("[ChangePassword] The sealed account's wrapped key is still owed: {e:#}"));
            app.error = Some(t!("envelope.server_update_pending").to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{sync::SyncMetadata, Note};
    use crate::repository::{EncryptionRepository, NoteRepository};
    use crate::test_support::{local_server, made_up, read_request};
    use serde_json::{json, Value};
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    const USER_ID: &str = "b3c1f5a2-8f0e-4c55-9d52-2f6a1c0e7a11";

    fn blob_for(crypto: &CryptoService, password: &str, key: &[u8; 32]) -> String {
        let wrapping_key = crypto.derive_wrapping_key(password, USER_ID).unwrap();
        serde_json::to_string(&crypto.wrap_master_key(&wrapping_key, key).unwrap()).unwrap()
    }

    /// What a client said it wanted from a PUT.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct PutSeen {
        if_match: Option<String>,
        replace: Option<bool>,
    }

    /// Serves one wrapped key as the real server does, conditional writes included, and
    /// records what's put there.
    struct StubServer {
        endpoint: String,
        stored: Arc<Mutex<Option<String>>>,
        puts: Arc<Mutex<usize>>,
        seen: Arc<Mutex<Vec<PutSeen>>>,
        refusing_puts: Arc<Mutex<bool>>,
        /// Written by "another device" just before the next PUT is looked at
        written_first: Arc<Mutex<Option<String>>>,
        /// Answer the next GET as though there were no key
        hide_next_get: Arc<Mutex<bool>>,
        /// An older server: it offers no updatedAt and ignores conditions
        older: Arc<Mutex<bool>>,
        /// Done once, when the next request has come and before it's answered
        meanwhile: Arc<Mutex<Option<Meanwhile>>>,
    }

    type Meanwhile = Box<dyn FnOnce() + Send>;

    impl StubServer {
        fn start(blob: Option<String>) -> Self {
            let (listener, endpoint) = local_server();
            let stored = Arc::new(Mutex::new(blob));
            let puts = Arc::new(Mutex::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let refusing_puts = Arc::new(Mutex::new(false));
            let written_first: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let hide_next_get = Arc::new(Mutex::new(false));
            let older = Arc::new(Mutex::new(false));
            let meanwhile: Arc<Mutex<Option<Meanwhile>>> = Arc::default();
            let server_meanwhile = meanwhile.clone();
            let (server_stored, server_puts, server_seen) = (stored.clone(), puts.clone(), seen.clone());
            let (server_refusing, server_written, server_hiding, server_older) =
                (refusing_puts.clone(), written_first.clone(), hide_next_get.clone(), older.clone());

            std::thread::spawn(move || {
                let mut revision = 0;
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let Some(request) = read_request(&mut stream) else {
                        continue;
                    };
                    // It knows nothing of sealed sync, like every server until now
                    if request.path.starts_with("/api/v2/") {
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                        continue;
                    }
                    if let Some(act) = server_meanwhile.lock().unwrap().take() {
                        act();
                    }
                    let if_match = request.header("if-match").map(String::from);
                    let (method, body) = (request.method, request.body);
                    let is_older = *server_older.lock().unwrap();

                    let (status, reply) = if method == "PUT" && *server_refusing.lock().unwrap() {
                        ("500 Internal Server Error", "{}".to_string())
                    } else if method == "PUT" {
                        let request: Value = serde_json::from_slice(&body).unwrap();
                        let replace = request["replace"].as_bool();
                        server_seen.lock().unwrap().push(PutSeen { if_match: if_match.clone(), replace });

                        if let Some(blob) = server_written.lock().unwrap().take() {
                            *server_stored.lock().unwrap() = Some(blob);
                            revision += 1;
                        }

                        let mut stored = server_stored.lock().unwrap();
                        let allowed = is_older || match (&if_match, replace) {
                            (Some(tag), _) => stored.is_some() && *tag == format!("revision-{revision}"),
                            (None, Some(false)) => stored.is_none(),
                            (None, _) => true,
                        };

                        if allowed {
                            *stored = request["blob"].as_str().map(String::from);
                            *server_puts.lock().unwrap() += 1;
                            revision += 1;
                            ("200 OK", "{}".to_string())
                        } else {
                            ("409 Conflict", "{}".to_string())
                        }
                    } else {
                        let hidden = std::mem::take(&mut *server_hiding.lock().unwrap());
                        match server_stored.lock().unwrap().as_ref().filter(|_| !hidden) {
                            Some(blob) if is_older => ("200 OK", json!({
                                "blob": blob,
                                "kdfVersion": WRAPPING_KDF_VERSION,
                                "kdfIterations": WRAPPING_ITERATIONS,
                            }).to_string()),
                            Some(blob) => ("200 OK", json!({
                                "blob": blob,
                                "kdfVersion": WRAPPING_KDF_VERSION,
                                "kdfIterations": WRAPPING_ITERATIONS,
                                "updatedAt": format!("revision-{revision}"),
                            }).to_string()),
                            None => ("404 Not Found", "{}".to_string()),
                        }
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len(),
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                }
            });

            Self { endpoint, stored, puts, seen, refusing_puts, written_first, hide_next_get, older, meanwhile }
        }

        /// Fail every upload from now on, or stop failing them.
        fn refuse_puts(&self, refuse: bool) {
            *self.refusing_puts.lock().unwrap() = refuse;
        }

        /// Have another device write this blob after this client's next read.
        fn another_device_writes_first(&self, blob: String) {
            *self.written_first.lock().unwrap() = Some(blob);
        }

        fn last_put(&self) -> PutSeen {
            self.seen.lock().unwrap().last().unwrap().clone()
        }

        fn blob(&self) -> Option<String> {
            self.stored.lock().unwrap().clone()
        }

        fn put_count(&self) -> usize {
            *self.puts.lock().unwrap()
        }
    }

    /// A vault holding one note, under a key of its own.
    fn local_vault(notes_password: &str) -> (Database, [u8; 32], Note) {
        let crypto = CryptoService::new();
        let db = Database::in_memory(&made_up()).unwrap();
        let key = vault::unlock(db.connection(), &crypto, notes_password).unwrap();
        let note = Note::new("Written before connecting".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        (db, key, note)
    }

    fn adopt(db: &Database, endpoint: &str, notes_password: &str, key: &[u8; 32]) -> Result<[u8; 32]> {
        let client = AuthClient::new(endpoint.to_string());
        let server = ServerLink { client: &client, api_key: &made_up(), user_id: USER_ID };
        adopt_account_key(db, &CryptoService::new(), &server, notes_password, key)
    }

    #[test]
    fn a_blob_wrapped_with_the_notes_password_is_adopted() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let account_key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &account_key)));
        let (db, local_key, _) = local_vault(&notes_password);

        let adopted = adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        assert_eq!(adopted, account_key);
    }

    /// The attack: the server saw the account password at login, so it can wrap a
    /// key of its own with it. A device must not accept that key.
    #[test]
    fn a_blob_wrapped_with_the_account_password_is_refused() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let planted_key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &planted_key)));
        let (db, local_key, note) = local_vault(&notes_password);
        let before = EncryptionRepository::new(db.connection()).get().unwrap().unwrap();

        let error = adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap_err();

        assert_eq!(error.to_string(), t!("envelope.unwrap_failed"));

        // Nothing moved: the vault still opens with what it had
        let after = EncryptionRepository::new(db.connection()).get().unwrap().unwrap();
        assert_eq!(after.local_wrapped_master, before.local_wrapped_master);
        let kept = NoteRepository::new(db.connection()).get(&note.id, &local_key).unwrap().unwrap();
        assert_eq!(kept.content, note.content);
    }

    #[test]
    fn joining_an_account_keeps_local_notes_readable() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let account_key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &account_key)));
        let (db, local_key, note) = local_vault(&notes_password);

        adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        let moved = NoteRepository::new(db.connection()).get(&note.id, &account_key).unwrap().unwrap();
        assert_eq!(moved.content, note.content);

        // And the next unlock leads to the account's key
        assert_eq!(vault::unlock(db.connection(), &crypto, &notes_password).unwrap(), account_key);
    }

    #[test]
    fn a_note_that_will_not_move_leaves_the_vault_as_it_was() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let account_key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &account_key)));
        let (db, local_key, note) = local_vault(&notes_password);
        let stranger = crypto.generate_master_key();
        NoteRepository::new(db.connection()).create(&Note::new("Damaged".to_string()), &stranger).unwrap();

        assert!(adopt(&db, &server.endpoint, &notes_password, &local_key).is_err());

        let kept = NoteRepository::new(db.connection()).get(&note.id, &local_key).unwrap().unwrap();
        assert_eq!(kept.content, note.content);
        assert_eq!(vault::unlock(db.connection(), &crypto, &notes_password).unwrap(), local_key);
    }

    #[test]
    fn the_first_device_gives_the_account_its_key() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let server = StubServer::start(None);
        let (db, local_key, _) = local_vault(&notes_password);

        let adopted = adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        assert_eq!(adopted, local_key);
        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &notes_password, USER_ID, &blob).unwrap(), local_key);
    }

    /// An unlocked, connected app. `synced` says whether a sync has ever finished.
    fn connected_app(endpoint: &str, key: [u8; 32], synced: bool) -> App {
        let mut app = App::in_test_folder();
        let db = Database::in_memory(&made_up()).unwrap();

        let api_key = app.crypto.encrypt_text(&made_up(), &key).unwrap();
        let metadata = SyncMetadata {
            api_key: Some(serde_json::to_string(&api_key).unwrap()),
            user_id: Some(USER_ID.to_string()),
            sync_enabled: true,
            sync_endpoint: endpoint.to_string(),
            last_sync_at: synced.then(chrono::Utc::now),
            ..Default::default()
        };
        SyncRepository::new(db.connection()).update_metadata(&metadata).unwrap();

        app.db = Some(db);
        app.key = Some(key);
        app
    }

    #[test]
    fn a_synced_device_repairs_a_blob_its_password_cannot_open() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.put_count(), 1);
        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &notes_password, USER_ID, &blob).unwrap(), key);
    }

    #[test]
    fn a_device_that_has_never_synced_leaves_the_blob_alone() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        let mut app = connected_app(&server.endpoint, key, false);

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.put_count(), 0);
    }

    #[test]
    fn a_blob_that_opens_is_left_alone() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.put_count(), 0);
        assert!(app.error.is_none());
    }

    #[test]
    fn a_blob_holding_another_key_is_never_overwritten() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let (this_device, the_account) = (crypto.generate_master_key(), crypto.generate_master_key());
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &the_account)));
        let mut app = connected_app(&server.endpoint, this_device, true);

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.put_count(), 0);
        assert!(app.error.is_some());
    }

    #[test]
    fn changing_the_password_rewraps_the_servers_copy() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        change_password(&mut app, &old_password, &new_password, &key).unwrap();

        assert!(!seen_and_stale(&app).1);
        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &new_password, USER_ID, &blob).unwrap(), key);
        let conn = app.db.as_ref().unwrap().connection();
        assert_eq!(vault::unlock(conn, &crypto, &new_password).unwrap(), key);
    }

    #[test]
    fn changing_the_password_never_overwrites_a_different_account_key() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let (this_device, the_account) = (crypto.generate_master_key(), crypto.generate_master_key());
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &the_account)));
        let mut app = connected_app(&server.endpoint, this_device, true);
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &this_device).unwrap();

        change_password(&mut app, &old_password, &new_password, &this_device).unwrap();

        assert_eq!(server.put_count(), 0);
        assert!(!seen_and_stale(&app).1);
    }

    fn seen_and_stale(app: &App) -> (Option<String>, bool) {
        let db = app.db.as_ref().unwrap();
        let metadata = SyncRepository::new(db.connection()).get_metadata().unwrap().unwrap();
        (metadata.server_key_seen, metadata.server_key_stale)
    }

    #[test]
    fn opening_the_blob_proves_it_is_not_in_the_old_format() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        assert!(seen_and_stale(&app).0.is_none());

        repair_server_key(&mut app, &notes_password).unwrap();

        assert!(seen_and_stale(&app).0.is_some());
    }

    #[test]
    fn joining_an_account_counts_as_having_opened_its_blob() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let account_key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &account_key)));
        let (db, local_key, _) = local_vault(&notes_password);

        adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        let metadata = SyncRepository::new(db.connection()).get_metadata().unwrap().unwrap();
        assert!(metadata.server_key_seen.is_some());
    }

    #[test]
    fn giving_an_account_its_key_counts_as_having_seen_the_blob() {
        let notes_password = made_up();
        let server = StubServer::start(None);
        let (db, local_key, _) = local_vault(&notes_password);

        adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        let metadata = SyncRepository::new(db.connection()).get_metadata().unwrap().unwrap();
        assert!(metadata.server_key_seen.is_some());
    }

    /// Device A changes the password, which re-wraps the blob. Device B, still on the
    /// old password, can't open it, but it has opened the blob before, so it knows that
    /// isn't the old format. Overwriting would undo A's change, and A would then do the
    /// same to B: this is the ping-pong the flag exists to stop.
    #[test]
    fn a_password_change_on_one_device_is_not_undone_by_another() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));

        let mut device_a = connected_app(&server.endpoint, key, true);
        let mut device_b = connected_app(&server.endpoint, key, true);
        vault::store_local_envelope(device_a.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();
        repair_server_key(&mut device_a, &old_password).unwrap();
        repair_server_key(&mut device_b, &old_password).unwrap();

        change_password(&mut device_a, &old_password, &new_password, &key).unwrap();
        let after_the_change = server.blob().unwrap();
        let uploads = server.put_count();

        repair_server_key(&mut device_b, &old_password).unwrap();

        assert_eq!(server.put_count(), uploads);
        assert_eq!(server.blob().unwrap(), after_the_change);
        assert_eq!(device_b.error, Some(t!("envelope.password_changed_elsewhere").to_string()));
        assert_eq!(unwrap_server_key(&crypto, &new_password, USER_ID, &after_the_change).unwrap(), key);

        // Device A is unaffected, and neither device starts a fight
        repair_server_key(&mut device_a, &new_password).unwrap();
        assert_eq!(server.put_count(), uploads);
        assert!(device_a.error.is_none());
    }

    #[test]
    fn a_device_only_heals_once() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);

        repair_server_key(&mut app, &notes_password).unwrap();
        assert_eq!(server.put_count(), 1);

        // Another device has since changed the password
        *server.stored.lock().unwrap() = Some(blob_for(&crypto, &made_up(), &key));
        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.put_count(), 1);
        assert_eq!(app.error, Some(t!("envelope.password_changed_elsewhere").to_string()));
    }

    #[test]
    fn changing_the_password_leaves_a_blob_changed_elsewhere_alone() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        repair_server_key(&mut app, &old_password).unwrap();
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        *server.stored.lock().unwrap() = Some(blob_for(&crypto, &made_up(), &key));
        change_password(&mut app, &old_password, &new_password, &key).unwrap();

        assert_eq!(server.put_count(), 0);
        assert_eq!(app.error, Some(t!("envelope.password_changed_elsewhere").to_string()));
        assert!(!seen_and_stale(&app).1);
    }

    /// This device knows the blob from having lost a race to it, and never could open it. That
    /// a new wrapping is owed from now on mustn't count as leave to replace it.
    #[test]
    fn a_blob_known_to_be_another_devices_survives_a_password_change() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let elsewhere = blob_for(&crypto, &made_up(), &key);
        let server = StubServer::start(Some(elsewhere.clone()));
        let mut app = connected_app(&server.endpoint, key, true);
        let conn = app.db.as_ref().unwrap().connection();
        remember_server_key(conn, Some(crypto.hash(&elsewhere)), false).unwrap();
        vault::store_local_envelope(conn, &crypto, &old_password, &key).unwrap();

        change_password(&mut app, &old_password, &new_password, &key).unwrap();

        assert_eq!(server.put_count(), 0);
        assert!(!seen_and_stale(&app).1);
        assert_eq!(app.error, Some(t!("envelope.password_changed_elsewhere").to_string()));
    }

    /// The program ended once the vault had its new password, and never asked the server.
    #[test]
    fn a_change_that_never_reached_the_server_is_made_up_for() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        repair_server_key(&mut app, &old_password).unwrap();

        change_local_password(&mut app, &old_password, &new_password, &key).unwrap();
        assert!(seen_and_stale(&app).1);
        assert_eq!(server.put_count(), 0);

        repair_server_key(&mut app, &new_password).unwrap();

        assert!(app.error.is_none());
        assert!(!seen_and_stale(&app).1);
        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &new_password, USER_ID, &blob).unwrap(), key);
    }

    /// The same with its vault in a file, which another copy of the program can open.
    fn app_with_a_file(endpoint: &str, key: [u8; 32], password: &str) -> App {
        let mut app = connected_app(endpoint, key, true);
        let metadata = SyncRepository::new(app.db.as_ref().unwrap().connection()).get_metadata().unwrap().unwrap();
        let db = Database::open(&app.db_path, password).unwrap();
        SyncRepository::new(db.connection()).update_metadata(&metadata).unwrap();
        vault::store_local_envelope(db.connection(), &app.crypto, password, &key).unwrap();
        app.db = Some(db);
        app
    }

    /// Another copy of the program changes the password while the server has this one's next
    /// request, and hasn't asked the server yet. The file keeps the password that this copy can read it with.
    fn changed_meanwhile(server: &StubServer, app: &App, file_password: &str, new: &str, key: [u8; 32]) {
        let (path, file_password, new) = (app.db_path.clone(), file_password.to_string(), new.to_string());
        *server.meanwhile.lock().unwrap() = Some(Box::new(move || {
            let crypto = CryptoService::new();
            let other = Database::open_another(&path, &file_password).unwrap();
            vault::store_local_envelope(other.connection(), &crypto, &new, &key).unwrap();
            owe_server_key(other.connection(), &crypto, &key).unwrap();
        }));
    }

    /// On a build that doesn't encrypt the file, a copy that was unlocked with the old password
    /// goes on. What it finds with that says nothing about the new one.
    #[test]
    fn a_check_with_the_old_password_does_not_cancel_what_is_owed() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();
        change_local_password(&mut app, &old_password, &new_password, &key).unwrap();

        repair_server_key(&mut app, &old_password).unwrap();

        assert!(seen_and_stale(&app).1);
        repair_server_key(&mut app, &new_password).unwrap();
        assert!(app.error.is_none());
        assert!(!seen_and_stale(&app).1);
        assert!(unwrap_server_key(&crypto, &new_password, USER_ID, &server.blob().unwrap()).is_ok());
    }

    #[test]
    fn a_check_during_which_the_password_changes_does_not_cancel_what_is_owed() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = app_with_a_file(&server.endpoint, key, &old_password);
        changed_meanwhile(&server, &app, &old_password, &new_password, key);

        repair_server_key(&mut app, &old_password).unwrap();

        assert!(seen_and_stale(&app).1);
        repair_server_key(&mut app, &new_password).unwrap();
        assert!(app.error.is_none());
        assert!(unwrap_server_key(&crypto, &new_password, USER_ID, &server.blob().unwrap()).is_ok());
    }

    /// Two changes, the second while the key for the first is on its way, by a check or by the
    /// change itself. The server's copy is this device's own then, and the second replaces it.
    #[test]
    fn a_second_change_is_still_owed_once_the_first_is_delivered() {
        for is_by_a_check in [true, false] {
            let crypto = CryptoService::new();
            let [first, second, third] = [(); 3].map(|()| made_up());
            let key = crypto.generate_master_key();
            let server = StubServer::start(Some(blob_for(&crypto, &first, &key)));
            let mut app = app_with_a_file(&server.endpoint, key, &first);
            repair_server_key(&mut app, &first).unwrap();

            if is_by_a_check {
                change_local_password(&mut app, &first, &second, &key).unwrap();
                changed_meanwhile(&server, &app, &second, &third, key);
                repair_server_key(&mut app, &second).unwrap();
            } else {
                changed_meanwhile(&server, &app, &second, &third, key);
                change_password(&mut app, &first, &second, &key).unwrap();
            }

            assert_eq!(server.put_count(), 1);
            assert!(seen_and_stale(&app).1, "{is_by_a_check}");
            repair_server_key(&mut app, &third).unwrap();
            assert!(app.error.is_none(), "{is_by_a_check}");
            assert!(!seen_and_stale(&app).1);
            assert!(unwrap_server_key(&crypto, &third, USER_ID, &server.blob().unwrap()).is_ok());
        }
    }

    /// The account has another key than this device, which the last check found. A change that's
    /// cut off mustn't replace that with this device's: the other devices' notes are under it.
    #[test]
    fn a_change_that_is_cut_off_never_replaces_another_key() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let (this_device, the_account) = (crypto.generate_master_key(), crypto.generate_master_key());
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &the_account)));
        let mut app = connected_app(&server.endpoint, this_device, true);
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &this_device).unwrap();
        repair_server_key(&mut app, &old_password).unwrap();

        change_local_password(&mut app, &old_password, &new_password, &this_device).unwrap();
        repair_server_key(&mut app, &new_password).unwrap();

        assert_eq!(server.put_count(), 0);
        // Changing the password here to match wouldn't help
        assert!(app.error == Some(t!("envelope.diverged").to_string()), "after a check");

        // Nor can the next change open it with either password
        app.error = None;
        change_password(&mut app, &new_password, &made_up(), &this_device).unwrap();
        assert_eq!(server.put_count(), 0);
        assert!(app.error == Some(t!("envelope.diverged").to_string()), "after a change");
    }

    /// The way out of the warning above: set this device to the password the other
    /// device chose. The blob already opens with it, so there's nothing to upload.
    #[test]
    fn catching_up_with_a_password_changed_elsewhere_uploads_nothing() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        repair_server_key(&mut app, &old_password).unwrap();
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        *server.stored.lock().unwrap() = Some(blob_for(&crypto, &new_password, &key));
        change_password(&mut app, &old_password, &new_password, &key).unwrap();

        assert_eq!(server.put_count(), 0);
        assert!(app.error.is_none());

        repair_server_key(&mut app, &new_password).unwrap();
        assert!(app.error.is_none());
    }

    #[test]
    fn a_missing_blob_is_put_back_by_a_device_that_has_synced() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let key = crypto.generate_master_key();
        let server = StubServer::start(None);
        let mut app = connected_app(&server.endpoint, key, true);

        repair_server_key(&mut app, &notes_password).unwrap();

        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &notes_password, USER_ID, &blob).unwrap(), key);
    }

    /// A password change while the server is down: the local change stands, the user
    /// hears about it, and the device owes the server an upload until it gets through.
    #[test]
    fn a_failed_rewrap_is_remembered_and_retried() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        repair_server_key(&mut app, &old_password).unwrap();
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        server.refuse_puts(true);
        change_password(&mut app, &old_password, &new_password, &key).unwrap();

        assert_eq!(app.error, Some(t!("envelope.server_update_pending").to_string()));
        assert!(seen_and_stale(&app).1);
        assert_eq!(vault::unlock(app.db.as_ref().unwrap().connection(), &crypto, &new_password).unwrap(), key);

        server.refuse_puts(false);
        app.error = None;
        repair_server_key(&mut app, &new_password).unwrap();

        assert!(!seen_and_stale(&app).1);
        assert!(app.error.is_none());
        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &new_password, USER_ID, &blob).unwrap(), key);
    }

    /// An owed upload is only owed to the blob this device last knew. If another device
    /// has re-wrapped it since, this one's change has lost.
    #[test]
    fn an_owed_upload_does_not_overwrite_a_newer_change() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        repair_server_key(&mut app, &old_password).unwrap();
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        server.refuse_puts(true);
        change_password(&mut app, &old_password, &new_password, &key).unwrap();
        server.refuse_puts(false);

        let elsewhere = blob_for(&crypto, &made_up(), &key);
        *server.stored.lock().unwrap() = Some(elsewhere.clone());
        repair_server_key(&mut app, &new_password).unwrap();

        assert_eq!(server.blob().unwrap(), elsewhere);
        assert_eq!(app.error, Some(t!("envelope.password_changed_elsewhere").to_string()));
        assert!(!seen_and_stale(&app).1);
    }

    #[test]
    fn a_first_upload_says_it_is_one() {
        let notes_password = made_up();
        let server = StubServer::start(None);
        let (db, local_key, _) = local_vault(&notes_password);

        adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        assert_eq!(server.last_put(), PutSeen { if_match: None, replace: Some(false) });
    }

    /// Two devices join an empty account at once. The loser must take the winner's key,
    /// or the account ends up with notes under two keys.
    #[test]
    fn a_device_that_loses_the_first_upload_adopts_the_winners_key() {
        let crypto = CryptoService::new();
        let notes_password = made_up();
        let winners_key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &notes_password, &winners_key)));
        *server.hide_next_get.lock().unwrap() = true;
        let (db, local_key, note) = local_vault(&notes_password);

        let adopted = adopt(&db, &server.endpoint, &notes_password, &local_key).unwrap();

        assert_eq!(adopted, winners_key);
        assert_eq!(server.put_count(), 0);
        let moved = NoteRepository::new(db.connection()).get(&note.id, &winners_key).unwrap().unwrap();
        assert_eq!(moved.content, note.content);
    }

    #[test]
    fn a_repair_names_the_blob_it_read() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.last_put(), PutSeen { if_match: Some("revision-0".to_string()), replace: None });
        assert_eq!(server.put_count(), 1);
    }

    /// The race the flag alone can't close: a device that has never seen the blob reads
    /// it, can't open it, and another device changes the password before the write lands.
    /// Without a condition, that write would undo the change.
    #[test]
    fn a_repair_that_loses_a_race_leaves_the_winner_alone() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);

        let the_new_blob = blob_for(&crypto, &made_up(), &key);
        server.another_device_writes_first(the_new_blob.clone());

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.blob().unwrap(), the_new_blob);
        assert_eq!(server.put_count(), 0);
        assert_eq!(app.error, Some(t!("envelope.password_changed_elsewhere").to_string()));

        // Losing proved the blob isn't in the old format, so this device can't heal later
        let (seen, _) = seen_and_stale(&app);
        assert_eq!(seen, Some(crypto.hash(&the_new_blob)));
    }

    /// If the race was lost to the very password this device has, it's simply settled.
    #[test]
    fn a_repair_that_loses_to_its_own_password_is_finished() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        server.another_device_writes_first(blob_for(&crypto, &notes_password, &key));

        repair_server_key(&mut app, &notes_password).unwrap();

        assert!(app.error.is_none());
        assert_eq!(server.put_count(), 0);
        assert!(seen_and_stale(&app).0.is_some());
    }

    #[test]
    fn a_password_change_says_it_means_to_replace() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        change_password(&mut app, &old_password, &new_password, &key).unwrap();

        assert_eq!(server.last_put(), PutSeen { if_match: None, replace: Some(true) });
    }

    /// `If-Match` can fail on an older server, so it only goes to one that offers an
    /// updatedAt, and the repair still works there.
    #[test]
    fn an_older_server_gets_no_if_match_and_a_repair_still_lands() {
        let crypto = CryptoService::new();
        let (notes_password, account_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &account_password, &key)));
        *server.older.lock().unwrap() = true;
        let mut app = connected_app(&server.endpoint, key, true);

        repair_server_key(&mut app, &notes_password).unwrap();

        assert_eq!(server.last_put(), PutSeen { if_match: None, replace: Some(false) });
        let blob = server.blob().unwrap();
        assert_eq!(unwrap_server_key(&crypto, &notes_password, USER_ID, &blob).unwrap(), key);
    }

    #[test]
    fn an_owed_rewrap_names_the_blob_it_replaces() {
        let crypto = CryptoService::new();
        let (old_password, new_password) = (made_up(), made_up());
        let key = crypto.generate_master_key();
        let server = StubServer::start(Some(blob_for(&crypto, &old_password, &key)));
        let mut app = connected_app(&server.endpoint, key, true);
        repair_server_key(&mut app, &old_password).unwrap();
        vault::store_local_envelope(app.db.as_ref().unwrap().connection(), &crypto, &old_password, &key).unwrap();

        server.refuse_puts(true);
        change_password(&mut app, &old_password, &new_password, &key).unwrap();
        server.refuse_puts(false);
        app.error = None;

        repair_server_key(&mut app, &new_password).unwrap();

        assert_eq!(server.last_put().if_match.as_deref(), Some("revision-0"));
        assert!(app.error.is_none());
    }
}
