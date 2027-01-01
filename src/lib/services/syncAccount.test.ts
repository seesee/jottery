/**
 * What the app asks the person about their account, and what it does without asking. The screens
 * only show what is decided here.
 */
import 'fake-indexeddb/auto';
import { get } from 'svelte/store';
import { addMessages, locale } from 'svelte-i18n';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { arrivesAfterJoining, oldWorld, openAccount, plantMuch, quickPasswords, sealedWorld } from '../../test/movingVault';
import { oldNote, oldVault, putRows, rowsOf, wrappedFor } from '../../test/oldVault';
import { OTHER_KEY_ID, OTHER_PASSWORD, PASSWORD, THIRD_PASSWORD } from '../../test/secrets';
import { closeVault, ID, type JoinedVault } from '../../test/sealedVault';
import { isLocked, isSyncing, notes, settings, syncsEnded, syncStopped } from '../stores/appStore';
import { vaultReloads } from '../stores/storeHelpers';
import type { UserSettings } from '../types';
import { followUp } from './accountMove';
import { changePassword, unlock } from './initService';
import { giveUpMove, runMove } from './sealedMove';
import {
  accountNeed, canReplaceKey, forgetAccount, generationToPass, isLookDue, isPasswordOwed, joinAccount, keepPaused, lookAtAccount, passwordCase, setWait, uploadAgain,
  upgradeLater, useOwnPassword,
} from './syncAccount';
import * as syncLock from './syncLock';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { recordRejectedRemoteRecord, rejectedRemoteRecords } from './vaultHealthService';
import { accountSeen, onUnlocked } from './unlockFollowUp';

beforeEach(() => {
  quickPasswords();
  setWait(0);
  settings.set({ syncEnabled: true, sortOrder: 'recent' } as UserSettings);
  isLocked.set(false);
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
});
const allSynced = () => vi.waitFor(() => expect(get(isSyncing)).toBe(false));
afterEach(async () => { await allSynced(); forgetAccount(); notes.set([]); await closeVault(); vi.restoreAllMocks(); });

const asked = ({ server }: Pick<JoinedVault, 'server'>) => server.requests.map(({ method, path }) => `${method} ${path}`);
/** A device of version 1 whose account another device has upgraded, under a password */
async function upgradedElsewhere(password = PASSWORD): Promise<JoinedVault> {
  const vault = await oldVault();
  vault.server.vaultOf(vault.account).wrappedKey = await wrappedFor(password);
  return vault;
}
/** The key is replaced by another device: this one holds only the old */
async function replacedElsewhere(vault: JoinedVault, password = PASSWORD): Promise<void> {
  Object.assign(vault.server.vaultOf(vault.account), { generation: 2, highest: 2, keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(password, undefined, 2), keyUpdatedAt: 'replaced' });
}
const shownNotes = () => get(notes).map(({ id }) => id).sort();

describe('a server that doesn\'t offer it shows and changes nothing', () => {
  it.each([
    ['an account of version 1', 'legacy'],
    ['a new account', 'new'],
    ['an account whose notes were deleted', 'empty'],
  ])('%s', async (_name, state) => {
    const world = await oldWorld();
    if (state !== 'legacy') Object.assign(world.server.vaultOf(world.account), { state: 'empty' });
    if (state === 'new') await syncRepository.updateMetadata({ lastSyncAt: undefined });
    world.server.isSealedSyncOff = true;
    await putRows({ notes: [await oldNote(1)] });
    const before = await rowsOf();

    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    expect(get(canReplaceKey)).toBe(false);
    // The one thing that has to be asked to know it
    expect(asked(world)).toEqual(['GET /api/v2/vault']);
    expect(await rowsOf()).toEqual(before);
    expect(get(passwordCase)).toBeUndefined();
  });

  it('nor does an old one, which doesn\'t know the question', async () => {
    const world = await oldWorld();
    world.server.before = async ({ path }) => path.startsWith('/api/v2') ? new Response('{}', { status: 401 })
      : path === '/api/v1/sync/status' ? new Response('{"clientId":"one"}') : undefined;
    const before = await rowsOf();
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    expect(await rowsOf()).toEqual(before);
  });

  it('nor one that can\'t be reached', async () => {
    const world = await oldWorld();
    world.server.before = async () => { throw new TypeError('offline'); };
    const before = await rowsOf();
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    expect(await rowsOf()).toEqual(before);
  });
});

