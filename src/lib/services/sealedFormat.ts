/**
 * The sealed sync format: keys, items, files, revision ids and the wrapped sync
 * key, as docs/superpowers/specs/2026-12-30-sealed-sync-design.md sets it out.
 * docs/sealed-item-fixture.json is the contract with the other clients.
 *
 * Everything here is pure: no storage, network or clock. Whatever goes wrong
 * comes out as a SealedDataError, so that a caller has one thing to catch when
 * the server hands it something it can't trust.
 */

import { arrayBufferToBase64, base64ToUint8Array, toBase64Url } from '../utils/base64';

export type RevisionKind = 'note' | 'search';

export interface SyncKeys {
  seal: CryptoKey;
  rev: CryptoKey;
  keyId: string;
}

export interface ItemName {
  kind: string;
  id: string;
  rev: string;
}

/**
 * Why something was refused, as the TUI and iOS tell it too. A key wrapped for another user or
 * generation also reads as a wrong password: AES-GCM can't tell them apart.
 */
export type SealedDataReason = 'invalidName' | 'unreadable' | 'unsupportedKey' | 'wrongPassword';

/** The message never holds a key, a password or anything that was sealed */
export class SealedDataError extends Error {
  override name = 'SealedDataError';
  readonly reason: SealedDataReason;

  constructor(reason: SealedDataReason, message: string) {
    super(message);
    this.reason = reason;
  }
}

const FORMAT = 'jottery/2';
const ENVELOPE_VERSION = 0x02;
const SYNC_KEY_BYTES = 32;
const NONCE_BYTES = 12;
const TAG_BYTES = 16;
const SHORT_ID_BYTES = 16; // key ids, revision ids and tokens
const SALT_BYTES = 32;
const WRAP_ITERATIONS = 1_000_000;
const MIN_ITERATIONS = 100_000;
const MAX_ITERATIONS = 10_000_000;

const encoder = new TextEncoder();

/** Run a step, turning any failure inside it into a SealedDataError */
async function guarded<T>(reason: SealedDataReason, failure: string, step: () => Promise<T>): Promise<T> {
  try {
    return await step();
  } catch (error) {
    throw error instanceof SealedDataError ? error : new SealedDataError(reason, failure);
  }
}

/** TextEncoder writes U+FFFD for half a surrogate pair, so what opened would differ from what was sealed */
function checkWellFormed(text: string, reason: SealedDataReason): void {
  // With the u flag a whole pair is one character, so this finds only halves
  if (/\p{Surrogate}/u.test(text)) throw new SealedDataError(reason, 'Text holds half a surrogate pair');
}

/** A line feed inside a part would let one set of names pass for another */
function joined(...parts: string[]): Uint8Array<ArrayBuffer> {
  if (parts.some(part => part.includes('\n'))) throw new SealedDataError('invalidName', 'A name holds a line feed');
  parts.forEach(part => checkWellFormed(part, 'invalidName'));
  return encoder.encode(parts.join('\n'));
}

function checkSyncKey(syncKey: Uint8Array): void {
  if (syncKey.length !== SYNC_KEY_BYTES) throw new SealedDataError('unsupportedKey', 'A sync key is 32 bytes');
}

function randomBytes(length: number): Uint8Array<ArrayBuffer> {
  return crypto.getRandomValues(new Uint8Array(length));
}

export function generateSyncKey(): Uint8Array {
  return randomBytes(SYNC_KEY_BYTES);
}

export function deriveSyncKeys(syncKey: Uint8Array): Promise<SyncKeys> {
  return guarded('unsupportedKey', 'Could not derive the sync keys', async () => {
    checkSyncKey(syncKey);
    const material = await crypto.subtle.importKey('raw', syncKey as BufferSource, 'HKDF', false, [
      'deriveKey',
      'deriveBits',
    ]);
    const hkdf = (label: string) => ({
      name: 'HKDF',
      hash: 'SHA-256',
      salt: new Uint8Array(0),
      info: encoder.encode(`${FORMAT}/${label}`),
    });

    const [seal, rev, keyId] = await Promise.all([
      crypto.subtle.deriveKey(hkdf('seal'), material, { name: 'AES-GCM', length: 256 }, false, [
        'encrypt',
        'decrypt',
      ]),
      crypto.subtle.deriveKey(hkdf('rev'), material, { name: 'HMAC', hash: 'SHA-256', length: 256 }, false, ['sign']),
      crypto.subtle.deriveBits(hkdf('id'), material, SHORT_ID_BYTES * 8),
    ]);
    return { seal, rev, keyId: toBase64Url(new Uint8Array(keyId)) };
  });
}

