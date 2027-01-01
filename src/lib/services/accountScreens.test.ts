/** What the app says about the account, and where: shown when, gone when, and what each button starts */
import 'fake-indexeddb/auto';
import { get } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('../utils/toast.svelte', () => ({ toast: { error: vi.fn() } }));

import { lookUpText } from '../../test/texts';
import { isLocked, syncsEnded, syncStopped } from '../stores/appStore';
import type { MoveView } from './accountMove';
import { moveView } from './accountMove';
import {
  accountDialog, act, cardsOf, closeDialog, followSync, forgetScreens, groupsOf, openElsewhere, quarterOf, sayOf, settingsCards, topCard, type AccountState, type Card,
} from './accountScreens';
import { keyManager } from './keyManager';
import type { LeftItem } from './sealedMove';
import * as syncAccount from './syncAccount';
import { accountNeed, forgetAccount, type AccountNeed, type UploadAnswer } from './syncAccount';
import { syncRepository } from './syncRepository';
import { toast } from '../utils/toast.svelte';

const QUIET: AccountState = { move: null, join: null, need: { kind: 'none' }, stopped: null, isPasswordOwed: false, outOfStep: 0 };
const upgrade = (isNew: boolean): AccountNeed => ({ kind: 'upgrade', isNew, neverSynced: false });
const password = (over: object = {}): AccountNeed => ({ kind: 'password', why: 'upgraded', isIn: false, hasOwnKey: false, ...over });
const deeds = (cards: Card[]) => cards.map(({ id, deeds: all }) => [id, ...all.map(({ deed }) => deed)].join(' '));
const wordsOf = (cards: Card[]) => cards.flatMap(({ title, body, deeds: all }) => [title, ...body, ...all.map(({ label }) => ({ key: label, values: undefined }))]);

afterEach(() => { forgetScreens(); forgetAccount(); moveView.set(null); isLocked.set(true); vi.restoreAllMocks(); vi.clearAllMocks(); });