it('unlocking with a server that doesn\'t offer it asks for the vault once more than before, and does the same otherwise', async () => {
  const world = await oldWorld();
  world.server.isSealedSyncOff = true;
  const unlocked = async () => {
    world.server.requests = [];
    await unlock(PASSWORD);
    await vi.waitFor(() => expect(asked(world)).toContain('GET /api/v1/auth/wrapped-key'));
    await accountSeen();
    return asked(world);
  };
  const before = await unlocked();
  onUnlocked(followUp);
  expect(await unlocked()).toEqual(['GET /api/v2/vault', ...before]);
  onUnlocked(undefined);
  expect(get(accountNeed)).toEqual({ kind: 'none' });
});

describe('a new account gets its key without a question', () => {
  async function newAccount() {
    const vault = await oldVault();
    Object.assign(vault.server.vaultOf(vault.account), { state: 'empty', generation: 0, highest: 0 });
    await syncRepository.updateMetadata({ lastSyncAt: undefined });
    await putRows({ notes: [await oldNote(1, { syncedAt: undefined, needsSync: true })] });
    return vault;
  }

  it('and this device\'s notes go up under it', async () => {
    const vault = await newAccount();
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    expect(await syncRepository.isJoined()).toBe(true);
    expect([...(await openAccount(vault.server, vault.account)).items.keys()]).toEqual([`note ${ID(1)}`]);
  });

  it('only once the password is at hand', async () => {
    const vault = await newAccount();
    expect(await lookAtAccount()).toEqual({ kind: 'none' });
    expect(asked(vault)).toEqual(['GET /api/v2/vault']);
  });

  it('one key, though it is asked for twice at once', async () => {
    const vault = await newAccount();
    await Promise.all([lookAtAccount(PASSWORD), lookAtAccount(PASSWORD)]);
    expect(vault.server.requests.filter(({ method, path }) => method === 'PUT' && path === '/api/v2/vault/key')).toHaveLength(1);
  });

  it('after another window\'s sync, which it waits for', async () => {
    const vault = await newAccount();
    let end = () => {};
    const other = alone(() => new Promise<void>(resolve => { end = resolve; }));
    const looking = lookAtAccount(PASSWORD);
    await vi.waitFor(() => expect(vault.server.requests.length).toBeGreaterThan(0));
    end();
    await other;
    await looking;
    expect(await syncRepository.isJoined()).toBe(true);
  });
});

