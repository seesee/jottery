# Writing a Jottery sync client

**Version**: 2.1
**Last Updated**: December 2026

This document is for anyone writing their own client for a Jottery server. It covers what
the API reference doesn't: how notes are encrypted so that the official clients (web, iOS,
TUI) can read what yours writes and the other way round, and the order of steps for a new
device.

Every route, field, status code and limit is in [sync-protocol.md](sync-protocol.md), the
API reference. The inbox is in [INBOX-API.md](INBOX-API.md). This document doesn't repeat
them; where it seems to disagree with them, they are right.

## Overview

- Note content, tags and attachments are encrypted on the client before they leave it. The
  server stores and returns ciphertext and can't read it.
- All of an account's devices share one random **master key**. The server keeps a copy
  wrapped with a key derived from the user's **notes password**, so a new device can fetch it.
- Each user can have many devices. Each device has its own API key.
- Sync is push and pull. Each note carries a chain of content hashes, so the server can tell
  an edit made on top of its copy (accepted) from a conflicting one (rejected, for the client
  to merge). Timestamps decide only when one side has no hash, between two copies of a note's
  first text, and when a first text has another hash but exactly the same time, which counts
  as the same save. See "How a note is accepted" in the reference.

```
┌─────────────────┐     ┌─────────────────┐     ┌─────────────────┐
│   Web Client    │     │ iOS / TUI Client│     │  Your Client    │
└────────┬────────┘     └────────┬────────┘     └────────┬────────┘
         │                       │                       │
         │  HTTPS/JSON           │  HTTPS/JSON           │
         └───────────────────────┼───────────────────────┘
                                 ▼
                    ┌─────────────────────────┐
                    │    Jottery Server       │
                    │ (stores ciphertext only)│
                    └─────────────────────────┘
```

## Two passwords

A user has two passwords, and they must not be confused:

- The **account password** signs in to the server: registration, device registration, the
  user portal. The server sees it in plaintext over TLS, and stores an Argon2id hash.
- The **notes password** encrypts the notes. It never leaves the device. The master key
  on the server is wrapped with it.

Never wrap the master key with the account password: the server operator could then open
it. The official clients only ever wrap and unwrap it with the notes password.

## Encryption

### Algorithms

| Item | Algorithm |
|---|---|
| Master key | 32 random bytes, used as an AES-256-GCM key |
| Wrapping key (`kdfVersion` 1) | PBKDF2-HMAC-SHA256 of the notes password (UTF-8), with the account's `userId` (the UUID string from registration, as UTF-8 bytes) as the salt, `kdfIterations` iterations (1,000,000 today), 256-bit output |
| Every encryption | AES-256-GCM, a fresh random 12-byte IV each time, no additional data, the 16-byte tag appended to the ciphertext (as Web Crypto does) |

### The encrypted value

Every encrypted field is a JSON object, serialised to a string:

```json
{"ciphertext":"<base64 of ciphertext with tag appended>","iv":"<base64 of the 12-byte IV>"}
```

Base64 is the standard alphabet with padding. Call this an `EncryptedValue` below.

### What is encrypted, and how

| Field | Holds |
|---|---|
| `note.content` | `EncryptedValue` of the note text (UTF-8) |
| `note.tags[]` | One `EncryptedValue` per tag. The plaintext is the tag as a JSON string, quotes included: the tag `work` is encrypted as the 6 bytes `"work"` |
| `attachment.filename` | `EncryptedValue` of the file name |
| attachment blob (`attachments[].data` on push and pull) | Base64 of the UTF-8 bytes of an `EncryptedValue` whose plaintext is the file's bytes. It is base64 twice over: once inside the JSON, once around it |
| versions | `content` and `tags` as for a note |
| saved search `name` and `query` | `EncryptedValue` of the text |
| wrapped master key (`blob` on `/auth/wrapped-key`) | `EncryptedValue` of the 32 master-key bytes, encrypted with the wrapping key |

Not encrypted, because the server needs them: ids, timestamps, `pinned`, `archived`,
`locked`, `deleted`, `version`, editor preferences (`wordWrap`, `syntaxLanguage`,
`showPreview`, `color`), the content hashes, an attachment's `mimeType` and `size`.
Inbox items are plaintext on the server until a client accepts them and encrypts them as a
note.

### Content hashes

`contentHash`, `parentHash` and `hashChain` let the server detect conflicts. A
`contentHash` is an opaque version token: any string that changes when the note changes
and stays the same when it doesn't. The official clients each compute it differently, and
nothing ever recomputes one to compare it. What matters is the chain: when you change a
note, put the new hash at the front of `hashChain` and set `parentHash` to the previous
one. The reference says what the server does with them.