const CASES: [string, Partial<AccountState>, string[], string[]][] = [
  ['nothing to say', {}, [], []],
  ['an upgrade, the first time', { need: upgrade(true) }, ['need later upgrade'], ['need upgrade']],
  ['an upgrade, after "Later"', { need: upgrade(false) }, [], ['need upgrade']],
  ['an upgrade that the server insists on', { need: upgrade(false), stopped: { reason: 'updateRequired' } }, ['need upgrade'], ['need upgrade']],
  ['a move that was stopped', { need: { kind: 'unfinished', purpose: 'replaceKey' } }, ['need carryOn'], ['need carryOn']],
  ['a move that may have gone through', { need: { kind: 'unfinished', purpose: 'upgrade', mayBeDone: true } }, ['need carryOn'], ['need carryOn']],
  ['a move that is given up', { move: { purpose: 'upgrade', step: 'givingUp' } }, ['move move'], ['move move']],
  ['the account was upgraded elsewhere', { need: password(), stopped: { reason: 'needsKey' } }, ['need password'], ['need password']],
  ['a joining that runs', { join: { step: 'joining', progress: { read: 2, of: 5 } }, need: password(), passwordCase: 'changedElsewhere' }, ['join password'], ['join password']],
  ['a joining that is over, and was hidden', { join: { step: 'done', tone: 'success', text: { key: 'accountSync.join.done' } } }, ['join dismissJoin'], ['join dismissJoin']],
  ['a joining that was hidden, and goes on with the next sync', { join: { step: 'done', tone: 'info', text: { key: 'accountSync.join.goesOn' } }, stopped: { reason: 'offline' } }, ['join dismissJoin'], ['join dismissJoin', 'stopped']],
  ['a joining that couldn\'t be finished', { need: password({ trouble: 'offline' }) }, ['need password'], ['need password']],
  ['the key was replaced', { need: password({ why: 'replaced' }) }, ['need password'], ['need password']],
  ['this device made the key', { need: password({ why: 'own' }) }, ['need password'], ['need password']],
  ['an emptied server', { need: { kind: 'emptied', isPaused: false }, stopped: { reason: 'serverEmpty' } }, ['need keepPaused upload'], ['need keepPaused upload']],
  ['an emptied server, paused', { need: { kind: 'emptied', isPaused: true }, stopped: { reason: 'serverEmpty' } }, [], ['need upload']],
  ['a server that was put back', { need: { kind: 'behind', canDelete: true }, stopped: { reason: 'lowerGeneration' } }, ['need settings'], ['need']],
  ['a server put back to before the upgrade', { need: { kind: 'behind', canDelete: false } }, ['need settings'], ['need']],
  ['a server that is too old', { need: { kind: 'oldServer' }, stopped: { reason: 'oldServer' } }, [], ['need']],
  ['this app is too old', { stopped: { reason: 'updateRequired' } }, ['stopped dismissStop settings'], ['stopped']],
  ['the device was removed', { stopped: { reason: 'revoked' } }, ['stopped dismissStop settings'], ['stopped']],
  ['a full account', { stopped: { reason: 'overQuota' } }, ['stopped dismissStop settings'], ['stopped']],
  ['no connection', { stopped: { reason: 'offline' } }, [], ['stopped']],
  ['another window syncs', { stopped: { reason: 'alreadySyncing' } }, [], []],
  ['another password', { passwordCase: 'changedElsewhere' }, [], ['passwordCase samePassword']],
  ['a damaged key', { passwordCase: 'damaged', isPasswordOwed: true }, [], ['passwordCase samePassword', 'owed']],
  ['things that aren\'t in step', { outOfStep: 3 }, [], ['outOfStep health']],
  ['the same after a sync that stopped, which isn\'t called synced', { outOfStep: 3, stopped: { reason: 'revoked' } }, ['stopped dismissStop settings'], ['stopped']],
  ['an upgrade that another device has begun', { need: { kind: 'upgrade', isNew: true, neverSynced: false, begunBy: 'Phone' } }, ['need later upgrade'], ['need upgrade']],
  ['a move that runs', { move: { purpose: 'upgrade', step: 'running' }, need: { kind: 'unfinished', purpose: 'upgrade' } }, ['move move'], ['move move']],
  ['a move that is over', { move: { purpose: 'replaceKey', step: 'done', leftBehind: 0 } }, ['move move'], ['move move']],
  ['a move that was given up', { move: { purpose: 'upgrade', step: 'gaveUp' } }, ['move dismissMove'], ['move dismissMove']],
];

describe('the cards at the top and in the settings', () => {
  it.each(CASES)('%s', (_name, over, top, settings) => {
    const state = { ...QUIET, ...over };
    expect(deeds(cardsOf(state, 'top'))).toEqual(top);
    expect(deeds(cardsOf(state, 'settings'))).toEqual(settings);
    for (const { key, values = {} } of wordsOf([...cardsOf(state, 'top'), ...cardsOf(state, 'settings')])) {
      const text = lookUpText(key);
      expect(text, key).toBeTruthy();
      // Every blank in the text is filled in
      expect([...text!.matchAll(/\{(\w+)\}/g)].map(([, name]) => name).sort(), key).toEqual(Object.keys(values).sort());
    }
  });

  it.each([
    [{ purpose: 'upgrade', step: 'password', whose: 'account', wasWrong: false }],
    [{ purpose: 'upgrade', step: 'agree', items: [], fresh: null }],
    [{ purpose: 'upgrade', step: 'elsewhere', device: null, canTakeOver: false }],
    [{ purpose: 'upgrade', step: 'lost', device: null }],
    [{ purpose: 'upgrade', step: 'stopped', reason: 'offline' }],
  ] satisfies [MoveView][])('a move at %j is shown again by its card', move => {
    const [card] = cardsOf({ ...QUIET, move }, 'top');
    expect(card.deeds.map(({ deed }) => deed)).toEqual(['move']);
    expect(lookUpText(card.title.key)).toBeTruthy();
  });
});