describe('the upgrade', () => {
  it('is offered once, and then only waits in the settings. Today\'s sync goes on', async () => {
    const world = await oldWorld();
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'upgrade', isNew: true, neverSynced: false });
    await upgradeLater();
    expect(get(accountNeed)).toMatchObject({ kind: 'upgrade', isNew: false });
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'upgrade', isNew: false });
    world.server.requests = [];
    expect(await syncService.syncNow()).toEqual({ success: true });
    expect(asked(world)).toContain('POST /api/v1/sync/pull');
  });

  it('warns on a device that has never synced the account', async () => {
    await oldWorld();
    await syncRepository.updateMetadata({ lastSyncAt: undefined });
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'upgrade', neverSynced: true });
  });

  it('names the device that has begun it, and forgets that one once its move is gone', async () => {
    const world = await oldWorld();
    const other = world.server.account(world.account);
    world.server.beginMove(other);
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'upgrade', begunBy: `Device ${other.apiKey}` });
    world.server.vaultOf(world.account).move = null;
    expect(await lookAtAccount(PASSWORD)).not.toHaveProperty('begunBy');
    // A third one does it, and isn't taken for the first
    Object.assign(world.server.vaultOf(world.account), { state: 'ready', generation: 1, highest: 1, wrappedKey: await wrappedFor(OTHER_PASSWORD) });
    expect(await lookAtAccount()).not.toHaveProperty('device');
  });

  it('is offered beside a changed password that the server hasn\'t heard of, also after a restart', async () => {
    await oldWorld();
    await syncRepository.updateMetadata({ serverKeyStale: true });
    forgetAccount();
    expect(await lookAtAccount()).toMatchObject({ kind: 'upgrade' });
    expect(get(isPasswordOwed)).toBe(true);
  });

  it('that runs in another window isn\'t called unfinished here, until that window is done or gone', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    await runMove({ purpose: 'upgrade', password: PASSWORD, signal: AbortSignal.abort() });
    world.server.before = async ({ path }) => path.endsWith('/next/commit') ? new Response(JSON.stringify({ error: 'no', code: 'account_disabled' }), { status: 403 }) : undefined;
    expect((await runMove({ purpose: 'upgrade', password: PASSWORD })).state).toBe('stopped');
    /** The locks of both windows. What the other holds is what this one asked for before */
    let held: string[] = [];
    let asked: string[] = [];
    vi.stubGlobal('navigator', { onLine: true, locks: {
      query: async () => ({ held: held.map(name => ({ name, mode: 'exclusive' })) }),
      request: async (name: string, _options: unknown, run: (lock: object) => unknown) => { asked.push(name); return run({}); },
    } });
    await syncLock.alone(async () => {});
    [held, asked] = [asked, []];
    expect(await lookAtAccount()).toMatchObject({ kind: 'unfinished' }); // that window only syncs
    for (const moving of [() => runMove({ purpose: 'upgrade', password: PASSWORD }), () => giveUpMove('another')]) {
      asked = [];
      await moving();
      held = asked;
      expect(await lookAtAccount()).toEqual({ kind: 'none' });
      expect(isLookDue()).toBe(true);
    }
    held = [];
    expect(await lookAtAccount()).toMatchObject({ kind: 'unfinished' });
    vi.unstubAllGlobals();
  });

  it('is offered again for another account', async () => {
    await oldWorld();
    await upgradeLater();
    await syncRepository.updateMetadata({ userId: ID(902) });
    expect((await syncRepository.getMetadata())?.account).toBeUndefined();
  });
});

describe('another device has upgraded the account', () => {
  it('the password that unlocked this device is tried first, and is enough', async () => {
    await upgradedElsewhere();
    const reloads = get(vaultReloads);
    recordRejectedRemoteRecord('note', ID(1), 'unreadable');
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    expect(await syncRepository.isJoined()).toBe(true);
    expect(get(rejectedRemoteRecords)).toEqual([]); // it was about what version 1's server had
    expect(get(vaultReloads)).toBe(reloads + 1);
    expect(get(canReplaceKey)).toBe(false); // known from the next look on
  });

  it('asks without naming a device: the one that was seen at it can have given up, and another have done it', async () => {
    const world = await oldWorld();
    const seen = world.server.account(world.account);
    world.server.beginMove(seen);
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'upgrade', begunBy: `Device ${seen.apiKey}` });
    // The server gives the next move the same number, and says of a finished one only that it was
    Object.assign(world.server.vaultOf(world.account), { state: 'ready', generation: 1, highest: 1, move: null, wrappedKey: await wrappedFor(OTHER_PASSWORD) });
    const need = await lookAtAccount();
    expect(need).toMatchObject({ kind: 'password', why: 'upgraded', isIn: false });
    expect(JSON.stringify([need, await syncRepository.getMetadata()])).not.toContain(seen.apiKey);
  });

  it('asks if that password isn\'t the account\'s, and joins with the one that is. This device keeps its own', async () => {
    await upgradedElsewhere(OTHER_PASSWORD);
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'password', why: 'upgraded', isIn: false, hasOwnKey: false });
    expect((await joinAccount(THIRD_PASSWORD)).state).toBe('wrongPassword');
    expect(get(accountNeed).kind).toBe('password');
    expect((await joinAccount(OTHER_PASSWORD)).state).toBe('joined');
    expect(get(accountNeed)).toEqual({ kind: 'none' });
    expect(get(passwordCase)).toBe('changedElsewhere');
  });

  it('what a third device sends while this one joins is here soon after, and not only at the next change', async () => {
    const vault = await upgradedElsewhere();
    await lookAtAccount();
    arrivesAfterJoining(vault);
    expect((await joinAccount(PASSWORD)).state).toBe('joined');
    await vi.waitFor(() => expect(shownNotes()).toContain(ID(700)));
  });

  it('a password that joins nothing starts no sync either', async () => {
    await upgradedElsewhere(OTHER_PASSWORD);
    await lookAtAccount();
    const syncs = vi.spyOn(syncService, 'syncNow');
    await joinAccount(THIRD_PASSWORD);
    expect(syncs).not.toHaveBeenCalled();
  });

  it('shows what came before it was stopped, and doesn\'t ask again for what the next sync does by itself', async () => {
    const vault = await upgradedElsewhere();
    await putRows({ notes: [await oldNote(1)] });
    vault.server.before = async ({ path }) => {
      if (path === '/api/v2/sync/pull') throw new TypeError('offline');
      return undefined;
    };
    const reloads = get(vaultReloads);
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    expect(get(vaultReloads)).toBe(reloads + 1);
    expect(shownNotes()).toContain(ID(1));
    expect(get(syncStopped)).toMatchObject({ reason: 'offline' });
  });

  it('a sync of version 1 that the server refuses for that leads here', async () => {
    const world = await oldWorld();
    world.server.before = async ({ path }) => path.startsWith('/api/v1/sync/p') ? new Response(JSON.stringify({ error: 'update', code: 'update_required' }), { status: 426 }) : undefined;
    expect((await syncService.syncNow()).success).toBe(false);
    expect(get(syncStopped)).toEqual({ reason: 'updateRequired' });
  });
});

