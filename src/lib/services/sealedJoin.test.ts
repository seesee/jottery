/**
 * Getting into a sealed account: with the password, with a key that this device made, and not at
 * all. What becomes of the vault's items is in sealedOldItems.test.ts.
 */
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import { oldNote, oldVault, putRows, reopen, rowsOf, setPassword, USER, wrappedFor } from '../../test/oldVault';
import { KEY_ID, LOCAL_KEY, OTHER_KEY_ID, OTHER_PASSWORD, OTHER_SYNC_KEY, PASSWORD, SYNC_KEY, THIRD_PASSWORD } from '../../test/secrets';
import { closeVault, encrypt, ID, type JoinedVault } from '../../test/sealedVault';
import { settings } from '../stores/appStore';
import type { SealedDevice } from '../types';
import { arrayBufferToBase64 } from '../utils/base64';
import { getDB, STORES, writeTogether } from './db';
import { changePassword } from './initService';
import { keyManager } from './keyManager';
import { unwrapSyncKey } from './sealedFormat';
import { join, joinWith, joinWithOwnKey, type JoinResult, type JoinStop } from './sealedJoin';
import { syncSealed } from './sealedSync';
import { checkServerPassword, putFirstKey } from './sealedVault';
import { alone, besideOthers } from './syncLock';
import { startMoveIn, storedKeyOf, syncRepository } from './syncRepository';
import { syncService } from './syncService';

// Each password takes as long as an unlock, and longer on a busy machine
vi.setConfig({ testTimeout: 60_000 });

let vault: JoinedVault;
const theirs = () => vault.server.vaultOf(vault.account);
const isKeyPut = ({ method, path }: FakeRequest) => method === 'PUT' && path === '/api/v2/vault/key';
const keyPuts = () => vault.server.requests.filter(isKeyPut);
const paths = () => vault.server.requests.map(({ method, path }) => `${method} ${path}`);
const device = async () => await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice | undefined;
const lost = () => { throw new TypeError('lost'); };
const opensWith = async (password: string) => unwrapSyncKey(theirs().wrappedKey, password, USER, theirs().generation);

beforeEach(async () => {
  vault = await oldVault();
  settings.set({ ...get(settings), syncEnabled: true });
  await putRows({ notes: [await oldNote(1)] });
});
afterEach(async () => {
  vi.restoreAllMocks();
  await closeVault();
});

type Said = Pick<JoinResult, 'state'> & { reason?: JoinStop; retryAfterSeconds?: number; hasOwnKey?: true };

/** That it says so, and that nothing here is another than before */
async function changesNothing(act: () => Promise<JoinResult>, result: Said): Promise<void> {
  const before = await rowsOf();
  expect(await act()).toEqual({ ...result, isIn: false });
  expect(await rowsOf()).toEqual(before);
  expect(vault.server.requests.filter(({ method }) => method !== 'GET')).toEqual([]);
}

describe('with the account\'s password', () => {
  it('this device is in the account, and no key was sent', async () => {
    const result = await join(PASSWORD);
    expect(result).toMatchObject({ state: 'joined', sync: { hasPulled: true } });
    expect(result).not.toHaveProperty('passwordDiffers');
    expect(await syncRepository.getSyncKey()).toEqual(SYNC_KEY);
    expect(await device()).toMatchObject({ generation: 1, keyId: KEY_ID, keyUpdatedAt: 'then' });
    expect((await device())!.joinStage).toBeUndefined();
    expect(await syncRepository.getSeenAccount(USER)).toEqual({ generation: 1, hasJoined: true });
    expect(keyPuts()).toEqual([]);
  });

  it('it has to be given', () => changesNothing(() => join(), { state: 'needsPassword' }));
  it('a wrong one changes nothing', () => changesNothing(() => join(OTHER_PASSWORD), { state: 'wrongPassword' }));

  it('which needn\'t be this vault\'s: that stays, and the two are known to differ', async () => {
    await setPassword(OTHER_PASSWORD);
    const envelope = await getDB().get(STORES.ENCRYPTION, 'metadata');
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined', passwordDiffers: true, sync: { passwordChangedElsewhere: true } });
    expect(await getDB().get(STORES.ENCRYPTION, 'metadata')).toEqual(envelope);
    expect(keyPuts()).toEqual([]);
    expect(await opensWith(PASSWORD)).toEqual(SYNC_KEY);
    // This vault's doesn't open the server's key, and this device never wrote that
    expect(await checkServerPassword(OTHER_PASSWORD)).toBe('changedElsewhere');
    expect(keyPuts()).toEqual([]);
  });

  it('this vault\'s own is known to differ too if another tab changes it meanwhile', async () => {
    const derive = crypto.subtle.decrypt.bind(crypto.subtle);
    let isChanged = false;
    vi.spyOn(crypto.subtle, 'decrypt').mockImplementation(async (...args) => {
      const opened = await derive(...args);
      // As the password has just opened it
      if (!isChanged && new Uint8Array(opened).every((byte, index) => byte === LOCAL_KEY[index])) {
        isChanged = true;
        await setPassword(THIRD_PASSWORD);
      }
      return opened;
    });
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined', passwordDiffers: true });
    expect(isChanged).toBe(true);
  });
});

