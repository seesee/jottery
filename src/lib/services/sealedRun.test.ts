/** What every step of a sealed sync goes by: why it stops, how it stores, and how the rules see what is stored */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { cleanupTestDB, createTestNote } from '../../test/db-utils';
import { EARLIER, ID, joinedVault, NOW, SYNC_KEY, token, type JoinedVault } from '../../test/sealedVault';
import { getSent, putSealed } from '../../test/sealedRecords';
import { ApplicationLockedError } from '../errors';
import type { ConflictData, NoteSyncMetadata, SavedSearch } from '../types';
import { closeDB, getDB, STORES } from './db';
import { keyManager } from './keyManager';
import { getVault, SealedSyncError, type SealedSyncReason } from './sealedClient';
import { legacyToken } from './sealedFormat';
import { putRecords, startRun, stopFor, storeIn, SyncStopped, type SealedRun } from './sealedRun';
import { asRemote, change, markVersionsUnsent, noteAsLocal, noteIn, putNote, removeNote, searchAsLocal, searchIn } from './sealedState';
import { checkVault } from './sealedVault';
import { sentKey, syncRepository } from './syncRepository';
import { joinAtOnce } from '../../test/joinAtOnce';

let vault: JoinedVault;
let run: SealedRun;

beforeEach(async () => {
  vault = await joinedVault();
  run = await startRun(vault.account);
});
afterEach(async () => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  keyManager.clearMasterKey();
  closeDB();
  await cleanupTestDB();
});

const reasonOf = async (promise: Promise<unknown>) => {
  const error = await promise.then(() => undefined, (thrown: unknown) => thrown);
  expect(error).toBeInstanceOf(SyncStopped);
  return (error as SyncStopped).reason;
};

describe('the vault of the server', () => {
  it('is gone on with if it is the one that was joined', async () => {
    await expect(checkVault(run)).resolves.toBeUndefined();
  });

  it.each<[string, Partial<{ state: 'ready' | 'empty' | 'legacy'; generation: number; keyId: string }>, string]>([
    ['another key', { keyId: 'AAAAAAAAAAAAAAAAAAAAAA' }, 'needsKey'],
    ['a later copy', { generation: 5 }, 'needsKey'],
    ['an earlier copy', { generation: 2 }, 'lowerGeneration'],
    ['an earlier copy with another key', { generation: 2, keyId: 'AAAAAAAAAAAAAAAAAAAAAA' }, 'lowerGeneration'],
    ['only notes from before', { state: 'legacy', generation: 3 }, 'needsUpgrade'],
    ['only notes from before, of an earlier copy', { state: 'legacy', generation: 0 }, 'lowerGeneration'],
    ['nothing', { state: 'empty', generation: 3 }, 'serverEmpty'],
    ['nothing, of an earlier copy', { state: 'empty', generation: 0 }, 'lowerGeneration'],
  ])('with %s stops the sync', async (_what, has, reason) => {
    await joinAtOnce(SYNC_KEY, 3, vault.account.keyId);
    run = await startRun(vault.account);
    Object.assign(vault.server.vaultOf(vault.account), { generation: 3 }, has);
    expect(await reasonOf(checkVault(run))).toBe(reason);
  });

  it('is gone on with while another device moves the account', async () => {
    const reply = await getVault(vault.account);
    vault.server.before = async () => new Response(JSON.stringify({ ...reply, move: { device: 'other', startedAt: 'a', lastActivity: 'b', mine: false } }));
    await expect(checkVault(run)).resolves.toBeUndefined();
  });
});