describe('another device has replaced the key', () => {
  it('asks for the password, as that is another by now', async () => {
    const vault = await sealedWorld();
    await replacedElsewhere(vault, OTHER_PASSWORD);
    expect((await syncService.syncNow()).success).toBe(false);
    expect(get(syncStopped)).toMatchObject({ reason: 'needsKey' });
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'password', why: 'replaced', isIn: true });
  });

  it.each<[string, (vault: JoinedVault) => void, string]>([
    ['the server can\'t be reached just then', vault => { vault.server.before = async () => { throw new TypeError('offline'); }; }, 'offline'],
    ['no password opens the new key', vault => { vault.server.vaultOf(vault.account).wrappedKey = 'opaque'; }, 'unreadableKey'],
  ])('goes on asking if %s: this device has only the old key', async (_name, act, reason) => {
    const vault = await sealedWorld();
    await replacedElsewhere(vault, OTHER_PASSWORD);
    await lookAtAccount(PASSWORD);
    act(vault);
    expect(await joinAccount(OTHER_PASSWORD)).toMatchObject({ state: 'stopped', reason });
    expect(get(accountNeed)).toMatchObject({ kind: 'password', trouble: reason });
  });
});

describe('the server\'s notes were deleted', () => {
  async function emptied() {
    const vault = await sealedWorld();
    vault.server.empty(vault.account);
    return vault;
  }

  it('asks before anything goes up, and remembers that it is to stay paused', async () => {
    const vault = await emptied();
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'emptied', isPaused: false });
    await keepPaused();
    expect(get(accountNeed)).toEqual({ kind: 'emptied', isPaused: true });
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'emptied', isPaused: true });
    await syncService.syncNow();
    expect(vault.server.vaultOf(vault.account).state).toBe('empty');
  });

  it('uploads everything here with this vault\'s password, and with no other', async () => {
    const vault = await emptied();
    await putRows({ notes: [await oldNote(1)] });
    await lookAtAccount();
    expect(await uploadAgain(OTHER_PASSWORD)).toMatchObject({ state: 'wrongPassword' });
    expect(vault.server.vaultOf(vault.account).state).toBe('empty');
    const syncs = vi.spyOn(syncService, 'syncNow');
    expect((await uploadAgain(PASSWORD)).state).toBe('joined');
    expect(syncs).toHaveBeenCalledTimes(1);
    expect((await openAccount(vault.server, vault.account)).items.has(`note ${ID(1)}`)).toBe(true);
    expect(get(accountNeed)).toEqual({ kind: 'none' });
    expect((await syncRepository.getMetadata())?.account?.emptied).toBeUndefined();
  });

  it('leads to the password if another device has uploaded first', async () => {
    const vault = await emptied();
    await lookAtAccount();
    Object.assign(vault.server.vaultOf(vault.account), { state: 'ready', keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(OTHER_PASSWORD, undefined, 2) });
    expect((await uploadAgain(PASSWORD)).state).toBe('wrongPassword');
    expect(get(accountNeed)).toMatchObject({ kind: 'password' });
  });

  it('on a device of version 1, today\'s sync waits for the answer too', async () => {
    const world = await oldWorld();
    await putRows({ notes: [await oldNote(1, { needsSync: true })] });
    Object.assign(world.server.vaultOf(world.account), { state: 'empty' });
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'emptied', isPaused: false });
    world.server.requests = [];
    addMessages('de', { accountSync: { emptied: { title: 'Pausiert' } } });
    await locale.set('de');
    const ended = get(syncsEnded);
    expect(await syncService.syncNow()).toEqual({ success: false, error: 'Pausiert' });
    expect(asked(world)).toEqual([]);
    expect(get(syncsEnded)).toBe(ended + 1); // so that it is looked at whether another device has uploaded
  });

  it('on a device of version 1, an unlock sends no key before the answer, as it does to any other account', async () => {
    const world = await oldWorld();
    world.old.wrappedKey = null;
    const sentKeys = () => asked(world).filter(request => request === 'PUT /api/v1/auth/wrapped-key');
    onUnlocked(followUp);
    world.server.vaultOf(world.account).state = 'empty';
    await unlock(PASSWORD);
    await accountSeen();
    expect(get(accountNeed)).toMatchObject({ kind: 'emptied' });
    for (let n = 0; n < 3; n++) await lookAtAccount(); // longer than it takes
    expect(asked(world).filter(request => request.endsWith('/wrapped-key'))).toEqual([]);

    world.server.vaultOf(world.account).state = 'legacy';
    await unlock(PASSWORD);
    await vi.waitFor(() => expect(sentKeys()).toHaveLength(1));
    onUnlocked(undefined);
  });

  it('and goes on if the server no longer offers it, as nothing asks any more', async () => {
    const world = await oldWorld();
    await putRows({ notes: [await oldNote(1, { needsSync: true })] });
    Object.assign(world.server.vaultOf(world.account), { state: 'empty' });
    await lookAtAccount(PASSWORD);
    world.server.isSealedSyncOff = true;
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    world.server.requests = [];
    await syncService.syncNow();
    expect(asked(world)).not.toEqual([]);
  });
});