describe('a key that no password opens', () => {
  const key = async () => JSON.parse(await wrappedFor(PASSWORD)) as Record<string, unknown>;
  it.each<[string, () => Promise<string>]>([
    ['no key at all', async () => 'opaque'],
    ['a count that would keep this device busy for hours', async () => JSON.stringify({ ...await key(), iterations: 2_000_000_000 })],
    ['a count that is no protection', async () => JSON.stringify({ ...await key(), iterations: 1000 })],
    ['another way of wrapping', async () => JSON.stringify({ ...await key(), v: 3 })],
  ])('%s', async (_, wrappedKey) => {
    theirs().wrappedKey = await wrappedKey();
    const derive = vi.spyOn(crypto.subtle, 'deriveKey');
    const deriveBits = vi.spyOn(crypto.subtle, 'deriveBits');
    await changesNothing(() => join(PASSWORD), { state: 'stopped', reason: 'unreadableKey' });
    expect(derive.mock.calls.length + deriveBits.mock.calls.length).toBe(0);
  });

  it('or that opens, and is another key than the vault\'s', async () => {
    theirs().wrappedKey = await wrappedFor(PASSWORD, OTHER_SYNC_KEY);
    await changesNothing(() => join(PASSWORD), { state: 'stopped', reason: 'unreadableKey' });
  });
});

describe('not at all', () => {
  const syncedNever = () => syncRepository.updateMetadata({ lastSyncAt: undefined });
  it.each<[string, () => unknown, Said]>([
    ['a server without sealed sync', () => { vault.server.before = async ({ path }) => path.startsWith('/api/v2') ? new Response('', { status: 404 }) : undefined; }, { state: 'stopped', reason: 'oldServer' }],
    ['an account that is as it was', () => { Object.assign(theirs(), { state: 'legacy', generation: 0 }); }, { state: 'stopped', reason: 'needsUpgrade' }],
    ['one whose notes were deleted', () => vault.server.empty(vault.account), { state: 'stopped', reason: 'serverEmpty' }],
    ['one that has no key yet', async () => { Object.assign(theirs(), { state: 'empty', generation: 0 }); await syncedNever(); }, { state: 'stopped', reason: 'newAccount' }],
    ['a server that is busy', () => { vault.server.before = async () => new Response('', { status: 503, headers: { 'Retry-After': '7' } }); }, { state: 'stopped', reason: 'busy', retryAfterSeconds: 7 }],
    ['one that can\'t be reached', () => { vault.server.before = lost; }, { state: 'stopped', reason: 'offline' }],
    ['a device that was removed', () => vault.server.revoke(vault.account), { state: 'stopped', reason: 'revoked' }],
  ])('%s', async (_, make, result) => {
    await make();
    await changesNothing(() => join(PASSWORD), result);
    await changesNothing(() => joinWith({ syncKey: SYNC_KEY, generation: 1, keyId: KEY_ID }), result);
    await changesNothing(() => joinWithOwnKey(), result);
  });

  it('a server that was put back to before what this device has seen', async () => {
    await syncRepository.putSeenAccounts([[USER, { generation: 3 }]]);
    await changesNothing(() => join(PASSWORD), { state: 'stopped', reason: 'lowerGeneration' });
  });

  it('a connection from before it said whose it is: no key opens without that, so the server isn\'t asked', async () => {
    await syncRepository.updateMetadata({ userId: undefined });
    await changesNothing(() => join(PASSWORD), { state: 'stopped', reason: 'unknownUser' });
    expect(paths()).toEqual([]);
  });

  it.each(['off', 'locked'] as const)('a device whose sync is off, or that is locked: %s', async how => {
    if (how === 'off') await syncRepository.updateMetadata({ syncEnabled: false });
    else keyManager.clearMasterKey();
    await changesNothing(() => join(PASSWORD), { state: 'stopped', reason: how === 'off' ? 'left' : 'locked' });
    expect(paths()).toEqual([]);
  });

  it.each([
    ['disconnects', () => syncRepository.clearAll()],
    ['connects to another account', async () => syncRepository.updateMetadata({ apiKey: await encrypt('of another'), userId: ID(950) })],
  ])('one that %s while the password is tried', async (_, leave) => {
    const wrappedKey = await wrappedFor(PASSWORD);
    const decrypt = crypto.subtle.decrypt.bind(crypto.subtle);
    let isLeft = false;
    vi.spyOn(crypto.subtle, 'decrypt').mockImplementation(async (...args) => {
      const isSyncKey = !isLeft && (args[0] as AesGcmParams).additionalData !== undefined;
      const opened = await decrypt(...args);
      if (isSyncKey) { isLeft = true; await leave(); }
      return opened;
    });
    expect(wrappedKey).toBe(theirs().wrappedKey);
    expect(await join(PASSWORD)).toEqual({ state: 'stopped', reason: 'left', isIn: false });
    expect(isLeft).toBe(true);
    expect(await device()).toBeUndefined();
  });
});