export function newToken(): string {
  return toBase64Url(randomBytes(SHORT_ID_BYTES));
}

async function shortHmac(keys: SyncKeys, ...parts: string[]): Promise<string> {
  const mac = await crypto.subtle.sign('HMAC', keys.rev, joined(...parts));
  return toBase64Url(new Uint8Array(mac, 0, SHORT_ID_BYTES));
}

/** The token of an item from before sealed sync that has no hash of its own */
export function legacyToken(keys: SyncKeys, kind: string, id: string, date: string): Promise<string> {
  return guarded('invalidName', 'Could not make a token', () => shortHmac(keys, 'legacy', kind, id, date));
}

export function revisionId(keys: SyncKeys, kind: RevisionKind, id: string, token: string): Promise<string> {
  return guarded('invalidName', 'Could not make a revision id', () => shortHmac(keys, kind, id, token));
}

async function sealEnvelope(
  keys: SyncKeys,
  additionalData: Uint8Array<ArrayBuffer>,
  plaintext: Uint8Array,
  nonce: Uint8Array
): Promise<Uint8Array> {
  if (nonce.length !== NONCE_BYTES) throw new SealedDataError('unreadable', 'A nonce is 12 bytes');
  const encrypted = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: nonce as BufferSource, additionalData },
    keys.seal,
    plaintext as BufferSource
  );

  const envelope = new Uint8Array(1 + NONCE_BYTES + encrypted.byteLength);
  envelope[0] = ENVELOPE_VERSION;
  envelope.set(nonce, 1);
  envelope.set(new Uint8Array(encrypted), 1 + NONCE_BYTES);
  return envelope;
}

async function openEnvelope(
  keys: SyncKeys,
  additionalData: Uint8Array<ArrayBuffer>,
  sealed: Uint8Array
): Promise<ArrayBuffer> {
  if (sealed.length < 1 + NONCE_BYTES + TAG_BYTES || sealed[0] !== ENVELOPE_VERSION) {
    throw new SealedDataError('unreadable', 'Not a sealed envelope');
  }
  return crypto.subtle.decrypt(
    { name: 'AES-GCM', iv: sealed.subarray(1, 1 + NONCE_BYTES) as BufferSource, additionalData },
    keys.seal,
    sealed.subarray(1 + NONCE_BYTES) as BufferSource
  );
}

const itemData = ({ kind, id, rev }: ItemName) => joined(FORMAT, kind, id, rev);
const blobData = (id: string) => joined(FORMAT, 'blob', id);

/** Pass a nonce only in tests: using one twice under a key gives the text away */
export function sealItem(keys: SyncKeys, name: ItemName, body: string, nonce?: Uint8Array): Promise<Uint8Array> {
  return guarded('unreadable', 'Could not seal the item', () => {
    checkWellFormed(body, 'unreadable');
    return sealEnvelope(keys, itemData(name), encoder.encode(body), nonce ?? randomBytes(NONCE_BYTES));
  });
}

export function openItem(keys: SyncKeys, name: ItemName, sealed: Uint8Array): Promise<string> {
  return guarded('unreadable', 'Could not open the item', async () => {
    const body = await openEnvelope(keys, itemData(name), sealed);
    // Exactly the text that was sealed: no replacement characters, and a byte order mark stays
    return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(body);
  });
}

/** Pass a nonce only in tests: using one twice under a key gives the file away */
export function sealBlob(keys: SyncKeys, id: string, bytes: Uint8Array, nonce?: Uint8Array): Promise<Uint8Array> {
  return guarded('unreadable', 'Could not seal the file', () =>
    sealEnvelope(keys, blobData(id), bytes, nonce ?? randomBytes(NONCE_BYTES))
  );
}

export function openBlob(keys: SyncKeys, id: string, sealed: Uint8Array): Promise<Uint8Array> {
  return guarded('unreadable', 'Could not open the file', async () =>
    new Uint8Array(await openEnvelope(keys, blobData(id), sealed))
  );
}