it('a card for a move that may have gone through says so, and one for a password that has changed does too', () => {
  const words = (over: Partial<AccountState>) => wordsOf(cardsOf({ ...QUIET, ...over }, 'top')).map(({ key }) => key);
  const uncertain = words({ need: { kind: 'unfinished', purpose: 'upgrade', mayBeDone: true } });
  expect(uncertain).toEqual(expect.arrayContaining(['accountSync.move.uncertainTitle', 'accountSync.move.uncertain']));
  expect(uncertain).not.toContain('accountSync.move.unfinishedUpgrade');
  expect(words({ move: { purpose: 'replaceKey', step: 'stopped', reason: 'offline', passwordChanged: true } })).toContain('accountSync.move.passwordChanged');
});

describe('the buttons', () => {
  it('open their dialogue, which takes the card away while it is open', async () => {
    accountNeed.set(password());
    await act('password');
    expect(get(accountDialog)).toBe('password');
    expect(get(topCard)).toBeUndefined();
    expect(get(settingsCards)).toHaveLength(1);
  });

  it('close the card of a reason until there is another', async () => {
    syncStopped.set({ reason: 'revoked' });
    await act('dismissStop');
    expect(get(topCard)).toBeUndefined();
    syncStopped.set({ reason: 'overQuota' });
    expect(get(topCard)?.id).toBe('stopped');
  });

  it.each<[string, 'later' | 'keepPaused', AccountNeed, string]>([
    ['"Later"', 'later', upgrade(true), 'need later upgrade'],
    ['"Keep sync paused"', 'keepPaused', { kind: 'emptied', isPaused: false }, 'need keepPaused upload'],
  ])('%s that the device can\'t store is told as an error, and the question stays', async (_name, deed, need, asked) => {
    vi.spyOn(keyManager, 'isLocked').mockReturnValue(false);
    vi.spyOn(syncRepository, 'getMetadata').mockRejectedValue(new Error('the storage is closed'));
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    accountNeed.set(need);
    await act(deed);
    expect(toast.error).toHaveBeenCalledOnce();
    expect(toast.error).toHaveBeenCalledWith(lookUpText('accountSync.stop.failed.title'));
    expect(log).toHaveBeenCalledOnce();
    expect(deeds([get(topCard)!])).toEqual([asked]);
  });

  it('send to the settings and to Vault Health', async () => {
    await act('settings');
    expect(get(openElsewhere)).toBe('settings');
    await act('health');
    expect(get(openElsewhere)).toBe('health');
  });
});

describe('what is said after a password', () => {
  it.each([
    ['in, with one password', { state: 'joined', sync: {} }, { isOver: true, tone: 'success', text: { key: 'accountSync.join.done' } }],
    ['in, with two', { state: 'joined', sync: {}, passwordDiffers: true }, { isOver: true, tone: 'success', text: { key: 'accountSync.join.doneDiffers' } }],
    ['wrong, and nothing has changed', { state: 'wrongPassword', isIn: false }, { isOver: false, wrong: 'accountSync.join.wrong' }],
    ['wrong, though the device is in under the key of before', { state: 'wrongPassword', isIn: true }, { isOver: false, wrong: 'accountSync.join.wrong' }],
    ['another key by now', { state: 'needsPassword', isIn: false }, { isOver: false, wrong: 'accountSync.join.almost' }],
    ['the rest comes with the next sync', { state: 'stopped', reason: 'offline', isIn: true, isInNow: true }, { isOver: true, tone: 'info', text: { key: 'accountSync.join.goesOn' } }],
    ['stopped, and it has only the key of before', { state: 'stopped', reason: 'offline', isIn: true }, { isOver: false, stop: 'offline' }],
    ['stopped, and it has the key itself', { state: 'stopped', reason: 'offline', isIn: true, hasOwnKey: true }, { isOver: false, stop: 'offline' }],
    ['stopped before anything', { state: 'stopped', reason: 'busy', isIn: false }, { isOver: false, stop: 'busy' }],
    ['another window syncs', { state: 'syncIsRunning', isIn: false }, { isOver: false, stop: 'alreadySyncing' }],
  ])('%s', (_name, result, said) => expect(sayOf(result as UploadAnswer)).toEqual(said));
  it.each([false, true])('a wrong one for this device is called that, in the account or not: %s', isIn =>
    expect(sayOf({ state: 'wrongPassword', isIn }, 'vault')).toEqual({ isOver: false, wrong: 'accountSync.join.wrongHere' }));
});

