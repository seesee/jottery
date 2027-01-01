/**
 * The key of a sealed account, and what the account is to this device: from what a server really
 * answers, with replies that are lost, other devices that are quicker, and the app closed halfway.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { FakeRequest } from '../../test/fakeSealedServer';
import type { TestAccount } from '../../test/sealedAcceptance';
import { closeVault, EARLIER, encrypt, ID, joinAccount, joinedVault, pushes, type JoinedVault } from '../../test/sealedVault';
import {
  KEY_ID, LOCAL_KEY, OTHER_KEY_ID, OTHER_PASSWORD, OTHER_SERVER, OTHER_SYNC_KEY, PASSWORD, SYNC_KEY, THIRD_PASSWORD,
} from '../../test/secrets';
import { ApplicationLockedError } from '../errors';
import type { EncryptionMetadata, MoveRecord, SealedDevice } from '../types';
import { createBatchedBackup, type BackupData } from './backupService';
import { closeDB, getDB, initDB, STORES, writeTogether } from './db';
import { changePassword, deleteAllLocalData, lock, restoreFromBackup, tryMigrateToEnvelope, unlock } from './initService';
import { keyManager } from './keyManager';
import { noteService } from './noteService';
import { deriveSyncKeys, unwrapSyncKey, wrapSyncKey } from './sealedFormat';
import { startRun, SyncStopped } from './sealedRun';
import { syncSealed } from './sealedSync';
import { checkServerPassword, checkVault, putFirstKey, readSituation, rewrapSyncKey, sendOwedKey } from './sealedVault';
import { startMoveIn, storedKeyOf, syncRepository } from './syncRepository';
import { joinAtOnce } from '../../test/joinAtOnce';
import { quickPasswords } from '../../test/movingVault';
import { setPassword } from '../../test/oldVault';

const USER = ID(900);
const OTHER_USER = ID(902);


let vault: JoinedVault;
/** What the server has, to look at and to change */
const theirs = () => vault.server.vaultOf(vault.account);
const isKeyPut = ({ method, path }: FakeRequest) => method === 'PUT' && path === '/api/v2/vault/key';
const keyPuts = () => vault.server.requests.filter(isKeyPut);
/** The highest that this device knows of for an account, 0 for none */
const seenGeneration = async (userId: string) => (await syncRepository.getSeenAccount(userId)).generation;
const device = async () => (await syncRepository.getSealedDevice())!;
const reasonOf = async (promise: Promise<unknown>) => {
  const error = await promise.then(() => { throw new Error('did not fail'); }, (thrown: unknown) => thrown);
  return (error as { reason?: string }).reason ?? error;
};
const lost = () => { throw new TypeError('lost'); };
/** Another device gives the account another key, or the same one another password */
const anotherKey = () => Object.assign(theirs(), { state: 'ready', generation: Math.max(theirs().generation, 1), keyId: OTHER_KEY_ID, wrappedKey: 'of another', keyUpdatedAt: 'later' });
const anotherPassword = () => Object.assign(theirs(), { wrappedKey: 'of another', keyUpdatedAt: 'later' });

/** A device that is connected, as every one is today, to an account that has nothing */
async function connectTo(account: TestAccount, { userId = OTHER_USER } = {}): Promise<void> {
  await syncRepository.clearAll();
  await syncRepository.updateMetadata({
    syncEnabled: true, syncEndpoint: account.endpoint, userId, clientId: ID(901), apiKey: await encrypt(account.apiKey),
  });
  vault.account = account;
}

beforeEach(async () => {
  quickPasswords();
  vault = await joinedVault();
});
afterEach(async () => {
  vi.restoreAllMocks();
  await closeVault();
});

describe('the situation', () => {
  const pending = (keyId: string) => getDB().put(STORES.SEALED_MOVE, { wrappedPendingKey: 'x', generation: 2, keyId, purpose: 'upgrade' }, 'move');
  const noSealed = async ({ path }: FakeRequest) => path.startsWith('/api/v2/') ? new Response('{"code":"session_expired"}', { status: 401 }) : undefined;

  const SITUATIONS: [name: string, arrange: () => unknown, situation: string, stop?: string][] = [
    ['a server without version 2', () => { vault.server.before = noSealed; }, 'oldServer', 'oldServer'],
    ['a server put back from a backup', () => joinAtOnce(SYNC_KEY, 3, KEY_ID), 'lowerGeneration', 'lowerGeneration'],
    ['one put back that is empty', async () => { await joinAtOnce(SYNC_KEY, 3, KEY_ID); theirs().state = 'empty'; }, 'lowerGeneration', 'lowerGeneration'],
    ['one put back to before the move', async () => { theirs().state = 'legacy'; theirs().generation = 0; }, 'lowerGeneration', 'lowerGeneration'],
    ['a move that went through unheard', async () => { await pending(OTHER_KEY_ID); anotherKey(); theirs().generation = 2; }, 'committed', 'committed'],
    ['a move that didn\'t', () => pending(OTHER_KEY_ID), 'current'],
    ['the copy that was joined', () => {}, 'current'],
    ['another key', anotherKey, 'needsKey', 'needsKey'],
    ['the same key in a later copy', () => { theirs().generation = 2; }, 'needsKey', 'needsKey'],
    ['an account of version 1', () => { theirs().state = 'legacy'; }, 'needsUpgrade', 'needsUpgrade'],
    ['an account that was emptied', () => vault.server.empty(vault.account), 'serverEmpty', 'serverEmpty'],
  ];

  it.each(SITUATIONS)('is told from %s, and a sync goes by the same', async (_name, arrange, situation, stop) => {
    await arrange();
    const run = await startRun(vault.account);
    expect(await readSituation()).toMatchObject({ situation });
    await expect(checkVault(run).then(() => undefined, (error: SyncStopped) => error.reason)).resolves.toBe(stop);
    const before = vault.server.requests.length;
    expect((await syncSealed(vault.account)).stopped).toBe(stop);
    if (stop) expect(vault.server.requests.slice(before).filter(({ method }) => method !== 'GET')).toEqual([]);
  });

  it.each<[string, () => unknown, string]>([
    ['that has just been made', () => {}, 'newAccount'],
    ['of version 1', () => { theirs().state = 'legacy'; }, 'needsUpgrade'],
    ['that another device has sealed', anotherKey, 'needsKey'],
    ['that this device has synced, and somebody has emptied', () => syncRepository.updateMetadata({ lastSyncAt: EARLIER }), 'serverEmpty'],
  ])('of a device that hasn\'t joined is told for an account %s', async (_name, arrange, situation) => {
    await connectTo(vault.server.newAccount());
    await arrange();
    expect(await readSituation()).toMatchObject({ situation, vault: { sealedSync: true } });
    expect(await syncRepository.isJoined()).toBe(false);
  });

  it('is an emptied account and no new one, if this device joined it once', async () => {
    const { account, server } = vault;
    await syncRepository.clearAll();
    server.empty(account);
    await connectTo(account, { userId: USER });
    expect((await syncRepository.getMetadata())!.lastSyncAt).toBeUndefined();
    expect(await readSituation()).toMatchObject({ situation: 'serverEmpty', highestGeneration: 1 });
    // But another account of the same server is new
    await connectTo(server.newAccount());
    expect(await readSituation()).toMatchObject({ situation: 'newAccount', highestGeneration: 0 });
  });

  it.each<[string, () => Response, string]>([
    ['revokes the device', () => new Response('{}', { status: 401 }), 'revoked'],
    ['has closed the account', () => new Response('{}', { status: 403 }), 'disabled'],
    ['is busy', () => new Response('', { status: 503 }), 'busy'],
    ['makes no sense', () => new Response('{"state":"ready"}'), 'unreadable_reply'],
    ['can\'t be reached', lost, 'offline'],
  ])('isn\'t known if the server %s', async (_name, answer, reason) => {
    const before = await device();
    vault.server.before = async () => answer();
    expect(await reasonOf(readSituation())).toBe(reason);
    expect(await device()).toEqual(before);
  });

  it('isn\'t that of an account that was left while the server answered, and nothing of it is stored', async () => {
    vault.server.after = async () => { await syncRepository.clearAll(); theirs().generation = 9; return undefined; };
    theirs().generation = 5;
    expect(await reasonOf(readSituation())).toBe('left');
    expect(await seenGeneration(USER)).toBe(1);
  });

  it('can\'t be asked for without an account, or while locked', async () => {
    lock();
    await expect(readSituation()).rejects.toThrow(ApplicationLockedError);
    keyManager.setMasterKey({ key: await crypto.subtle.importKey('raw', LOCAL_KEY, 'AES-GCM', true, ['encrypt', 'decrypt']), keyBytes: LOCAL_KEY.slice(), derivedAt: 0 });
    // From a backup, with what is another device's until the next unlock
    await syncRepository.updateMetadata({ apiKey: `RESTORE:${(await syncRepository.getMetadata())!.apiKey}` });
    expect(await reasonOf(readSituation())).toBe('left');
    await syncRepository.clearAll();
    expect(await reasonOf(readSituation())).toBe('left');
    expect(vault.server.requests).toEqual([]);
  });

  it('keeps the time of the wrapped key with the joining, but only of the key that was joined', async () => {
    await readSituation();
    expect((await device()).keyUpdatedAt).toBe('then');
    anotherPassword();
    await readSituation();
    expect((await device()).keyUpdatedAt).toBe('later');
    Object.assign(theirs(), { generation: 2, keyUpdatedAt: 'of another copy' });
    await readSituation();
    expect((await device()).keyUpdatedAt).toBe('later');
  });
});

