# Jottery admin dashboard and user portal

This directory is one Svelte application that shows two different sites, depending on the address it is opened at:

| Address on a running server | What it is | Who signs in |
|---|---|---|
| `/admin` | Admin dashboard | An account with the admin role |
| `/user` | User portal | Any approved sync account, with its email and account password |

The sync server serves the built files itself, at both addresses. Neither site ever sees a note: notes are encrypted on the device before they are synced, and the server holds only the encrypted form.

## What each one is for

### Admin dashboard (`/admin`)

- **Dashboard**: counts of users, devices and notes, storage in use, and accounts waiting for approval.
- **Users**: approve a new account, deactivate or reactivate one, delete one, and grant or revoke the admin role. Opening a user shows their storage and inbox use, and lets an admin change their storage quota, upload limit and inbox limits, set a new account password for them (optionally revoking their devices), and revoke, delete or rename their devices.
- **Audit log**: a permanent record of what admins have done on this server, which can be filtered by action. It does not record sync activity.
- **Settings**: interface language, and changing your own password.

A new server has one admin account. Its password is either `DEFAULT_ADMIN_PASSWORD` or a random one printed once in the server log, and a generated password must be changed at first sign-in: the dashboard shows only a change-password screen until it is.

### User portal (`/user`)

The portal is the only place where someone can manage their sync account without an admin.

- **Account**: number of notes and attachments, storage used against the quota, the last sync, and the devices registered to the account, any of which can be revoked or deleted (for a lost phone, say). The inbox token is generated and revoked here too; it is shown once, when it is generated.
- **Settings**: interface language, changing the account password, deleting every note the server holds for the account, and deleting the account. The two deletions ask for the password again.
- **Sign-in page**: "check my account status" tells the owner of an account that cannot sign in yet whether it is still waiting for approval or has been deactivated. It needs the account's password as well as its email.

The account password is not the notes password. The account password signs in to the server, here and when a device is registered. The notes password encrypts the notes on each device and is never sent to the server, so nothing in the portal can change or recover it.

## Running it for development

You need Node 24 (see `.nvmrc` in the repository root).

```bash
cd admin
npm ci
npm run dev
```

The development server listens on port 5174 and passes every `/api` request to a sync server on `http://localhost:3030`, so start one first (see `server/README.md`). In development the application is served from the root, so:

- `http://localhost:5174/` is the admin dashboard
- `http://localhost:5174/user` is the user portal

Any path that starts with `/user` shows the portal, and everything else shows the dashboard (`src/lib/appMode.ts`).

To use a server at another address without the proxy, set `VITE_API_BASE_URL` to its origin, for example `VITE_API_BASE_URL=http://localhost:8088 npm run dev`. That server must allow requests from the development origin.

## Checks

```bash
npm test          # unit and component tests (Vitest with happy-dom)
npm run check     # svelte-check and the TypeScript compiler
npm run build     # production build into dist/
```

Run all three before opening a pull request. CI runs the first two for any change under `admin/`.

Two of the tests read files outside the source they test:

- `src/lib/apiErrors.test.ts` reads `../server/src` to confirm that every server message the dashboards translate is still one the server sends. If you reword an error in the server, this test tells you to update `src/lib/apiErrors.ts`.
- `src/locales/locales.test.ts` fails when a language is missing a key that `en-GB.json` has, has a key that `en-GB.json` lacks, uses different placeholders, or when `en-GB.json` has a key that no source file uses.

The Playwright tests in the repository root (`e2e/user-portal.spec.ts`) start this development server themselves.

## Building and how it is served

`npm run build` writes `dist/` with `/admin/` as its base path, so the page loads its script and stylesheet from `/admin/assets/` whether it was opened at `/admin` or at `/user`. The server serves `dist/` at both addresses, and the Docker image builds it in its own stage. If you put a proxy in front that restricts `/admin` by address, `/admin/assets/` must stay reachable or the portal will be a blank page.

## Sessions

Signing in creates a session on the server that lasts one day by default (`SESSION_EXPIRY_DAYS`). When the server runs with `ENABLE_HSTS=true` the session is an HttpOnly cookie that script cannot read. Otherwise it is a token kept in `sessionStorage`, which belongs to one tab and is gone when the tab closes. It is never kept in `localStorage`, because the notes application shares the origin and could read it there. The dashboard and the portal have separate sessions.

A session ends on its own when the server answers 401, or 403 with no explanation (the account was deactivated, or is no longer an admin); the sign-in page is shown again.

## How the code is laid out

```
src/
  main.ts                    starts i18n, then mounts App
  App.svelte                 picks UserApp or AdminApp from the address
  AdminApp.svelte            dashboard shell and navigation
  UserApp.svelte             portal shell and tabs
  pages/                     dashboard pages (Dashboard, Users, Audit, Settings, Login)
  pages/user/                portal pages (Account, UserSettings, Login)
  components/                Modal, ConfirmModal, Toast, ForcedPasswordChange, UserDetailModal
  lib/session.ts             where the session is kept
  lib/dashboardClient.ts     sends requests, and decides what a refusal means for the session
  lib/api.ts, lib/userApi.ts one wrapper per server route, for the dashboard and the portal
  lib/dashboardAuth.svelte.ts  sign-in state, used once for each site
  lib/apiErrors.ts           turns a failed request into translated text
  lib/format.ts, lib/language.ts, lib/types.ts  shared helpers and types
  locales/                   one JSON file per language; en-GB is the reference
```

The layers depend downwards only: pages call `api.ts` or `userApi.ts`, which call `dashboardClient.ts`, which uses `session.ts`.

## Conventions

- Every string a person reads comes from `src/locales/` through `$_('key')`. Add a new string to all fifteen files; the tests fail otherwise.
- British English in `en-GB.json`, comments and documentation.
- No `alert()`, `confirm()` or `prompt()`: use `ConfirmModal`, `Modal` and the toast in `lib/toast.svelte.ts`.
- Package versions follow the web client in the repository root. When the root `package.json` moves a package that this one also uses, move it here in the same change.