describe('what can\'t be converted', () => {
  const item = (id: string, over: Partial<LeftItem> = {}): LeftItem => ({ name: id, entry: id, kind: 'note', id, reason: 'badId', isHeldHere: false, ...over });
  const items = [item('bare'), item('gone', { isGone: true, isHeldHere: true }), item('here', { isHeldHere: true }), item('copy', { canCopy: true, isHeldHere: true }), item('copied', { copiedTo: 'x' })];
  it.each([['upgrade', 'oldOnly'], ['replaceKey', 'lost']] as const)('is told by what becomes of it: %s', (purpose, worst) =>
    expect(groupsOf(items, purpose).map(({ fate, items: some }) => [fate, ...some.map(({ id }) => id)])).toEqual([
      [worst, 'bare'], ['copy', 'copy', 'copied'], ['here', 'here'], ['gone', 'gone'],
    ]));
});

it('a dialogue that ends late doesn\'t close another one', () => {
  accountDialog.set('move');
  closeDialog('password', 'samePassword');
  expect(get(accountDialog)).toBe('move');
  closeDialog('move');
  expect(get(accountDialog)).toBeNull();
});

describe('a sync that stops over the account has it looked at', () => {
  it('once for each reason, and not while the app is locked', () => {
    const look = vi.spyOn(syncAccount, 'lookAtAccount').mockResolvedValue({ kind: 'none' });
    isLocked.set(true);
    const end = followSync();
    syncStopped.set({ reason: 'needsKey' });
    expect(look).not.toHaveBeenCalled();
    isLocked.set(false);
    syncStopped.set(null);
    syncStopped.set({ reason: 'needsKey' });
    syncStopped.set({ reason: 'needsKey' });
    syncStopped.set({ reason: 'offline' });
    expect(look).toHaveBeenCalledOnce();
    syncStopped.set({ reason: 'serverEmpty' });
    expect(look).toHaveBeenCalledTimes(2);
    end();
  });

  it('and nothing is said of it until then, as another device\'s upgrade looks like an app that is too old', async () => {
    let answer = () => {};
    vi.spyOn(syncAccount, 'lookAtAccount').mockImplementation(() => new Promise(resolve => { answer = () => resolve({ kind: 'none' }); }));
    isLocked.set(false);
    const end = followSync();
    syncStopped.set({ reason: 'updateRequired' });
    expect(get(topCard)).toBeUndefined();
    expect(get(settingsCards)).toEqual([]);
    answer();
    await vi.waitFor(() => expect(get(topCard)?.id).toBe('stopped')); // it is too old after all
    end();
  });
});

describe('a sync that succeeds has what is still asked for looked at again', () => {
  it.each<[string, () => void, number]>([
    ['as another window can have upgraded', () => accountNeed.set(upgrade(false)), 1],
    ['as another device can have uploaded', () => accountNeed.set({ kind: 'emptied', isPaused: true }), 1],
    ['but not if nothing is', () => {}, 0],
    ['nor while the app is locked', () => { accountNeed.set(upgrade(false)); isLocked.set(true); }, 0],
  ])('%s', (_name, arrange, looks) => {
    const look = vi.spyOn(syncAccount, 'lookAtAccount').mockResolvedValue({ kind: 'none' });
    isLocked.set(false);
    arrange();
    const end = followSync();
    expect(look).not.toHaveBeenCalled();
    syncsEnded.update(count => count + 1);
    expect(look).toHaveBeenCalledTimes(looks);
    end();
  });
});

it.each([
  [undefined, undefined, undefined], [0, 0, undefined], [1, undefined, undefined], [0, 10, 0], [3, 10, 25], [9, 10, 75], [10, 10, 100], [12, 10, 100],
])('%s of %s is read out as %s', (read, of, quarter) => {
  const progress = read === undefined ? undefined : { read, sent: 0, files: 0, ...(of !== undefined && { of }) };
  expect(quarterOf(progress)).toBe(quarter);
});
