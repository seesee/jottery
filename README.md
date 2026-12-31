# Jottery

Jottery is a searchable scratchpad for notes, code snippets and quick calculations, with every note encrypted on your own device. There are clients for the web browser, iOS and the terminal, and an optional sync server you host yourself. The server stores notes, tags and attachments only in encrypted form, and never has the key to read them. Without a server, everything stays on the device.

## Why Jottery?

Most note-taking apps are either too heavy (designed for long-form documents) or too limited (plain text files). Jottery is a lightweight scratchpad that allows notes to be easily created, tagged and found again. It handles code snippets, searchable tags, and includes a "repl" calculator. Its clients sync with each other, so you can reach your notes from a browser, a phone or an SSH session. A script to convert Evernote `.enex` files into something Jottery can import is included in `scripts/evernote2jottery/`.

## Features

*   **End-to-End Encryption**: Notes are encrypted on your device before they are stored or sent to the sync server. The server only stores encrypted data.
*   **Several Clients**: a web client, a native iOS app and a terminal client (TUI) with a CLI. They read each other's exports and backups.
*   **Self-Hostable**: one Docker image holds the sync server, the web client, the admin dashboard and the user portal.
*   **Multi-User Support**: several users can share a server, each with their own encrypted notes and devices. New accounts need an admin's approval.
*   **Device Management**: each device gets its own API key, and can be revoked on its own.
*   **Inbox API**: submit notes from scripts with a simple REST API, no encryption password needed. Items are held unencrypted on the server until a client accepts them. See [docs/INBOX-API.md](docs/INBOX-API.md).
*   **Version History**: earlier versions of each note are kept and synced, and can be restored. On iOS, history of states that were never synced stays on the device and is not in backups.
*   **Search**: tags, phrases, wildcards, `|` for OR, `-` to exclude, and modifiers such as `has:attachment`, `created:>2024-01-01`, `words:<50`, `color:red`, `category:"Work Stuff"` and `archived`. The same query finds the same notes in every client.
*   **Multi-Select & Bulk Operations**: add or remove tags, colour, archive, export, delete or combine several notes at once.
*   **Encrypted Backups**: a `.jottery-backup` file that any client can restore. See [docs/backup-format.md](docs/backup-format.md).
*   **Tagging, Colours and Categories**: tags, eight note colours, and category names for the colours.
*   **Attachments**: add, preview and download files, up to 10 MB each. With the server's default upload limit of 5 MB, a file over roughly 2.8 MB doesn't sync, because encryption and encoding make it larger. It stays on the device and the client names it. The administrator can raise an account's limit in the dashboard; run a full sync afterwards to try the file again at once.
*   **Code, Calc and Outliner Notes**: syntax highlighting, a calculator note type, and an outliner.
*   **Drawings** (web and iOS): draw with a pen, finger or mouse inside a Markdown note, or in a Drawing note with several pages. There are a pen, a pencil, a highlighter, erasers, a lasso and simple shapes. The TUI has each drawing as an ordinary PNG attachment. Two limits for now: a Drawing note's pages can't be printed or exported on their own, though JSON exports and backups include them, and a crash loses what was drawn since the last save. A drawing is saved when you finish it, go to another page, or the app locks or goes to the background.
*   **Keyboard Shortcuts**: customisable in the web client.
*   **Auto-Lock**: locks the vault after a period without use.
*   **15 Languages**: English (UK and US), German, French, Spanish, Italian, Dutch, Polish, Portuguese, Russian, Turkish, Greek, Japanese, Korean and Chinese. The TUI has all but US English.

## Components