### Example (JavaScript, Web Crypto)

```javascript
const enc = new TextEncoder();
const b64 = (bytes) => btoa(String.fromCharCode(...new Uint8Array(bytes)));
const unb64 = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

async function wrappingKey(notesPassword, userId, iterations) {
  const material = await crypto.subtle.importKey(
    'raw', enc.encode(notesPassword), 'PBKDF2', false, ['deriveKey']);
  return crypto.subtle.deriveKey(
    { name: 'PBKDF2', hash: 'SHA-256', salt: enc.encode(userId), iterations },
    material, { name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
}

async function encryptBytes(bytes, key) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, bytes);
  return JSON.stringify({ ciphertext: b64(ciphertext), iv: b64(iv) });
}

async function decryptBytes(value, key) {
  const { ciphertext, iv } = JSON.parse(value);
  return new Uint8Array(
    await crypto.subtle.decrypt({ name: 'AES-GCM', iv: unb64(iv) }, key, unb64(ciphertext)));
}

const encryptText = (text, key) => encryptBytes(enc.encode(text), key);
const encryptTag = (tag, key) => encryptText(JSON.stringify(tag), key);

// The master key itself, once unwrapped:
const masterKey = (bytes) =>
  crypto.subtle.importKey('raw', bytes, 'AES-GCM', false, ['encrypt', 'decrypt']);
```

## A new device, step by step

1. **Account.** `POST /api/v1/auth/register-user` with the account password, then wait for an
   admin to approve it. Poll `POST /api/v1/user/status` with the address and password; it
   reports `isApproved`.
2. **Device.** `POST /api/v1/auth/register-device` with the account password, a device name
   and a short `deviceType`. Keep the `apiKey` and `userId` it returns: the key is shown only
   once, and the `userId` is the wrapping salt. A device that already has a key can set up
   another with `POST /api/v1/auth/clone-device`; never let two devices share one key.
3. **Master key.** `GET /api/v1/auth/wrapped-key` with the device's key.
   - If it returns a blob, derive the wrapping key from the notes password, `userId` and the
     returned `kdfIterations` (refuse a `kdfVersion` you don't know), and decrypt the blob.
     If it won't open, the notes password is wrong.
   - If it returns 404, this is the account's first device: generate 32 random bytes and
     `PUT` them wrapped, with `"replace": false`. A 409 means another device got there
     first: GET again and unwrap that one.
   - Keep the master key on the device however you like (the official clients wrap it with
     a key derived from the notes password and a local salt). Don't send that local form
     anywhere.
4. **Sync.** Pull in cursor mode until `hasMore` is false, apply what you get, then push
   your changes. The reference describes both, how a push can be rejected, how deletions
   work, and what to do with `rejectedDeletions` and `skippedDeleted`. Its last section,
   "What each client needs to do", is the checklist.
5. **Live updates (optional).** Ask for a short-lived token and open the event stream; pull
   when it says something changed.

When the user changes their notes password, re-wrap the same master key with the new one and
`PUT` it with `"replace": true`. Notes don't need re-encrypting, and other devices go on
working; they need the new password only to unwrap the key again.

## Security considerations

1. Never send plaintext note data, tags, file names or attachment bytes.
2. Use a fresh random IV for every encryption.
3. Keep the master key in memory only while unlocked, and clear it after a period of
   inactivity (the official clients default to 15 minutes).
4. Use TLS for anything but a server on the same machine.
5. Treat a 403 from a device route as "account suspended or not yet approved", not "device
   removed": keep the key.

## Changelog

### 2.1 (January 2027)
- Hashes decide whenever both sides have one and they differ. Until now timestamps decided for
  a push without a `parentHash`, so a change of flags to a note's first text could overwrite
  a newer edit.

### 2.0 (December 2026)
- Rewritten as a guide to encryption and device setup. Routes, fields and limits now live
  only in [sync-protocol.md](sync-protocol.md).
- Envelope encryption: a shared random master key, wrapped with the notes password and
  stored through `/api/v1/auth/wrapped-key` (in the clients since v1.1.0). The old scheme,
  a key derived straight from the password with a per-device salt, can't read their notes.
- Conflicts are detected with hash chains, not last-write-wins.
- Credentials are no longer shared between devices: use `clone-device`.

### 1.1 (February 2026)
- Added Inbox API for programmatic note submission

### 1.0 (January 2026)
- Initial specification
