#!/usr/bin/env node
// Writes docs/sealed-item-fixture.json, the contract for the sealed sync format
// (docs/superpowers/specs/2026-12-30-sealed-sync-design.md) that web, the TUI
// and iOS are all tested against. It uses node:crypto alone, never a client's
// code, so that a client's mistake can't be copied into the expected values.
//
//   node scripts/sealed-item-fixture.mjs          write the fixture
//   node scripts/sealed-item-fixture.mjs --check  fail if the committed one differs

import { createCipheriv, createHmac, hkdfSync, pbkdf2Sync } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';

const FIXTURE = new URL('../docs/sealed-item-fixture.json', import.meta.url);

const b64 = (bytes) => Buffer.from(bytes).toString('base64');
const b64url = (bytes) => Buffer.from(bytes).toString('base64url');

const syncKey = Buffer.from(Array.from({ length: 32 }, (_, i) => i));
const hkdf = (info, length) =>
  Buffer.from(hkdfSync('sha256', syncKey, Buffer.alloc(0), info, length));
const sealKey = hkdf('jottery/2/seal', 32);
const revKey = hkdf('jottery/2/rev', 32);
const keyId = b64url(hkdf('jottery/2/id', 16));

// Fixed nonces, numbered in order of use, so that every run writes the same
// bytes. A client draws a random one each time.
let nonceCount = 0;
const nextNonce = () => Buffer.alloc(12, 0xa0 + nonceCount++);

function encrypt(key, nonce, plaintext, additional) {
  const cipher = createCipheriv('aes-256-gcm', key, nonce);
  cipher.setAAD(Buffer.from(additional, 'utf8'));
  return Buffer.concat([cipher.update(plaintext), cipher.final(), cipher.getAuthTag()]);
}

const envelope = (nonce, plaintext, additional) =>
  Buffer.concat([Buffer.from([0x02]), nonce, encrypt(sealKey, nonce, plaintext, additional)]);

const mac = (...parts) =>
  b64url(createHmac('sha256', revKey).update(parts.join('\n'), 'utf8').digest().subarray(0, 16));

const revision = (kind, id, token) => mac(kind, id, token);
const legacyToken = (kind, id, date) => mac('legacy', kind, id, date);

// Stand-ins for the 16 random bytes of a new token.
const token = (byte) => b64url(Buffer.alloc(16, byte));

// ---------------------------------------------------------------- Items

const NOTE_ID = '3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34';
const UPPER_ID = 'A1B2C3D4-E5F6-4A7B-8C9D-0E1F2A3B4C5D';
const VERSION_ID = `${NOTE_ID}:5`;
const SEARCH_ID = '7c9e6679-7425-40de-944b-e07fc1f90ae7';
const GONE_ID = '550e8400-e29b-41d4-a716-446655440000';
const ATTACHMENT_ID = '9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d';

const content = 'Caf\u00e9 \u2615 \u{1f58b}\n# Title';
const attachments = [
  { id: ATTACHMENT_ID, filename: 'r\u00e9sum\u00e9.txt', mimeType: 'text/plain', size: 256 },
];

const note = {
  id: NOTE_ID,
  createdAt: '2025-01-01T14:30:00.000Z',
  modifiedAt: '2025-01-02T09:15:00.000Z',
  content,
  tags: ['Work', 'caf\u00e9'],
  attachments,
  pinned: true,
  archived: true,
  archivedAt: '2025-01-02T09:00:00.000Z',
  locked: true,
  lockedAt: '2025-01-02T09:05:00.000Z',
  deleted: true,
  deletedAt: '2025-01-02T09:10:00.000Z',
  color: 'blue',
  syntaxLanguage: 'markdown',
  wordWrap: false,
  version: 6,
  contentHash: token(0x11),
  parentHash: token(0x12),
  hashChain: [token(0x11), token(0x12), token(0x13)],
  later: { a: 1 },
};

const upperNote = {
  id: UPPER_ID,
  createdAt: '2025-02-01T08:00:00.000Z',
  modifiedAt: '2025-02-01T08:00:00.000Z',
  content: 'An id in upper case, as iOS writes them',
  tags: [],
  attachments: [],
  pinned: false,
  archived: false,
  locked: false,
  deleted: false,
  version: 1,
  contentHash: token(0x21),
  parentHash: null,
  hashChain: [token(0x21)],
};

