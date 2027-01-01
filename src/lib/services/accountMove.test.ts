/** An upgrade and a new key as the person goes through them: each answer that can come, and what is asked then */
import 'fake-indexeddb/auto';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FakeRequest } from '../../test/fakeSealedServer';
import { arrivesAfterJoining, oldNote, oldWorld, openAccount, plantBad, plantMuch, plantOld, quickPasswords, sealedWorld, wrappedOld } from '../../test/movingVault';
import { wrappedFor } from '../../test/oldVault';
import { OTHER_PASSWORD, PASSWORD, THIRD_PASSWORD } from '../../test/secrets';
import { closeVault, ID, type JoinedVault } from '../../test/sealedVault';
import { isLocked, notes, settings } from '../stores/appStore';
import { vaultReloads } from '../stores/storeHelpers';
import type { UserSettings } from '../types';
import {
  agreeToLeave, answerPassword, dismissMove, followUp, forgetMove, giveUp, moveView, replaceKeyWithNewPassword, seeToAccount, startMove, stopMove, whenIdle, type MoveView,
} from './accountMove';
import { changePassword, verifyUnlockPassword } from './initService';
import { accountNeed, forgetAccount, lookAtAccount, passwordCase, setWait } from './syncAccount';
import * as syncAccount from './syncAccount';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';

beforeEach(() => {
  quickPasswords();
  setWait(0);
  settings.set({ syncEnabled: true, sortOrder: 'recent' } as UserSettings);
  isLocked.set(false);
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
});
afterEach(async () => { forgetMove(); await whenIdle(); forgetAccount(); notes.set([]); await closeVault(); vi.restoreAllMocks(); });

const MOVE = '/api/v2/vault/next';
const isCommit = ({ path }: FakeRequest) => path === `${MOVE}/commit`;
const isItems = ({ path }: FakeRequest) => path === `${MOVE}/items`;
/** The move's next stop, whatever it runs through before that */
const until = async <Step extends MoveView['step']>(step: Step): Promise<Extract<MoveView, { step: Step }>> => {
  await vi.waitFor(() => {
    const view = get(moveView);
    if (view?.step !== step) throw new Error(`it is at ${JSON.stringify(view)}`);
  }, { timeout: 2000, interval: 2 });
  return get(moveView) as Extract<MoveView, { step: Step }>;
};
const settled = () => vi.waitFor(() => { expect(get(moveView)?.step).not.toBe('running'); }, { timeout: 2000, interval: 2 });
/** Agree to what is on the screen, and see what comes of it */
async function agreed(copyNotes = false): Promise<MoveView> {
  agreeToLeave({ copyNotes });
  await settled();
  return get(moveView)!;
}
const offline = async (): Promise<never> => { throw new TypeError('offline'); };
/** The answer to the commit gets lost, and then the connection is. @param isMade - Whether the server had switched */
function loseCommit({ server }: Pick<JoinedVault, 'server'>, isMade: boolean) {
  server.before = async request => {
    if (!isCommit(request)) return undefined;
    if (isMade) { server.after = async () => { server.before = offline; server.after = undefined; throw new TypeError('lost'); }; return undefined; }
    server.before = offline;
    throw new TypeError('lost');
  };
}
/** It tries for as long as that is of use, and the person has had enough */
async function stopWaiting(): Promise<MoveView> {
  await vi.waitFor(() => expect(get(moveView)).toMatchObject({ waiting: expect.anything() as object }));
  stopMove();
  return until('stopped');
}
/** Keep an answer back until the test lets it go */
function hold({ server }: Pick<JoinedVault, 'server'>, is: (request: FakeRequest) => boolean) {
  let go = () => {};
  const isHeld = new Promise<void>(arrived => {
    const let_go = new Promise<void>(resolve => { go = resolve; });
    server.before = async request => {
      if (!is(request)) return undefined;
      server.before = undefined;
      arrived();
      await let_go;
      return undefined;
    };
  });
  return { isHeld, go: () => go() };
}

