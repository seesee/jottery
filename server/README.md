# Jottery Sync Server

A lightweight, self-hosted sync server for Jottery that stores encrypted note data. The server never decrypts data - it simply manages encrypted payloads and handles conflict resolution through versioning.

## Features

- **End-to-end encryption**: Server stores only encrypted payloads
- **SQLite backend**: Simple, portable database
- **RESTful API**: Standard HTTP/JSON interface
- **Conflict resolution**: each note carries a hash chain, so an edit made on top of the server's copy wins and true conflicts are detected; timestamps decide only when one side has no hash, between two copies of a note's first text, and when a first text has another hash but exactly the same time, which counts as the same save
- **Multi-user, multi-device**: accounts need an admin's approval, and each device gets its own API key
- **Attachment support**: Store encrypted file attachments
- **Inbox**: a separate, submit-only token lets scripts drop notes into an account
- **Same-origin by default**: set `CORS_ALLOWED_ORIGINS` to let a web client on another origin call it

## Requirements

- **Rust**: 1.94 or later (for building; the exact toolchain is pinned in `rust-toolchain.toml`)
- **SQLite**: 3.35+ (bundled with sqlx)

## Quick Start

### 1. Configuration

Copy the example environment file and edit as needed:

```bash
cd server
cp .env.example .env
```

Edit `.env` to configure your server:

```env
# Database location (SQLite file)
DATABASE_URL=sqlite:jottery.db

# Server port
PORT=3030

# Largest request body in bytes. Each user's upload limit still applies beneath it.
# Default: 100 MB (104857600 bytes)
MAX_PAYLOAD_SIZE=104857600

# Logging level (trace, debug, info, warn, error)
RUST_LOG=info
```

### 2. Build

Build the server in release mode for optimal performance:

```bash
cargo build --release
```

The compiled binary will be at `./target/release/jottery-server`.

### 3. Run

Run the server directly:

```bash
./target/release/jottery-server
```

Or with cargo:

```bash
cargo run --release
```

The server will:
1. Initialize the SQLite database
2. Run database migrations automatically
3. Start listening on the configured port (default: 3030)

### 4. Verify

Check the server is running:

```bash
curl http://localhost:3030/health
# Should return: OK
```

## Admin Dashboard

The server includes a web-based admin dashboard for managing users, viewing statistics, and monitoring server activity.

### Accessing the Dashboard

Navigate to: `http://localhost:3030/admin`

### Admin Credentials

The admin account is `admin@localhost` unless you set `DEFAULT_ADMIN_EMAIL`. On first start:

- If `DEFAULT_ADMIN_PASSWORD` is set and meets the password policy, it is applied.
- Otherwise the server generates a random password and prints it once in its log. You must change it at first sign-in. If you lose it before signing in, restart the server to generate another.

**Upgrading an older install:** an admin account still on the old default password keeps working, so you aren't locked out, but every admin route is blocked until the password is changed. Devices keep syncing in the meantime. Setting `DEFAULT_ADMIN_PASSWORD` and restarting also replaces the old password.

### Admin Features