function wrapData(userId: string, generation: number): Uint8Array<ArrayBuffer> {
  if (!Number.isSafeInteger(generation) || generation < 0) {
    throw new SealedDataError('invalidName', 'Not a key generation');
  }
  return joined(`${FORMAT}/key`, userId, String(generation));
}

/** The password is used exactly as typed: normalising it would lock out the other clients */
async function wrappingKey(
  password: string,
  salt: Uint8Array,
  iterations: number,
  usage: 'encrypt' | 'decrypt'
): Promise<CryptoKey> {
  const material = await crypto.subtle.importKey('raw', encoder.encode(password), 'PBKDF2', false, ['deriveKey']);
  return crypto.subtle.deriveKey(
    { name: 'PBKDF2', hash: 'SHA-256', salt: salt as BufferSource, iterations },
    material,
    { name: 'AES-GCM', length: 256 },
    false,
    [usage]
  );
}

export function wrapSyncKey(syncKey: Uint8Array, password: string, userId: string, generation: number): Promise<string> {
  return guarded('unsupportedKey', 'Could not wrap the sync key', async () => {
    checkSyncKey(syncKey);
    const additionalData = wrapData(userId, generation);
    const salt = randomBytes(SALT_BYTES);
    const iv = randomBytes(NONCE_BYTES);
    const key = await wrappingKey(password, salt, WRAP_ITERATIONS, 'encrypt');
    const ciphertext = await crypto.subtle.encrypt(
      { name: 'AES-GCM', iv, additionalData },
      key,
      syncKey as BufferSource
    );

    return wrappedText(WRAP_ITERATIONS, salt, iv, new Uint8Array(ciphertext));
  });
}

/** The one accepted text of a wrapped key: JSON.stringify keeps this order and adds no whitespace */
function wrappedText(iterations: number, salt: Uint8Array, iv: Uint8Array, ciphertext: Uint8Array): string {
  return JSON.stringify({
    v: 2,
    kdf: 'pbkdf2-sha256',
    iterations,
    salt: arrayBufferToBase64(salt),
    iv: arrayBufferToBase64(iv),
    ciphertext: arrayBufferToBase64(ciphertext),
  });
}

export function unwrapSyncKey(blob: string, password: string, userId: string, generation: number): Promise<Uint8Array> {
  return guarded('unsupportedKey', 'Could not unwrap the sync key', async () => {
    const wrapped: unknown = JSON.parse(blob);
    const { iterations, salt, iv, ciphertext } = wrapped as Record<string, unknown>;
    // The server chose all of this. Check it before deriving, or a huge count would freeze the client
    if (
      typeof iterations !== 'number' ||
      !Number.isInteger(iterations) ||
      iterations < MIN_ITERATIONS ||
      iterations > MAX_ITERATIONS ||
      typeof salt !== 'string' ||
      typeof iv !== 'string' ||
      typeof ciphertext !== 'string'
    ) {
      throw new SealedDataError('unsupportedKey', 'Not a wrapped sync key');
    }

    const additionalData = wrapData(userId, generation);
    const saltBytes = base64ToUint8Array(salt);
    const ivBytes = base64ToUint8Array(iv);
    const sealedKey = base64ToUint8Array(ciphertext);
    // Readers differ on duplicate fields, number spellings and malformed text, so only the one text
    // is taken. This checks `v` and `kdf` too, but not that the count is whole: a fraction is written back as read.
    // AES-GCM would take another length of nonce, which the other clients would not
    if (blob !== wrappedText(iterations, saltBytes, ivBytes, sealedKey) || ivBytes.length !== NONCE_BYTES) {
      throw new SealedDataError('unsupportedKey', 'Not a wrapped sync key');
    }

    const key = await wrappingKey(password, saltBytes, iterations, 'decrypt');
    const refusal = 'Wrong password, or the wrapped sync key is damaged or belongs elsewhere';
    const opened = await guarded('wrongPassword', refusal, () =>
      crypto.subtle.decrypt(
        { name: 'AES-GCM', iv: ivBytes as BufferSource, additionalData },
        key,
        sealedKey as BufferSource
      )
    );
    const syncKey = new Uint8Array(opened);
    checkSyncKey(syncKey);
    return syncKey;
  });
}
