/** A vault that has joined an account of the fake server, and another device of it that sends whatever a test wants */
import { vi } from 'vitest';
import { createBatchedBackup, restoreFromBackup } from '../lib/services/backupService';
import { cryptoService } from '../lib/services/crypto';
import { clearAllStores, closeDB, initDB } from '../lib/services/db';
import { encryptionRepository } from '../lib/services/encryptionRepository';
import { keyManager, requireMasterKey } from '../lib/services/keyManager';
import { noteService } from '../lib/services/noteService';
import type { Body,NoteBody, SearchBody, VersionBody } from '../lib/services/sealedBody';
import { openSealed, sealBody, sealDeletion } from '../lib/services/sealedItems';
import { startRun, type SealedOutcome } from '../lib/services/sealedRun';
import { syncSealed } from '../lib/services/sealedSync';
import { deriveSyncKeys, type SyncKeys } from '../lib/services/sealedFormat';
import { syncRepository } from '../lib/services/syncRepository';
import type { DeletionRecord, SealedItem } from '../lib/types';
import { arrayBufferToBase64, base64ToArrayBuffer } from '../lib/utils/base64';
import { cleanupTestDB } from './db-utils';
import { FakeSealedServer } from './fakeSealedServer';
import type { TestAccount, WireItem } from './sealedAcceptance';

export const SYNC_KEY = Uint8Array.from({ length: 32 }, (_, index) => index * 7 + 1);
export const NOW = '2026-12-01T10:00:00.000Z';
export const EARLIER = '2026-11-01T10:00:00.000Z';
export const DAY = 24 * 60 * 60 * 1000;
export const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
/** A token of a readable name, as long as real ones are */
export const token = (name: string) => name.replaceAll(' ', '-').padEnd(22, '_');

export const encrypt = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, requireMasterKey()));

export interface JoinedVault {
  server: FakeSealedServer;
  account: TestAccount;
  keys: SyncKeys;
}

/** Only the date is faked, as the client's time limits have to go on */
export async function joinedVault(): Promise<JoinedVault> {
  vi.useFakeTimers({ toFake: ['Date'], now: new Date(NOW) });
  const key = await crypto.subtle.importKey('raw', new Uint8Array(32).fill(7), 'AES-GCM', true, ['encrypt', 'decrypt']);
  keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32).fill(7), derivedAt: Date.now() });
  await initDB();
  const server = new FakeSealedServer();
  const account = server.account();
  await joinAccount(account);
  vi.stubGlobal('fetch', server.fetch);
  return { server, account, keys: await deriveSyncKeys(SYNC_KEY) };
}

export async function joinAccount(account: TestAccount): Promise<void> {
  await syncRepository.updateMetadata({
    syncEnabled: true, syncEndpoint: account.endpoint, userId: ID(900), clientId: ID(901), apiKey: await encrypt(account.apiKey),
  });
  await syncRepository.join(SYNC_KEY, account.generation, account.keyId);
}

/** Put a backup of the vault in the place of the vault, and join this account with it */
export async function restoredInto(account: TestAccount): Promise<void> {
  await encryptionRepository.setMetadata({ createdAt: EARLIER, algorithm: 'AES-256-GCM', envelopeVersion: 1, deviceSalt: btoa('salt'), localWrappedMaster: btoa('7') });
  const backup = await createBatchedBackup();
  const { keyBytes } = keyManager.getMasterKey()!;
  await clearAllStores();
  await restoreFromBackup(backup, keyBytes);
  await joinAccount(account);
}

export async function closeVault(): Promise<void> {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  keyManager.clearMasterKey();
  closeDB();
  await cleanupTestDB();
}

/** A sync that has to get to its end */
export async function synced({ account }: JoinedVault): Promise<SealedOutcome> {
  const outcome = await syncSealed(account);
  if (outcome.stopped) throw outcome.error ?? new Error(`stopped: ${outcome.stopped}`);
  return outcome;
}