**Users:**
- List users with their device and note counts, and approve pending registrations (there is no reject: delete the account instead)
- Deactivate and reactivate accounts; delete an account and everything in it
- Grant or revoke the admin role (the last admin can't be demoted)
- Reset a user's password, optionally revoking all their device keys too
- Set per-user limits: storage quota, largest upload, inbox items and inbox size
- See each user's devices, storage and inbox usage; rename, revoke or delete a device

**Server:**
- Totals: users (approved, pending, active), devices, notes and storage

**Audit log:** a permanent record of what admins have done: approving, deactivating, activating and deleting users, resetting passwords, granting and revoking admin, changing a user's limits, revoking, deleting and renaming devices, and changing their own password. Each entry has the admin, the target, the time and the client's address and browser. It records no sync activity.

**Your account:** change your password; sessions last one day by default (`SESSION_EXPIRY_DAYS`).

The same bundle serves the **user portal** at `/user`, where anyone with an approved account can see their usage, change their password, manage their devices and inbox token, and delete their notes or account.

### Security Recommendations

1. **Set Admin Credentials:** Set `DEFAULT_ADMIN_EMAIL` and `DEFAULT_ADMIN_PASSWORD` in `.env` before deployment, or use the random password the server logs once
2. **Configure CORS:** Set `CORS_ALLOWED_ORIGINS` to your frontend domain(s) in production (comma-separated list)
3. **HTTPS Only:** Always use HTTPS in production (configure with reverse proxy like Nginx/Caddy)
4. **Strong Password Hashing:** Adjust `ARGON2_M_COST`, `ARGON2_T_COST`, `ARGON2_P_COST` for your security requirements
5. **Session Security:** Configure `SESSION_EXPIRY_DAYS` based on your security needs (shorter = more secure)
6. **Rate Limiting:** Built in, but set `TRUSTED_PROXY_HOPS` if you run behind a reverse proxy (see [Rate Limiting](#rate-limiting))
7. **Review Users:** Regularly review pending registrations and active users
8. **Review the Audit Log:** check what admins have done, and from where
9. **Backup Database:** Regular backups include all user data and credentials (passwords are hashed)

## API Endpoints

The sync protocol, the account routes and the dashboard sessions are described in
[docs/sync-protocol.md](../docs/sync-protocol.md), which is the reference for client
authors. The inbox is in [docs/INBOX-API.md](../docs/INBOX-API.md). Every error has
the shape `{ "error": "message" }`, sometimes with a `code`.

This section covers what those leave out: signing in to the dashboard, and the
admin routes. It also lists the routes of [sealed sync](#sealed-sync), which is off
by default.

### Register User Account

Create a new user account (pending admin approval).

```http
POST /api/v1/auth/register-user
Content-Type: application/json

{
  "email": "user@example.com",
  "password": "secure-password-min-12-chars"
}
```

**Response** (201 Created):
```json
{
  "userId": "uuid-v4",
  "email": "user@example.com",
  "status": "pending_approval",
  "message": "Account created. Awaiting admin approval."
}
```

**Errors:**
- `400` - Invalid email format, or a password that fails the policy (`PASSWORD_COMPLEXITY`, at least 12 characters)
- `409` - Email already registered

### Admin Login

Sign in to the admin dashboard. The user portal's equivalent is `POST /api/v1/user/login`, which takes and returns the same.

```http
POST /api/v1/auth/login
Content-Type: application/json

{
  "email": "admin@localhost",
  "password": "your-admin-password"
}
```

**Response** (200 OK):
```json
{
  "sessionId": "64-character-hex-token",
  "expiresAt": "2025-01-06T10:30:00Z",
  "user": {
    "id": "uuid-v4",
    "email": "admin@localhost",
    "isAdmin": true
  },
  "mustChangePassword": false
}
```

When `mustChangePassword` is true, the session can only change the password or sign out until it has.

**Errors:**
- `401` - Wrong email or password
- `403` - Not an admin (`Admin access required`), not approved, or deactivated
- `429` - Too many wrong passwords for this address; wait `retryAfter` seconds

**Session usage:** send the token on each admin request:
```http
Authorization: Bearer <sessionId>
```
A browser may instead ask for a cookie with `"cookieSession": true` in the request. On a server with `ENABLE_HSTS=true`, the response then sets an `HttpOnly`, `Secure` cookie and has `"cookieSession": true` and no `sessionId`; any other server ignores the field. A cookie request that changes something needs the header `X-Requested-With: JotteryDashboard`. See "Dashboard sessions" in the sync protocol.

A missing, expired or signed-out session gets 401 with `code: "session_expired"`. A session whose account is deactivated or unapproved afterwards gets 403 with `code: "account_inactive"`; one whose account loses the admin role gets 403 with `code: "not_admin"`. Both mean the session is over.

### Register Device

Register a device for an existing, approved user.

```http
POST /api/v1/auth/register-device
Content-Type: application/json

{
  "email": "user@example.com",
  "password": "user-password",
  "deviceName": "My Laptop",
  "deviceType": "web"
}
```

**Response** (201 Created):
```json
{
  "clientId": "uuid-v4",
  "apiKey": "64-character-hex-string",
  "userId": "uuid-v4",
  "deviceName": "My Laptop"
}
```

`deviceType` is a short word (at most 32 letters, digits, `-`, `_`, `.` or spaces); the clients send `web`, `ios`, `tui` or `cli`.

**Errors:**
- `400` - Device name or type not allowed
- `401` - Invalid email or password
- `403` - User not approved or account deactivated

⚠️ **Important**: Save the `apiKey` - it's only returned once and cannot be recovered!

To add another device without the password, `POST /api/v1/auth/clone-device` with `{ "apiKey", "deviceName", "deviceType" }` from a device that already has a key. It returns the same response with a new key for the new device; never share one key between two devices.

### Sealed Sync

The second version of the sync protocol, under `/api/v2`. Everything synced is a sealed item that the server stores and can't read, and an account moves over in one switch. [docs/sync-protocol.md](../docs/sync-protocol.md#version-2-sealed-sync) describes the fields, limits and refusals.

`SEALED_SYNC` is `false` by default, and then no account can move: a first key and the start of a move get 403 with `code: "sealed_sync_off"`. Every account syncs as before, from any version of the apps.

**Leave it off in 1.9.0.** While an account moves, a request that reaches the server very late can put an older text of a note back. It is rare, and will be mended in a later release. Nothing of the kind happens while sealed sync is off.

**Leave it off until every device of every account is on 1.9.0 or later.** Those are the first apps that can use it. Before you turn it on:

- **It is for the whole server.** The apps then offer each user the upgrade. One device does it for the account, and the others then join with the notes password. An account that has nothing on the server yet starts on sealed sync without being asked.
- **Older apps are refused** by an account that has moved, and don't sync until they are updated.
- **There is no way back** for an account that has moved, other than [restoring a backup from before](#going-back-to-a-version-before-sealed-sync), which loses everything synced since.
- **Back up first**: the database here, and a backup in each user's app.
- **Leave room for a second copy** of every account's data: it is there twice during the move and for [30 days after](#old-copies-after-a-move).

**Turning it off again** moves nobody back. Accounts that have moved go on syncing, but can't replace their key. If their notes are deleted from the server, they can't sync again until it is back on. A move that was interrupted can't go on until then either.

All of these take a device's API key:

| Route | What it does | Answers |
|---|---|---|
| `GET /api/v2/vault` | The account's state (`legacy`, `empty` or `ready`), generation, wrapped key, and any move in progress | 200 |
| `PUT /api/v2/vault/key` | Stores the first key, or a new wrapping of the present one | 200; 400; 403; 409; 413 |
| `POST /api/v2/sync/push` | Up to 1,000 items | 200; 400; 409; 413; 507 |
| `POST /api/v2/sync/pull` | What has changed since a cursor, in pages of up to 16 MiB | 200; 400; 409 |
| `GET /api/v2/items/{kind}/{id}` | One item | 200; 400; 404; 409 |
| `PUT /api/v2/blobs/{id}` | Stores one file, as raw bytes | 201 new, 200 held already; 400; 409; 413; 507 |
| `GET /api/v2/blobs/{id}` | One file | 200; 400; 404; 409 |
| `POST /api/v2/vault/next` | Starts a move to a new copy under a new key, or carries on with it | 201; 400; 403; 409 |
| `GET /api/v2/vault/next` | What has arrived of the new copy, 2,000 entries to a page | 200; 400; 404 |
| `PUT /api/v2/vault/next/items` | Adds up to 1,000 items to the new copy | 204; 400; 409; 413; 507 |
| `PUT /api/v2/vault/next/blobs/{id}` | Adds one file to it | 201 new, 200 held already; 400; 409; 413; 507 |
| `POST /api/v2/vault/next/commit` | Makes the new copy the account's | 200; 400; 409; 413 |
| `DELETE /api/v2/vault/next` | Gives the move up and deletes the new copy | 204; 400; 409 |

`DELETE /api/v1/user/notes` also takes `atLeastGeneration`, and empties the vault of an account that has moved.

Once an account has a sealed vault, the version 1 routes that carry notes, files or the wrapped key answer it with 426 and `code: "update_required"`. For other accounts they work as before.

### Admin API Endpoints

All admin endpoints take an admin session (see Admin Login above):

```http
Authorization: Bearer <session-token>
```

| Route | What it does | Answers |
|---|---|---|
| `GET /api/v1/admin/me` | The signed-in admin: `{ id, email, isAdmin }` | 200 |
| `POST /api/v1/admin/logout` | Ends the session and clears its cookie | 204 |
| `POST /api/v1/admin/change-password` | `{ currentPassword, newPassword }`. Wrong guesses count towards the sign-in throttle | 204; 401 wrong password; 400 weak password; 429 |
| `GET /api/v1/admin/users` | `{ users: [{ id, email, approved, isAdmin, isActive, createdAt, deviceCount, noteCount }], total }`. `deviceCount` is active devices, `noteCount` notes not in the bin, or for an account that has moved to [sealed sync](#sealed-sync) those not deleted for good, bin included | 200 |
| `GET /api/v1/admin/users/:id` | The account, its limits (`storageQuotaMb`, `maxUploadSizeMb`, `inboxMaxItems`, `inboxMaxSizeMb`), `stats` (devices, notes, attachments, inbox, `lastSyncAt`) and `devices` | 200; 404 |
| `POST /api/v1/admin/users/:id/approve` | Approves a pending account | 204, also when it already was; 404 |
| `POST /api/v1/admin/users/:id/deactivate` | Suspends the account: its sessions, devices and inbox token get 403 | 204, also when it already was; 400 for the last admin; 404 |
| `POST /api/v1/admin/users/:id/activate` | Reverses that | 204, also when it already was; 404 |
| `POST /api/v1/admin/users/:id/toggle-admin` | `{ "is_admin": true }` grants the role, `false` revokes it | 204; 400 for the last admin or yourself |
| `DELETE /api/v1/admin/users/:id` | Deletes the account with its notes, attachments and devices | 204; 400 for the last admin or your own account |
| `POST /api/v1/admin/users/:id/reset-password` | `{ "new_password": "...", "revokeDevices": false }`. With `revokeDevices` true, every device key of the account stops working too | 204; 400 weak password |
| `PATCH /api/v1/admin/users/:id/settings` | Any of `storageQuotaMb` (1–100,000), `maxUploadSizeMb` (1–1,000), `inboxMaxItems` (1–10,000), `inboxMaxSizeMb` (1–1,000) | 204; 400 out of range |
| `GET /api/v1/admin/users/:id/devices` | `{ devices: [{ id, name, type, createdAt, lastSeenAt, isActive }] }` | 200 |
| `PATCH /api/v1/admin/devices/:id` | `{ "name": "..." }`, checked as at registration | 204; 400; 404 |
| `DELETE /api/v1/admin/devices/:id` | Revokes an active device; deletes one already revoked. Its notes stay | 204; 404 |
| `GET /api/v1/admin/stats` | `{ users: { total, approved, pending, active }, devices: { total, active }, notes: { total }, storage: { totalBytes, quotaBytes } }` | 200 |
| `GET /api/v1/admin/audit` | `{ logs: [{ id, adminUserId, action, targetUserId, targetResourceId, metadata, createdAt, ipAddress, userAgent }], total }`, newest first. Optional query: `adminId`, `targetId`, `action`, `from` and `to` (RFC 3339, inclusive), `limit` (default 100, at most 500), `offset` | 200; 400 bad time |

The admin dashboard at `/admin` does all of this through a visual interface.

## Database Schema

The server uses SQLite with the following tables:

- **`users`**: User accounts with email, Argon2id password hash, approval status, admin role
- **`sessions`**: Admin dashboard and user portal sessions with token hash and expiry (1 day by default)
- **`clients`**: Registered devices with hashed API keys (linked to users via user_id)
- **`notes`**: Encrypted note data with versioning (linked to users via user_id)
- **`attachments_meta`**: Attachment metadata
- **`attachments_data`**: Binary attachment storage (BLOB)
- **`note_versions`**: Note version history (linked to users)

**Multi-User Schema:**
- Each user can have multiple devices (clients)
- Each note belongs to a user (via user_id foreign key)
- Device API keys are hashed (SHA-256) before storage
- Passwords use Argon2id hashing (memory=19456, time=2, parallelism=1)
- Sessions expire after 1 day by default and are automatically cleaned up

Also: `wrapped_keys` (each account's wrapped master key), `note_attachments`, `note_deletions` (tombstones), `sync_state`, `saved_searches`, `inbox_items` and `admin_audit_log`.

[Sealed sync](#sealed-sync) has tables of its own, all by account, and all but `vaults` and `vault_moves` by generation too:

- **`vaults`**: an account's state, generation, key id and wrapped key, and when its old copy may go. An account without a row hasn't moved
- **`vault_moves`**: the move in progress, at most one for each account
- **`items`**: sealed notes, versions, saved searches and deletions
- **`item_blobs`**: which files each item names
- **`blobs`**: sealed files
- **`unused_blobs`**: files that no item names, and since when

The schema is created automatically via SQLx migrations on first run. Migration 003 adds the multi-user system and creates the default admin user.

## Production Deployment

### Systemd Service

Create `/etc/systemd/system/jottery-server.service`:

```ini
[Unit]
Description=Jottery Sync Server
After=network.target

[Service]
Type=simple
User=jottery
Group=jottery
WorkingDirectory=/opt/jottery
EnvironmentFile=/opt/jottery/.env
ExecStart=/opt/jottery/jottery-server
Restart=on-failure
RestartSec=5s

# Security hardening
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/opt/jottery

[Install]
WantedBy=multi-user.target
```

Install and start:

```bash
# Copy binary and config
sudo mkdir -p /opt/jottery
sudo cp target/release/jottery-server /opt/jottery/
sudo cp .env /opt/jottery/

# Create user
sudo useradd -r -s /bin/false jottery
sudo chown -R jottery:jottery /opt/jottery

# Enable and start service
sudo systemctl daemon-reload
sudo systemctl enable jottery-server
sudo systemctl start jottery-server

# Check status
sudo systemctl status jottery-server
```

### Nginx Reverse Proxy

To expose the server with HTTPS, configure Nginx as a reverse proxy.

Create `/etc/nginx/sites-available/jottery`:

```nginx
server {
    listen 80;
    server_name sync.example.com;

    # Redirect HTTP to HTTPS
    return 301 https://$server_name$request_uri;
}

server {
    listen 443 ssl http2;
    server_name sync.example.com;

    # SSL certificates (use certbot/Let's Encrypt)
    ssl_certificate /etc/letsencrypt/live/sync.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/sync.example.com/privkey.pem;

    # SSL configuration
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_ciphers HIGH:!aNULL:!MD5;
    ssl_prefer_server_ciphers on;

    # Proxy to Jottery server: sync, which can be large
    location ~ ^/api/(v1/sync|v2)/ {
        proxy_pass http://127.0.0.1:3030;
        proxy_http_version 1.1;

        # Headers
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;

        # Timeouts (for large attachments)
        proxy_connect_timeout 60s;
        proxy_send_timeout 60s;
        proxy_read_timeout 60s;

        # As MAX_PAYLOAD_SIZE. Nginx refuses anything larger itself, with a page
        # that isn't the server's JSON
        client_max_body_size 100M;
    }

    # Everything else, sign-in included
    location / {
        proxy_pass http://127.0.0.1:3030;
        proxy_http_version 1.1;

        # Headers
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;

        # Timeouts (for large attachments)
        proxy_connect_timeout 60s;
        proxy_send_timeout 60s;
        proxy_read_timeout 60s;

        # Nginx writes a body to disk before the server sees it, whoever sends it.
        # The largest here is an inbox item: twice MAX_INBOX_CONTENT_SIZE and 64 KB
        client_max_body_size 3M;
    }
}
```

Whatever proxy you use, let it send `X-Forwarded-For`, as here. A proxy can drop its client as soon as it has an answer, even if the client is still sending. When the server refuses an upload that comes with this header, it therefore waits for the rest of it, within limits, before it answers.

Enable and reload:

```bash
sudo ln -s /etc/nginx/sites-available/jottery /etc/nginx/sites-enabled/
sudo nginx -t
sudo systemctl reload nginx
```

Get SSL certificate with certbot:

```bash
sudo certbot --nginx -d sync.example.com
```

## Backup and Maintenance

### Backup Database

The SQLite database is a single file. Back it up regularly:

```bash
# Stop the server
sudo systemctl stop jottery-server

# Backup database
sudo cp /opt/jottery/jottery.db /opt/jottery/backups/jottery-$(date +%Y%m%d).db

# Restart server
sudo systemctl start jottery-server
```

Or use SQLite's backup command while server is running:

```bash
sqlite3 /opt/jottery/jottery.db ".backup /opt/jottery/backups/jottery-$(date +%Y%m%d).db"
```

### Automated Backups

Add to crontab for daily backups:

```bash
# Daily backup at 2 AM
0 2 * * * sqlite3 /opt/jottery/jottery.db ".backup /opt/jottery/backups/jottery-$(date +\%Y\%m\%d).db"

# Delete backups older than 30 days
0 3 * * * find /opt/jottery/backups -name "jottery-*.db" -mtime +30 -delete
```

### Housekeeping

The server tidies up when it starts and then every hour. For each account it:

- purges notes that have been in the bin for 30 days, unless the account has moved to [sealed sync](#sealed-sync), where the server can't see the bin
- ends a move with no activity for 7 days, and deletes the copy it was preparing
- deletes sealed copies that are no longer in use, such as what an interrupted deletion left
- deletes the data from before the account moved, once it has been kept for 30 days
- deletes files that nothing has referred to for 7 days
- measures the storage used

It also removes expired sessions. An account it can't tidy is named in the log, and the others still get their turn.

### Old Copies After a Move

When an account moves to sealed sync, its data in the old format, wrapped key included, stays in the old tables for **30 days**, so that you can recover from it. No route reads it, and it doesn't count towards the account's storage. It goes earlier if the user replaces the encryption key or deletes the server's notes.

- **Your backups made before that still hold it**, with the old wrapped key, and so do those made during the 30 days. A user who replaces a key because their old password leaked is protected only once those backups are gone too, so delete them when you no longer need them.
- **Leave room for a second copy.** During a move, and for 30 days after an upgrade, an account's data is there twice.
- **The database file doesn't shrink by itself.** SQLite keeps the freed space for new data, until you run `VACUUM`. The server overwrites what it deletes (`PRAGMA secure_delete`), so it can't be read from the database file afterwards. Three things are outside that: what an older version of the server deleted, which stays readable until the space is used again or you run `VACUUM`; the blocks of SQLite's rollback journal, a temporary file that holds the old content during a write and is then removed but not overwritten; and your backups. `VACUUM` needs free disk space for a second copy of the database while it runs. Stop the server first.

### Storage Figures

What the dashboards and `jottery-admin` show for an account that has moved is that of its sealed vault in use, not of an old copy or one being prepared:

- **Notes** include those in the bin, because the server can't tell them apart. A note counts until it is deleted for good.
- **Storage** is the size as stored: the sealed items and files, and the lists of revisions and file names kept with them. Between two hourly measurements a push only adds to the figure that the quota goes by, so an edit counts in full until the next one.

### Monitoring

Check server logs:

```bash
# View recent logs
sudo journalctl -u jottery-server -n 100

# Follow logs in real-time
sudo journalctl -u jottery-server -f

# Filter by log level
sudo journalctl -u jottery-server -p err
```

Monitor disk usage:

```bash
# Check database size
ls -lh /opt/jottery/jottery.db

# Analyze database
sqlite3 /opt/jottery/jottery.db "PRAGMA integrity_check; VACUUM;"
```

## Security Considerations

1. **API Keys**: Generated with cryptographically secure random bytes, hashed with SHA-256 before storage
2. **HTTPS Required**: Always use HTTPS in production (configure via Nginx)
3. **CORS**: Same-origin only by default; `CORS_ALLOWED_ORIGINS` lists the origins that may call it from a browser
4. **Rate Limiting**: Built in (see [Rate Limiting](#rate-limiting)). Set `TRUSTED_PROXY_HOPS` behind a proxy
5. **Firewall**: Only expose port 443 (HTTPS) publicly, keep 3030 internal
6. **Updates**: Keep Rust dependencies updated with `cargo update`

## Troubleshooting

### Database Locked

If you see "database is locked" errors:

```bash
# Check for stale lock
fuser /opt/jottery/jottery.db

# If needed, stop server and remove locks
sudo systemctl stop jottery-server
rm -f /opt/jottery/jottery.db-shm /opt/jottery/jottery.db-wal
sudo systemctl start jottery-server
```

### Port Already in Use

If port 3030 is already in use:

```bash
# Find process using port 3030
sudo lsof -i :3030

# Change port in .env
echo "PORT=3031" >> .env
```

### High Memory Usage

SQLite connection pool can be tuned in `src/db.rs`:

```rust
// Reduce max connections
.max_connections(5)  // Default is 10
```

### Rate Limiting

The server throttles anonymous routes itself, so every deployment gets this without extra configuration:

| What | Limit | Setting |
|------|-------|---------|
| Sign-in, device registration, device cloning | 20 a minute per address | `RATE_LIMIT_AUTH_PER_MINUTE` |
| Account registration | 20 an hour per address | `RATE_LIMIT_REGISTER_PER_HOUR` |
| Approval status check | 60 a minute per address | `RATE_LIMIT_STATUS_PER_MINUTE` |
| Wrong passwords for one email, across all three password routes | 5 free, then waits doubling from 1 second up to 15 minutes | |

A refused request gets a 429 with a `Retry-After` header. A correct password during a wait is refused too, so a wait tells a guesser nothing. Waits end by themselves, a successful sign-in clears the count, and a lock never affects device sync, which uses API keys rather than passwords. `RATE_LIMIT_ENABLED=false` turns all of this off.

**Behind a reverse proxy, set `TRUSTED_PROXY_HOPS`.** The default of 0 ignores `X-Forwarded-For`, because any client can send one, and uses the connection's address. Behind a proxy that address is the proxy's, so every client shares one limit. Set it to the number of proxies in front of the server, and the server takes the entry that many from the right, which is the one your outermost proxy wrote. Don't set it higher than the proxies you really have, or clients can forge their address. A warning appears in the log if the header arrives while the setting is 0.

The Docker image sets `TRUSTED_PROXY_HOPS=1` for its bundled Caddy, which replaces any `X-Forwarded-For` a client sends. If you run another proxy in front of the container, Caddy replaces that proxy's header too, so all clients appear as that proxy and share a limit. That's safe, but to separate them, add [`trusted_proxies`](https://caddyserver.com/docs/caddyfile/options#trusted-proxies) to the Caddyfile and set `TRUSTED_PROXY_HOPS=2`.

### Upgrading

The server applies migrations itself when it starts. **Take a backup first** (see above), then let the server do it: never run `sqlx migrate run` against a database that holds data.

Some migrations rebuild tables, and SQLite's `DROP TABLE` deletes through `ON DELETE CASCADE` while foreign keys are on, which would empty the child tables. The server turns foreign keys off for the migration; `sqlx migrate run` doesn't. Migration 016 checks its row counts and rolls back rather than lose data, but migrations 003 and 004 predate that check.

A failed migration rolls back and the server exits, leaving the database as it was.

Servers older than migration 004 that were already upgraded with an earlier release lost their child rows at that point, and that can't be repaired here. A full sync from a device that still holds the notes restores them.

### Going Back to a Version Before Sealed Sync

Migration 022 adds tables beside the old ones and changes none of them. An older server still refuses to start on the database, because it doesn't know the migration. To go back:

1. Stop the server and take a backup.
2. Check that no account has moved. This must print `0`:

   ```bash
   sqlite3 /opt/jottery/jottery.db "SELECT count(*) FROM vaults;"
   ```

   **If it prints anything else, you can't go back.** An account counted there has its notes only in the new tables, which an older server can't read, or has deleted them. With [`SEALED_SYNC`](#sealed-sync) off, as it is by default, no account gets there. Restoring a backup from before the first of them moved is then the only way, and loses everything synced since.
3. Remove what the migration added. If an account has moved after all, the first statements stop with an error and nothing is changed:

   ```bash
   sqlite3 -bail /opt/jottery/jottery.db <<'SQL'
   BEGIN IMMEDIATE;
   CREATE TEMP TABLE moved (accounts INTEGER CHECK (accounts = 0));
   INSERT INTO moved SELECT count(*) FROM vaults;
   DROP TABLE unused_blobs;
   DROP TABLE blobs;
   DROP TABLE item_blobs;
   DROP TABLE items;
   DROP TABLE vault_moves;
   DROP TABLE vaults;
   DROP INDEX idx_notes_binned;
   DELETE FROM _sqlx_migrations WHERE version = 22;
   COMMIT;
   SQL
   ```

4. Start the older server. Everything synced through the newer one is still there. The migration runs again if you upgrade later.

### Migration Failures

If migrations fail:

```bash
# Check migration status
sqlx migrate info --database-url sqlite:jottery.db

# Reset database (⚠️ destroys all data)
rm jottery.db
./target/release/jottery-server  # Will recreate with migrations
```

## Development

### Running in Development

```bash
# Run with auto-reload
cargo watch -x run

# Run tests
cargo test

# Check for issues, as CI does
cargo clippy --all-targets -- -D warnings
```

### Database Migrations

Create new migration:

```bash
# Install sqlx-cli
cargo install sqlx-cli --no-default-features --features sqlite

# Create migration
sqlx migrate add <migration_name>

# Edit the generated file in migrations/
# Then run the server to apply it automatically
```

A migration that rebuilds a table is safe only because `db::run_migrations` runs it with foreign keys off. Don't reach for the `-- no-transaction` marker: sqlx's SQLite driver ignores it, so a `BEGIN` in the file fails, and a `PRAGMA foreign_keys = OFF` silently does nothing and the rebuild cascade-deletes. Test any rebuild against a populated database, as `tests/migration_tests.rs` does.

If you change a `sqlx::query!` macro, regenerate the offline cache, because the Docker build compiles with `SQLX_OFFLINE`. Use a database built from the migrations:

```bash
export DATABASE_URL=sqlite:///tmp/jottery-prepare.db
rm -f /tmp/jottery-prepare.db
sqlx database setup --source migrations
cargo sqlx prepare -- --all-targets
```

### Environment Variables

[`.env.example`](.env.example) is the complete list: every variable the server reads, with its default and what it does. A value that is set but can't be used (`ENABLE_HSTS=1`, say) keeps the default, and the server logs a warning naming it at start-up.

## License

MIT License - see LICENSE file in project root

## Support

For issues and questions:
- GitHub: https://github.com/seesee/jottery
- Sync Protocol: See [docs/sync-protocol.md](../docs/sync-protocol.md)