const version = {
  versionKey: VERSION_ID,
  noteId: NOTE_ID,
  version: 5,
  createdAt: '2025-01-01T18:00:00.000Z',
  syncedAt: '2025-01-01T18:00:05.000Z',
  content: 'Caf\u00e9\n# Title',
  tags: ['Work'],
  attachments,
  syntaxLanguage: 'markdown',
  wordWrap: true,
  color: 'blue',
  reason: 'sync',
  contentHash: token(0x12),
  parentHash: token(0x13),
};

const search = {
  id: SEARCH_ID,
  name: 'Caf\u00e9 notes',
  query: '#work "caf\u00e9"',
  order: 0,
  createdAt: '2025-01-03T10:00:00.000Z',
  modifiedAt: '2025-01-04T11:00:00.000Z',
  deleted: false,
  version: 2,
  contentHash: token(0x31),
  hashChain: [token(0x31), token(0x32)],
};

const deletion = {
  gone: true,
  deletedAt: '2025-01-05T12:00:00.000Z',
  contentHash: token(0x41),
  hashChain: [token(0x41), token(0x42)],
};

function item(name, kind, id, value, rev = revision(kind, id, value.contentHash)) {
  const nonce = nextNonce();
  const body = JSON.stringify(value);
  const sealed = envelope(nonce, Buffer.from(body, 'utf8'), ['jottery/2', kind, id, rev].join('\n'));
  return {
    name,
    kind,
    id,
    token: value.contentHash,
    rev,
    nonce: b64(nonce),
    body,
    sealed: b64(sealed),
  };
}

const items = [
  item('a note with every field, and one not yet known', 'note', NOTE_ID, note),
  item('a note with an upper-case id', 'note', UPPER_ID, upperNote),
  // A version's rev is that of the note state it holds, not of its own name.
  item(
    'a version with an old id',
    'version',
    VERSION_ID,
    version,
    revision('note', NOTE_ID, version.contentHash),
  ),
  item('a saved search', 'search', SEARCH_ID, search),
  item('a deletion', 'note', GONE_ID, deletion),
];

// ---------------------------------------------------------------- Files

function blob(name, id, bytes) {
  const nonce = nextNonce();
  const sealed = envelope(nonce, bytes, ['jottery/2', 'blob', id].join('\n'));
  return { name, id, nonce: b64(nonce), bytes: b64(bytes), sealed: b64(sealed) };
}

const blobs = [
  blob('a file of zero bytes', 'c56a4180-65aa-42ec-a945-5fd21dec0538', Buffer.alloc(0)),
  blob(
    'every byte value in order',
    ATTACHMENT_ID,
    Buffer.from(Array.from({ length: 256 }, (_, i) => i)),
  ),
];

// ---------------------------------------------------------------- Revisions

const revCase = (name, kind, id, value) => ({
  name,
  kind,
  id,
  token: value,
  rev: revision(kind, id, value),
});

const revs = [
  revCase('a note', 'note', NOTE_ID, note.contentHash),
  revCase('an ancestor of that note', 'note', NOTE_ID, note.parentHash),
  revCase('an upper-case id', 'note', UPPER_ID, upperNote.contentHash),
  revCase('a saved search', 'search', SEARCH_ID, search.contentHash),
  revCase('a token from before sealed sync', 'note', NOTE_ID, 'ab'.repeat(32)),
];

const legacyCase = (name, kind, id, date) => ({
  name,
  kind,
  id,
  date,
  token: legacyToken(kind, id, date),
});

const legacyTokens = [
  legacyCase('a note, by modifiedAt', 'note', NOTE_ID, note.modifiedAt),
  legacyCase('a saved search, by modifiedAt', 'search', SEARCH_ID, search.modifiedAt),
  legacyCase('a version, by createdAt', 'version', VERSION_ID, version.createdAt),
  legacyCase('a deletion, by deletedAt', 'note', GONE_ID, deletion.deletedAt),
  // The same moment as the first case, so that a client that reformats dates fails.
  legacyCase('a date with an offset', 'note', NOTE_ID, '2025-01-02T10:15:00+01:00'),
  legacyCase('a date with microseconds', 'note', NOTE_ID, '2025-01-02T09:15:00.000000Z'),
];