it('a stop at a question is heard of if the account can\'t be looked at then, and ends nothing else', async () => {
  const world = await oldWorld();
  world.old.putKey(await wrappedOld(OTHER_PASSWORD));
  await startMove('upgrade', PASSWORD);
  await until('password');
  await whenIdle();
  vi.spyOn(syncAccount, 'lookAtAccount').mockRejectedValue(new Error('the storage is gone'));
  stopMove();
  await expect(whenIdle()).resolves.toBeUndefined();
  expect(console.error).toHaveBeenCalledWith(expect.stringContaining('[AccountMove]'), expect.objectContaining({ message: 'the storage is gone' }));
  expect(get(moveView)).toMatchObject({ step: 'stopped', reason: 'cancelled' });
});

describe('upgrading', () => {
  it('goes from the password to the end, and shows everything anew', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    await lookAtAccount();
    const reloads = get(vaultReloads);
    const seen: MoveView[] = [];
    const stopWatching = moveView.subscribe(view => { if (view) seen.push(view); });
    expect(await startMove('upgrade', PASSWORD)).toBe(true);
    expect(await until('done')).toEqual({ purpose: 'upgrade', step: 'done', leftBehind: 0 });
    stopWatching();
    expect(seen.some(view => view.step === 'running' && view.progress && view.progress.sent > 0)).toBe(true);
    expect(get(vaultReloads)).toBeGreaterThan(reloads);
    await vi.waitFor(() => expect(get(accountNeed)).toEqual({ kind: 'none' }));
    dismissMove();
    expect(get(moveView)).toBeNull();
  });

  it('brings what another device sent meanwhile soon after, and not only at the next change', async () => {
    const world = await oldWorld();
    arrivesAfterJoining(world);
    await startMove('upgrade', PASSWORD);
    await until('done');
    await vi.waitFor(() => expect(get(notes).map(({ id }) => id)).toContain(ID(700)));
  });

  it('sends what was written meanwhile soon after it was stopped, as the old account goes on', async () => {
    const world = await oldWorld();
    const { isHeld, go } = hold(world, ({ path }) => path.startsWith(MOVE));
    const syncs = vi.spyOn(syncService, 'syncNow');
    await startMove('upgrade', PASSWORD);
    await isHeld;
    stopMove();
    syncs.mockClear();
    go();
    await until('stopped');
    await whenIdle();
    expect(syncs).toHaveBeenCalledTimes(1);
  });

  it('begins nothing with a password that isn\'t this vault\'s', async () => {
    const world = await oldWorld();
    expect(await startMove('upgrade', OTHER_PASSWORD)).toBe(false);
    expect(get(moveView)).toBeNull();
    expect(world.server.requests).toEqual([]);
  });

  it('asks for the account\'s password where that is another, without calling this one wrong', async () => {
    const world = await oldWorld();
    world.old.putKey(await wrappedOld(OTHER_PASSWORD));
    await startMove('upgrade', PASSWORD);
    expect(await until('password')).toMatchObject({ whose: 'account', wasWrong: false });
    await answerPassword(THIRD_PASSWORD);
    await vi.waitFor(() => expect(get(moveView)).toMatchObject({ step: 'password', wasWrong: true }));
    await answerPassword(OTHER_PASSWORD);
    expect(await until('done')).toMatchObject({ passwordDiffers: true });
    expect(get(passwordCase)).toBe('changedElsewhere');
  });

  it('calls this vault\'s password wrong where the account\'s other one was asked for, and not only asks again', async () => {
    const world = await oldWorld();
    world.old.putKey(await wrappedOld(OTHER_PASSWORD));
    await startMove('upgrade', PASSWORD);
    await until('password');
    await answerPassword(PASSWORD);
    await settled();
    expect(get(moveView)).toMatchObject({ step: 'password', whose: 'account', wasWrong: true });
    await answerPassword(OTHER_PASSWORD);
    await until('done');
  });

  it('asks before it leaves anything behind, and marks what is new when the list has grown', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await startMove('upgrade', PASSWORD);
    const first = await until('agree');
    expect(first.fresh).toBeNull();
    await plantOld(world, { notes: [await oldNote(70, { createdAt: 'then', modifiedAt: 'one day' })] });
    const isNew = (view: MoveView) => view.step === 'agree' ? view.items.filter(({ name }) => view.fresh!.has(name)).map(({ id }) => id) : [];
    expect(isNew(await agreed())).toEqual([ID(70)]);
    // A file that no note names is found only as the server asks for it
    const last = await agreed();
    expect(isNew(last)).toEqual([ID(62)]);
    expect(await agreed()).toEqual({ purpose: 'upgrade', step: 'done', leftBehind: (last as Extract<MoveView, { step: 'agree' }>).items.length });
  });

  it('keeps the notes that can have another id as copies, if the person says so', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await startMove('upgrade', PASSWORD);
    expect((await until('agree')).items.some(({ canCopy }) => canCopy)).toBe(true);
    while ((await agreed(true)).step === 'agree');
    expect(get(moveView)?.step).toBe('done');
    expect(get(notes).filter(({ content }) => content.startsWith('# Kept'))).toHaveLength(1);
  });

  it('can be stopped, and then waits for the person, also after an unlock', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    const { isHeld, go } = hold(world, isItems);
    await startMove('upgrade', PASSWORD);
    await isHeld;
    stopMove();
    expect(get(moveView)).toMatchObject({ step: 'running', isStopping: true });
    go();
    expect(await until('stopped')).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'cancelled', isKept: true });
    await vi.waitFor(() => expect(get(accountNeed)).toEqual({ kind: 'unfinished', purpose: 'upgrade' }));
    dismissMove();

    await followUp(PASSWORD);
    expect(get(moveView)).toBeNull();
    expect(world.server.vaultOf(world.account).state).toBe('legacy');
    await startMove('upgrade', PASSWORD);
    await until('done');
  });

  it('goes on by itself after the app was closed in the middle', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    const { isHeld, go } = hold(world, isItems);
    await startMove('upgrade', PASSWORD);
    await isHeld;
    forgetMove(); // as it locks
    go();
    expect(get(moveView)).toBeNull();
    await vi.waitFor(async () => expect(await alone(async () => true)).toBe(true));

    await followUp(PASSWORD);
    await until('done');
    expect(await syncRepository.isJoined()).toBe(true);
  });

  it('goes on after the unlock if the app locked itself in the middle, as its screen says', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    const { isHeld, go } = hold(world, isItems);
    await startMove('upgrade', PASSWORD);
    await isHeld;
    forgetMove(); // what a lock calls
    go();
    await whenIdle();
    expect(get(moveView)).toBeNull();
    await followUp(PASSWORD);
    await until('done');
  });

  it('says that it is done if the app was closed just as the server switched', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    world.server.after = async (request, response) => {
      if (!isCommit(request) || !response.ok) return undefined;
      world.server.before = async () => { throw new TypeError('offline'); };
      world.server.after = undefined;
      throw new TypeError('the window is closed');
    };
    await startMove('upgrade', PASSWORD);
    await vi.waitFor(() => expect(world.server.vaultOf(world.account).state).toBe('ready'));
    forgetMove();
    await whenIdle();
    world.server.before = undefined;
    await followUp(PASSWORD);
    expect(get(moveView)).toEqual({ purpose: 'upgrade', step: 'done', leftBehind: 0 });
  });

  /** The server refuses everything that is uploaded for the move */
  const refuseItems = (world: Pick<JoinedVault, 'server'>, status: number, code: string) => {
    world.server.before = async request => isItems(request) ? new Response(JSON.stringify({ error: 'no', code }), { status }) : undefined;
  };
  it.each([
    ['a full account', 507, 'storage_quota_exceeded', 'overQuota'],
    ['an account that was disabled', 403, 'account_disabled', 'disabled'],
  ])('stopped by %s, it waits for the person, and an unlock doesn\'t begin it again', async (_name, status, code, reason) => {
    const world = await oldWorld();
    await plantMuch(world);
    refuseItems(world, status, code);
    await startMove('upgrade', PASSWORD);
    expect(await until('stopped')).toMatchObject({ reason });
    await whenIdle();
    dismissMove();
    forgetMove();
    world.server.before = undefined;

    await followUp(PASSWORD);
    await whenIdle();
    expect(get(moveView)).toBeNull();
    expect(get(accountNeed)).toMatchObject({ kind: 'unfinished' });
    expect(world.server.vaultOf(world.account).state).toBe('legacy');
    await startMove('upgrade', PASSWORD);
    await until('done');
  });

  it('can be given up, and then everything is as it was', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await startMove('upgrade', PASSWORD);
    await until('agree');
    stopMove();
    await until('stopped');
    await giveUp();
    await until('gaveUp');
    expect(get(accountNeed)).toMatchObject({ kind: 'upgrade' });
    expect(await syncRepository.getMove()).toBeUndefined();
    expect(world.server.vaultOf(world.account).move).toBeNull();
  });

  it('waits for a sync of another window', async () => {
    await oldWorld();
    let end = () => {};
    const other = alone(() => new Promise<void>(resolve => { end = resolve; }));
    await startMove('upgrade', PASSWORD);
    await new Promise(resolve => setTimeout(resolve, 5));
    end();
    await other;
    await until('done');
  });

  it('says so when the server doesn\'t allow it', async () => {
    const world = await oldWorld();
    world.server.isSealedSyncOff = true;
    await startMove('upgrade', PASSWORD);
    expect(await until('stopped')).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'switchedOff' }); // nothing was prepared that could be kept
  });

  it('says nothing of what was switched if another window has done it already', async () => {
    const world = await oldWorld();
    await startMove('upgrade', PASSWORD);
    await until('done');
    await whenIdle();
    dismissMove();
    await startMove('upgrade', PASSWORD);
    expect(await until('stopped')).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'alreadyMoved' });
    expect(world.server.vaultOf(world.account).state).toBe('ready');
  });

  it('never says that the account isn\'t switched once it is, whatever keeps this device from following', async () => {
    const world = await oldWorld();
    world.server.after = async (request, response) => {
      if (!isCommit(request) || !response.ok) return undefined;
      world.server.after = undefined;
      await changePassword(PASSWORD, OTHER_PASSWORD);
      return undefined;
    };
    await startMove('upgrade', PASSWORD);
    expect(await until('password')).toMatchObject({ whose: 'vault' });
    stopMove();
    expect(await until('stopped')).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'cancelled', isDone: true });
  });

  it('shows the copies that it stored before it was stopped', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await startMove('upgrade', PASSWORD);
    await until('agree');
    world.server.before = async request => isItems(request) || isCommit(request) ? new Response(JSON.stringify({ error: 'no', code: 'account_disabled' }), { status: 403 }) : undefined;
    await agreed(true);
    await settled();
    expect(get(moveView)).toMatchObject({ step: 'stopped' });
    expect(get(notes).filter(({ content }) => content.startsWith('# Kept'))).toHaveLength(1);
  });

  it('says how much room it took of a full account', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    world.server.before = async request => request.path.startsWith(`${MOVE}/blobs/`)
      ? new Response(JSON.stringify({ error: 'full', code: 'storage_quota_exceeded' }), { status: 507 }) : undefined;
    await startMove('upgrade', PASSWORD);
    expect(await until('stopped')).toMatchObject({ reason: 'overQuota', copyBytes: expect.any(Number) });
  });

  it('never says that nothing has changed while that isn\'t known', async () => {
    const world = await oldWorld();
    world.server.after = async (request, response) => {
      if (!isCommit(request) || !response.ok) return undefined;
      world.server.before = async () => { throw new TypeError('offline'); };
      return new Response('{}', { status: 500, headers: { 'Retry-After': '3600' } });
    };
    await startMove('upgrade', PASSWORD);
    await vi.waitFor(() => expect(get(moveView)).toMatchObject({ waiting: { seconds: 3600 } }));
    stopMove();
    await settled();
    expect(get(moveView)).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'cancelled', mayBeDone: true });
    await whenIdle();
    expect(get(accountNeed)).toEqual({ kind: 'unfinished', purpose: 'upgrade', mayBeDone: true });
  });

  it('nor after a restart, nor as it can\'t be given up', async () => {
    const world = await oldWorld();
    loseCommit(world, false);
    await startMove('upgrade', PASSWORD);
    await stopWaiting();
    await whenIdle();
    forgetMove();
    forgetAccount(); // the app starts again
    world.server.before = undefined;
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'unfinished', purpose: 'upgrade', mayBeDone: true });
    world.server.before = offline;
    const isOver = giveUp();
    expect(await stopWaiting()).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'cancelled', mayBeDone: true, wasGivingUp: true });
    await isOver;
    world.server.before = undefined;
    await giveUp();
    expect(get(moveView)).toMatchObject({ step: 'gaveUp' });
  });

  it('nor as this device can\'t read its own storage after the commit', async () => {
    const world = await oldWorld();
    world.server.after = async (request, response) => {
      if (isCommit(request) && response.ok) vi.spyOn(syncRepository, 'getMove').mockRejectedValue(new Error('storage'));
      return undefined;
    };
    await startMove('upgrade', PASSWORD);
    expect(await until('stopped')).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'failed', mayBeDone: true });
    await whenIdle();
  });

  it('is done if it is, though the notes can\'t be shown anew at that moment', async () => {
    await oldWorld();
    vi.spyOn(vaultReloads, 'update').mockImplementation(() => { throw new Error('storage'); });
    await startMove('upgrade', PASSWORD);
    await settled();
    expect(get(moveView)).toMatchObject({ step: 'done' });
  });

  it('says what stayed behind, also if only the next unlock finds out that it is done', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    await plantBad(world);
    await startMove('upgrade', PASSWORD);
    await until('agree');
    const view = await agreed(); // the server names a file that no note does
    if (view.step !== 'agree') throw new Error(`it is at ${JSON.stringify(view)}`);
    loseCommit(world, true);
    agreeToLeave({ copyNotes: false });
    await vi.waitFor(() => expect(get(moveView)).toMatchObject({ waiting: expect.anything() as object }));
    forgetMove();
    await whenIdle();
    forgetAccount(); // the app was closed there, and starts again
    world.server.before = undefined;
    await followUp(PASSWORD);
    await whenIdle();
    expect(view.items.length).toBeGreaterThan(0);
    expect(get(moveView)).toMatchObject({ step: 'done', leftBehind: view.items.length });
  });

  it('isn\'t given up if the server had switched', async () => {
    const world = await oldWorld();
    loseCommit(world, true);
    await startMove('upgrade', PASSWORD);
    await stopWaiting();
    await whenIdle();
    world.server.before = undefined;
    await giveUp();
    expect(get(moveView)).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'committed', isDone: true });
    expect(world.server.vaultOf(world.account).state).toBe('ready');
  });

  it('can be stopped while it is given up, which isn\'t called upgrading, and then doesn\'t go on by itself', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await startMove('upgrade', PASSWORD);
    await until('agree');
    forgetMove(); // closed there, and not stopped
    await lookAtAccount();
    world.server.before = offline;
    const isOver = giveUp();
    await vi.waitFor(() => expect(get(moveView)).toMatchObject({ step: 'givingUp', waiting: expect.anything() as object }));
    expect(get(moveView)).not.toHaveProperty('isStopping');
    stopMove();
    await isOver;
    expect(get(moveView)).toEqual({ purpose: 'upgrade', step: 'stopped', reason: 'cancelled', isKept: true, wasGivingUp: true });
    dismissMove();
    world.server.before = undefined;
    await followUp(PASSWORD);
    expect(get(moveView)).toBeNull();
    expect(get(accountNeed)).toMatchObject({ kind: 'unfinished' });
  });
});