it.each<[SealedSyncReason, string]>([
  ['old_server', 'oldServer'], ['revoked', 'revoked'], ['disabled', 'disabled'], ['sealed_sync_off', 'switchedOff'],
  ['storage_quota_exceeded', 'overQuota'], ['busy', 'busy'], ['offline', 'offline'], ['timed_out', 'timedOut'], ['server_error', 'serverError'],
  ['unreadable_reply', 'unreadableReply'], ['reply_too_large', 'replyTooLarge'], ['locked', 'locked'], ['update_required', 'updateRequired'],
  ['move_in_progress', 'moving'], ['bad_request', 'unreadableReply'],
])('a request that ends with %s stops the sync as %s', (reason, stop) => {
  expect(stopFor(new SealedSyncError(reason, { retryAfterSeconds: 7 }))).toMatchObject({ reason: stop, retryAfterSeconds: 7 });
});

it('a fault of this client is no reason of its own, unless the app was locked meanwhile', () => {
  expect(stopFor(new TypeError('x'))).toBeUndefined();
  expect(stopFor(new ApplicationLockedError())).toMatchObject({ reason: 'locked' });
  keyManager.clearMasterKey();
  expect(stopFor(new TypeError('x'))).toMatchObject({ reason: 'locked' });
});

describe('storing', () => {
  const store = () => storeIn(run, tx => putNote(tx, createTestNote({ id: ID(1) })));
  const count = () => getDB().count(STORES.NOTES);

  it.each<[string, () => Promise<unknown>]>([
    ['left the account', () => syncRepository.leave()],
    ['joined it again', () => joinAtOnce(SYNC_KEY, 1, vault.account.keyId)],
    ['connected to another', () => syncRepository.updateMetadata({ userId: ID(999) })],
    ['forgot all about its sync', () => syncRepository.clearAll()],
    ['switched sync off', () => syncRepository.updateMetadata({ syncEnabled: false })],
  ])('stops once this device has %s', async (_what, happens) => {
    await store();
    await happens();
    const before = await count();
    expect(await reasonOf(storeIn(run, tx => putNote(tx, createTestNote({ id: ID(2) }))))).toBe('left');
    expect(await count()).toBe(before);
  });

  it('happens whole or not at all', async () => {
    await expect(storeIn(run, async tx => {
      await putNote(tx, createTestNote({ id: ID(1) }));
      await putRecords(tx, { 'sent:file:x': { sent: true } });
      throw new Error('half way');
    })).rejects.toThrow('half way');
    expect([await count(), (await getSent('file')).size]).toEqual([0, 0]);
  });

  it('can\'t start for a device that hasn\'t joined', async () => {
    await syncRepository.leave();
    expect(await reasonOf(startRun(vault.account))).toBe('left');
  });
});

describe('a change made from what was read', () => {
  it('is decided again if that has moved meanwhile, and not stored from the first reading', async () => {
    await getDB().put(STORES.NOTES, createTestNote({ id: ID(1), content: 'read' }));
    const seen: (string | undefined)[] = [];
    const after = vi.fn();
    await change(run, noteIn(ID(1)), async ({ note }) => {
      seen.push(note?.content);
      if (seen.length === 1) await getDB().put(STORES.NOTES, { ...note!, content: 'typed' });
      return { write: tx => putNote(tx, { ...note!, color: 'red' }), after };
    });
    expect(seen).toEqual(['read', 'typed']);
    expect(await getDB().get(STORES.NOTES, ID(1))).toMatchObject({ content: 'typed', color: 'red' });
    expect(after).toHaveBeenCalledOnce();
  });

  it('goes by the conflict and the deletion too', async () => {
    await getDB().put(STORES.NOTES, createTestNote({ id: ID(1) }));
    let times = 0;
    await change(run, noteIn(ID(1)), async () => {
      if (++times === 1) await syncRepository.updateNoteSyncMetadata(ID(1), { lastSyncStatus: 'conflict' });
      return { write: tx => removeNote(tx, ID(1)) };
    });
    expect(times).toBe(2);
    expect(await syncRepository.getNoteSyncMetadata(ID(1))).toBeNull();
  });
});