describe('the highest generation seen', () => {
  it('goes up with joining, and never down', async () => {
    expect(await seenGeneration(USER)).toBe(1);
    await joinAtOnce(SYNC_KEY, 4, KEY_ID);
    expect(await seenGeneration(USER)).toBe(4);
    theirs().generation = 2;
    expect(await readSituation()).toMatchObject({ situation: 'lowerGeneration', highestGeneration: 4 });
    await joinAtOnce(SYNC_KEY, 3, KEY_ID);
    expect(await seenGeneration(USER)).toBe(4);
    await joinAtOnce(SYNC_KEY, 6, KEY_ID);
    expect(await seenGeneration(USER)).toBe(6);
  });

  it('isn\'t what a server merely says, or one reply would keep this device out for good', async () => {
    await noteService.createNote('a note');
    theirs().generation = 2 ** 40;
    expect(await readSituation()).toMatchObject({ situation: 'needsKey', highestGeneration: 1 });
    expect((await syncSealed(vault.account)).stopped).toBe('needsKey');
    theirs().generation = 1;
    const outcome = await syncSealed(vault.account);
    expect(outcome.stopped).toBeUndefined();
    expect(outcome.pushed).toBe(1);
    expect(await seenGeneration(USER)).toBe(1);
  });

  it.each(['legacy', 'empty'])('is 1 once an account was sealed, so that a server which says %s after that is behind, for a device that never joined too', async state => {
    await connectTo(vault.server.newAccount());
    anotherKey();
    theirs().generation = 7;
    expect(await readSituation()).toMatchObject({ situation: 'needsKey', highestGeneration: 1 });
    Object.assign(theirs(), { state, generation: 0 });
    expect(await readSituation()).toMatchObject({ situation: 'lowerGeneration', highestGeneration: 1 });
  });

  it('isn\'t that of a server which is empty or of version 1', async () => {
    for (const state of ['empty', 'legacy'] as const) {
      Object.assign(theirs(), { state, generation: 8 });
      await readSituation();
      expect(await seenGeneration(USER)).toBe(1);
    }
  });

  it('is kept over leaving the account, for each account by itself', async () => {
    await joinAtOnce(SYNC_KEY, 5, KEY_ID);
    await syncRepository.leave();
    expect(await seenGeneration(USER)).toBe(5);
    await syncRepository.updateMetadata({ userId: OTHER_USER, syncEndpoint: OTHER_SERVER });
    await joinAtOnce(OTHER_SYNC_KEY, 2, OTHER_KEY_ID);
    expect([await seenGeneration(USER), await seenGeneration(OTHER_USER), await seenGeneration(ID(903))]).toEqual([5, 2, 0]);
    await syncRepository.clearAll();
    expect([await seenGeneration(USER), await seenGeneration(OTHER_USER)]).toEqual([5, 2]);

    // The server of the first is put back meanwhile
    await connectTo(vault.account, { userId: USER });
    theirs().generation = 4;
    expect(await readSituation()).toMatchObject({ situation: 'lowerGeneration', highestGeneration: 5 });
  });

  describe('and a backup', () => {
    let backup: BackupData;
    beforeEach(async () => {
      await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
      await joinAtOnce(SYNC_KEY, 5, KEY_ID);
      await getDB().put(STORES.SEALED_MOVE, { wrappedPendingKey: 'pending key', generation: 6, keyId: OTHER_KEY_ID, purpose: 'replaceKey' }, 'move');
      backup = await createBatchedBackup();
    });

    it('have nothing of each other', async () => {
      expect(Object.keys(backup)).not.toEqual(expect.arrayContaining([expect.stringMatching(/seen|move/i)]));
      await deleteAllLocalData();
      await initDB();
      await restoreFromBackup(backup, PASSWORD);
      expect(await seenGeneration(USER)).toBe(0);
      expect(await getDB().count(STORES.SEALED_MOVE)).toBe(0);
    });

    it.each([[''], [', even if that fails halfway']])('that takes the vault\'s place leaves it as it was%s', async which => {
      const put = IDBObjectStore.prototype.put;
      if (which) {
        vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (this: IDBObjectStore, ...args) {
          if (this.name === 'sync_metadata') throw new Error('full');
          return put.apply(this, args as never);
        });
        await expect(restoreFromBackup(backup, PASSWORD)).rejects.toThrow('full');
      } else {
        await restoreFromBackup(backup, PASSWORD);
      }
      expect(await seenGeneration(USER)).toBe(5);
      expect(await syncRepository.isJoined()).toBe(false);
      expect(await getDB().count(STORES.SEALED_MOVE)).toBe(0);
    });
  });
});

