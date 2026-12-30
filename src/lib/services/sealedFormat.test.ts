/**
 * The sealed sync format, shared with the other clients through
 * docs/sealed-item-fixture.json.
 */
import { describe, it, expect, vi, afterEach, beforeAll } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import {
  SealedDataError,
  deriveSyncKeys,
  generateSyncKey,
  legacyToken,
  newToken,
  openBlob,
  openItem,
  revisionId,
  sealBlob,
  sealItem,
  unwrapSyncKey,
  wrapSyncKey,
  type SealedDataReason,
  type ItemName,
  type RevisionKind,
  type SyncKeys,
} from './sealedFormat';
import { arrayBufferToBase64, base64ToUint8Array } from '../utils/base64';

interface Item {
  name: string;
  kind: string;
  id: string;
  token: string;
  rev: string;
  nonce: string;
  body: string;
  sealed: string;
}

interface Wrapped {
  name: string;
  password: string;
  userId: string;
  generation: number;
  blob: string;
}

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/sealed-item-fixture.json'), 'utf-8')
) as {
  syncKey: string;
  sealKey: string;
  revKey: string;
  keyId: string;
  items: Item[];
  blobs: Array<{ name: string; id: string; nonce: string; bytes: string; sealed: string }>;
  revs: Array<{ name: string; kind: RevisionKind; id: string; token: string; rev: string }>;
  legacyTokens: Array<{ name: string; kind: string; id: string; date: string; token: string }>;
  wrapped: Wrapped[];
  refused: Array<{ name: string; kind: string; id: string; rev: string; sealed: string }>;
  wrappedRefused: Wrapped[];
};

const syncKey = base64ToUint8Array(fixture.syncKey);
const userId = fixture.wrapped[0].userId;
let keys: SyncKeys;

beforeAll(async () => {
  keys = await deriveSyncKeys(syncKey);
});

afterEach(() => {
  vi.restoreAllMocks();
});

/** The same bytes, part way into a larger buffer */
function view(bytes: Uint8Array): Uint8Array {
  const larger = new Uint8Array(bytes.length + 10).fill(0xee);
  larger.set(bytes, 7);
  return larger.subarray(7, 7 + bytes.length);
}

/** Refused, for the reason the TUI and iOS give too */
async function expectRefusal(result: Promise<unknown>, reason: SealedDataReason): Promise<void> {
  await expect(result).rejects.toThrow(SealedDataError);
  await expect(result).rejects.toMatchObject({ reason });
}

async function hkdf(info: string, length: number): Promise<Uint8Array> {
  const material = await crypto.subtle.importKey('raw', syncKey as BufferSource, 'HKDF', false, ['deriveBits']);
  const bits = await crypto.subtle.deriveBits(
    { name: 'HKDF', hash: 'SHA-256', salt: new Uint8Array(0), info: new TextEncoder().encode(info) },
    material,
    length * 8
  );
  return new Uint8Array(bits);
}

/** An item sealed around bytes that sealItem would not write */
async function sealRaw(name: ItemName, body: Uint8Array): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey('raw', (await hkdf('jottery/2/seal', 32)) as BufferSource, 'AES-GCM', false, ['encrypt']);
  const iv = new Uint8Array(12);
  const additionalData = new TextEncoder().encode(`jottery/2\n${name.kind}\n${name.id}\n${name.rev}`);
  const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData }, key, body as BufferSource);
  return new Uint8Array([2, ...iv, ...new Uint8Array(ciphertext)]);
}

describe('keys', () => {
  it.each([
    ['sealKey', 'jottery/2/seal', 32, fixture.sealKey],
    ['revKey', 'jottery/2/rev', 32, fixture.revKey],
  ])('%s is as the fixture has it', async (_name, info, length, expected) => {
    expect(arrayBufferToBase64(await hkdf(info, length))).toBe(expected);
  });

  it('gives the key id', () => {
    expect(keys.keyId).toBe(fixture.keyId);
  });

  it('cannot be exported', () => {
    expect(keys.seal.extractable).toBe(false);
    expect(keys.rev.extractable).toBe(false);
  });

  it('are the same from a view into a larger buffer', async () => {
    expect((await deriveSyncKeys(view(syncKey))).keyId).toBe(fixture.keyId);
  });

  it.each([0, 31, 33])('refuses a sync key of %i bytes', async length => {
    await expectRefusal(deriveSyncKeys(new Uint8Array(length)), 'unsupportedKey');
  });

  it('are made from 32 random bytes', () => {
    expect(generateSyncKey()).toHaveLength(32);
    expect(generateSyncKey()).not.toEqual(generateSyncKey());
  });
});

