/** A vault that has synced with version 1 of the protocol, and its account, which another device has sealed since */
import { vi } from 'vitest';
import { CRYPTO_PBKDF2_ITERATIONS } from '../lib/constants';
import { cryptoService } from '../lib/services/crypto';
import { closeDB, getDB, initDB, STORES, writeTogether } from '../lib/services/db';
import { encryptionRepository } from '../lib/services/encryptionRepository';
import { keyManager } from '../lib/services/keyManager';
import { deriveSyncKeys, wrapSyncKey } from '../lib/services/sealedFormat';
import { syncRepository } from '../lib/services/syncRepository';
import type { DeletionRecord, EncryptionMetadata, Note, NoteSyncMetadata, NoteVersion, SavedSearch } from '../lib/types';
import { arrayBufferToBase64 } from '../lib/utils/base64';
import { FakeSealedServer } from './fakeSealedServer';
import { LOCAL_KEY, PASSWORD, SYNC_KEY } from './secrets';
import { EARLIER, encrypt, ID, NOW, type JoinedVault } from './sealedVault';

export const USER = ID(900);

/** What each password opens, made once as it takes as long as an unlock */
const envelopes = new Map<string, EncryptionMetadata>();
export async function envelopeFor(password: string, key: Uint8Array = LOCAL_KEY): Promise<EncryptionMetadata> {
  const name = `${password} ${key[0]}`;
  if (!envelopes.has(name)) {
    const salt = cryptoService.generateSalt();
    const deviceKey = await cryptoService.deriveKey({ password, salt, iterations: CRYPTO_PBKDF2_ITERATIONS, extractable: false });
    envelopes.set(name, {
      createdAt: EARLIER, algorithm: 'AES-256-GCM', envelopeVersion: 1, deviceSalt: arrayBufferToBase64(salt),
      localWrappedMaster: JSON.stringify(await cryptoService.wrapMasterKey(deviceKey, key)),
    });
  }
  return envelopes.get(name)!;
}

/** Have a password open the vault, as the first setup or a change of it does */
export async function setPassword(password: string): Promise<void> {
  await encryptionRepository.setMetadata(await envelopeFor(password));
}

/** An account's key as its server has it. Made once too */
const wrapped = new Map<string, string>();
export async function wrappedFor(password: string, syncKey: Uint8Array = SYNC_KEY, generation = 1): Promise<string> {
  const name = `${password} ${syncKey[0]} ${generation}`;
  if (!wrapped.has(name)) wrapped.set(name, await wrapSyncKey(syncKey, password, USER, generation));
  return wrapped.get(name)!;
}

/** Opened, and not joined. Only the date is faked, as the client's time limits have to go on */
export async function oldVault(): Promise<JoinedVault> {
  vi.useFakeTimers({ toFake: ['Date'], now: new Date(NOW) });
  const key = await crypto.subtle.importKey('raw', LOCAL_KEY, 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: LOCAL_KEY.slice(), derivedAt: Date.now() });
  await initDB();
  await setPassword(PASSWORD);
  const server = new FakeSealedServer();
  const account = server.account();
  server.vaultOf(account).wrappedKey = await wrappedFor(PASSWORD);
  await connect(account.apiKey, account.endpoint);
  vi.stubGlobal('fetch', server.fetch);
  return { server, account, keys: await deriveSyncKeys(SYNC_KEY) };
}

export async function connect(apiKey: string, endpoint: string): Promise<void> {
  await syncRepository.updateMetadata({
    syncEnabled: true, syncEndpoint: endpoint, userId: USER, clientId: ID(901), apiKey: await encrypt(apiKey), lastSyncAt: EARLIER, serverKeyVerified: true,
  });
}

/** A hash as version 1 made them, of a readable name */
export const hash = (name: string) => `${btoa(name.padEnd(32, '.')).slice(0, 43)}=`;

/** A note as version 1 leaves it, in step with its server unless it says otherwise */
export async function oldNote(n: number, over: Partial<Note> & { text?: string } = {}): Promise<Note> {
  const { text = `text ${n}`, ...rest } = over;
  const contentHash = 'contentHash' in over ? over.contentHash : hash(`note ${n}`);
  return {
    id: ID(n), createdAt: EARLIER, modifiedAt: EARLIER, content: await encrypt(text), tags: [], attachments: [], pinned: false, archived: false,
    locked: false, deleted: false, version: 1, contentHash, parentHash: null, hashChain: contentHash ? [contentHash] : undefined,
    needsSync: false, syncedAt: EARLIER, showPreview: false, ...rest,
  } as Note;
}

export interface OldRows {
  notes?: Note[];
  states?: NoteSyncMetadata[];
  versions?: NoteVersion[];
  searches?: SavedSearch[];
  deletions?: DeletionRecord[];
}

/** Put rows there as an earlier release left them, without this one's ways of changing a note */
export const putRows = ({ notes = [], states = [], versions = [], searches = [], deletions = [] }: OldRows): Promise<void> =>
  writeTogether([STORES.NOTES, STORES.SYNC_METADATA, STORES.NOTE_VERSIONS, STORES.SAVED_SEARCHES, STORES.DELETIONS], async tx => {
    for (const note of notes) await tx.objectStore(STORES.NOTES).put(note);
    for (const state of states) await tx.objectStore(STORES.SYNC_METADATA).put(state, `note:${state.noteId}`);
    for (const version of versions) await tx.objectStore(STORES.NOTE_VERSIONS).put(version);
    for (const search of searches) await tx.objectStore(STORES.SAVED_SEARCHES).put(search);
    for (const deletion of deletions) await tx.objectStore(STORES.DELETIONS).put(deletion);
  });

/** Every record of the vault, as it is stored, but for what it remembers of accounts */
export async function rowsOf(): Promise<Record<string, unknown>> {
  const db = getDB();
  const rows: Record<string, unknown> = {};
  for (const name of db.objectStoreNames) {
    if (name === STORES.SEEN_ACCOUNTS) continue;
    const [keys, values] = [await db.getAllKeys(name), await db.getAll(name)];
    rows[name] = keys.map((key, index) => [key, values[index]]);
  }
  return rows;
}

/** The app is closed and opened again, and unlocked */
export async function reopen(): Promise<void> {
  closeDB();
  await initDB();
}