describe('a first key', () => {
  beforeEach(async () => {
    await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
    await connectTo(vault.server.newAccount());
    vault.server.requests = [];
  });
  const opensWith = (password: string) => unwrapSyncKey(theirs().wrappedKey, password, OTHER_USER, theirs().generation);
  /** The server takes the key, and the app is closed before it hears */
  const sentUnheard = async (password = PASSWORD) => {
    vault.server.after = async request => {
      if (isKeyPut(request)) vault.server.before = async () => lost();
      return isKeyPut(request) ? lost() : undefined;
    };
    expect(await reasonOf(putFirstKey(password))).toBe('offline');
    vault.server.after = vault.server.before = undefined;
    closeDB();
    await initDB();
    vault.server.requests = [];
  };
  const move = async () => (await getDB().get(STORES.SEALED_MOVE, 'move')) as { keyId: string; generation: number; purpose: string } | undefined;

  it('is made, sent and given back, and opens with the password', async () => {
    const made = await putFirstKey(PASSWORD);
    if (!made.isStored) throw new Error('not stored');

    expect(theirs()).toMatchObject({ state: 'ready', generation: 1, keyId: made.keyId });
    expect(keyPuts().map(({ body }) => (body as { replace: boolean }).replace)).toEqual([false]);
    expect(made).toMatchObject({ generation: 1, keyId: (await deriveSyncKeys(made.syncKey)).keyId });
    expect(await unwrapSyncKey(theirs().wrappedKey, PASSWORD, OTHER_USER, 1)).toEqual(made.syncKey);
    expect(await seenGeneration(OTHER_USER)).toBe(1);
    // For the caller to join with, after which nothing of it is left but the joining
    expect(await syncRepository.isJoined()).toBe(false);
    expect(await readSituation()).toMatchObject({ situation: 'committed' });
    expect(made.keyUpdatedAt).toBe(theirs().keyUpdatedAt);
    await joinAtOnce(made.syncKey, made.generation, made.keyId, made.keyUpdatedAt);
    expect(await getDB().count(STORES.SEALED_MOVE)).toBe(0);
    expect((await device()).keyUpdatedAt).toBe(theirs().keyUpdatedAt);
    expect(await readSituation()).toMatchObject({ situation: 'current' });
  });

  it('joined with is replaced by a change of the password only as it was, even before the first sync', async () => {
    const made = await putFirstKey(PASSWORD);
    if (!made.isStored) throw new Error('not stored');
    await joinAtOnce(made.syncKey, made.generation, made.keyId, made.keyUpdatedAt);
    anotherPassword();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false, passwordChangedElsewhere: true });
    expect(theirs().wrappedKey).toBe('of another');
  });

  it.each([
    ['1 for a new account', 0, 0, 1],
    ['the account\'s, if it was emptied', 4, 0, 4],
    ['the account\'s, if this device has seen no higher one', 4, 3, 4],
    ['one above the highest that this device has seen', 2, 6, 7],
  ])('has the generation %s', async (_what, generation, seen, expected) => {
    if (seen) await getDB().put(STORES.SEEN_ACCOUNTS, { generation: seen }, OTHER_USER);
    theirs().generation = generation;
    expect(await putFirstKey(PASSWORD)).toMatchObject({ isStored: true, generation: expected });
    expect(theirs()).toMatchObject({ state: 'ready', generation: expected });
    expect(await seenGeneration(OTHER_USER)).toBe(expected);
  });

  it('is stored here before it is sent, and not as it is', async () => {
    let held: unknown;
    vault.server.before = async request => {
      if (isKeyPut(request)) held = await move();
      return undefined;
    };
    const made = await putFirstKey(PASSWORD);
    expect(held).toMatchObject({ purpose: 'firstKey', generation: 1, keyId: (made as { keyId: string }).keyId });
    expect(Object.keys(held as object).sort()).toEqual(['generation', 'keyId', 'ownKeys', 'purpose', 'wrappedPendingKey']);
    // What was sent is known again by its hash, and nothing can be opened with that
    expect(JSON.stringify(held)).not.toContain((JSON.parse(theirs().wrappedKey) as { ciphertext: string }).ciphertext);
  });

  it('whose reply is lost is found in the vault', async () => {
    vault.server.after = async request => isKeyPut(request) ? lost() : undefined;
    const made = await putFirstKey(PASSWORD);
    expect(made).toMatchObject({ isStored: true, generation: 1, keyId: theirs().keyId });
    expect(keyPuts()).toHaveLength(1);
    expect(await seenGeneration(OTHER_USER)).toBe(1);
  });

  it('is found there later, if the app was closed before it heard', async () => {
    theirs().generation = 4; // of an emptied account
    await sentUnheard();
    expect(await readSituation()).toMatchObject({ situation: 'committed' });
    const made = await putFirstKey(PASSWORD);
    expect(made).toMatchObject({ isStored: true, keyId: theirs().keyId, keyUpdatedAt: theirs().keyUpdatedAt });
    expect(await opensWith(PASSWORD)).toEqual((made as { syncKey: Uint8Array }).syncKey);
    expect(keyPuts()).toEqual([]);
    expect(await seenGeneration(OTHER_USER)).toBe(4);
  });

  it('that is found there later opens with the password of now, if that was changed in between', async () => {
    await sentUnheard();
    const { keyUpdatedAt } = theirs();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const made = await putFirstKey(OTHER_PASSWORD);
    if (!made.isStored) throw new Error('not stored');
    expect(keyPuts()).toMatchObject([{ ifMatch: keyUpdatedAt }]);
    expect(made.keyUpdatedAt).toBe(theirs().keyUpdatedAt);
    expect(await opensWith(OTHER_PASSWORD)).toEqual(made.syncKey);

    await joinAtOnce(made.syncKey, made.generation, made.keyId, made.keyUpdatedAt);
    expect((await syncSealed(vault.account)).stopped).toBeUndefined();
    lock();
    await unlock(OTHER_PASSWORD);
    expect(await sendOwedKey()).toBe('inStep');
    expect(await opensWith(OTHER_PASSWORD)).toEqual(made.syncKey);
  });

  it('that is found there later opens with the password of now, even if its reply is lost too', async () => {
    await sentUnheard();
    await setPassword(OTHER_PASSWORD);
    vault.server.after = async request => { if (isKeyPut(request)) { vault.server.after = undefined; lost(); } return undefined; };
    const made = await putFirstKey(OTHER_PASSWORD);
    expect(made).toMatchObject({ isStored: true, keyUpdatedAt: theirs().keyUpdatedAt });
    expect(await opensWith(OTHER_PASSWORD)).toEqual((made as { syncKey: Uint8Array }).syncKey);
  });

  it('that was wrapped again unheard too is still this device\'s, for a third password', async () => {
    await sentUnheard();
    await setPassword(OTHER_PASSWORD);
    await sentUnheard(OTHER_PASSWORD);
    await opensWith(OTHER_PASSWORD);
    await setPassword(THIRD_PASSWORD);
    const made = await putFirstKey(THIRD_PASSWORD);
    expect(made).toMatchObject({ isStored: true });
    expect(await opensWith(THIRD_PASSWORD)).toEqual((made as { syncKey: Uint8Array }).syncKey);
  });

  /** One that opened it with the first password, joined, and was given another since */
  const changedElsewhere = async () => {
    const syncKey = await opensWith(PASSWORD);
    Object.assign(theirs(), { wrappedKey: await wrapSyncKey(syncKey, THIRD_PASSWORD, OTHER_USER, 1), keyUpdatedAt: 'later' });
  };

  it('that another device has joined with and changed the password of is left as that, and this one needs it', async () => {
    await sentUnheard();
    await changedElsewhere();
    for (const password of [PASSWORD, OTHER_PASSWORD]) {
      expect(await putFirstKey(password)).toEqual({ isStored: false, situation: 'committed', needsPassword: true });
    }
    expect(keyPuts()).toEqual([]);
    const made = await putFirstKey(THIRD_PASSWORD);
    expect(made).toMatchObject({ isStored: true, keyUpdatedAt: 'later' });
    expect(await opensWith(THIRD_PASSWORD)).toEqual((made as { syncKey: Uint8Array }).syncKey);
  });

  it('is left to another device\'s password too if that came just before this one\'s', async () => {
    await sentUnheard();
    await setPassword(OTHER_PASSWORD);
    vault.server.before = async request => { if (isKeyPut(request)) { vault.server.before = undefined; await changedElsewhere(); } return undefined; };
    expect(await putFirstKey(OTHER_PASSWORD)).toEqual({ isStored: false, situation: 'committed', needsPassword: true });
    await opensWith(THIRD_PASSWORD);
  });

  it('isn\'t there if the text under its name holds another', async () => {
    await sentUnheard();
    theirs().wrappedKey = await wrapSyncKey(OTHER_SYNC_KEY, PASSWORD, OTHER_USER, 1);
    expect(await putFirstKey(PASSWORD)).toEqual({ isStored: false, situation: 'committed', needsPassword: true });
  });

  it('that is found there later, and can\'t be given the password of now, isn\'t called stored', async () => {
    await sentUnheard();
    await setPassword(OTHER_PASSWORD);
    vault.server.before = async request => isKeyPut(request) ? new Response('', { status: 503 }) : undefined;
    expect(await reasonOf(putFirstKey(OTHER_PASSWORD))).toBe('busy');
    expect(keyPuts().length).toBeLessThan(10);
  });

  it('is wrapped once however often it is tried, and what the server has of this device\'s stays known', async () => {
    await sentUnheard();
    await setPassword(OTHER_PASSWORD);
    const made = (await move())!;
    const [there] = (made as unknown as { ownKeys: string[] }).ownKeys;
    const others = Array.from({ length: 19 }, (_, n) => `of another try ${n}`);
    await getDB().put(STORES.SEALED_MOVE, { ...made, ownKeys: [there, ...others] } as MoveRecord, 'move');
    vault.server.before = async request => isKeyPut(request) ? new Response('', { status: 503 }) : undefined;
    for (let calls = 1; calls <= 2; calls++) {
      vault.server.requests = [];
      expect(await reasonOf(putFirstKey(OTHER_PASSWORD))).toBe('busy');
      expect(new Set(keyPuts().map(({ body }) => (body as { wrappedKey: string }).wrappedKey)).size).toBe(1);
      const { ownKeys } = await move() as unknown as { ownKeys: string[] };
      expect(ownKeys).toHaveLength(20);
      expect(ownKeys).toContain(there);
      expect(ownKeys.filter(hash => !others.includes(hash))).toHaveLength(1 + calls);
    }
    vault.server.before = undefined;
    expect(await putFirstKey(OTHER_PASSWORD)).toMatchObject({ isStored: true });
    await opensWith(OTHER_PASSWORD);
  });

  it('isn\'t sent once another tab has made another in its place, as only that one is kept', async () => {
    vault.server.before = async request => isKeyPut(request) ? lost() : undefined;
    expect(await reasonOf(putFirstKey(PASSWORD))).toBe('offline');
    vault.server.before = undefined;
    vault.server.requests = [];
    const another = { ...(await move())!, wrappedPendingKey: 'of the other tab', keyId: OTHER_KEY_ID, ownKeys: ['its own'] };
    const openMove = syncRepository.openMove.bind(syncRepository);
    vi.spyOn(syncRepository, 'openMove').mockImplementationOnce(async () => {
      const held = await openMove();
      await getDB().put(STORES.SEALED_MOVE, another, 'move');
      return held;
    });
    expect(await reasonOf(putFirstKey(PASSWORD))).toBe('key_changed');
    expect(keyPuts()).toEqual([]);
    expect(await move()).toEqual(another);
  });

  it('that didn\'t get there is sent again as the same, so that it is known if it did after all', async () => {
    vault.server.before = async request => isKeyPut(request) ? lost() : undefined;
    expect(await reasonOf(putFirstKey(PASSWORD))).toBe('offline');
    const { keyId } = (await move())!;
    vault.server.before = undefined;
    expect(await putFirstKey(OTHER_PASSWORD)).toMatchObject({ isStored: true, keyId });
    // With the password of the second time
    await expect(unwrapSyncKey(theirs().wrappedKey, OTHER_PASSWORD, OTHER_USER, 1)).resolves.toHaveLength(32);
  });

  it('of another generation is another key', async () => {
    vault.server.before = async request => isKeyPut(request) ? lost() : undefined;
    await putFirstKey(PASSWORD).catch(() => {});
    const { keyId } = (await move())!;
    vault.server.before = undefined;
    theirs().generation = 3;
    const made = await putFirstKey(PASSWORD);
    expect(made).toMatchObject({ isStored: true, generation: 3 });
    expect((made as { keyId: string }).keyId).not.toBe(keyId);
  });

  it('gives way to that of a device that was quicker', async () => {
    vault.server.before = async request => { if (isKeyPut(request)) anotherKey(); return undefined; };
    expect(await putFirstKey(PASSWORD)).toEqual({ isStored: false, situation: 'needsKey' });
    expect(theirs().keyId).toBe(OTHER_KEY_ID);
  });

  it('of two tabs at once is one', async () => {
    const [one, two] = await Promise.all([putFirstKey(PASSWORD), putFirstKey(PASSWORD)]);
    expect(one).toEqual(two);
    expect(one).toMatchObject({ isStored: true, keyId: theirs().keyId });
  });

  it.each<[string, () => unknown, string]>([
    ['has one', anotherKey, 'needsKey'],
    ['is of version 1', () => { theirs().state = 'legacy'; }, 'needsUpgrade'],
  ])('isn\'t made for an account that %s', async (_what, arrange, situation) => {
    await arrange();
    expect(await putFirstKey(PASSWORD)).toEqual({ isStored: false, situation });
    expect(keyPuts()).toEqual([]);
    expect(await move()).toBeUndefined();
  });

  it('isn\'t made where sealed sync is off', async () => {
    vault.server.isSealedSyncOff = true;
    expect(await reasonOf(putFirstKey(PASSWORD))).toBe('sealed_sync_off');
    expect(keyPuts()).toEqual([]);
    expect(await move()).toBeUndefined();
  });

  it('that the server refuses is told as it was refused', async () => {
    vault.server.beginMove(vault.server.account(vault.account));
    expect(await reasonOf(putFirstKey(PASSWORD))).toBe('move_in_progress');
    expect(theirs().state).toBe('empty');
  });

  it('is nothing to a device that has left meanwhile', async () => {
    vault.server.after = async request => { if (isKeyPut(request)) await syncRepository.clearAll(); return undefined; };
    expect(await reasonOf(putFirstKey(PASSWORD))).toBe('left');
    expect(await getDB().count(STORES.SEALED_MOVE)).toBe(0);
    expect(await seenGeneration(OTHER_USER)).toBe(0);
  });
});