// ---------------------------------------------------------------- Wrapped keys

const salt = Buffer.alloc(32, 0x5a);

function wrap(password, userId, generation, iterations) {
  const key = pbkdf2Sync(Buffer.from(password, 'utf8'), salt, iterations, 32, 'sha256');
  const iv = nextNonce();
  const additional = ['jottery/2/key', userId, String(generation)].join('\n');
  return JSON.stringify({
    v: 2,
    kdf: 'pbkdf2-sha256',
    iterations,
    salt: b64(salt),
    iv: b64(iv),
    ciphertext: b64(encrypt(key, iv, syncKey, additional)),
  });
}

const wrappedCase = (name, password, userId, generation, iterations = 100_000) => ({
  name,
  password,
  userId,
  generation,
  blob: wrap(password, userId, generation, iterations),
});

const USER_ID = '6fa459ea-ee8a-4ca4-894e-db77e160355e';
const OTHER_USER_ID = '16fd2706-8baf-433b-82eb-8c7fada847da';
const COMPOSED = 'p\u00e4ssw\u00f6rd \u{1f511}';
const DECOMPOSED = 'pa\u0308ssw\u00f6rd \u{1f511}';

const ascii = wrappedCase('an ASCII password', 'correct horse battery staple', USER_ID, 1);
const accented = wrappedCase('accents and an emoji, not normalised', COMPOSED, USER_ID, 1);
const wrapped = [
  ascii,
  accented,
  wrappedCase('generation 12, at the usual count', ascii.password, USER_ID, 12, 1_000_000),
];

// ---------------------------------------------------------------- Refusals

const [full] = items;
const [, file] = blobs;
const fullSealed = Buffer.from(full.sealed, 'base64');

const changed = (bytes, index, value = bytes[index] ^ 0x01) => {
  const copy = Buffer.from(bytes);
  copy[index] = value;
  return copy;
};

// `kind`, `id` and `rev` are what the reader is told, `sealed` what it is given.
const refusal = (name, change = {}) => {
  const { kind, id, rev, sealed } = { ...full, sealed: fullSealed, ...change };
  return { name, kind, id, rev, sealed: b64(sealed) };
};

const fileAsBlob = { kind: 'blob', id: file.id, rev: '', sealed: Buffer.from(file.sealed, 'base64') };

const refused = [
  refusal('another id', { id: GONE_ID }),
  refusal('kind version', { kind: 'version' }),
  refusal('another rev', { rev: revision('note', NOTE_ID, note.parentHash) }),
  refusal('last byte flipped', { sealed: changed(fullSealed, fullSealed.length - 1) }),
  refusal('nonce byte flipped', { sealed: changed(fullSealed, 1) }),
  refusal('first byte 0x01', { sealed: changed(fullSealed, 0, 0x01) }),
  refusal('empty', { sealed: Buffer.alloc(0) }),
  refusal('28 bytes long', { sealed: fullSealed.subarray(0, 28) }),
  refusal('a file opened under another id', { ...fileAsBlob, id: blobs[0].id }),
  refusal('a file opened as an item', { ...fileAsBlob, kind: 'note', rev: full.rev }),
];

const wrongly = (name, from, change) => {
  const { password, userId, generation, blob } = { ...from, ...change };
  return { name, password, userId, generation, blob };
};

// Changes one field of a wrapped blob and nothing else. For `v` and `kdf` that
// leaves a good ciphertext, so a client that skips the check opens it. For a bad
// count it doesn't: the key was not derived with that number.
const altered = (name, field, value, from = ascii) =>
  wrongly(name, from, { blob: JSON.stringify({ ...JSON.parse(from.blob), [field]: value }) });

// Truly wrapped at this count, so only the lower limit can refuse it.
const belowMinimum = wrappedCase('iterations 99999', ascii.password, USER_ID, 1, 99_999);
// Wrapped at 1 iteration, so a client that cuts 1.5 down to 1 and skips the
// limit opens it. Made after the case above to keep the order of the nonces.
const onceWrapped = wrappedCase('', ascii.password, USER_ID, 1, 1);

// The same bytes, spelt as a lenient decoder would still read them, so that only
// a check of the spelling can refuse them. The salt is the field to change: 32
// bytes need a `=` and leave two bits over in the last character.
const spelt = (name, respell) =>
  altered(name, 'salt', respell(JSON.parse(ascii.blob).salt));

