/** An upgrade and a new key as the person goes through them: each answer that can come, and what is asked then */
import 'fake-indexeddb/auto';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FakeRequest } from '../../test/fakeSealedServer';
import { oldNote, oldWorld, openAccount, plantBad, plantMuch, plantOld, quickPasswords, sealedWorld, wrappedOld } from '../../test/movingVault';
import { wrappedFor } from '../../test/oldVault';
import { OTHER_PASSWORD, PASSWORD, THIRD_PASSWORD } from '../../test/secrets';
import { closeVault, ID, type JoinedVault } from '../../test/sealedVault';
import { isLocked, notes, settings } from '../stores/appStore';
import { vaultReloads } from '../stores/storeHelpers';
import type { UserSettings } from '../types';
import {
  agreeToLeave, answerPassword, dismissMove, followUp, forgetMove, giveUp, moveView, replaceKeyWithNewPassword, startMove, stopMove, whenIdle, type MoveView,
} from './accountMove';
import { verifyUnlockPassword } from './initService';
import { accountNeed, forgetAccount, lookAtAccount, passwordCase, setWait } from './syncAccount';
import { alone } from './syncLock';
import { syncRepository } from './syncRepository';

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
    expect(await until('stopped')).toMatchObject({ reason: 'cancelled' });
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
    expect(await until('stopped')).toMatchObject({ reason: 'switchedOff' });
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
    expect(get(moveView)).toMatchObject({ step: 'stopped', mayBeDone: true });
  });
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