export const runOf = ({ account }: JoinedVault) => startRun(account);

/** The body of what the server has, or none */
export async function serverBody<Kind extends Body['type'] = 'note'>(
  { server, account, keys }: JoinedVault, kind: 'note' | 'version' | 'search', id: string
): Promise<Extract<Body, { type: Kind }> | undefined> {
  const item = server.held(account, kind, id);
  if (!item) return undefined;
  const opened = await openSealed({ ...item, kind, data: new Uint8Array(base64ToArrayBuffer(item.data)) }, keys);
  if (!opened.ok) throw new Error(`doesn't open: ${opened.refusal.reason}`);
  return opened.body as Extract<Body, { type: Kind }>;
}

/** What the versions of a note say that the server has */
export async function textsOnServer(vault: JoinedVault, noteId: string): Promise<string[]> {
  const versions = [...vault.server.vaultOf(vault.account).items.values()].filter(({ item }) => item.kind === 'version' && item.noteId === noteId);
  return Promise.all(versions.map(async ({ item }) => (await serverBody<'version'>(vault, 'version', item.id))!.content));
}

/** Save a note twice, with a version between that has the older text */
export async function saveTwice(id: string): Promise<void> {
  await noteService.updateNote(id, { content: 'older' });
  await noteService.keepClosingVersion(id);
  await noteService.updateNote(id, { content: 'newer' });
}

/** The pushes that arrived,each as the names of its items */
export const pushes = ({ server }: Pick<JoinedVault, 'server'>): string[][] => server.requests
  .filter(({ path }) => path === '/api/v2/sync/push')
  .map(({ body }) => (body as { items: WireItem[] }).items.map(({ kind, id, gone }) => `${gone ? '-' : ''}${kind} ${id}`));

/** An item as another device sends it */
export const wire = ({ data, ...item }: SealedItem): WireItem => ({ ...item, data: arrayBufferToBase64(data) });

export async function sealed(keys: SyncKeys, body: Exclude<Body, { type: 'deletion' }>): Promise<WireItem> {
  return wire(await sealBody(body, keys));
}

export async function sealedDeletion(keys: SyncKeys, id: string, chain: string[], kind: 'note' | 'search' = 'note'): Promise<WireItem> {
  const deletion: DeletionRecord = { id, kind, deletedAt: NOW, synced: false, token: chain[0], chain };
  return wire(await sealDeletion(deletion, keys));
}

export const noteBody = (over: Partial<NoteBody> = {}): NoteBody => {
  const hashChain = over.hashChain ?? [token('theirs')];
  return {
    type: 'note', id: ID(1), createdAt: EARLIER, modifiedAt: EARLIER, content: 'theirs', tags: ['Work'], attachments: [], pinned: false,
    archived: false, archivedAt: undefined, locked: false, lockedAt: undefined, deleted: false, deletedAt: undefined, version: 1, wordWrap: undefined,
    syntaxLanguage: undefined, color: undefined, extra: {}, ...over, contentHash: hashChain[0], parentHash: hashChain[1], hashChain,
  };
};

export const versionBody = (over: Partial<VersionBody> = {}): VersionBody => ({
  type: 'version', versionKey: ID(30), noteId: ID(1), version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: 'as it was', tags: [],
  attachments: [], wordWrap: undefined, syntaxLanguage: undefined, color: undefined, reason: 'sync', contentHash: token('was'),
  parentHash: undefined, extra: {}, ...over,
});

export const searchBody = (over: Partial<SearchBody> = {}): SearchBody => {
  const hashChain = over.hashChain ?? [token('their search')];
  return {
    type: 'search', id: ID(20), name: 'theirs', query: '#work', order: 1, createdAt: EARLIER, modifiedAt: EARLIER, deleted: false,
    deletedAt: undefined, version: 1, extra: {}, ...over, contentHash: hashChain[0], hashChain,
  };
};