it.each<[string, () => void]>([
  ['what was begun can\'t be read', () => { vi.spyOn(syncRepository, 'getMove').mockRejectedValue(new Error('storage')); }],
  ['the answer can\'t be stored', () => { vi.spyOn(syncRepository, 'changeAccountNotes').mockRejectedValue(new Error('storage')); }],
])('giving up comes to an end that is told, though the device\'s storage fails: %s', async (_name, fail) => {
  const world = await oldWorld();
  await plantBad(world);
  await startMove('upgrade', PASSWORD);
  await until('agree');
  stopMove();
  await whenIdle();
  dismissMove();
  fail();
  await giveUp();
  expect(get(moveView)).toMatchObject({ purpose: 'upgrade', step: 'stopped', reason: 'failed', wasGivingUp: true });
  expect(get(accountNeed)).toMatchObject({ kind: 'unfinished' }); // so that it can be tried again
  vi.restoreAllMocks();
  await giveUp();
  expect(get(moveView)).toMatchObject({ step: 'gaveUp' });
});

it('what was given up stays so, though the device can\'t note that it is over', async () => {
  const world = await oldWorld();
  await plantBad(world);
  await startMove('upgrade', PASSWORD);
  await until('agree');
  stopMove();
  await whenIdle();
  const change = syncRepository.changeAccountNotes.bind(syncRepository);
  vi.spyOn(syncRepository, 'changeAccountNotes').mockImplementationOnce(change).mockRejectedValueOnce(new Error('storage')).mockImplementation(change);
  await giveUp();
  expect(get(moveView)).toMatchObject({ step: 'gaveUp' });
  expect(await syncRepository.getMove()).toBeUndefined();
});