describe('a change of the password, once joined', () => {
  beforeEach(async () => {
    await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
    theirs().wrappedKey = await wrapSyncKey(SYNC_KEY, PASSWORD, USER, 1);
    await readSituation();
    vault.server.requests = [];
  });
  const opensWith = async (password: string) => expect(await unwrapSyncKey(theirs().wrappedKey, password, USER, 1)).toEqual(SYNC_KEY);
  const offline = () => { vault.server.before = async () => lost(); };
  const online = () => { vault.server.before = undefined; vault.server.after = undefined; };
  const isInStep = async () => {
    const { owedKey, passwordChangedElsewhere, keyUpdatedAt } = await device();
    expect({ owedKey, passwordChangedElsewhere, keyUpdatedAt }).toEqual({ keyUpdatedAt: theirs().keyUpdatedAt });
  };

  it('wraps the key again for the server, in place of what was seen there', async () => {
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(vault.server.requests).toMatchObject([{ method: 'PUT', path: '/api/v2/vault/key', ifMatch: 'then', body: { generation: 1, keyId: KEY_ID } }]);
    expect(keyPuts()[0].body).not.toHaveProperty('replace');
    await opensWith(OTHER_PASSWORD);
    await isInStep();
    expect((await syncRepository.getMetadata())!.serverKeyStale).toBeUndefined();
    lock();
    await unlock(OTHER_PASSWORD);
    expect(await syncRepository.getSyncKey()).toEqual(SYNC_KEY);
  });

  it('replaces whatever is there, if the server\'s key was never seen', async () => {
    await joinAtOnce(SYNC_KEY, 1, KEY_ID);
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(keyPuts()).toMatchObject([{ body: { replace: true } }]);
    expect(keyPuts()[0]).not.toHaveProperty('ifMatch');
    await opensWith(OTHER_PASSWORD);
  });

  it('that couldn\'t be sent goes before anything else in the next sync', async () => {
    offline();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    expect((await device()).owedKey).toEqual({ wrappedKey: expect.stringContaining('"v":2'), keyUpdatedAt: 'then' });
    online();
    vault.server.requests = [];
    await noteService.createNote('a note');

    // By then the app was closed, and opened without the password
    closeDB();
    await initDB();
    const outcome = await syncSealed(vault.account);

    expect(outcome.stopped).toBeUndefined();
    expect(outcome).not.toHaveProperty('passwordChangedElsewhere');
    expect(vault.server.requests.map(({ method, path }) => `${method} ${path}`).slice(0, 3))
      .toEqual(['GET /api/v2/vault', 'PUT /api/v2/vault/key', 'POST /api/v2/sync/push']);
    await opensWith(OTHER_PASSWORD);
    await isInStep();
    // And no more after that
    await syncSealed(vault.account);
    expect(keyPuts()).toHaveLength(1);
  });

  it('is owed from the moment that it counts here, and not without it', async () => {
    const stored = async () => [(await getDB().get(STORES.ENCRYPTION, 'metadata'))!.localWrappedMaster, (await device()).owedKey?.wrappedKey];
    const before = await stored();
    const put = IDBObjectStore.prototype.put;
    for (const store of ['encryption', 'sealed_sync']) {
      const failing = vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (this: IDBObjectStore, ...args) {
        if (this.name === store) throw new Error('full');
        return put.apply(this, args as never);
      });
      await expect(changePassword(PASSWORD, OTHER_PASSWORD)).rejects.toThrow('full');
      failing.mockRestore();
      expect(await stored(), store).toEqual(before);
    }
    expect(vault.server.requests).toEqual([]);

    // Seen by the first request that it makes
    let owed: unknown;
    vault.server.before = async () => { owed = (await stored())[1]; return lost(); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(owed).toEqual((await stored())[1]);
    expect(owed).toBeTypeOf('string');
  });

  it('whose reply was lost is found to be there', async () => {
    vault.server.after = async () => lost();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    online();
    await opensWith(OTHER_PASSWORD);
    expect(await sendOwedKey()).toBe('inStep');
    await isInStep();
  });

  it('gives way to one of another device that this one hadn\'t seen, and that is told until it is settled', async () => {
    anotherPassword();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false, passwordChangedElsewhere: true });
    expect(theirs().wrappedKey).toBe('of another');
    expect(await device()).toMatchObject({ passwordChangedElsewhere: true, keyUpdatedAt: 'later' });
    expect((await device()).owedKey).toBeUndefined();
    for (let n = 0; n < 2; n++) {
      const outcome = await syncSealed(vault.account);
      expect(outcome).toMatchObject({ passwordChangedElsewhere: true });
      expect(outcome.stopped).toBeUndefined();
    }
    expect(keyPuts()).toHaveLength(1);

    // The person's own answer, once they know
    expect(await changePassword(OTHER_PASSWORD, THIRD_PASSWORD)).toEqual({ serverKeyUpdated: true });
    await opensWith(THIRD_PASSWORD);
    await isInStep();
  });

  it('that waited gives way in a sync, which goes on', async () => {
    offline();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    online();
    anotherPassword();
    await noteService.createNote('a note');
    const outcome = await syncSealed(vault.account);
    expect(outcome).toMatchObject({ passwordChangedElsewhere: true, pushed: 1 });
    expect(outcome.stopped).toBeUndefined();
    expect(theirs().wrappedKey).toBe('of another');
  });

  it('twice over is the second, whichever of them the server had', async () => {
    for (const isFirstStored of [true, false]) {
      const before = theirs().keyUpdatedAt;
      if (isFirstStored) vault.server.after = async () => lost(); else offline();
      await changePassword(PASSWORD, OTHER_PASSWORD);
      online();
      offline();
      await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
      expect((await device()).owedKey).toEqual({ keyUpdatedAt: before, wrappedKey: expect.any(String) });
      online();
      expect(await sendOwedKey()).toBe('inStep');
      await opensWith(THIRD_PASSWORD);
      await isInStep();
      await changePassword(THIRD_PASSWORD, PASSWORD);
    }
  });

  it('twice over gives way to another device\'s too, even if that was seen in between', async () => {
    offline();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    online();
    anotherPassword();
    await readSituation();
    expect(await changePassword(OTHER_PASSWORD, THIRD_PASSWORD)).toMatchObject({ passwordChangedElsewhere: true });
    expect(theirs().wrappedKey).toBe('of another');
  });

  it('made while the one before is being sent is sent after it, as what replaces that', async () => {
    vault.server.after = async () => {
      vault.server.after = undefined;
      offline();
      await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
      vault.server.requests = [];
      online();
      return undefined;
    };
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(keyPuts()).toHaveLength(1);
    expect(keyPuts()[0].ifMatch).not.toBe('then');
    await opensWith(THIRD_PASSWORD);
    await isInStep();
  });

  /** Hold an answer back until something else is done */
  const late = (which: (request: FakeRequest) => boolean) => {
    let arrive!: () => void;
    let release!: () => void;
    const arrived = new Promise<void>(resolve => { arrive = resolve; });
    const released = new Promise<void>(resolve => { release = resolve; });
    vault.server.after = async request => {
      if (!which(request)) return undefined;
      vault.server.after = undefined;
      arrive();
      await released;
      return undefined;
    };
    return { arrived, release };
  };

  it.each<[string, (request: FakeRequest) => boolean, () => Promise<unknown>, string, string]>([
    ['a look at the vault from before it', ({ path }) => path === '/api/v2/vault', () => readSituation(), PASSWORD, OTHER_PASSWORD],
    ['the first look at the vault', ({ path }) => path === '/api/v2/vault', async () => { await joinAtOnce(SYNC_KEY, 1, KEY_ID); return readSituation(); }, PASSWORD, OTHER_PASSWORD],
    ['the one before it', isKeyPut, () => changePassword(PASSWORD, OTHER_PASSWORD), OTHER_PASSWORD, THIRD_PASSWORD],
  ])('isn\'t taken for another device\'s by the next one, if the answer to %s comes late', async (_what, which, ask, from, to) => {
    const { arrived, release } = late(which);
    const asking = ask();
    await arrived;
    expect(await changePassword(from, to)).toEqual({ serverKeyUpdated: true });
    release();
    await asking;
    await isInStep();
    vault.server.requests = [];
    expect(await changePassword(to, 'a fourth, made up as well')).toEqual({ serverKeyUpdated: true });
    expect(vault.server.requests).toHaveLength(1);
    await opensWith('a fourth, made up as well');
  });

  it('knows the server\'s key as this device\'s own, whatever time is stored', async () => {
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const row = await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice;
    await getDB().put(STORES.SEALED_SYNC, { ...row, keyUpdatedAt: 'some other' }, 'device');
    expect(await changePassword(OTHER_PASSWORD, THIRD_PASSWORD)).toEqual({ serverKeyUpdated: true });
    await opensWith(THIRD_PASSWORD);
    await isInStep();
  });

  it('is in step if another device was given the same password', async () => {
    Object.assign(theirs(), { wrappedKey: await wrapSyncKey(SYNC_KEY, OTHER_PASSWORD, USER, 1), keyUpdatedAt: 'later' });
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    await isInStep();
    expect(await syncSealed(vault.account)).not.toHaveProperty('passwordChangedElsewhere');
    expect(theirs().keyUpdatedAt).toBe('later');
  });

  it('is in step with the same password elsewhere, but one that was changed once more meanwhile is sent', async () => {
    Object.assign(theirs(), { wrappedKey: await wrapSyncKey(SYNC_KEY, OTHER_PASSWORD, USER, 1), keyUpdatedAt: 'later' });
    vault.server.before = async () => {
      offline();
      await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
      online();
      return undefined;
    };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    await opensWith(THIRD_PASSWORD);
    await isInStep();
  });

  it('is still owed after a refusal that was about the vault, if that is the same after all', async () => {
    vault.server.before = async request => isKeyPut(request) ? new Response('{"code":"vault_changed"}', { status: 409 }) : undefined;
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    online();
    expect(await syncSealed(vault.account)).not.toHaveProperty('stopped');
    await opensWith(OTHER_PASSWORD);
    await isInStep();
  });

  it('that a server refuses for its vault, and has the same one, holds up nothing else', async () => {
    vault.server.before = async request => isKeyPut(request) ? new Response('{"code":"vault_changed"}', { status: 409 }) : undefined;
    await changePassword(PASSWORD, OTHER_PASSWORD);
    for (let n = 0; n < 2; n++) {
      await noteService.createNote('a note');
      expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, pushed: 1 });
      expect((await device()).owedKey).toBeDefined();
    }
  });

  /** The server has an older key of this device's own again */
  const putBack = async () => {
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const { wrappedKey, keyUpdatedAt } = theirs();
    await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
    return () => Object.assign(theirs(), { wrappedKey, keyUpdatedAt });
  };

  it('is sent again by a look with the password, if the server was put back to one from before it', async () => {
    (await putBack())();
    vault.server.requests = [];
    expect(await checkServerPassword(THIRD_PASSWORD)).toBe('inStep');
    expect(keyPuts()).toHaveLength(1);
    await opensWith(THIRD_PASSWORD);
    await isInStep();
  });

  it('isn\'t undone by a look with the password from before, at a server that was put back', async () => {
    const put = await putBack();
    put();
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/vault') return undefined;
      vault.server.after = undefined;
      offline();
      await changePassword(THIRD_PASSWORD, PASSWORD);
      online();
      return undefined;
    };
    await checkServerPassword(THIRD_PASSWORD);
    await opensWith(PASSWORD);
    await isInStep();
  });

  it('is still sent by a sync if the server was put back while it was owed', async () => {
    const put = await putBack();
    offline();
    await changePassword(THIRD_PASSWORD, PASSWORD);
    online();
    put();
    expect(await syncSealed(vault.account)).not.toHaveProperty('stopped');
    await opensWith(PASSWORD);
    await isInStep();
  });

  it('is still owed to a server that was put back for a while', async () => {
    const before = { ...theirs() };
    Object.assign(theirs(), { state: 'legacy', generation: 0 });
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    expect((await syncSealed(vault.account)).stopped).toBe('lowerGeneration');
    Object.assign(theirs(), before);
    expect(await syncSealed(vault.account)).not.toHaveProperty('stopped');
    await opensWith(OTHER_PASSWORD);
  });

  it('is asked for no end of times by no server, and holds up nothing else there', async () => {
    await changePassword(PASSWORD, OTHER_PASSWORD);
    vault.server.before = async request => isKeyPut(request) ? new Response('{"code":"key_changed"}', { status: 409 }) : undefined;
    vault.server.requests = [];
    expect(await changePassword(OTHER_PASSWORD, THIRD_PASSWORD)).toEqual({ serverKeyUpdated: false });
    expect(vault.server.requests.length).toBeLessThan(20);
    await noteService.createNote('a note');
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'unreadableReply', hasPulled: true, pushed: 1 });
    expect((await device()).owedKey).toBeDefined();
  });

  it('is dropped if the account has another key by now, and the sync says to join', async () => {
    offline();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    online();
    vault.server.after = async ({ path }) => { if (path === '/api/v2/vault') { anotherKey(); vault.server.after = undefined; } return undefined; };
    expect((await syncSealed(vault.account)).stopped).toBe('needsKey');
    expect((await device()).owedKey).toBeUndefined();
    expect(theirs().wrappedKey).toBe('of another');
  });

  it('that the server can\'t take just now holds up nothing else', async () => {
    vault.server.before = async request => isKeyPut(request) ? new Response('', { status: 503 }) : undefined;
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const note = await noteService.createNote('a note');
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'busy', hasPulled: true, pushed: 1 });
    expect(pushes(vault)).toEqual([[`note ${note.id}`]]);
    expect((await device()).owedKey).toBeDefined();
  });

  it('is stored but not sent while sync is off', async () => {
    await syncRepository.updateMetadata({ syncEnabled: false });
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    expect(vault.server.requests).toEqual([]);
    expect((await device()).owedKey).toBeDefined();
  });

  it('is for the account that is joined when it counts, whatever it was before', async () => {
    const open = syncRepository.openDevice.bind(syncRepository);
    vi.spyOn(syncRepository, 'openDevice').mockImplementationOnce(async () => {
      const opened = await open();
      await joinAtOnce(OTHER_SYNC_KEY, 2, OTHER_KEY_ID);
      return opened;
    });
    offline();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const { owedKey } = await device();
    expect(await unwrapSyncKey(owedKey!.wrappedKey, OTHER_PASSWORD, USER, 2)).toEqual(OTHER_SYNC_KEY);
  });

  it('counts here even if the sync key can\'t be read, and then the server is known to have the other', async () => {
    const row = await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice;
    await getDB().put(STORES.SEALED_SYNC, { ...row, wrappedSyncKey: '{}' }, 'device');
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toMatchObject({ serverKeyUpdated: false });
    expect(await device()).toMatchObject({ passwordChangedElsewhere: true });
    lock();
    await unlock(OTHER_PASSWORD);
  });

  it('is nothing to a device that has left meanwhile', async () => {
    vault.server.after = async () => { await syncRepository.clearAll(); return undefined; };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(await getDB().count(STORES.SEALED_SYNC)).toBe(0);
  });
});