describe('what is stored, as the rules see it', () => {
  const hashed = { contentHash: token('own'), parentHash: token('parent'), hashChain: [token('own'), token('parent')], syncedAt: EARLIER };
  const see = async () => noteAsLocal(run.keys, await storeIn(run, noteIn(ID(1))));
  const put = (over: object = {}) => getDB().put(STORES.NOTES, createTestNote({ id: ID(1), modifiedAt: EARLIER, ...hashed, needsSync: false, ...over }));

  it('is a clean note, one with an unsent change, and one that was only binned', async () => {
    await put();
    expect(await see()).toEqual({
      state: 'live', token: token('own'), chain: hashed.hashChain, unsent: false, onlyBinned: false, deletedElsewhere: false,
    });
    await put({ needsSync: true, serverHash: token('accepted') });
    expect(await see()).toMatchObject({ unsent: true, chain: [token('own'), token('accepted'), token('parent')] });
    await put({ needsSync: true, onlyBinned: true, deleted: true, deletionHeld: true });
    expect(await see()).toMatchObject({ unsent: true, onlyBinned: true, deletedElsewhere: true });
  });

  it('is an unsent change if the note waits in a conflict, never one that was only binned', async () => {
    await put({ onlyBinned: true });
    await syncRepository.updateNoteSyncMetadata(ID(1), { lastSyncStatus: 'conflict', conflictData: {} as ConflictData } as Partial<NoteSyncMetadata>);
    expect(await see()).toMatchObject({ unsent: true, onlyBinned: false });
  });

  it('has the token that every device makes, if it is from before there were any', async () => {
    await put({ contentHash: undefined, parentHash: undefined, hashChain: undefined });
    const legacy = await legacyToken(run.keys, 'note', ID(1), EARLIER);
    expect(await see()).toMatchObject({ token: legacy, chain: [legacy] });
  });

  it('is a deletion of that kind only, and only if the item isn\'t here', async () => {
    const deletion = { id: ID(1), deletedAt: NOW, synced: false, kind: 'search' as const, token: token('gone'), chain: [token('gone'), token('own')] };
    await getDB().put(STORES.DELETIONS, deletion);
    expect(await see()).toEqual({ state: 'none' });
    const search = async () => searchAsLocal(run.keys, await storeIn(run, searchIn(ID(1))));
    expect(await search()).toEqual({ state: 'deleted', token: token('gone'), chain: deletion.chain });
    await getDB().put(STORES.SAVED_SEARCHES, {
      id: ID(1), name: '', query: '', order: 1, createdAt: NOW, modifiedAt: NOW, deleted: false, version: 1, needsSync: true, contentHash: token('search'),
    } as SavedSearch);
    expect(await search()).toMatchObject({ state: 'live', token: token('search'), unsent: true });
    // One from before there were kinds is of a note
    await getDB().put(STORES.DELETIONS, { id: ID(1), deletedAt: NOW, synced: true });
    expect(await see()).toMatchObject({ state: 'deleted', token: await legacyToken(run.keys, 'note', ID(1), NOW) });
  });

  it('and a body is live or gone by its type', () => {
    const chain = [token('b'), token('a')];
    expect(asRemote({ type: 'deletion', deletedAt: NOW, contentHash: chain[0], hashChain: chain, extra: {} } as never)).toEqual({ state: 'gone', token: chain[0], chain });
  });
});

it('the versions of one note are unsent again, and of no other', async () => {
  const version = (versionKey: string, noteId: string) => ({ versionKey, noteId, version: 1, createdAt: NOW, content: '', tags: [], attachments: [], reason: 'sync' as const });
  await getDB().put(STORES.NOTE_VERSIONS, version('a', ID(1)));
  await getDB().put(STORES.NOTE_VERSIONS, version('b', ID(2)));
  await putSealed({ [sentKey('version', 'a')]: { sent: true }, [sentKey('version', 'b')]: { sent: true } });
  await storeIn(run, tx => markVersionsUnsent(tx, ID(1)));
  expect(await getSent('version')).toEqual(new Set(['b']));
});