describe('another device is at work', () => {
  it.each([['two minutes', 2, false], ['twenty minutes', 20, true]])('and was heard of %s ago', async (_name, minutes, canTakeOver) => {
    const world = await oldWorld();
    world.server.beginMove(world.server.account(world.account));
    world.server.forgetActivity(world.account, minutes * 60_000);
    await startMove('upgrade', PASSWORD);
    expect(await until('elsewhere')).toMatchObject({ device: expect.stringContaining('Device'), canTakeOver });
    if (!canTakeOver) return;
    await startMove('upgrade', PASSWORD, { takeOver: true });
    await until('done');
  });

  it('and isn\'t on the account any more: nobody has to wait for it', async () => {
    const world = await oldWorld();
    world.server.before = async ({ method, path }) => method === 'POST' && path === MOVE
      ? new Response(JSON.stringify({ error: 'no', code: 'move_in_progress', device: null, lastActivity: new Date().toISOString() }), { status: 409 }) : undefined;
    await startMove('upgrade', PASSWORD);
    expect(await until('elsewhere')).toMatchObject({ device: null, canTakeOver: true });
  });

  it('and takes over from this one', async () => {
    const world = await oldWorld();
    await plantMuch(world);
    const { isHeld, go } = hold(world, isItems);
    await startMove('upgrade', PASSWORD);
    await isHeld;
    world.server.forgetActivity(world.account);
    world.server.beginMove(world.server.account(world.account), true);
    go();
    expect((await until('lost')).device).toContain('Device');
  });
});