describe('a change of the password, once joined and with another key on its way', () => {
  const owed = async () => [(await device())?.owedKey?.wrappedKey, (await syncRepository.getMove())?.owedWrappedKey];
  const offline = () => { vault.server.before = async () => lost(); };
  const online = () => { vault.server.before = undefined; vault.server.after = undefined; };
  /** The account was emptied, and has a new first key of this device's, which was closed before it joined with that */
  const withFirstKey = async () => {
    Object.assign(theirs(), { state: 'empty', generation: 2 });
    const made = await putFirstKey(PASSWORD);
    if (!made.isStored) throw new Error('not stored');
    vault.server.requests = [];
    return made;
  };
  /** A move that gives the account another key has begun, and the account still has the one from before */
  const withMove = async () => {
    await writeTogether([STORES.SEALED_MOVE], async tx => startMoveIn(tx, {
      wrappedPendingKey: await pendingKey, generation: 2, keyId: OTHER_KEY_ID, purpose: 'replaceKey', moveId: 'a move',
    }));
    vault.server.requests = [];
  };
  let pendingKey: Promise<string>;
  const opens = (password: string, generation = 2) => unwrapSyncKey(theirs().wrappedKey, password, USER, generation);

  beforeEach(async () => {
    await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
    theirs().wrappedKey = await wrapSyncKey(SYNC_KEY, PASSWORD, USER, 1);
    await readSituation();
    pendingKey = storedKeyOf(OTHER_SYNC_KEY);
    await pendingKey;
  });

  it('gives the account that key under it, and never the one that it had', async () => {
    const made = await withFirstKey();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(await opens(OTHER_PASSWORD)).toEqual(made.syncKey);
    expect(keyPuts().map(({ body }) => (body as { keyId: string }).keyId)).toEqual([made.keyId]);
    expect(await owed()).toEqual([undefined, undefined]);
  });

  it('that couldn\'t be sent is owed for both, each under its own key', async () => {
    const made = await withFirstKey();
    offline();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    const [joined, pending] = await owed();
    expect(await unwrapSyncKey(joined!, OTHER_PASSWORD, USER, 1)).toEqual(SYNC_KEY);
    expect(await unwrapSyncKey(pending!, OTHER_PASSWORD, USER, 2)).toEqual(made.syncKey);
    online();
    expect(await sendOwedKey()).toBe('inStep');
    expect(theirs().wrappedKey).toBe(pending);
  });

  it('is owed for both from the moment that it counts here, or for none', async () => {
    await withFirstKey();
    const stored = async () => [(await getDB().get(STORES.ENCRYPTION, 'metadata'))!.localWrappedMaster, ...await owed()];
    const before = await stored();
    const put = IDBObjectStore.prototype.put;
    for (const store of ['encryption', 'sealed_sync', 'sealed_move']) {
      const failing = vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (this: IDBObjectStore, ...args) {
        if (this.name === store) throw new Error('full');
        return put.apply(this, args as never);
      });
      await expect(changePassword(PASSWORD, OTHER_PASSWORD)).rejects.toThrow('full');
      failing.mockRestore();
      expect(await stored(), store).toEqual(before);
    }
    expect(vault.server.requests).toEqual([]);
  });

  it('whose reply was lost is found to be there, and the next one replaces it', async () => {
    const made = await withFirstKey();
    vault.server.after = async request => isKeyPut(request) ? lost() : undefined;
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false });
    online();
    expect(await changePassword(OTHER_PASSWORD, THIRD_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(await opens(THIRD_PASSWORD)).toEqual(made.syncKey);
    vault.server.requests = [];
    expect((await owed())[1]).toBeUndefined();
    expect(keyPuts()).toEqual([]);
  });

  it('made while the one before is being sent is sent after it', async () => {
    const made = await withFirstKey();
    vault.server.after = async request => {
      if (!isKeyPut(request)) return undefined;
      vault.server.after = undefined;
      offline();
      await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
      online();
      return undefined;
    };
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(await opens(THIRD_PASSWORD)).toEqual(made.syncKey);
  });

  it('is owed for one that another tab makes at that moment too', async () => {
    const getMove = syncRepository.getMove.bind(syncRepository);
    vi.spyOn(syncRepository, 'getMove').mockImplementationOnce(async () => {
      const before = await getMove();
      await withMove();
      return before;
    });
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(await unwrapSyncKey((await owed())[1]!, OTHER_PASSWORD, USER, 2)).toEqual(OTHER_SYNC_KEY);
  });

  it('gives way to another device\'s that has joined with that key', async () => {
    await withFirstKey();
    anotherPassword();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: false, passwordChangedElsewhere: true });
    expect(theirs().wrappedKey).toBe('of another');
    expect(keyPuts()).toEqual([]);
    expect((await owed())[1]).toBeUndefined();
  });

  it('gives an account that is still empty no key of itself', async () => {
    Object.assign(theirs(), { state: 'empty', generation: 2 });
    await withMove();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(theirs().state).toBe('empty');
    expect(keyPuts().every(({ body }) => (body as { keyId: string }).keyId === KEY_ID)).toBe(true);
    expect(await unwrapSyncKey((await owed())[1]!, OTHER_PASSWORD, USER, 2)).toEqual(OTHER_SYNC_KEY);
  });

  it('during a move gives the account its key of now, and keeps the other for the end of that', async () => {
    await withMove();
    expect(await changePassword(PASSWORD, OTHER_PASSWORD)).toEqual({ serverKeyUpdated: true });
    expect(await opens(OTHER_PASSWORD, 1)).toEqual(SYNC_KEY);
    expect(keyPuts()).toMatchObject([{ body: { keyId: KEY_ID, generation: 1 } }]);
    const [joined, pending] = await owed();
    expect(joined).toBeUndefined();
    expect(await unwrapSyncKey(pending!, OTHER_PASSWORD, USER, 2)).toEqual(OTHER_SYNC_KEY);
  });

  it('leaves nothing owed under the one before, if that key can\'t be read any more', async () => {
    await withMove();
    offline();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    await getDB().put(STORES.SEALED_MOVE, { ...(await syncRepository.getMove())!, wrappedPendingKey: '{}' }, 'move');
    await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
    const [joined, pending] = await owed();
    expect(await unwrapSyncKey(joined!, THIRD_PASSWORD, USER, 1)).toEqual(SYNC_KEY);
    expect(pending).toBeUndefined();
  });

  it('knows what the server has again, however many it has sent', async () => {
    const made = await withFirstKey();
    const move = (await syncRepository.getMove())!;
    await getDB().put(STORES.SEALED_MOVE, { ...move, ownKeys: [...move.ownKeys!, ...Array.from({ length: 19 }, (_, n) => `hash ${n}`)] }, 'move');
    vault.server.before = async request => isKeyPut(request) ? lost() : undefined;
    await changePassword(PASSWORD, OTHER_PASSWORD);
    online();
    expect(await sendOwedKey()).toBe('inStep');
    expect(await opens(OTHER_PASSWORD)).toEqual(made.syncKey);
  });

  it('made in another tab as a first key is given comes before the one that this is given with', async () => {
    const made = await withFirstKey();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    expect(await putFirstKey(PASSWORD)).toMatchObject({ isStored: false, needsPassword: true });
    expect(await opens(OTHER_PASSWORD)).toEqual(made.syncKey);
  });
});

