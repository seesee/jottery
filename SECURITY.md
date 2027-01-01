# Security Policy

This document outlines the security architecture of Jottery and provides guidance for secure deployment.

## Reporting Vulnerabilities

If you discover a security vulnerability, please report it privately:

1. **Do not** open a public GitHub issue
2. Use GitHub's **Report a vulnerability** button on the repository's **Security** tab. Only the maintainers can read the report
3. Include a detailed description of the vulnerability, and how to reproduce it
4. Allow reasonable time for a fix before public disclosure

We aim to acknowledge reports within 48 hours and provide a fix timeline within 7 days.

## Supported Versions

Only the latest release gets security fixes. Fixes are not backported to older releases, so upgrade to the latest release (see "Upgrading" in the [README](README.md#upgrading)).

## Security Architecture

### End-to-End Encryption

All sensitive data is encrypted on the client, with the vault's master key, before it is stored or sent to the server. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) shows which fields are encrypted and which the server can read.

| Data Type | Encryption | Key Source |
|-----------|------------|------------|
| Note content | AES-256-GCM | Master key |
| Tags | AES-256-GCM | Master key |
| Attachment data | AES-256-GCM | Master key |
| Attachment filenames | AES-256-GCM | Master key |
| Saved search names | AES-256-GCM | Master key |
| Saved search queries | AES-256-GCM | Master key |

**The server never sees unencrypted note content, tags, or attachments.**

This depends on your notes password and account password being different. The server receives your account password when you sign in, so if the two match it could unwrap the master key it stores. Clients refuse a match when either password is being chosen, and warn if an existing vault already has one. Changing your notes password restores the guarantee.

### Keys in Memory

Locking overwrites the raw master key bytes and drops the key, but JavaScript can't guarantee more than that: a `CryptoKey` can't be wiped, and copies stay in memory until the browser reclaims them. Someone with access to a running browser's memory could still recover a key after a lock.

### Envelope Encryption (v1.1.0+)

Jottery uses an envelope encryption model that decouples the master key from the user's password:

```
Password + Device Salt ──PBKDF2──▶ Device Key ──AES-GCM──▶ Wrapped Master Key (local)
Password + User ID     ──PBKDF2──▶ Wrapping Key ─AES-GCM─▶ Wrapped Master Key (server)
                                    Master Key ──AES-GCM──▶ Encrypted Notes
```

- A **random 256-bit master key** encrypts all note data
- The master key is **wrapped** (encrypted) with a device-specific key derived from the password
- A second wrapped copy is stored on the server for multi-device onboarding
- **Password changes** only re-wrap the master key — no note re-encryption needed (O(1) operation)
- **New devices** download the server-wrapped master key and unwrap it with the user's password

#### Key Derivation

| Purpose | Algorithm | Iterations | Salt |
|---------|-----------|------------|------|
| Device key (local unlock) | PBKDF2-SHA256 | 600,000 | 32-byte random per device |
| Wrapping key (server) | PBKDF2-SHA256 | 1,000,000 | User ID (UTF-8) |
| Legacy key (pre-envelope) | PBKDF2-SHA256 | 600,000 | 32-byte random per vault |

The higher iteration count for the server wrapping key provides additional protection since the wrapped blob is stored remotely.

#### Legacy Vaults

Vaults created before v1.1.0 use a legacy model where the master key is derived directly from the password + salt. These vaults are automatically migrated to envelope encryption on next unlock when sync is enabled. The migration is transparent and non-destructive — if it fails, the legacy path continues to work.

### Password Hashing (Server)

User account passwords are hashed using Argon2id:

- **Memory**: 19,456 KiB
- **Iterations**: 2
- **Parallelism**: 1

These parameters follow OWASP recommendations for server-side password storage.

### API Key Security

- Device API keys are 32 bytes of cryptographically secure random data
- Keys are SHA-256 hashed before storage in the database
- Each device has a unique API key
- Keys can be individually revoked or deleted from the admin dashboard

### Admin Audit Log

Approving, deactivating, reactivating and deleting users, resetting passwords, changing roles and storage settings, and revoking or renaming devices are recorded permanently in the `admin_audit_log` table, with the admin, the target, the time, the client address and the user agent. Actions taken with `jottery-admin` are recorded with no admin named. Admins can read it at `GET /api/v1/admin/audit`, filtered by `adminId`, `targetId`, `action`, `from` and `to`.

The record outlives the accounts it mentions, so it keeps ids, addresses and user agents after a user is deleted. There is no automatic expiry. It holds no passwords and nothing from notes. Recording happens after the action and is advisory: if a write fails, the action stands and the server logs an error, so alert on `Audit log write failed` if you depend on it.

### Session Management

- Admin sessions use tokens of 32 random bytes (64 hex characters), SHA-256 hashed before storage
- User portal sessions use the same mechanism
- Default session expiry: 1 day (configurable via `SESSION_EXPIRY_DAYS`). A session is a way into the account, its settings and its wrapped key, so it's kept short. The cost is signing in to the dashboards daily. Device keys don't expire, so sync isn't affected
- Sessions are invalidated on logout
- Changing a password ends the account's other sessions, and an admin reset ends all of them. Device keys aren't tied to the password, so they keep working unless the admin also asks to revoke them
- With `ENABLE_HSTS=true`, the admin dashboard and user portal keep their session in an HttpOnly, Secure, SameSite=Strict cookie, scoped to their own API, which script can't read. A request that changes anything must also carry a custom header, so another site can't forge one. HttpOnly stops a token being stolen, not a script in the same origin using the session while it lasts, so serving the dashboards from their own origin is stronger still
- Without it, on an install reached over plain HTTP, the dashboards keep their session in `sessionStorage`, so it belongs to one browser tab and ends when the tab closes. They share an origin with the web client, so a script running in the web client in another tab can't read it, but one running in that same tab could. Don't use a dashboard tab for your notes

### SSE Token Security

Server-Sent Events (SSE) connections use short-lived tokens instead of API keys:

- Tokens are obtained by exchanging a valid API key via an authenticated endpoint
- Tokens are 32 random bytes, and expire after 5 minutes
- A device can hold at most 8 open streams, and an account 32
- Tokens are SHA-256 hashed before storage (in-memory only)
- This prevents API keys from appearing in URLs, browser history, or server logs

## Deployment Security Checklist

Before deploying Jottery to production, complete this checklist:

### Required

- [ ] **Set the admin password**
  - Set `DEFAULT_ADMIN_PASSWORD` before first run, or use the random password the server logs once and change it at first sign-in
  - An older install still on the old default password can do nothing in the admin dashboard until the password is changed
  - Use a strong password (12+ characters)

- [ ] **Enable HTTPS/TLS**
  - Deploy behind a reverse proxy (Caddy, Nginx, Traefik)
  - Obtain valid TLS certificates (Let's Encrypt recommended)
  - Never expose the application over plain HTTP in production

- [ ] **Set CORS origins** (if using external clients)
  ```bash
  -e CORS_ALLOWED_ORIGINS=https://your-domain.com
  ```

### Recommended

- [ ] **Configure session expiry**
  ```bash
  -e SESSION_EXPIRY_DAYS=1  # The default. Raise it only if daily sign-in is a real cost
  ```

- [ ] **Set up database backups**
  - The SQLite database is stored in `/app/data/jottery.db`
  - Back up regularly (daily recommended)
  - Store backups encrypted and off-site

- [ ] **Enable disk encryption**
  - The server SQLite database is not encrypted at rest
  - Use full-disk encryption (LUKS, FileVault, BitLocker)

- [ ] **Configure logging and monitoring**
  - Monitor for unusual access patterns
  - Set up alerts for failed login attempts
  - Review logs periodically

- [ ] **Restrict network access**
  - Use firewall rules to limit access
  - Consider VPN for internal deployments
  - Limit the admin dashboard to known addresses with `ADMIN_ALLOWED_IPS`. Behind another proxy, restrict `/admin`, `/api/v1/admin` and `/api/v1/auth/login` there instead

### Environment Variables

| Variable | Default | Security Impact |
|----------|---------|-----------------|
| `DEFAULT_ADMIN_PASSWORD` | *(none)* | **Critical** — If unset, a random password is generated and logged once |
| `SESSION_EXPIRY_DAYS` | `1` | Lower values reduce session hijacking window |
| `CORS_ALLOWED_ORIGINS` | *(none)* | Restrict to trusted domains |
| `TRUSTED_PROXY_HOPS` | `0` (`1` in the Docker image) | Set to the number of proxies in front of the server. Too low and clients share one rate limit; too high and they can forge their address |
| `MAX_PAYLOAD_SIZE` | `104857600` | Limits request size (DoS prevention). Each user's upload limit still applies beneath it |
| `ENABLE_HSTS` | `false` | Set to `true` on HTTPS deployments so browsers refuse to downgrade to plain HTTP |
| `ADMIN_ALLOWED_IPS` | *(everyone)* | Limits who can reach the admin dashboard and its API |

## Known Limitations

### Server-Side SQLite At-Rest Encryption

The server-side SQLite database is **not encrypted at rest**. While all sensitive note data is encrypted client-side before storage, metadata (user IDs, timestamps, note IDs) is stored in plaintext.

**Mitigation**: Use full-disk encryption on the server.

### TUI Local Database

The macOS release of the TUI uses SQLCipher for its local database, which provides transparent AES-256 encryption at rest. The database password is derived from the user's vault password.

So on that build the notes password opens two things: the file, and the wrapped master key in it. A password change gives both the new password in one database transaction, and asks the server only after that. Releases up to 1.6.2 did it in two steps with the server in between, and a program that ended there left a vault that no password opened. Later releases recognise such a vault and finish the change (see the TUI's README).

The Linux and Windows releases use plain SQLite, so the database file itself isn't encrypted. Notes and tags inside it still are, but your email, server address, attachment names and dates are not. The TUI says so on its unlock screen. On Linux and macOS the file can only be read by your own user. For anything stronger, use full-disk encryption.

### Remember Password Feature (TUI)

The TUI "Remember Password" feature has two backends:

**macOS Keychain** (preferred): On macOS, the TUI uses the system keychain for secure password storage. This requires the binary to be properly code-signed. Ad-hoc signed binaries fall back to file-based storage.

**File-based** (fallback): Stores an obfuscated copy of the password:

- Uses AES-256-GCM with a **hardcoded key** (visible in source code)
- Provides convenience, not security
- File stored at `~/.config/jottery/.jottery_remember` with mode `0600`
- Anyone with access to the file and source code can recover the password

**Recommendation**: Only use file-based password storage on trusted, single-user systems. Prefer the macOS Keychain backend where available. For shared or untrusted systems, enter your password each time.

### Browser Session Storage

The web client can keep your notes password in the browser, so you don't have to type it each time:

- **Remember Password** keeps it in `localStorage`, until you turn the option off.
- **Persist Session** keeps it in `sessionStorage`, until the tab closes.

Either way it's the password itself, base64 encoded. That isn't encryption: anyone who can read your browser profile, and any script running on the same origin, can recover the actual password. It is **not** synced to the server.

**Recommendation**: Don't use either option on a shared or untrusted machine.

A web vault with sync switched off may only connect to its own origin (`connect-src 'self'`), so a script that got into the page couldn't send notes anywhere else. Turning sync on may reload the page to widen that.

### iOS

- The vault is a SQLite database in the app's container. Note content, tags and attachments in it are encrypted; dates, flags and other metadata are not. It is included in iCloud and device backups, because a vault that isn't synced has no other copy.
- **Biometric unlock** keeps the master key in the Keychain, readable only on this device, only while it has a passcode, and only by the faces or fingers enrolled when it was stored. Enrolling another makes it unreadable.
- The sync API key is kept in the Keychain, readable only while the device is unlocked, and never in a backup or on another device.
- Text and files shared into Jottery from other apps wait, unencrypted and outside backups, until the app is next unlocked. There is no time limit on how long they wait.
- A note copied to the pasteboard expires after 10 minutes.

### Password Recovery

There is **no password recovery mechanism**. If you forget your password:

- Your encrypted notes cannot be recovered
- You must delete your account and start fresh
- This is by design — we cannot decrypt your data

With envelope encryption, the server stores a wrapped copy of the master key, but it can only be unwrapped with the correct password. There is no backdoor.

**Recommendation**: Use a password manager.

### Wrapped Key Security

The server-stored wrapped master key is encrypted with a key derived from `password + userId` using PBKDF2 with 1,000,000 iterations. An attacker who compromises the server database would need to brute-force the user's password to unwrap the master key. The high iteration count makes this computationally expensive.

The wrapped key blob contains no information about the password — it is indistinguishable from random data without the correct wrapping key.

**This depends on your notes password being different from your account password.** The server receives your account password in plaintext when you sign in, so if the two match, whoever controls the server has what it takes to unwrap your master key, with no brute force needed. Clients refuse a match when you choose a new password, and warn about an existing one when they can tell.

## Security Best Practices

### For Users

1. **Use a strong, unique password** (12+ characters)
2. **Use a password manager** to store your Jottery password
3. **Enable HTTPS** when connecting to sync servers
4. **Review connected devices** periodically in the admin or user portal
5. **Delete devices** you no longer use
6. **Create backups** regularly and store them securely

### For Administrators

1. **Keep software updated** — Apply updates promptly
2. **Monitor access logs** for suspicious activity
3. **Review user accounts** — Deactivate unused accounts
4. **Test backups** — Verify you can restore from backups
5. **Use separate admin account** — Don't use the admin account for daily notes

## Threat Model

### What Jottery Protects Against

- **Server compromise** — Attacker gains encrypted blobs, not plaintext. The wrapped master key requires the user's notes password to unwrap, which is why it must differ from the account password (see [Wrapped Key Security](#wrapped-key-security)).
- **Network eavesdropping** — with TLS. Note content is encrypted before it is sent, but without TLS the account password and session tokens travel in clear, and the account password is what a sign-in uses. Always put TLS in front of a server that is reached over a network.
- **Unauthorised access** — every route that reads or changes an account's data needs a device key, a session or, for inbox submissions, an inbox token. Registration, sign-in and the account status checks don't, and one of those, `GET /api/v1/user/status`, tells anyone whether an email address has an account.
- **Accidental data exposure** — All sensitive data is encrypted before leaving the client.
- **Password change overhead** — Envelope encryption means password changes don't require re-encrypting all notes.

### What Jottery Does NOT Protect Against

- **Compromised client device** — Attacker has access to decrypted notes in memory
- **Keylogger/malware** — Password can be captured at input
- **Weak passwords** — Brute-force attacks on the wrapped master key
- **Rubber-hose cryptanalysis** — User coercion
- **Compromised server + weak password** — If the server is compromised AND the user has a weak password, the wrapped master key could be brute-forced

### What a Malicious or Compromised Server Can Do

The clients treat the server as untrusted for the content of notes, but not for everything. These are known limits, each tracked as an open issue:

- **See metadata.** Note ids, creation and modification times, pinned, archived, locked and deleted flags, note colour, syntax language, the number and size of attachments and their MIME types, and account and device details are stored in plaintext. Inbox items are stored unencrypted until they are accepted.
- **Change metadata and delete notes.** Those plaintext fields aren't authenticated, so the server can change them, or mark notes deleted, and the clients will apply it.
- **Swap encrypted fields.** An encrypted field isn't bound to the note or field it belongs to, so the server could move one note's encrypted content, tags or attachment into another note without the client noticing.
- **Weaken the wrapped key's salt.** The key that wraps the server-held copy of the master key is derived with the user id as its salt, and the server chooses the user id.
- **Keep access after a password change.** Changing the password re-wraps the master key but doesn't replace it, so anyone who already has the master key, or an old wrapped copy and the old password, can still read notes encrypted afterwards.
- **Read the account password.** The server receives it at every sign-in, which is why it must differ from the notes password (see [Wrapped Key Security](#wrapped-key-security)).

### Sealed Sync (Not Switched On)

The clients and the server contain a second way to sync that closes several of the limits above. **It isn't switched on, so it protects nobody yet**: no released client uses it, of the clients only web and the TUI can join a sealed account, and a server lets no account in unless its operator sets `SEALED_SYNC`. Until then the list above is what holds. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#two-ways-to-sync) explains the two ways.

**What it will protect, for an account that uses it:**

- **Everything in a note is encrypted as one item**: text, tags, dates, flags, colour, language, and the names and types of its files. So are versions and saved searches. The server can no longer read or change any of these by themselves.
- **An item is bound to what it is.** Its kind, id and revision are authenticated with it, and a file's id with the file. An item or file that was changed, or passed off as another, doesn't open, and the client keeps its own copy and records that it couldn't verify the server's.
- **Only a deletion made by one of the account's devices deletes.** It is sealed like everything else.
- **The server doesn't choose the salt** of the wrapped key. That is random, and the user id and the key's generation are authenticated with it.
- **The key for the server's copy is separate** from the key of each device's own vault, so that it can be replaced without re-encrypting the devices. The web client and the TUI can do that, where a server allows it; iOS can't yet.

So a server won't be able to make a device show, send or delete anything that no device of the account made. A device that was lost or stolen while it was in the account is still one of its devices: what it seals is genuine.

#### What a Server Can Do That No Client Can See

Sealing proves who made an item, not that it is the latest one, or that it is all there is. A malicious or compromised server will still be able to:

- **Withhold.** It can leave out a change, a file or everything, and the device believes that it is up to date. Clients pull everything again every 30 days, which finds what was left out, but not if the server leaves it out then too.
- **Stay behind.** It can serve only states that it once had. A device recognises a state as older, and sends its own again, only if that state is among the note's last 50 changes. Anything older it takes for the newest, as a new device or one that was away for long does with any old state. An edit that hasn't been sent isn't replaced. Otherwise:
  - **An old text** replaces the one on the device, whose own goes into the note's history. If the note had already changed 50 times by the old state, nothing looks wrong to the device, and that version stays on it alone.
  - **An old deletion** of a note that was brought back, and has changed 50 times since, deletes it again. iOS puts it in the bin. So does the TUI, which asks first if there are 10 or more within 24 hours. Web uses the bin if the note had changed fewer than 50 times when it was deleted, or if many are deleted at once. If not, it removes the note for good, with its history. Web is planned to use the bin here too, before anyone can join.
- **Say that it took what it threw away.** The device marks the item as sent. A note that the server still has in an older state is sent again after the next full pull, if that state is among the note's last 50 changes. If not, the device takes the older state, as above. A new note is sent again only when it is changed, and a version only when the device finds that the server has lost a state of its note. Until then the only copy is on that device.
- **Serve devices differently.** Each sees something consistent. They find out only if one of them gets a state that the other made.
- **Delete everything.** The devices keep what they hold. What only the server had is lost.
- **Refuse or stall.** That shows, but not whether it is ill will or a fault. A server can also have a device fetch up to 100 MB for a file that never ends, at each sync.
- **Fill storage with records.** A device records each item that it couldn't verify, and one genuine deletion sent under 10,000 ids leaves 10,000 records. Nothing limits them until the next full pull, which clears them.
- **See** ids, kinds, sizes and times of arrival, which versions and files belong to which note, which items are deleted for good, and which revision follows which. Account email, device names, and inbox items until they are accepted, are plaintext as they are today.

These limits stay as they are:

- **The account password.** The server still receives it at every sign-in, so it must differ from the notes password.
- **An old password.** Changing the notes password doesn't change the sync key. Whoever kept an old wrapped key, the server included, and knows the old password can still read everything, later notes too. Only a new sync key ends that, which the web client and the TUI can make, where a server allows it.
- **A weak notes password.** The server holds the wrapped key, so it can guess at the password as often as it likes, without anybody noticing.
- **The web client's code** comes from the server, so a web user has to trust it.
- **A device's own vault** can be opened by someone who has the device's storage from before a password change, and the old password.

## Cryptographic Details

### Algorithms

| Purpose | Algorithm | Key Size |
|---------|-----------|----------|
| Note encryption | AES-256-GCM | 256 bits |
| Master key wrapping | AES-256-GCM | 256 bits |
| Device key derivation | PBKDF2-SHA256 | 256 bits |
| Server wrapping key derivation | PBKDF2-SHA256 | 256 bits |
| Password hashing (server) | Argon2id | — |
| API key hashing | SHA-256 | 256 bits |
| Session tokens | 32 random bytes + SHA-256 | 256 bits |
| SSE tokens | 32 random bytes + SHA-256 | 256 bits |

### Libraries

| Client | Cryptographic Library |
|--------|----------------------|
| Web client | Web Crypto API (browser native) |
| iOS client | CryptoKit (AES-GCM), CommonCrypto (PBKDF2) |
| TUI client | `aes-gcm`, `pbkdf2`, `sha2` (Rust crates) |
| Server | `argon2`, `sha2` (Rust crates) |

### Nonce/IV Generation

All AES-256-GCM operations use a 12-byte (96-bit) randomly generated nonce via a cryptographically secure random number generator. Nonces are stored alongside the ciphertext in the encrypted data format:

```json
{"ciphertext": "<base64>", "iv": "<base64>"}
```

The GCM authentication tag (16 bytes) is appended to the ciphertext.

## Updates

For the latest version of this policy, see the repository at: https://github.com/seesee/jottery