| Component | Where | Read more |
|---|---|---|
| Web client | `src/` | Below |
| iOS app | `ios-native/` | [ios-native/README.md](ios-native/README.md) |
| TUI and CLI | `tui/` | [tui/README.md](tui/README.md) |
| Sync server | `server/` | [server/README.md](server/README.md) |
| Admin dashboard and user portal | `admin/` | [admin/README.md](admin/README.md) |
| Editor pages for the mobile apps | `webview-bundles/` | [ios-native/README.md](ios-native/README.md#the-web-view-pages) |

An Android client also exists, in `android-native/`. It is parked: not in active development and not part of releases. See [android-native/README.md](android-native/README.md).

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the parts fit together, how the encryption works and what the server can see, and compares the clients feature by feature.

### Web Client

A Svelte application that runs in the browser and keeps its vault in IndexedDB. The Docker image serves it at `/`, and each release also has an offline copy (see [Downloads](#downloads)). It has a CodeMirror editor with syntax highlighting, Markdown preview with embedded attachments, a PDF viewer, calc and outliner notes, drawings, version history, and a layout that works on a phone's browser.

### iOS App

A native SwiftUI app for iPhone and iPad (iOS 17 or later), with its own encrypted vault on the device, Face ID or Touch ID unlock, drawing with an Apple Pencil or a finger, a share extension and home-screen quick actions. It has not yet been released on the App Store; [ios-native/README.md](ios-native/README.md) explains how to build it.

### TUI and CLI

A terminal client, `jottery`, for those who prefer to work in a terminal. It edits notes in your `$EDITOR`, and its CLI suits scripts:

```bash
jottery note                         # a new note in $EDITOR
jottery search '#work deadline'
# Scripts pipe the password in first, then the note
{ cat ~/.jottery-password; ls -la; } | jottery --password-stdin note --tags system,logs
```

It shows drawings as pictures, but can't make or edit them.

See [tui/README.md](tui/README.md) for every command and key.

### Sync Server

A Rust server that stores each account's encrypted notes and passes changes between its devices, with live updates over Server-Sent Events. It also serves the admin dashboard and the user portal. See [server/README.md](server/README.md) and [docs/sync-protocol.md](docs/sync-protocol.md).

### Admin Dashboard

At `http://your-server:8088/admin`, for accounts with the admin role:

- Approve new accounts, deactivate or reactivate them, delete them, and grant or revoke the admin role
- See each user's notes, devices and storage, and change their storage quota, upload limit and inbox limits
- Set a new account password for a user, optionally revoking their devices
- Revoke, delete or rename a user's devices
- Server statistics
- The audit log: a permanent record of what admins have done (approvals, deactivations, deletions, password resets, role, setting and device changes). It does not record sync activity.

### User Portal

At `http://your-server:8088/user`, for every approved account. Sign in with the sync account's email and account password. Here a user can:

- See their notes, attachments and storage against the quota, and when they last synced
- Revoke or delete their devices, for example a lost phone
- Generate or revoke the inbox token
- Change the account password
- Delete every note the server holds for them, or delete the account. Both ask for the password again

An account that can't sign in yet can use "check my account status" on the sign-in page to see whether it is still waiting for approval or has been deactivated.

The account password is not the notes password. The account password signs in to the server; the notes password encrypts your notes on each device and is never sent to the server, so nothing in the portal can change or recover it.

## Getting Started

### With Docker

Pre-built images for amd64, arm64 and arm/v7 are published at `ghcr.io/seesee/jottery`. The server listens on port 8088, over plain HTTP. Docker's published ports bypass host firewalls such as ufw, so the examples below publish it on this machine only. To reach it from elsewhere, put a TLS proxy in front of it; `docker-compose.yml` shows how to open it to a trusted LAN.

#### Using Docker Compose (Recommended)

```bash
git clone https://github.com/seesee/jottery.git
cd jottery
docker compose up -d
```

`docker-compose.yml` names an exact release and runs the container without extra privileges. The web interface is at `http://localhost:8088`, the admin dashboard at `http://localhost:8088/admin` and the user portal at `http://localhost:8088/user`.

#### Using `docker run`

The same settings as the compose file. Replace `v1.3.1` with the latest release from the [Releases](https://github.com/seesee/jottery/releases) page:

```bash
docker run -d \
  --name jottery \
  -p 127.0.0.1:8088:8088 \
  -v jottery-data:/app/data \
  --cap-drop ALL --cap-add CHOWN --cap-add SETGID --cap-add SETUID \
  --security-opt no-new-privileges:true \
  --restart unless-stopped \
  ghcr.io/seesee/jottery:v1.3.1
```

The three added capabilities are used only while the container starts, to take ownership of the data volume and switch to the `jottery` user.

#### Building from Source

```bash
git clone https://github.com/seesee/jottery.git
cd jottery
docker build -t jottery .
docker run -d --name jottery -p 127.0.0.1:8088:8088 -v jottery-data:/app/data \
  --cap-drop ALL --cap-add CHOWN --cap-add SETGID --cap-add SETUID \
  --security-opt no-new-privileges:true jottery
```

#### Environment Variables

You can configure the server using environment variables:

| Variable | Default | Description |
|----------|---------|-------------|
| `DEFAULT_ADMIN_EMAIL` | `admin@localhost` | Admin account email, applied while the account is unconfigured |
| `DEFAULT_ADMIN_PASSWORD` | *(none)* | Admin account password. If unset, or too weak for `PASSWORD_COMPLEXITY`, a random one is generated and logged once |
| `DATABASE_URL` | `sqlite:jottery.db` | Database file path |
| `PORT` | `3030` | Internal server port |
| `SESSION_EXPIRY_DAYS` | `1` | How long a dashboard session lasts, in days. Device keys don't expire, so sync isn't affected |
| `DEFAULT_STORAGE_QUOTA_MB` | `1000` | Storage quota in MB that new users get |
| `DEFAULT_MAX_UPLOAD_SIZE_MB` | `5` | Largest push in MB that new users can send. A file takes up about 1.8 times its size, so the default stops files over roughly 2.8 MB from syncing. Change an existing account's limit in the dashboard |
| `DEFAULT_INBOX_MAX_ITEMS` | `100` | Inbox items that new users can hold |
| `DEFAULT_INBOX_MAX_SIZE_MB` | `10` | Inbox size in MB that new users can hold |
| `ENFORCE_STORAGE_QUOTA` | `false` | Refuse pushes that would take an account past its quota. Check accounts in the dashboard first: quotas weren't enforced before, so one may already be over, and a refused push stops that device's sync |
| `MAX_PAYLOAD_SIZE` | `104857600` | Max size of a sync push in bytes (100 MB), which the Docker image also applies in Caddy. Other routes have small fixed limits. Lowering it can stop large syncs with a 413 |
| `PASSWORD_COMPLEXITY` | `standard` | Character classes a password needs, on top of the 12-character minimum: `none`, `basic` (2), `standard` (3) or `strong` (4) |
| `CORS_ALLOWED_ORIGINS` | *(none)* | Comma-separated list of allowed CORS origins. If unset, only the server's own origin can call it from a browser |
| `ENABLE_HSTS` | `false` | Send `Strict-Transport-Security`, on the web client as well as the server's routes, and keep dashboard sessions in an HttpOnly cookie that script can't read. Set to `true` only when clients reach the site over HTTPS |
| `ADMIN_ALLOWED_IPS` | *(everyone)* | Space-separated addresses or CIDR ranges allowed to reach `/admin` and the admin API; everyone else gets a 403. Behind another proxy, every request appears to come from that proxy, so restrict access there instead. If it's set but empty, nobody can reach them. The notes app, sync and the user portal aren't affected |
| `TRUSTED_PROXY_HOPS` | `1` in the Docker image, otherwise `0` | Proxies that append to `X-Forwarded-For`, used for rate limiting. See the [server README](server/README.md#rate-limiting) |

`server/.env.example` lists every setting, including password hashing, rate limits, inbox defaults and input limits.

Example with custom admin credentials:

```bash
docker run -d \
  --name jottery \
  -p 127.0.0.1:8088:8088 \
  -v jottery-data:/app/data \
  --cap-drop ALL --cap-add CHOWN --cap-add SETGID --cap-add SETUID \
  --security-opt no-new-privileges:true \
  -e DEFAULT_ADMIN_EMAIL=admin@example.com \
  -e DEFAULT_ADMIN_PASSWORD='Choose-a-Str0ng-Password' \
  ghcr.io/seesee/jottery:v1.3.1
```

In Compose, set them under `environment:` in `docker-compose.yml`.

#### Upgrading

`docker-compose.yml` names an exact version, so a pull never brings in a new release and its database migrations unannounced. Some migrations can't be rolled back, so back up the `jottery_data` volume first. Then change the `image:` tag to the version you want and run:

```bash
docker compose pull && docker compose up -d
```

With `docker run`, change the version in the image name in the same way. A `:latest` tag also exists, but it moves with each release, so it can bring in migrations when you didn't choose to.

The services run as an unprivileged `jottery` user (uid 10001). Earlier images ran as root, so on its first start a new image takes ownership of the data volume, then drops to that user. If you bind-mount a host directory instead, that changes its owner to uid 10001. To keep your own owner, start the container with `--user` (`user:` in Compose) set to a uid that can write to the directory.

### First-Time Setup

1.  **Sign in to the admin dashboard:**

    Navigate to `http://localhost:8088/admin` and sign in with the credentials you set through `DEFAULT_ADMIN_EMAIL` and `DEFAULT_ADMIN_PASSWORD`.

    If you didn't set a password, the server generates one on first start and prints it once in its log (`docker logs jottery`), with the email `admin@localhost`. You must choose a new password when you first sign in. If you lose it before signing in, restart the server to generate another.

    **Upgrading an older install:** if the admin account still has the old default password, you can still sign in with it, but every admin action stays blocked until you change it. Device sync keeps working in the meantime. Setting `DEFAULT_ADMIN_PASSWORD` and restarting replaces the old password too.

2.  **Create your first user account:**

    - Create a sync account from a client: in the web client at `http://localhost:8088`, the iOS app or the TUI. The password needs at least 12 characters
    - Approve it in the admin dashboard, or with `jottery-admin users approve <email>` (see below)
    - Each device then registers with the account and gets its own API key, and starts syncing

#### Recovering access

If the dashboard can't help, because the only admin was deactivated or their password is lost, the image includes `jottery-admin`. It works on the database directly, so nobody needs to sign in. With a container named `jottery`:

```bash
docker exec --user jottery jottery jottery-admin users list
docker exec --user jottery jottery jottery-admin users activate admin@example.com
docker exec --user jottery -it jottery jottery-admin users reset-password admin@example.com
```

Keep `--user jottery`. Without it the command runs as root, and any database file it creates can't be written by the server afterwards.

### Running from Source

For development. You need:

- Node.js 24 (the version in `.nvmrc`)
- Rust through [rustup](https://rustup.rs), which installs the compiler pinned in `server/rust-toolchain.toml` and `tui/rust-toolchain.toml` the first time you run `cargo` there

```bash
git clone https://github.com/seesee/jottery.git
cd jottery
npm ci
(cd admin && npm ci && npm run build)   # the server serves /admin and /user from admin/dist
export SQLX_OFFLINE=true                # compile the server's queries against the committed .sqlx cache
npm run dev:all
```

`npm run dev:all` (`scripts/dev-harness.js`) starts three processes in one terminal:

| Process | Address |
|---|---|
| Web client (Vite) | `http://localhost:5173` |
| Admin dashboard and user portal (Vite) | `http://localhost:5174` for the dashboard, `http://localhost:5174/user` for the portal |
| Sync server (`cargo run --bin jottery-server` in `server/`) | `http://localhost:3030`, which also serves the built dashboard at `/admin` and `/user` |

The server prints a generated admin password in its log on first start. The development web client runs on another origin than the server, so to sync from it, copy `server/.env.example` to `server/.env` and set `CORS_ALLOWED_ORIGINS=http://localhost:5173`.

To run the pieces on their own:

```bash
npm run dev                                       # web client
(cd server && cargo run --bin jottery-server)     # sync server
(cd tui && cargo run --bin jottery)               # TUI
```

The iOS app is built with Xcode ([ios-native/README.md](ios-native/README.md)). Its Markdown preview, calc and outliner pages are built from `webview-bundles/`, and the built files in `webview-bundles/dist` are committed: after changing anything there, run `npm ci && npm run build` in that directory and commit `dist`.

[TESTING.md](TESTING.md) says how to run each test suite.

## Screenshots

### Web Client

**Main Interface (Dark Theme)**
![Main Interface - Dark](public/screenshots/en-GB/01-main-interface-dark.png)

**Main Interface (Light Theme)**
![Main Interface - Light](public/screenshots/en-GB/01-main-interface-light.png)

**Rich Editor with Syntax Highlighting**
![Rich Editor](public/screenshots/en-GB/02-rich-editor-dark.png)

**Multi-Select and Bulk Operations**
![Multi-Select](public/screenshots/en-GB/03-multi-select-dark.png)

**Version History**
![Version History](public/screenshots/en-GB/04-version-history-dark.png)

**Built-in Calculator**
![Calculator](public/screenshots/en-GB/05-calculator-dark.png)

### TUI Client

**Terminal Interface**
![TUI Interface](public/screenshots/en-GB/tui-interface.gif)

**CLI Commands**
![TUI CLI](public/screenshots/en-GB/tui-cli.gif)

**Piping Content**
![TUI Piping](public/screenshots/en-GB/tui-piping.gif)

**Sync Operations**
![TUI Sync](public/screenshots/en-GB/tui-sync.gif)

### Web Client on a Phone

The web client also works in a phone's browser.

**Note List (Dark)**
![Mobile List](public/screenshots/en-GB/06-mobile-list-dark.png)

**Japan Itinerary (Dark)**
![Mobile Japan](public/screenshots/en-GB/07-mobile-japan-dark.png)

**Calculator (Dark)**
![Mobile Calculator](public/screenshots/en-GB/08-mobile-calculator-dark.png)

## Caveats

*   **Passwords**: there are two. The **notes password** encrypts your notes; if you forget it, there is no recovery, and the notes are lost. The **account password** signs in to the sync server. Keep them different: the server receives the account password at every sign-in, and the clients refuse a match when you choose either.
*   **Convenience options**: the web client can remember your notes password or keep it for the session, and the TUI can remember it. Anyone with access to that browser profile or account can then open your notes. Use them only on trusted devices. [SECURITY.md](SECURITY.md) explains how each is stored.
*   **Sync**: changes reach other devices through Server-Sent Events. Each note carries a chain of content hashes, so an edit made on top of the server's copy wins, and two edits made apart are shown as a conflict to resolve. When the two have different drawings, web and iOS can keep both sides' drawings in one note. Version history is kept, so earlier versions can be restored.
*   **What an admin sees**: accounts need an admin's approval. Admins can see each account's email address, devices, number of notes and storage used, but not the notes.

## Security

[SECURITY.md](SECURITY.md) covers how to report a vulnerability, the security design, deployment advice and the threat model, including what a compromised server could do.

## Downloads

### Web Application (Offline Bundle)

Download the standalone web application for local use from the [Releases](https://github.com/seesee/jottery/releases) page.

**Usage:** Extract and open `index.html` in any modern browser. All data is stored locally in IndexedDB.

⚠️ **Note:** When opened directly from the filesystem (`file://` protocol), server sync is unavailable due to browser security restrictions. For sync functionality, serve via a local web server (e.g., `python -m http.server 8000`).

### TUI Client

Binaries for Linux (x64, arm64 and armv7), macOS and Windows are on the [Releases](https://github.com/seesee/jottery/releases) page, which the web client's Settings also link to. The macOS build encrypts its whole database with SQLCipher; the Linux and Windows builds encrypt notes and tags but not the rest of the file (see [SECURITY.md](SECURITY.md#tui-local-database)).

### Verifying a Download

Releases after v1.3.1 include a `SHA256SUMS` file. Download it alongside the files you want, then check them:

```bash
sha256sum --check --ignore-missing SHA256SUMS
```

On macOS, use `shasum -a 256 --check --ignore-missing SHA256SUMS`.

The checksums come from the same release as the files, so they detect a corrupted or incomplete download, but they don't prove who built it. For that, each file and the Docker image of those releases also carry a signed build provenance attestation, which the [GitHub CLI](https://cli.github.com) checks:

```bash
gh attestation verify <file> -R seesee/jottery
gh attestation verify oci://ghcr.io/seesee/jottery:<version> -R seesee/jottery
```

The release notes name the image's digest.

## Backups, Import and Export

There are two file formats:

- **Encrypted backup** (`.jottery-backup`): the whole vault, encrypted with its master key, so the notes password opens it. Every client writes and restores it. Use this for backups. The web client offers a restore only when it has no vault yet; iOS and the TUI merge a backup into the vault they have. On iOS, history of states that were never synced stays on the device and is not in the backup. See [docs/backup-format.md](docs/backup-format.md).
- **JSON export**: notes in **plain text**, for moving notes between vaults or into other tools. Anyone who can read the file can read the notes, so store it carefully and delete it when you're done.

### Export Format

```json
{
  "version": "1.0",
  "exportDate": "2025-12-30T18:30:00.000Z",
  "notes": [
    {
      "id": "550e8400-e29b-41d4-a716-446655440000",
      "createdAt": "2025-12-25T10:00:00.000Z",
      "modifiedAt": "2025-12-29T15:30:00.000Z",
      "content": "# Meeting Notes\n\nDiscussed project timeline...\n\n![diagram](attachment:7c9e6679-7425-40de-944b-e07fc1f90ae7)",
      "tags": ["work", "meetings", "project-alpha"],
      "attachments": [
        {
          "id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
          "filename": "diagram.png",
          "mimeType": "image/png",
          "data": "iVBORw0KGgoAAAANSUhEUgAAAAUA..."
        }
      ],
      "pinned": false,
      "archived": false,
      "locked": false,
      "wordWrap": true,
      "syntaxLanguage": "markdown",
      "color": "blue"
    }
  ],
  "settings": {
    "colorPalette": { "blue": { "light": "#E5F0FF", "dark": "#1A3A5C", "displayName": "Work" } },
    "tagColors": { "urgent": "red" }
  }
}
```

| Field | Required | Description |
|-------|----------|-------------|
| `version` | Yes | `"1.0"` |
| `exportDate` | Yes | ISO 8601 time of the export |
| `notes` | Yes | The notes, as below |
| `settings` | No | `colorPalette` (colour key to `light`, `dark` and `displayName`) and `tagColors` (tag to colour key). Category names and tag colours travel this way between clients |
| `skipped` | No | Web only: how many notes and attachments couldn't be read when exporting, so a partial export is never silent |

Each note has `id` (a UUID), `createdAt` and `modifiedAt` (ISO 8601 with a timezone), `content` and `tags` (decrypted), `attachments` (optional `id`, `filename`, `mimeType`, and the file as base64 `data`; may be empty) and `pinned`. Optional: `archived`, `locked`, `wordWrap`, `syntaxLanguage`, `showPreview` and `color`.

The TUI's export also includes notes in its recycle bin, marked `deleted: true` with a `deletedAt`. **The web, iOS and TUI importers skip entries marked `deleted: true`**, so they don't come back as live notes.

### Import

When a note in the file has the same id as one you already have, you choose what happens:

- **skip** (the default on web and iOS): keep yours
- **replace**: take the file's copy. What the note held before goes into its version history. In the web app, what the file brought goes there too. The web app and the TUI leave a note alone whose stored text can't be read, and say so
- **merge**: keep yours, and add the file's copy as a new note

The TUI also offers **newer**, its default: take the file's copy if it is newer, as with replace (`jottery import --strategy`).

Imported attachments can get new ids. When the file gives an attachment's `id`, `attachment:<id>` references in the note's text are changed to match. Files from older versions have no `id`, and import as before.

Attachments are base64-encoded, which makes an export about a third larger than the files. The format is plain JSON, so `jq` and other tools can read it:

```bash
jq -r '.notes[].tags[]' jottery-export.json | sort -u
```

## Using Attachments in Markdown

Jottery supports embedding attachments directly in your markdown notes. This allows you to create rich documents with inline images, PDFs, and other file types.

### Attachment Syntax

Use markdown link syntax with the attachment's id. The text in square brackets is only a label:

**Images** (will be displayed inline when previewing markdown):
```markdown
![description](attachment:3f2b8c1e-7d4a-4e9b-8a6f-1c2d3e4f5a6b)
```

**Other files** (PDFs, documents, etc. - will show as clickable links):
```markdown
[Attachment: filename.pdf](attachment:9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d)
```

The web client's preview also accepts a filename in place of the id, such as `attachment:filename.png`, if the name has no spaces. iOS follows only ids, so prefer the id.

The TUI doesn't write these links or show attachments inline: open them from the note's attachment list instead.

### How to Get the Markdown Link

1. **Add an attachment** to your note
2. **Copy its markdown link**: in the web client, click the 📋 (clipboard) button next to the attachment; on iOS, use its Copy Markdown action
3. **Paste the markdown link** into your note content

The correct syntax will be copied automatically:
- Images use `![filename](attachment:id)` syntax
- Other files use `[Attachment: filename](attachment:id)` syntax

### Preview Behaviour

When you preview a markdown note with attachment links:

- **Images** are rendered inline (displayed directly in the preview)
- **PDFs, audio, and video** show as clickable cards that open a full preview modal
- **Text files** can be previewed in the modal as well
- **Other file types** show a download link

### Supported Previews

- **Images**: PNG, JPG, GIF, SVG, WebP
- **PDFs**: Full page-by-page viewer with zoom controls
- **Audio**: MP3, WAV, OGG, etc.
- **Video**: MP4, WebM, etc.
- **Text**: TXT, JSON, XML, source code files
- **Unsupported types**: Download button to view externally

### Example

```markdown
# Project Documentation

Here's the architecture diagram:

![System architecture](attachment:3f2b8c1e-7d4a-4e9b-8a6f-1c2d3e4f5a6b)

And here's the detailed specification:

[Attachment: specifications.pdf](attachment:9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d)

## Audio Notes

Meeting recording:

[Attachment: meeting-2025-01-02.mp3](attachment:1f2e3d4c-5b6a-4798-8a9b-0c1d2e3f4a5b)
```

### Notes

- Attachment filenames are **encrypted** in the database
- The markdown preview decrypts attachments and resolves references automatically
- A reference by id keeps working when the attachment is renamed; only a link written by hand with a filename (web) breaks
- You can reference the same attachment multiple times in one note

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the components fit together, the encryption, the cross-client rules and the feature comparison
- [SECURITY.md](SECURITY.md): security design, deployment advice, threat model and how to report a vulnerability
- [docs/sync-protocol.md](docs/sync-protocol.md): the sync API reference
- [docs/SYNC-SPEC.md](docs/SYNC-SPEC.md): encryption and device set-up, for anyone writing a client
- [docs/backup-format.md](docs/backup-format.md): the encrypted backup format
- [docs/INBOX-API.md](docs/INBOX-API.md): submitting notes from scripts
- [TESTING.md](TESTING.md): the test suites and CI
- [VERSIONING.md](VERSIONING.md): versions and the release process

## Development

### Regenerating Landing Page Demos

All landing page screenshots and demos can be regenerated using the consolidated generation script:

```bash
./demo-generation/generate.sh
```

This will:
- Generate 16 web screenshots (Playwright)
- Generate 4 TUI demo GIFs (VHS)
- Verify all files are present

See [demo-generation/README.md](demo-generation/README.md) for detailed documentation on modifying and regenerating individual demos.

## License

This project is licensed under the MIT License - see the [LICENSE](LICENSE) file for details.