describe('wrapping the key again', () => {
  beforeEach(async () => { await readSituation(); });

  it.each([
    ['that was looked at', { ifUpdatedAt: 'then' }, { ifMatch: 'then' }],
    ['whatever it is', { replace: true }, { body: { replace: true } }],
  ] as const)('replaces the server\'s key %s', async (_what, condition, sent) => {
    expect(await rewrapSyncKey(PASSWORD, condition)).toBe('inStep');
    expect(keyPuts()).toMatchObject([sent]);
    expect(await unwrapSyncKey(theirs().wrappedKey, PASSWORD, USER, 1)).toEqual(SYNC_KEY);
  });

  it('gives way to what another device wrote since then', async () => {
    anotherPassword();
    expect(await rewrapSyncKey(PASSWORD, { ifUpdatedAt: 'then' })).toBe('changedElsewhere');
    expect(theirs().wrappedKey).toBe('of another');
  });

  it('is owed if it can\'t be sent', async () => {
    vault.server.before = async () => lost();
    expect(await reasonOf(rewrapSyncKey(PASSWORD, { ifUpdatedAt: 'then' }))).toBe('offline');
    vault.server.before = undefined;
    await syncSealed(vault.account);
    expect(await unwrapSyncKey(theirs().wrappedKey, PASSWORD, USER, 1)).toEqual(SYNC_KEY);
  });

  it('is only for a device that has joined', async () => {
    await syncRepository.leave();
    expect(await reasonOf(rewrapSyncKey(PASSWORD, { replace: true }))).toBe('left');
    expect(keyPuts()).toEqual([]);
  });
});