describe('beside a sync', () => {
  it.each([['of version 1', besideOthers], ['of a sealed account', alone]] as const)('%s that is under way, it says so and changes nothing', async (_, take) => {
    await take(async () => {
      await changesNothing(() => join(PASSWORD), { state: 'syncIsRunning' });
      await changesNothing(() => joinWithOwnKey(), { state: 'syncIsRunning' });
      expect(paths()).toEqual([]);
    });
  });

  it('it lets none begin, and one that was waiting to sends nothing of version 1 after it', async () => {
    const during: unknown[] = [];
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/sync/pull' || during.length > 0) return undefined;
      during.push((await syncSealed(vault.account)).stopped, await besideOthers(async () => 'had its turn'));
      return undefined;
    };
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    expect(during).toEqual(['alreadySyncing', 'taken']);
    vault.server.requests = [];
    await syncService.syncNow();
    expect(paths()).toEqual(['GET /api/v2/vault', 'POST /api/v2/sync/pull']);
  });
});

describe('with a key that this device made', () => {
  const made = async () => {
    Object.assign(theirs(), { state: 'empty', generation: 0 });
    await syncRepository.updateMetadata({ lastSyncAt: undefined });
    const first = await putFirstKey(PASSWORD);
    if (!first.isStored) throw new Error('not stored');
    vault.server.requests = [];
    return first;
  };
  /** Another device joined with it and changed the password */
  const changedElsewhere = async (syncKey: Uint8Array) => Object.assign(theirs(), { wrappedKey: await wrappedFor(THIRD_PASSWORD, syncKey), keyUpdatedAt: 'later' });
  const ownKeys = async () => (await device())?.ownKeys;

  it('it joins without asking again, and knows that key again at the server', async () => {
    const first = await made();
    expect(await joinWith(first, PASSWORD)).not.toHaveProperty('passwordDiffers');
    expect(await syncRepository.getSyncKey()).toEqual(first.syncKey);
    expect(await ownKeys()).toHaveLength(1);
    expect(await syncRepository.getMove()).toBeUndefined();
    expect(await checkServerPassword(PASSWORD)).toBe('inStep');
    expect(keyPuts()).toEqual([]);
  });

  it('the password changed in between: nothing is joined until the key is under the one of now', async () => {
    const first = await made();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    vault.server.requests = [];
    await changesNothing(() => joinWith(first, PASSWORD), { state: 'needsPassword', hasOwnKey: true });
    const again = await putFirstKey(OTHER_PASSWORD);
    expect(again).toMatchObject({ isStored: true, syncKey: first.syncKey });
    expect(await joinWith(again as typeof first, OTHER_PASSWORD)).not.toHaveProperty('passwordDiffers');
    expect(await opensWith(OTHER_PASSWORD)).toEqual(first.syncKey);
  });

  it('the app was closed in between: the password joins, and so does one that was given since', async () => {
    const first = await made();
    await reopen();
    await changesNothing(() => join(), { state: 'needsPassword', hasOwnKey: true });
    await changesNothing(() => join(THIRD_PASSWORD), { state: 'wrongPassword', hasOwnKey: true });
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(await join(OTHER_PASSWORD)).toMatchObject({ state: 'joined' });
    expect((await device())!.passwordChangedElsewhere).toBeUndefined();
    expect(await opensWith(OTHER_PASSWORD)).toEqual(first.syncKey);
  });

  it('under a password that nobody here knows, it joins all the same, and that is known', async () => {
    const first = await made();
    await changedElsewhere(first.syncKey);
    await changesNothing(() => join(PASSWORD), { state: 'wrongPassword', hasOwnKey: true });
    expect(await joinWithOwnKey()).toMatchObject({ state: 'joined', passwordDiffers: true });
    expect(await syncRepository.getSyncKey()).toEqual(first.syncKey);
    expect(keyPuts()).toEqual([]);
  });

  it('under one that this vault had before, a look with the one of now puts it right', async () => {
    const first = await made();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(await joinWithOwnKey()).toMatchObject({ state: 'joined', passwordDiffers: true });
    expect(await checkServerPassword(OTHER_PASSWORD)).toBe('inStep');
    expect(await opensWith(OTHER_PASSWORD)).toEqual(first.syncKey);
  });

  /** The password is changed while the server can't be reached */
  const changedOffline = async () => {
    vault.server.before = async () => lost();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    vault.server.before = undefined;
    vault.server.requests = [];
  };

  it.each(['firstKey', 'upgrade', 'replaceKey'] as const)('found in the account under the password of before, it joins with the one of now: %s', async purpose => {
    const first = await made();
    await getDB().put(STORES.SEALED_MOVE, { ...(await syncRepository.getMove())!, purpose }, 'move');
    await changedOffline();
    await changesNothing(() => join(THIRD_PASSWORD), { state: 'wrongPassword', hasOwnKey: true });
    const result = await join(OTHER_PASSWORD);
    expect(result).toMatchObject({ state: 'joined' });
    expect(result).not.toHaveProperty('passwordDiffers');
    expect(await syncRepository.getSyncKey()).toEqual(first.syncKey);
    expect(await opensWith(OTHER_PASSWORD)).toEqual(first.syncKey);
  });

  it('in place of the one it had joined with, the same, and another device\'s password still counts', async () => {
    for (const isAnothers of [false, true]) {
      if (isAnothers) { await closeVault(); vault = await oldVault(); }
      expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
      // The app was closed right after the account took the new key
      const wrappedKey = await wrappedFor(PASSWORD, OTHER_SYNC_KEY, 2);
      const ownKeys = [arrayBufferToBase64(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(wrappedKey)))];
      const wrappedPendingKey = await storedKeyOf(OTHER_SYNC_KEY);
      await writeTogether([STORES.SEALED_MOVE], tx => startMoveIn(tx, { wrappedPendingKey, generation: 2, keyId: OTHER_KEY_ID, purpose: 'replaceKey', ownKeys }));
      Object.assign(theirs(), { generation: 2, keyId: OTHER_KEY_ID, keyUpdatedAt: 'later', wrappedKey: isAnothers ? await wrappedFor(THIRD_PASSWORD, OTHER_SYNC_KEY, 2) : wrappedKey });
      await changedOffline();
      const result = await join(OTHER_PASSWORD);
      if (isAnothers) {
        expect(result).toEqual({ state: 'wrongPassword', hasOwnKey: true, isIn: true });
        expect(keyPuts()).toEqual([]);
      } else {
        expect(result).toMatchObject({ state: 'joined' });
        expect(result).not.toHaveProperty('passwordDiffers');
        expect(await opensWith(OTHER_PASSWORD)).toEqual(OTHER_SYNC_KEY);
      }
    }
  });

  it('a change of the password before it joins gives the account that key under it', async () => {
    const first = await made();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(await opensWith(OTHER_PASSWORD)).toEqual(first.syncKey);
    expect(paths().filter(path => path.includes('/v1/'))).toEqual([]);
    expect(await join(OTHER_PASSWORD)).not.toHaveProperty('passwordDiffers');
  });

  it('a password changed in the moment before it joins is owed from then on', async () => {
    const first = await made();
    await changedOffline();
    const digest = crypto.subtle.digest.bind(crypto.subtle);
    let isChanged = false;
    vi.spyOn(crypto.subtle, 'digest').mockImplementation(async (...args) => {
      if (!isChanged) {
        isChanged = true;
        vault.server.before = async () => lost();
        await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
        vault.server.before = undefined;
      }
      return digest(...args);
    });
    expect(await joinWithOwnKey()).not.toHaveProperty('passwordDiffers');
    expect(isChanged).toBe(true);
    expect(await opensWith(THIRD_PASSWORD)).toEqual(first.syncKey);
  });

  it('what is still owed for it goes up as it joins', async () => {
    const first = await made();
    await changedOffline();
    expect(await joinWithOwnKey()).not.toHaveProperty('passwordDiffers');
    expect(keyPuts()).toHaveLength(1);
    expect(await opensWith(OTHER_PASSWORD)).toEqual(first.syncKey);
    expect(await device()).not.toHaveProperty('owedKey');
    expect(await device()).not.toHaveProperty('passwordChangedElsewhere');
  });

  it('what is still owed for it gives way to another device\'s password', async () => {
    const first = await made();
    await changedOffline();
    await changedElsewhere(first.syncKey);
    expect(await joinWithOwnKey()).toMatchObject({ state: 'joined', passwordDiffers: true });
    expect(keyPuts()).toEqual([]);
    expect(await device()).not.toHaveProperty('owedKey');
  });

  it('what is owed for it is nothing to an account with another key', async () => {
    await made();
    await changedOffline();
    Object.assign(theirs(), { generation: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(THIRD_PASSWORD, OTHER_SYNC_KEY, 2) });
    expect(await join(THIRD_PASSWORD)).toMatchObject({ state: 'joined', passwordDiffers: true });
    expect(keyPuts()).toEqual([]);
    expect(await device()).not.toHaveProperty('owedKey');
    expect(await syncRepository.getMove()).toBeUndefined();
  });

  it('given another password elsewhere before it joins, it knows that they differ', async () => {
    const first = await made();
    await changedElsewhere(first.syncKey);
    expect(await joinWith(first, PASSWORD)).toMatchObject({ state: 'joined', passwordDiffers: true });
  });

  it.each<[string, () => Promise<string>]>([
    ['can\'t be read', async () => 'opaque'],
    ['opens, and is of another key', async () => wrappedFor(PASSWORD, OTHER_SYNC_KEY)],
  ])('that the account has in a text that %s, would do all the same, and it says so', async (_, wrappedKey) => {
    const first = await made();
    theirs().wrappedKey = await wrappedKey();
    await changesNothing(() => join(PASSWORD), { state: 'stopped', reason: 'unreadableKey', hasOwnKey: true });
    expect(await joinWithOwnKey()).toMatchObject({ state: 'joined' });
    expect(await syncRepository.getSyncKey()).toEqual(first.syncKey);
  });

  it('one that isn\'t the account\'s any more joins nothing', async () => {
    const first = await made();
    Object.assign(theirs(), { generation: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(OTHER_PASSWORD, OTHER_SYNC_KEY, 2) });
    await changesNothing(() => joinWith(first, PASSWORD), { state: 'stopped', reason: 'moving' });
    await changesNothing(() => joinWithOwnKey(), { state: 'stopped', reason: 'needsKey' });
  });

  it('one that can\'t be read any more is of no use, and the password is', async () => {
    await made();
    const move = await syncRepository.getMove();
    await getDB().put(STORES.SEALED_MOVE, { ...move!, wrappedPendingKey: '{}' }, 'move');
    await changesNothing(() => joinWithOwnKey(), { state: 'needsPassword' });
    await changesNothing(() => join(), { state: 'needsPassword' });
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
  });
});