describe('replacing the key', () => {
  it('with the password of now', async () => {
    const vault = await sealedWorld();
    await startMove('replaceKey', PASSWORD);
    await until('done');
    expect(vault.server.vaultOf(vault.account).generation).toBe(2);
    await openAccount(vault.server, vault.account, PASSWORD);
  });

  it('with a new one, which unlocks this device from then on as well', async () => {
    const vault = await sealedWorld();
    await replaceKeyWithNewPassword(PASSWORD, OTHER_PASSWORD);
    await until('done');
    await openAccount(vault.server, vault.account, OTHER_PASSWORD);
    expect(await verifyUnlockPassword(OTHER_PASSWORD)).toBe(true);
    expect(get(passwordCase)).toBeUndefined();
  });

  it('with a new one, closed in the middle: it goes on with that and never with the old', async () => {
    const vault = await sealedWorld();
    const { isHeld, go } = hold(vault, isItems);
    await replaceKeyWithNewPassword(PASSWORD, OTHER_PASSWORD);
    await isHeld;
    forgetMove();
    go();
    await vi.waitFor(async () => expect(await alone(async () => true)).toBe(true));
    await followUp(OTHER_PASSWORD);
    await until('done');
    await openAccount(vault.server, vault.account, OTHER_PASSWORD);
  });

  it('with a new one, and it doesn\'t come to it: nobody goes back to the old one in good faith', async () => {
    const { server } = await sealedWorld();
    server.isSealedSyncOff = true;
    await replaceKeyWithNewPassword(PASSWORD, OTHER_PASSWORD);
    expect(await until('stopped')).toEqual({ purpose: 'replaceKey', step: 'stopped', reason: 'switchedOff', passwordChanged: true });
    expect(await verifyUnlockPassword(PASSWORD)).toBe(false);
  });

  it.each<[string, () => void]>([
    ['changing it', () => { vi.spyOn(syncRepository, 'isJoined').mockRejectedValueOnce(new Error('storage')); }],
    ['showing whose password it is', () => { vi.spyOn(syncRepository, 'getSealedDevice').mockRejectedValue(new Error('storage')); }],
  ])('with a new one, and the device fails right after the change, at %s: that it has changed is said all the same', async (_where, fail) => {
    await sealedWorld();
    fail();
    vi.spyOn(syncRepository, 'changeAccountNotes').mockRejectedValue(new Error('storage'));
    await replaceKeyWithNewPassword(PASSWORD, OTHER_PASSWORD);
    expect(await until('stopped')).toMatchObject({ purpose: 'replaceKey', reason: 'failed', passwordChanged: true });
    await whenIdle();
    vi.mocked(syncRepository.changeAccountNotes).mockRestore();
    expect(await verifyUnlockPassword(OTHER_PASSWORD)).toBe(true);
  });

  it('with a new one that is refused, which changes nothing and is the dialogue\'s to say', async () => {
    await sealedWorld();
    await expect(replaceKeyWithNewPassword(THIRD_PASSWORD, OTHER_PASSWORD)).rejects.toThrow('Incorrect password');
    expect(get(moveView)).toBeNull();
  });

  it('with a new one that is then stopped at a question, too', async () => {
    const world = await sealedWorld();
    world.server.beginMove(world.server.account(world.account));
    await replaceKeyWithNewPassword(PASSWORD, OTHER_PASSWORD);
    expect(await until('elsewhere')).toMatchObject({ passwordChanged: true });
  });

  it('where the account has another password by now', async () => {
    const vault = await sealedWorld();
    Object.assign(vault.server.vaultOf(vault.account), { wrappedKey: await wrappedFor(OTHER_PASSWORD), keyUpdatedAt: 'later' });
    await startMove('replaceKey', PASSWORD);
    expect(await until('password')).toMatchObject({ whose: 'account', wasWrong: false });
    await answerPassword(OTHER_PASSWORD);
    await until('done');
    await openAccount(vault.server, vault.account, OTHER_PASSWORD);
    expect(get(passwordCase)).toBe('changedElsewhere');
  });
});

it('closing the window is asked about once while it runs, and not after', async () => {
  const world = await oldWorld();
  await plantMuch(world);
  const { isHeld, go } = hold(world, isItems);
  const isAsked = () => !window.dispatchEvent(new Event('beforeunload', { cancelable: true }));
  expect(isAsked()).toBe(false);
  await startMove('upgrade', PASSWORD);
  await isHeld;
  expect(isAsked()).toBe(true);
  expect(isAsked()).toBe(false);
  go();
  await settled();
  expect(isAsked()).toBe(false);
});

it('the first sync of a device of version 1 waits until the account was looked at, and that of one in the account doesn\'t', async () => {
  const world = await oldWorld();
  const { isHeld, go } = hold(world, ({ path }) => path === '/api/v2/vault');
  let isOver = false;
  const seen = seeToAccount().then(() => { isOver = true; });
  await isHeld;
  await new Promise(resolve => setTimeout(resolve, 5));
  expect(isOver).toBe(false);
  go();
  await seen;
  await closeVault();

  const joined = await sealedWorld();
  const answer = hold(joined, ({ path }) => path === '/api/v2/vault');
  await seeToAccount();
  answer.go();
  await lookAtAccount(); // in line behind the look that nobody waited for
});