describe('the server\'s key held against the vault\'s password', () => {
  const opening = async (password: string) => Object.assign(theirs(), { wrappedKey: await wrapSyncKey(SYNC_KEY, password, USER, 1), keyUpdatedAt: 'later' });
  const isTold = async () => !!(await device()).passwordChangedElsewhere;
  beforeEach(async () => { await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY); });

  it('is in step if it opens, and what was told of another password is over', async () => {
    await readSituation();
    await opening(OTHER_PASSWORD);
    vault.server.before = async () => lost();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    vault.server.before = undefined;
    // A sync doesn't know the password, so it can't tell that they are the same
    expect(await syncSealed(vault.account)).toMatchObject({ passwordChangedElsewhere: true });
    expect(await checkServerPassword(OTHER_PASSWORD)).toBe('inStep');
    expect(await isTold()).toBe(false);
    expect(await syncSealed(vault.account)).not.toHaveProperty('passwordChangedElsewhere');
  });

  it('is another device\'s if it doesn\'t, and that is told from then on', async () => {
    await opening(OTHER_PASSWORD);
    expect(await checkServerPassword(PASSWORD)).toBe('changedElsewhere');
    expect(await isTold()).toBe(true);
    expect(await checkServerPassword(PASSWORD)).toBe('changedElsewhere');
  });

  it('isn\'t called another device\'s because of a password that another tab has changed, before or meanwhile', async () => {
    await opening(PASSWORD);
    await readSituation();
    vault.server.before = async ({ path }) => {
      vault.server.before = undefined;
      if (path === '/api/v2/vault') await changePassword(PASSWORD, OTHER_PASSWORD);
      return undefined;
    };
    expect(await checkServerPassword(PASSWORD)).toBe('inStep');
    expect(await checkServerPassword(PASSWORD)).toBe('inStep');
    expect(await isTold()).toBe(false);
    expect(await unwrapSyncKey(theirs().wrappedKey, OTHER_PASSWORD, USER, 1)).toEqual(SYNC_KEY);
  });

  it('is another device\'s if it opens, but holds another key', async () => {
    Object.assign(theirs(), { wrappedKey: await wrapSyncKey(OTHER_SYNC_KEY, PASSWORD, USER, 1), keyUpdatedAt: 'later' });
    expect(await checkServerPassword(PASSWORD)).toBe('changedElsewhere');
  });

  it('is sent first if it is owed', async () => {
    await opening(PASSWORD);
    await readSituation();
    vault.server.before = async () => lost();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    vault.server.before = undefined;
    expect(await checkServerPassword(OTHER_PASSWORD)).toBe('inStep');
    expect(await unwrapSyncKey(theirs().wrappedKey, OTHER_PASSWORD, USER, 1)).toEqual(SYNC_KEY);
  });

  it('is still told to be under another password if this device can\'t read its sync key, and so couldn\'t send the new one', async () => {
    await readSituation();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const row = await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice;
    await getDB().put(STORES.SEALED_SYNC, { ...row, wrappedSyncKey: '{}' }, 'device');
    await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
    expect(await isTold()).toBe(true);
    expect(await checkServerPassword(THIRD_PASSWORD)).toBe('changedElsewhere');
    expect(await isTold()).toBe(true);
  });

  it('isn\'t given a password that another tab had changed before the check began, nor told of by it', async () => {
    await readSituation();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const first = { wrappedKey: theirs().wrappedKey, keyUpdatedAt: theirs().keyUpdatedAt };
    await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
    await changePassword(THIRD_PASSWORD, PASSWORD);
    Object.assign(theirs(), first); // put back
    vault.server.requests = [];
    const before = await device();
    expect(await checkServerPassword(THIRD_PASSWORD)).toBe('inStep');
    expect(keyPuts()).toEqual([]);
    expect(await device()).toEqual(before);
    // Nor does one that the server's key opens with say that all is well
    await opening(THIRD_PASSWORD);
    await getDB().put(STORES.SEALED_SYNC, { ...await getDB().get(STORES.SEALED_SYNC, 'device') as SealedDevice, passwordChangedElsewhere: true }, 'device');
    expect(await checkServerPassword(THIRD_PASSWORD)).toBe('changedElsewhere');
    Object.assign(theirs(), first);
    expect(await checkServerPassword(PASSWORD)).toBe('inStep');
    expect(await unwrapSyncKey(theirs().wrappedKey, PASSWORD, USER, 1)).toEqual(SYNC_KEY);
    expect(await isTold()).toBe(false);
  });

  it('isn\'t given one that is changed between the look at the server and the sending', async () => {
    await readSituation();
    await changePassword(PASSWORD, OTHER_PASSWORD);
    const first = { wrappedKey: theirs().wrappedKey, keyUpdatedAt: theirs().keyUpdatedAt };
    await changePassword(OTHER_PASSWORD, THIRD_PASSWORD);
    Object.assign(theirs(), first);
    // Changed by a tab that couldn't wrap the key, so that only the vault itself says so
    vault.server.after = async ({ path }) => {
      if (path !== '/api/v2/vault') return undefined;
      vault.server.after = undefined;
      await getDB().put(STORES.ENCRYPTION, { ...(await getDB().get(STORES.ENCRYPTION, 'metadata')) as EncryptionMetadata, localWrappedMaster: 'another' }, 'metadata');
      return undefined;
    };
    vault.server.requests = [];
    await checkServerPassword(THIRD_PASSWORD);
    expect(keyPuts()).toEqual([]);
    expect((await device()).owedKey).toBeUndefined();
  });

  it('can\'t be if the server doesn\'t answer, has another key, or this device hasn\'t joined', async () => {
    vault.server.before = async () => lost();
    expect(await reasonOf(checkServerPassword(PASSWORD))).toBe('offline');
    vault.server.before = undefined;
    anotherKey();
    expect(await reasonOf(checkServerPassword(PASSWORD))).toBe('needsKey');
    await syncRepository.leave();
    expect(await reasonOf(checkServerPassword(PASSWORD))).toBe('left');
  });
});

