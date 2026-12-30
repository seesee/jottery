/** A vault that has joined an account of the fake server, and another device of it that sends whatever a test wants */
import { vi } from 'vitest';
import { cryptoService } from '../lib/services/crypto';
import { initDB } from '../lib/services/db';
import { keyManager, requireMasterKey } from '../lib/services/keyManager';
import type { Body, NoteBody, SearchBody, VersionBody } from '../lib/services/sealedBody';
import { sealBody, sealDeletion } from '../lib/services/sealedItems';
import { deriveSyncKeys, type SyncKeys } from '../lib/services/sealedFormat';
import { syncRepository } from '../lib/services/syncRepository';
import type { DeletionRecord, SealedItem } from '../lib/types';
import { arrayBufferToBase64 } from '../lib/utils/base64';
import { FakeSealedServer } from './fakeSealedServer';
import type { TestAccount, WireItem } from './sealedAcceptance';

export const SYNC_KEY = Uint8Array.from({ length: 32 }, (_, index) => index * 7 + 1);
export const NOW = '2026-12-01T10:00:00.000Z';
export const EARLIER = '2026-11-01T10:00:00.000Z';
export const DAY = 24 * 60 * 60 * 1000;
export const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
/** A token of a readable name, as long as real ones are */
export const token = (name: string) => name.padEnd(22, '_');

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
  await syncRepository.updateMetadata({
    syncEnabled: true, syncEndpoint: account.endpoint, userId: ID(900), clientId: ID(901), apiKey: await encrypt(account.apiKey),
  });
  await syncRepository.join(SYNC_KEY, account.generation, account.keyId);
  vi.stubGlobal('fetch', server.fetch);
  return { server, account, keys: await deriveSyncKeys(SYNC_KEY) };
}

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
    syntaxLanguage: undefined, color: undefined, contentHash: hashChain[0], parentHash: hashChain[1], hashChain, extra: {}, ...over,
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
    deletedAt: undefined, version: 1, contentHash: hashChain[0], hashChain, extra: {}, ...over,
  };
};