describe('a server that is behind, or too old', () => {
  it('one that was put back shows the way back, with the generation that it is to go above', async () => {
    const vault = await sealedWorld();
    await syncRepository.updateMetadata({});
    await changeGeneration(5);
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'behind', canDelete: true });
    expect(await generationToPass()).toBe(5);
    expect(vault.server.vaultOf(vault.account).generation).toBe(1);
  });

  it('one that was put back to before the upgrade takes no such deletion, so it isn\'t offered', async () => {
    const vault = await sealedWorld();
    Object.assign(vault.server.vaultOf(vault.account), { state: 'legacy', generation: 0 });
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'behind', canDelete: false });
    expect(await generationToPass()).toBeUndefined();
  });

  it('an account that was never sealed passes none, as the server would refuse that', async () => {
    await oldWorld();
    expect(await generationToPass()).toBeUndefined();
  });

  it('one that doesn\'t know the account any more needs updating', async () => {
    const vault = await sealedWorld();
    vault.server.before = async ({ path }) => path.startsWith('/api/v2') ? new Response('{}', { status: 401 })
      : path === '/api/v1/sync/status' ? new Response('{"clientId":"one"}') : undefined;
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'oldServer' });
  });

  async function changeGeneration(generation: number) {
    const { writeTogether, STORES } = await import('./db');
    const { deviceIn, putDeviceIn } = await import('./syncRepository');
    await writeTogether([STORES.SEALED_SYNC], async tx => putDeviceIn(tx, { ...(await deviceIn(tx))!, generation }));
  }
});