describe('items', () => {
  it.each(fixture.items)('seals $name', async item => {
    const sealed = await sealItem(keys, item, item.body, base64ToUint8Array(item.nonce));
    expect(arrayBufferToBase64(sealed)).toBe(item.sealed);
  });

  it.each(fixture.items)('opens $name', async item => {
    expect(await openItem(keys, item, base64ToUint8Array(item.sealed))).toBe(item.body);
  });

  // A version's rev is that of the note state it holds, not of its own name
  it.each(fixture.items)('gives $name the rev of its token', async ({ kind, id, token, rev, body }) => {
    const [revKind, revOf] = kind === 'version' ? ['note', (JSON.parse(body) as { noteId: string }).noteId] : [kind, id];
    expect(await revisionId(keys, revKind as RevisionKind, revOf, token)).toBe(rev);
  });

  const name = { kind: 'note', id: fixture.items[0].id, rev: fixture.items[0].rev };

  it('opens from, and seals with, views into larger buffers', async () => {
    const item = fixture.items[0];
    expect(await openItem(keys, item, view(base64ToUint8Array(item.sealed)))).toBe(item.body);
    const sealed = await sealItem(keys, item, item.body, view(base64ToUint8Array(item.nonce)));
    expect(arrayBufferToBase64(sealed)).toBe(item.sealed);
  });

  it('uses a new nonce each time', async () => {
    expect(await sealItem(keys, name, 'x')).not.toEqual(await sealItem(keys, name, 'x'));
  });

  it('keeps a byte order mark, so the text comes back exactly', async () => {
    expect(await openItem(keys, name, await sealItem(keys, name, '\uFEFFx'))).toBe('\uFEFFx');
  });

  it('refuses a body that is not UTF-8', async () => {
    expect(await openItem(keys, name, await sealRaw(name, new Uint8Array([0x78])))).toBe('x');
    await expectRefusal(openItem(keys, name, await sealRaw(name, new Uint8Array([0xff]))), 'unreadable');
  });

  it.each(['kind', 'id', 'rev'] as const)('refuses a line feed in the %s', async field => {
    const bad = { ...name, [field]: 'a\nb' };
    await expectRefusal(sealItem(keys, bad, 'x'), 'invalidName');
    // Sealed around the very same additional data, so only the check can refuse it
    await expectRefusal(openItem(keys, bad, await sealRaw(bad, new Uint8Array([0x78]))), 'invalidName');
  });

  // TextEncoder would write U+FFFD for half a pair, so something else than this would open
  it.each([
    ['a high surrogate alone', 'a\ud800b'],
    ['a low surrogate alone', '\udc00'],
    ['a pair the wrong way round', '\udc00\ud800'],
  ])('refuses %s, in the body or a name', async (_name, text) => {
    await expectRefusal(sealItem(keys, name, text), 'unreadable');
    for (const field of ['kind', 'id', 'rev'] as const) {
      const bad = { ...name, [field]: text };
      await expectRefusal(sealItem(keys, bad, 'x'), 'invalidName');
      await expectRefusal(openItem(keys, bad, await sealRaw(bad, new Uint8Array([0x78]))), 'invalidName');
    }
    await expectRefusal(sealBlob(keys, text, new Uint8Array(1)), 'invalidName');
    await expectRefusal(revisionId(keys, 'note', text, 't'), 'invalidName');
    await expectRefusal(revisionId(keys, 'note', 'i', text), 'invalidName');
    await expectRefusal(legacyToken(keys, 'note', 'i', text), 'invalidName');
  });

  it.each([0, 11, 13])('refuses a nonce of %i bytes', async length => {
    await expectRefusal(sealItem(keys, name, 'x', new Uint8Array(length)), 'unreadable');
  });
});