it('no password and no key is in anything that is stored, sent, logged or thrown', async () => {
  const told: unknown[] = [];
  for (const method of ['log', 'info', 'warn', 'error', 'debug'] as const) vi.spyOn(console, method).mockImplementation((...args) => { told.push(...args); });
  const failing = async (promise: Promise<unknown>) => { told.push(await promise.catch((error: unknown) => error)); };
  const textOf = (value: unknown): string => {
    if (value instanceof Error) return `${value.name} ${value.message} ${value.stack} ${textOf({ ...value })} ${textOf(value.cause)}`;
    if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) return Buffer.from(value as Uint8Array).toString('base64');
    return JSON.stringify(value, (_key, each: unknown) => each instanceof Uint8Array ? Buffer.from(each).toString('base64') : each) ?? String(value);
  };
  const stored: string[] = [];
  const look = async () => { for (const store of Object.values(STORES)) stored.push(textOf(await getDB().getAll(store))); };

  await tryMigrateToEnvelope(PASSWORD, LOCAL_KEY);
  await connectTo(vault.server.newAccount());
  vault.server.before = async request => isKeyPut(request) ? new Response('{"code":"move_in_progress"}', { status: 409 }) : undefined;
  await failing(putFirstKey(PASSWORD));
  await look();
  vault.server.before = undefined;
  const made = await putFirstKey(PASSWORD);
  if (!made.isStored) throw new Error('not stored');
  await joinAccount({ ...vault.account, generation: made.generation, keyId: made.keyId });
  await joinAtOnce(made.syncKey, made.generation, made.keyId);
  vault.server.before = async () => lost();
  await failing(changePassword(PASSWORD, OTHER_PASSWORD));
  await failing(sendOwedKey());
  await look();
  vault.server.before = undefined;
  await failing(syncSealed(vault.account));
  anotherPassword();
  await failing(rewrapSyncKey(THIRD_PASSWORD, { ifUpdatedAt: 'before' }));
  anotherKey();
  await failing(rewrapSyncKey(THIRD_PASSWORD, { replace: true }));
  await failing(changePassword('not the password', THIRD_PASSWORD));
  await look();

  expect(stored.join()).toContain(made.keyId);
  const everything = [...stored, ...told.map(textOf), ...vault.server.requests.map(textOf)].join('\n');
  const formsOf = (key: Uint8Array) => [
    Buffer.from(key).toString('base64'), Buffer.from(key).toString('base64url'), Buffer.from(key).toString('hex'), [...key].join(),
  ];
  for (const secret of [PASSWORD, OTHER_PASSWORD, THIRD_PASSWORD, 'not the password', ...formsOf(made.syncKey), ...formsOf(LOCAL_KEY)]) {
    expect(everything.includes(secret), secret).toBe(false);
  }
}, 60_000);