describe('the account\'s password', () => {
  const ofServer = (vault: JoinedVault, change: object) => Object.assign(vault.server.vaultOf(vault.account), change);

  it('is the same: nothing is said', async () => {
    await sealedWorld();
    await lookAtAccount(PASSWORD);
    expect(get(passwordCase)).toBeUndefined();
    expect(get(canReplaceKey)).toBe(true);
  });

  it.each([
    ['doesn\'t open with this one: no device is blamed for it', async () => ({ wrappedKey: await wrappedFor(OTHER_PASSWORD) }), 'cannotOpen'],
    ['is no key at all', async () => ({ wrappedKey: 'nonsense' }), 'damaged'],
  ])('%s', async (_name, change, found) => {
    const vault = await sealedWorld();
    ofServer(vault, { ...await change(), keyUpdatedAt: 'later' });
    await lookAtAccount(PASSWORD);
    expect(get(passwordCase)).toBe(found);
    // For as long as it is so, also without the password at hand
    forgetAccount();
    await lookAtAccount();
    expect(get(passwordCase)).toBe(found);

    expect(await useOwnPassword(OTHER_PASSWORD)).toBe('wrongPassword');
    expect(await useOwnPassword(PASSWORD)).toBe('done');
    expect(get(passwordCase)).toBeUndefined();
    await openAccount(vault.server, vault.account, PASSWORD);
  });

  it('is the same again at the next unlock, once the other device has changed it back', async () => {
    const vault = await sealedWorld();
    ofServer(vault, { wrappedKey: await wrappedFor(OTHER_PASSWORD), keyUpdatedAt: 'later' });
    await lookAtAccount(PASSWORD);
    ofServer(vault, { wrappedKey: await wrappedFor(PASSWORD), keyUpdatedAt: 'last' });
    await lookAtAccount(PASSWORD);
    expect(get(passwordCase)).toBeUndefined();
    expect((await syncRepository.getMetadata())?.account?.passwordCase).toBeUndefined();
  });

  it('is still the old one after a change that the server hasn\'t heard of, until it has', async () => {
    const vault = await sealedWorld();
    vault.server.before = async () => { throw new TypeError('offline'); };
    await changePassword(PASSWORD, OTHER_PASSWORD);
    await lookAtAccount();
    expect(get(isPasswordOwed)).toBe(true);
    vault.server.before = undefined;
    await syncService.syncNow();
    await lookAtAccount();
    expect(get(isPasswordOwed)).toBe(false);
  });

  it('isn\'t known, but this device made the key: it goes in with that, and gives the account its own', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    // The switch goes through, and then another device changes the password before this one is in
    world.server.after = async ({ path }, response) => {
      if (path !== '/api/v2/vault/next/commit' || !response.ok) return response;
      world.server.before = async () => { throw new TypeError('offline'); };
      const { generation } = world.server.vaultOf(world.account);
      Object.assign(world.server.vaultOf(world.account), { wrappedKey: await wrappedFor(OTHER_PASSWORD, undefined, generation), keyUpdatedAt: 'elsewhere' });
      throw new TypeError('the reply is lost');
    };
    await runMove({ purpose: 'upgrade', password: PASSWORD, sync: async () => {}, pace: { now: () => 0, wait: async () => {} } });
    expect(await syncRepository.isJoined()).toBe(false);
    world.server.before = undefined;
    expect(await lookAtAccount(PASSWORD)).toMatchObject({ kind: 'password', why: 'own', hasOwnKey: true });
    const syncs = vi.spyOn(syncService, 'syncNow');
    expect(await useOwnPassword(PASSWORD)).toBe('done');
    await vi.waitFor(() => expect(syncs).toHaveBeenCalledTimes(1));
    expect(await syncRepository.isJoined()).toBe(true);
    await openAccount(world.server, world.account, PASSWORD);
    expect(get(accountNeed)).toEqual({ kind: 'none' });
    expect(get(passwordCase)).toBeUndefined();
  });
});

it('a locked app shows nothing of the account', async () => {
  await oldWorld();
  await lookAtAccount(PASSWORD);
  forgetAccount();
  expect(get(accountNeed)).toEqual({ kind: 'none' });
});