describe('files', () => {
  it.each(fixture.blobs)('seals $name', async blob => {
    const sealed = await sealBlob(keys, blob.id, base64ToUint8Array(blob.bytes), base64ToUint8Array(blob.nonce));
    expect(arrayBufferToBase64(sealed)).toBe(blob.sealed);
  });

  it.each(fixture.blobs)('opens $name', async blob => {
    expect(await openBlob(keys, blob.id, base64ToUint8Array(blob.sealed))).toEqual(base64ToUint8Array(blob.bytes));
  });

  it('seals and opens views into larger buffers', async () => {
    const blob = fixture.blobs[1];
    const sealed = await sealBlob(keys, blob.id, view(base64ToUint8Array(blob.bytes)), base64ToUint8Array(blob.nonce));
    expect(arrayBufferToBase64(sealed)).toBe(blob.sealed);
    expect(await openBlob(keys, blob.id, view(sealed))).toEqual(base64ToUint8Array(blob.bytes));
  });

  it('round-trips 10 MB', async () => {
    const bytes = new Uint8Array(10 * 1024 * 1024);
    for (let i = 0; i < bytes.length; i++) bytes[i] = i % 251;
    const id = fixture.blobs[0].id;

    const sealed = await sealBlob(keys, id, bytes);
    expect(sealed).toHaveLength(bytes.length + 29);
    // toEqual walks 10 million elements one at a time
    expect(Buffer.from(await openBlob(keys, id, sealed)).equals(bytes)).toBe(true);
  });

  it('refuses a line feed in the id', async () => {
    await expectRefusal(sealBlob(keys, 'a\nb', new Uint8Array(1)), 'invalidName');
    await expectRefusal(openBlob(keys, 'a\nb', new Uint8Array(29)), 'invalidName');
  });
});

describe('refused', () => {
  it.each(fixture.refused)('$name', async ({ kind, id, rev, sealed }) => {
    const bytes = base64ToUint8Array(sealed);
    const opened = kind === 'blob' ? openBlob(keys, id, bytes) : openItem(keys, { kind, id, rev }, bytes);
    await expectRefusal(opened, 'unreadable');
  });
});

describe('revision ids and tokens', () => {
  it.each(fixture.revs)('gives the revision id of $name', async ({ kind, id, token, rev }) => {
    expect(await revisionId(keys, kind, id, token)).toBe(rev);
  });

  it.each(fixture.legacyTokens)('gives the token of $name', async ({ kind, id, date, token }) => {
    expect(await legacyToken(keys, kind, id, date)).toBe(token);
  });

  it('refuses a line feed', async () => {
    await expectRefusal(revisionId(keys, 'note', 'a\nb', 't'), 'invalidName');
    await expectRefusal(revisionId(keys, 'note', 'i', 'a\nb'), 'invalidName');
    await expectRefusal(revisionId(keys, 'no\nte' as RevisionKind, 'i', 't'), 'invalidName');
    await expectRefusal(legacyToken(keys, 'a\nb', 'i', 'd'), 'invalidName');
    await expectRefusal(legacyToken(keys, 'note', 'a\nb', 'd'), 'invalidName');
    await expectRefusal(legacyToken(keys, 'note', 'i', 'a\nb'), 'invalidName');
  });

  it('makes new tokens of 16 bytes', () => {
    expect(newToken()).toMatch(/^[A-Za-z0-9_-]{22}$/);
    expect(newToken()).not.toBe(newToken());
  });
});