const wrappedRefused = [
  wrongly('wrong password', ascii, { password: 'correct horse battery stapler' }),
  wrongly('the same password, decomposed', accented, { password: DECOMPOSED }),
  wrongly('another user id', ascii, { userId: OTHER_USER_ID }),
  wrongly('generation 2 for a key wrapped at 1', ascii, { generation: 2 }),
  altered('v 1', 'v', 1),
  altered('kdf argon2id', 'kdf', 'argon2id'),
  altered('iterations 0', 'iterations', 0),
  altered('iterations -1', 'iterations', -1),
  altered('iterations 1.5', 'iterations', 1.5, onceWrapped),
  belowMinimum,
  altered('iterations 4000000000', 'iterations', 4_000_000_000),
  wrongly('a blob that is not JSON', ascii, { blob: 'not JSON' }),
  spelt('base64 with its padding missing', (text) => text.replace(/=+$/, '')),
  spelt('base64 with a line feed inside', (text) => `${text.slice(0, 20)}\n${text.slice(20)}`),
  // `p` differs from the `o` it replaces only in the bits that are thrown away.
  spelt('base64 with a spare bit set', (text) => text.replace(/o=$/, 'p=')),
];

// A wrapped key has one accepted text. These hold the values of the good ASCII
// case in other texts, which some JSON reader would take, so only comparing the
// text refuses them.
const reworded = (name, from, to) => {
  const blob = ascii.blob.replace(from, to);
  if (blob === ascii.blob) throw new Error(`${name}: nothing changed`);
  return wrongly(name, ascii, { blob });
};

const COUNT = '"iterations":100000';

wrappedRefused.push(
  reworded('iterations spelt 100000.0', COUNT, '"iterations":100000.0'),
  reworded('iterations spelt 1e5', COUNT, '"iterations":1e5'),
  reworded('a leading byte order mark', /^/, '\ufeff'),
  reworded('a trailing comma', /}$/, ',}'),
  reworded('a space after a colon', '"v":2', '"v": 2'),
  reworded('iterations twice, 100000 then 200000', COUNT, `${COUNT},"iterations":200000`),
  reworded('iterations twice, 200000 then 100000', COUNT, `"iterations":200000,${COUNT}`),
  reworded('an extra field', /}$/, ',"extra":1}'),
  reworded('two fields swapped', '"v":2,"kdf":"pbkdf2-sha256"', '"kdf":"pbkdf2-sha256","v":2'),
  reworded('a trailing line feed', /$/, '\n'),
  reworded('iterations 100000.5', COUNT, '"iterations":100000.5'),
);

// ---------------------------------------------------------------- Output

const fixture = {
  description:
    'The sealed sync format: keys, items, files, revision ids, wrapped sync keys, and what must be refused. Written by scripts/sealed-item-fixture.mjs; change that and run it, never this file. The format is set out in docs/superpowers/specs/2026-12-30-sealed-sync-design.md. `body` and `blob` are exact text. In `refused` and `wrappedRefused` every field but `name` and the sealed value is what the reader is told; kind `blob` means a file, which has no rev. The `rev` of a version is that of the note state it holds (kind `note`, the note\'s id, the version\'s token), not of its own kind and id. The note\'s id is `noteId` in the body; do not split it out of the item\'s id. A wrapped key has exactly one accepted text: the six fields of a `wrapped` blob in that order, no others, no whitespace, the count in plain decimal digits and padded standard base64.',
  syncKey: b64(syncKey),
  sealKey: b64(sealKey),
  revKey: b64(revKey),
  keyId,
  items,
  blobs,
  revs,
  legacyTokens,
  wrapped,
  refused,
  wrappedRefused,
};

const text = `${JSON.stringify(fixture, null, 2)}\n`;

if (process.argv.includes('--check')) {
  let committed = '';
  try {
    committed = readFileSync(FIXTURE, 'utf8');
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
  }
  if (committed !== text) {
    console.error(
      'sealed-item-fixture.json is out of date: run node scripts/sealed-item-fixture.mjs',
    );
    process.exit(1);
  }
  console.log('sealed-item-fixture.json is up to date');
} else {
  writeFileSync(FIXTURE, text);
  console.log('wrote docs/sealed-item-fixture.json');
}