describe('another key while it joins', () => {
  /** Another device gives the account a new key as this one pulls, which holds what it held */
  const rekeyed = async (password: string) => Object.assign(theirs(), {
    generation: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(password, OTHER_SYNC_KEY, 2), keyUpdatedAt: 'later', items: new Map(),
  });
  const atThePull = (act: () => Promise<unknown>) => {
    vault.server.before = async ({ path }) => {
      if (path !== '/api/v2/sync/pull') return undefined;
      vault.server.before = undefined;
      await act();
      return undefined;
    };
  };

  it('under the same password: it begins again with that', async () => {
    atThePull(() => rekeyed(PASSWORD));
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    expect(await syncRepository.getSyncKey()).toEqual(OTHER_SYNC_KEY);
    expect(await device()).toMatchObject({ generation: 2, keyId: OTHER_KEY_ID, keyUpdatedAt: 'later' });
  });

  it('under another: that is asked for, and nothing goes up before', async () => {
    atThePull(() => rekeyed(OTHER_PASSWORD));
    expect(await join(PASSWORD)).toEqual({ state: 'needsPassword', isIn: true });
    expect(await join(THIRD_PASSWORD)).toEqual({ state: 'wrongPassword', isIn: true });
    await alone(async () => expect(await join(PASSWORD)).toEqual({ state: 'syncIsRunning', isIn: true }));
    expect(theirs().items.size).toBe(0);
    expect(await device()).toMatchObject({ generation: 1, joinStage: expect.any(String) as string });
    expect((await syncSealed(vault.account)).stopped).toBe('needsKey');
    expect(await join(OTHER_PASSWORD)).toMatchObject({ state: 'joined', passwordDiffers: true });
    expect([...theirs().items.keys()]).toEqual([`note ${ID(1)}`]);
  });

  it.each<[string, () => unknown, object]>([
    ['a new key that no password opens', async () => { await rekeyed(PASSWORD); theirs().wrappedKey = 'opaque'; }, { state: 'stopped', reason: 'unreadableKey', isIn: true }],
    ['and then no answer', async () => {
      await rekeyed(PASSWORD);
      // The sync looks at the account when it is refused, and after that the joining does
      let looks = 0;
      vault.server.after = async ({ path }) => path === '/api/v2/vault' && ++looks === 2 ? lost() : undefined;
    }, { state: 'stopped', reason: 'offline', isIn: true }],
  ])('%s: it says that this device is in, by the key of before', async (_, act, result) => {
    atThePull(async () => act());
    const stopped = await join(PASSWORD);
    expect(stopped).toMatchObject(result);
    expect(stopped).not.toHaveProperty('sync'); // it didn't get to another
    expect(stopped).not.toHaveProperty('isInNow'); // so that nobody is told that it has the key
    expect(await device()).toMatchObject({ generation: 1, joinStage: 'pull' });
  });

  it('whoever stopped it says whether this device is in, in a later try too', async () => {
    vault.server.before = async () => lost();
    expect(await join(PASSWORD)).toEqual({ state: 'stopped', reason: 'offline', isIn: false });
    vault.server.before = async ({ path }) => path === '/api/v2/sync/pull' ? lost() : undefined;
    expect(await join(PASSWORD)).toMatchObject({ state: 'stopped', reason: 'offline', isIn: true, isInNow: true });
    vault.server.before = async () => lost();
    for (const again of [() => join(PASSWORD), () => join(), () => joinWithOwnKey()]) {
      expect(await again()).toEqual({ state: 'stopped', reason: 'offline', isIn: true });
    }
    vault.server.before = undefined;
    vault.server.empty(vault.account);
    expect(await join(PASSWORD)).toEqual({ state: 'stopped', reason: 'serverEmpty', isIn: true });
  });

  it('a server that is emptied: it stops with that, and keeps everything here', async () => {
    atThePull(async () => vault.server.empty(vault.account));
    const stopped = await join(PASSWORD);
    expect(stopped).toMatchObject({ state: 'stopped', reason: 'serverEmpty', sync: { stopped: 'serverEmpty' } });
    expect(stopped).not.toHaveProperty('isInNow');
    expect(await getDB().get(STORES.NOTES, ID(1))).toMatchObject({ id: ID(1) });
    expect(theirs().items.size).toBe(0);
  });
});