describe('the wrapped sync key', () => {
  const usual = fixture.wrapped[0];
  const fields = JSON.parse(usual.blob) as Record<string, unknown>;

  const unwrap = (blob: string) => unwrapSyncKey(blob, usual.password, usual.userId, usual.generation);

  function derivations() {
    return [vi.spyOn(crypto.subtle, 'deriveKey'), vi.spyOn(crypto.subtle, 'deriveBits')];
  }

  it.each(fixture.wrapped)('unwraps with $name', async ({ blob, password, userId, generation }) => {
    expect(await unwrapSyncKey(blob, password, userId, generation)).toEqual(syncKey);
  });

  // AES-GCM can't tell a wrong password from a key wrapped for someone or something else
  const wrongPasswordCases = [
    'wrong password',
    'the same password, decomposed',
    'another user id',
    'generation 2 for a key wrapped at 1',
  ];

  it('has every case that reads as a wrong password in the fixture', () => {
    expect(fixture.wrappedRefused.map(({ name }) => name)).toEqual(expect.arrayContaining(wrongPasswordCases));
  });

  it.each(fixture.wrappedRefused)('refuses $name', async ({ name, blob, password, userId, generation }) => {
    const reason = wrongPasswordCases.includes(name) ? 'wrongPassword' : 'unsupportedKey';
    await expectRefusal(unwrapSyncKey(blob, password, userId, generation), reason);
  });

  // A JSON or crypto error passed on could quote what it was given
  it.each(fixture.wrappedRefused)('says nothing it was given when it refuses $name', async wrapped => {
    const { blob, password, userId, generation } = wrapped;
    const error: unknown = await unwrapSyncKey(blob, password, userId, generation).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(SealedDataError);
    const { message, cause } = error as SealedDataError;
    expect(cause).toBeUndefined();
    expect([
      'Not a wrapped sync key',
      'Could not unwrap the sync key',
      'Wrong password, or the wrapped sync key is damaged or belongs elsewhere',
    ]).toContain(message);
  });

  // Well formed, so only the decryption can refuse them
  it.each([
    ['an empty salt', { salt: '' }],
    ['an empty ciphertext', { ciphertext: '' }],
    ['a ciphertext shorter than its tag', { ciphertext: 'AAAA' }],
  ])('takes %s for a wrong password', async (_name, change) => {
    await expectRefusal(unwrap(JSON.stringify({ ...fields, ...change })), 'wrongPassword');
  });

  // Everything but a wrong password, name or generation is told from the blob alone
  it.each(fixture.wrappedRefused)('derives for $name only if the blob is the one text', async wrapped => {
    const wrongPassword = wrongPasswordCases.includes(wrapped.name);
    const spy = vi.spyOn(crypto.subtle, 'deriveKey');
    const { blob, password, userId, generation } = wrapped;
    await expect(unwrapSyncKey(blob, password, userId, generation)).rejects.toThrow(SealedDataError);
    expect(spy).toHaveBeenCalledTimes(wrongPassword ? 1 : 0);
  });

  it('wraps and unwraps a password holding a NUL', async () => {
    const blob = await wrapSyncKey(syncKey, 'a\0b', userId, 1);
    expect(await unwrapSyncKey(blob, 'a\0b', userId, 1)).toEqual(syncKey);
    await expectRefusal(unwrapSyncKey(blob, 'a', userId, 1), 'wrongPassword');
  });

  it('wraps so that it can be unwrapped, with a new salt each time', async () => {
    const password = 'pa\u0308sswo\u0308rd';
    const first = await wrapSyncKey(view(syncKey), password, userId, 3);
    const second = await wrapSyncKey(syncKey, password, userId, 3);
    const [a, b] = [JSON.parse(first), JSON.parse(second)];

    expect(first).toMatch(
      /^\{"v":2,"kdf":"pbkdf2-sha256","iterations":1000000,"salt":"[A-Za-z0-9+/]{43}=","iv":"[A-Za-z0-9+/]{16}","ciphertext":"[A-Za-z0-9+/]{64}"\}$/
    );
    expect(a).toMatchObject({ v: 2, kdf: 'pbkdf2-sha256', iterations: 1_000_000 });
    expect(Object.keys(a)).toEqual(['v', 'kdf', 'iterations', 'salt', 'iv', 'ciphertext']);
    expect(base64ToUint8Array(a.salt)).toHaveLength(32);
    expect(a.salt).not.toBe(b.salt);
    expect(a.iv).not.toBe(b.iv);
    expect(await unwrapSyncKey(first, password, userId, 3)).toEqual(syncKey);
    expect(await unwrapSyncKey(second, password, userId, 3)).toEqual(syncKey);
  });

  it.each([0, -1, 1.5, 99_999, 10_000_001, 4_000_000_000, '100000', null, undefined])(
    'refuses a bad iteration count without deriving: %j',
    async iterations => {
      const spies = derivations();
      await expectRefusal(unwrap(JSON.stringify({ ...fields, iterations })), 'unsupportedKey');
      for (const spy of spies) expect(spy).not.toHaveBeenCalled();
    }
  );

  it.each([100_000, 10_000_000])('goes on to derive at %i iterations', async iterations => {
    const spy = vi.spyOn(crypto.subtle, 'deriveKey').mockRejectedValue(new Error('stop here'));
    await expectRefusal(unwrap(JSON.stringify({ ...fields, iterations })), 'unsupportedKey');
    expect(spy).toHaveBeenCalledWith(
      expect.objectContaining({ iterations }),
      expect.anything(),
      expect.anything(),
      false,
      ['decrypt']
    );
  });

  it.each([
    ['null', 'null'],
    ['a number', '2'],
    ['a salt that is not a string', JSON.stringify({ ...fields, salt: [1, 2] })],
    ['no iv', JSON.stringify({ ...fields, iv: undefined })],
    ['a ciphertext that is not a string', JSON.stringify({ ...fields, ciphertext: 7 })],
    ['a salt that is not base64', JSON.stringify({ ...fields, salt: '!!!' })],
    ['an iv that is not base64', JSON.stringify({ ...fields, iv: '!!!' })],
    ['a ciphertext that is not base64', JSON.stringify({ ...fields, ciphertext: '!!!' })],
    ['an iv of 16 bytes', JSON.stringify({ ...fields, iv: arrayBufferToBase64(new Uint8Array(16)) })],
    ['an iv with whitespace in it', JSON.stringify({ ...fields, iv: ` ${fields.iv}` })],
    ['a ciphertext with whitespace in it', JSON.stringify({ ...fields, ciphertext: `${fields.ciphertext}\n` })],
  ])('refuses %s without deriving', async (_name, blob) => {
    const spies = derivations();
    await expectRefusal(unwrap(blob), 'unsupportedKey');
    for (const spy of spies) expect(spy).not.toHaveBeenCalled();
  });

  it.each([-1, 1.5, NaN, 1e21])('refuses generation %d', async generation => {
    await expectRefusal(wrapSyncKey(syncKey, 'p', userId, generation), 'invalidName');
    await expectRefusal(unwrapSyncKey(usual.blob, usual.password, usual.userId, generation), 'invalidName');
  });

  it('refuses a line feed in the user id', async () => {
    await expectRefusal(wrapSyncKey(syncKey, 'p', 'a\nb', 1), 'invalidName');
    await expectRefusal(unwrapSyncKey(usual.blob, usual.password, 'a\nb', 1), 'invalidName');
  });

  it('refuses to wrap a key of the wrong length', async () => {
    await expectRefusal(wrapSyncKey(new Uint8Array(16), 'p', userId, 1), 'unsupportedKey');
  });

  it('refuses a wrapped key of the wrong length', async () => {
    const salt = new Uint8Array(32);
    const iv = new Uint8Array(12);
    const material = await crypto.subtle.importKey('raw', new TextEncoder().encode('p'), 'PBKDF2', false, ['deriveKey']);
    const key = await crypto.subtle.deriveKey(
      { name: 'PBKDF2', hash: 'SHA-256', salt, iterations: 100_000 },
      material,
      { name: 'AES-GCM', length: 256 },
      false,
      ['encrypt']
    );
    const additionalData = new TextEncoder().encode(`jottery/2/key\n${userId}\n1`);
    const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData }, key, new Uint8Array(16));
    const blob = JSON.stringify({
      v: 2,
      kdf: 'pbkdf2-sha256',
      iterations: 100_000,
      salt: arrayBufferToBase64(salt),
      iv: arrayBufferToBase64(iv),
      ciphertext: arrayBufferToBase64(ciphertext),
    });

    await expectRefusal(unwrapSyncKey(blob, 'p', userId, 1), 'unsupportedKey');
  });
});
