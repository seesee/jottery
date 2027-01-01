/** The cards and dialogues about the synced account, as somebody goes through them, against a server in memory */
import 'fake-indexeddb/auto';
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { addMessages, locale } from 'svelte-i18n';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../utils/toast.svelte', () => ({ toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() } }));

import enGB from '../../../locales/en-GB.json';
import { oldWorld, openAccount, plantBad, quickPasswords, sealedWorld } from '../../../test/movingVault';
import { oldVault, USER, wrappedFor } from '../../../test/oldVault';
import { OTHER_KEY_ID, OTHER_PASSWORD, PASSWORD, THIRD_PASSWORD } from '../../../test/secrets';
import { closeVault, ID, noteBody, sealed, token } from '../../../test/sealedVault';
import { discardMove } from '../../services/sealedMoveRecord';
import { forgetMove, moveView, whenIdle, type MoveView } from '../../services/accountMove';
import { forgetScreens, startJoin } from '../../services/accountScreens';
import * as initService from '../../services/initService';
import { changePassword, unlock } from '../../services/initService';
import { encryptionRepository } from '../../services/encryptionRepository';
import { keyManager } from '../../services/keyManager';
import { noteService } from '../../services/noteService';
import { forgetAccount, joinView, lookAtAccount, passwordCase, setWait } from '../../services/syncAccount';
import * as syncAccount from '../../services/syncAccount';
import { unwrapSyncKey } from '../../services/sealedFormat';
import { syncRepository } from '../../services/syncRepository';
import { syncService } from '../../services/syncService';
import { isLocked, isSyncing, notes, settings, syncStopped } from '../../stores/appStore';
import type { UserSettings } from '../../types';
import { toast } from '../../utils/toast.svelte';
import ChangePasswordPanel from '../settings/ChangePasswordPanel.svelte';
import ReplaceKeyPanel from '../settings/ReplaceKeyPanel.svelte';
import SealedUpgradePanel from '../settings/SealedUpgradePanel.svelte';
import AccountDialogs from './AccountDialogs.svelte';
import AccountNotice from './AccountNotice.svelte';

let views: ReturnType<typeof mount>[] = [];
/** The offer of the upgrade asks the server for a number beside everything else. Left alone it would outlive a short test, and ask a real one */
let counting: Promise<unknown> = Promise.resolve();
beforeEach(async () => {
  const count = syncAccount.countServerNotes;
  vi.spyOn(syncAccount, 'countServerNotes').mockImplementation(() => { const number = count(); counting = number; return number; });
  addMessages('en-GB', enGB);
  await locale.set('en-GB');
  quickPasswords();
  setWait(0);
  settings.set({ syncEnabled: true, sortOrder: 'recent' } as UserSettings);
  isLocked.set(false);
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
  views = [AccountNotice, SealedUpgradePanel, ReplaceKeyPanel, AccountDialogs].map(component => mount(component, { target: document.body }));
});
afterEach(async () => {
  for (const view of views) await unmount(view);
  document.body.replaceChildren();
  forgetMove();
  await whenIdle();
  await counting;
  await vi.waitFor(() => expect(get(isSyncing)).toBe(false)); // the one that follows a joining
  forgetAccount();
  forgetScreens();
  notes.set([]);
  await closeVault();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

const dialog = () => document.querySelector('[data-testid="account-dialog"]');
const textOf = (node: Element | null) => node?.textContent?.replace(/\s+/g, ' ') ?? '';
const buttonsIn = (node: Element | null) => [...node?.querySelectorAll('button') ?? []].filter(({ textContent }) => textContent?.trim());
const named = (node: Element | null, name: string) => buttonsIn(node).find(({ textContent }) => textContent?.trim().startsWith(name));
const press = (name: string, where: Element | null = dialog()) => {
  flushSync();
  const button = named(where, name);
  if (!button || button.disabled) throw new Error(`There is no "${name}" to press among ${buttonsIn(where).map(({ textContent }) => textContent?.trim())}`);
  button.click();
  flushSync();
};
const type = (value: string, index = 0) => {
  flushSync();
  const input = dialog()!.querySelectorAll<HTMLInputElement>('input[type="password"]')[index];
  input.value = value;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
};
const shows = (text: string) => vi.waitFor(() => { flushSync(); expect(textOf(dialog())).toContain(text); }, { timeout: 3000, interval: 2 });
const isClosed = () => vi.waitFor(() => { flushSync(); expect(dialog()).toBeNull(); }, { timeout: 3000, interval: 2 });
const escape = () => dialog()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
const tapBeside = (detail = 1) => dialog()!.parentElement!.dispatchEvent(new MouseEvent('click', { bubbles: true, detail }));
/** Every way out of the dialogue, tried while something is under way */
const nothingCloses = (button: string) => {
  flushSync();
  const open = textOf(dialog());
  expect(open).not.toBe('');
  expect(named(dialog(), button)!.disabled).toBe(true);
  escape();
  tapBeside();
  flushSync();
  expect(textOf(dialog())).toBe(open);
};
const banner = () => { flushSync(); return document.body.querySelector('[role="status"] [data-testid^="account-card"]'); };

it('shows nothing at all with a server that doesn\'t offer it', async () => {
  const world = await oldWorld();
  world.server.isSealedSyncOff = true;
  await lookAtAccount(PASSWORD);
  flushSync();
  expect(document.body.textContent?.trim()).toBe('');
  expect(buttonsIn(document.body)).toEqual([]);
});

describe('the upgrade', () => {
  it('goes from the notice to the end, past a wrong password', async () => {
    const world = await oldWorld();
    await lookAtAccount(PASSWORD);
    expect(textOf(banner())).toContain('Upgrade your synced notes This version protects them better, and your other devices need updating before they can sync again. It may take a few minutes. Keep Jottery open.');
    press('Upgrade', banner());
    await shows('don\'t open an older version of Jottery on this device');
    expect(banner()).toBeNull();
    type(OTHER_PASSWORD);
    press('Upgrade');
    await shows('That isn\'t the password that unlocks this device');
    type(PASSWORD);
    press('Upgrade');
    await shows('Your synced notes are upgraded');
    expect(world.server.vaultOf(world.account).state).toBe('ready');
    press('Close');
    await isClosed();
    expect(banner()).toBeNull();
  });

  it('comes once, and "Later" leaves it to the settings', async () => {
    await oldWorld();
    await lookAtAccount(PASSWORD);
    press('Later', banner());
    await vi.waitFor(() => expect(banner()).toBeNull());
    expect(named(document.body, 'Upgrade')).toBeDefined();
  });

  it('warns a device that has never synced the account, and has the safe answer as the main one', async () => {
    const world = await oldWorld();
    await syncRepository.updateMetadata({ lastSyncAt: undefined });
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    await shows('These notes haven\'t been upgraded yet. If another of your devices has already upgraded them, stop: something is wrong with this server.');
    expect(named(dialog(), 'Don\'t upgrade')?.className).toContain('bg-blue-600');
    expect(dialog()!.querySelector('input')).toBeNull();
    // Enter presses nothing, least of all the risky one
    await vi.waitFor(() => expect(document.activeElement).toBe(dialog()!.querySelector('h2')));
    named(dialog(), 'Go ahead')!.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 2 })); // a second tap on the notice's button
    flushSync();
    expect(dialog()!.querySelector('input')).toBeNull();
    press('Go ahead');
    type(PASSWORD);
    press('Upgrade');
    await shows('Your synced notes are upgraded');
    expect(world.server.vaultOf(world.account).state).toBe('ready');
  });

  it('lists what can\'t be converted, and the button says what it agrees to', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    type(PASSWORD);
    press('Upgrade');
    await shows('Some things can\'t be converted');
    expect(textOf(dialog())).toContain('Kept');
    // The list is read from its beginning
    await vi.waitFor(() => expect(document.activeElement).toBe(dialog()!.querySelector('h2')));
    const view = get(moveView) as Extract<MoveView, { step: 'agree' }>;
    expect(dialog()!.querySelectorAll('li')).toHaveLength(view.items.length);
    press('Keep the copies');
    await vi.waitFor(() => {
      flushSync();
      if (named(dialog(), 'Keep the copies')) press('Keep the copies');
      expect(textOf(dialog())).toContain('Your synced notes are upgraded');
    }, { timeout: 3000, interval: 5 });
    expect(get(notes).filter(({ content }) => content.startsWith('# Kept'))).toHaveLength(1);
  });

  it('can wait at the list, be carried on with later, or be given up', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    type(PASSWORD);
    press('Upgrade');
    await shows('Some things can\'t be converted');
    press('Not now');
    await shows('Nothing has been switched over');
    await vi.waitFor(() => { flushSync(); expect(named(dialog(), 'Carry on')).toBeDefined(); });
    press('Carry on');
    await shows('The upgrade isn\'t finished');
    press('Give up');
    await shows('Your synced notes stay as they were.');
    expect(await syncRepository.getMove()).toBeUndefined();
  });

  it.each(['Give up', 'Carry on'])('that another window gave up already leaves no empty dialogue behind "%s"', async button => {
    const world = await oldWorld();
    await plantBad(world);
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    type(PASSWORD);
    press('Upgrade');
    await shows('Some things can\'t be converted');
    press('Not now');
    await vi.waitFor(() => press('Carry on'));
    await discardMove((await syncRepository.getMove())!.wrappedPendingKey);
    world.server.vaultOf(world.account).move = null;
    type(PASSWORD);
    press(button);
    await isClosed();
    await vi.waitFor(() => expect(textOf(banner())).toContain('Upgrade your synced notes'));
    expect(world.server.vaultOf(world.account).state).toBe('legacy');
  });
});

describe('the account\'s password', () => {
  it('is asked for by the words of the design, and a wrong one changes nothing', async () => {
    const vault = await oldVault();
    vault.server.vaultOf(vault.account).wrappedKey = await wrappedFor(OTHER_PASSWORD);
    await lookAtAccount(PASSWORD);
    expect(textOf(banner())).toContain('Your synced notes were upgraded on another device. Enter your notes password to carry on syncing.');
    press('Enter password', banner());
    await shows('Enter your notes password to carry on syncing.');
    type(THIRD_PASSWORD);
    press('Carry on');
    await shows('That password doesn\'t open your account\'s encryption key. Nothing has changed.');
    expect(await syncRepository.isJoined()).toBe(false);
    type(OTHER_PASSWORD);
    press('Carry on');
    await isClosed();
    expect(toast.success).toHaveBeenCalledWith(expect.stringContaining('This device still unlocks with its own password'));
    // And for as long as there are two
    expect(textOf(document.body)).toContain('Your account has another notes password');
    press('Use this device\'s password', document.body);
    await shows('Devices that you add, or that have to sign in again, will ask for this password.');
    type(PASSWORD);
    press('Use this device\'s password');
    await isClosed();
    await openAccount(vault.server, vault.account, PASSWORD);
    expect(textOf(document.body)).not.toContain('another notes password');
  });
});

describe('a joining whose password was right can be hidden', () => {
  /** An account with much in it, whose second page waits until the test lets it go. @returns What the person does up to there */
  async function joining(answer?: () => Response) {
    const vault = await oldVault();
    vault.server.vaultOf(vault.account).wrappedKey = await wrappedFor(OTHER_PASSWORD);
    for (let index = 1; index <= 5; index++) vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: ID(index), content: `note ${index}`, hashChain: [token(`n${index}`)] })));
    let go = () => {};
    const isLetGo = new Promise<void>(resolve => { go = resolve; });
    let pulls = 0;
    vault.server.before = async ({ path, body }) => {
      if (path !== '/api/v2/sync/pull') return undefined;
      (body as { limit?: number }).limit = 2;
      if (++pulls !== 2) return undefined;
      await isLetGo;
      return answer?.();
    };
    await lookAtAccount(PASSWORD);
    press('Enter password', banner());
    const seen: unknown[] = [];
    const stopLooking = joinView.subscribe(view => seen.push(view));
    type(THIRD_PASSWORD);
    press('Carry on');
    await shows('That password doesn\'t open');
    stopLooking();
    expect(seen).toEqual([null]); // it could never be hidden
    type(OTHER_PASSWORD);
    press('Carry on');
    await shows('Read: 2 of 5');
    return { vault, go };
  }

  it('which tells how far it is, lets the person write meanwhile, and says there that it is over', async () => {
    const { vault, go } = await joining();
    expect(textOf(dialog())).toContain('You can go on writing');
    press('Hide');
    await isClosed();
    expect(textOf(banner())).toContain('Getting your synced notes Read: 2 of 5');
    const written = await noteService.createNote('written meanwhile');
    go();
    await vi.waitFor(() => expect(textOf(banner())).toContain('Your notes are syncing again.'), { timeout: 3000 });
    expect(toast.success).not.toHaveBeenCalled();
    expect(vault.server.held(vault.account, 'note', written.id)).toBeDefined();
    expect(get(notes).map(({ content }) => content)).toEqual(expect.arrayContaining(['note 5', 'written meanwhile']));
    press('Close', banner());
    expect(banner()).toBeNull();
  });

  it('and shown again, with what comes of it then', async () => {
    const { go } = await joining();
    escape();
    await isClosed();
    press('Show', banner());
    await shows('Read: 2 of 5');
    go();
    await isClosed();
    expect(toast.success).toHaveBeenCalledOnce();
    expect(banner()).toBeNull();
  });

  it('and asks again there if the account has another key by then', async () => {
    const { vault, go } = await joining(() => {
      Object.assign(vault.server.vaultOf(vault.account), { generation: 2, keyId: OTHER_KEY_ID, wrappedKey: replaced, keyUpdatedAt: 'later' });
      return new Response(JSON.stringify({ error: 'no', code: 'vault_changed' }), { status: 409 });
    });
    const replaced = await wrappedFor(THIRD_PASSWORD, undefined, 2);
    press('Hide');
    go();
    await vi.waitFor(() => expect(textOf(banner())).toContain('One thing is left: the account has another encryption key by now.'), { timeout: 3000 });
    press('Enter password', banner());
    await shows('One thing is left');
    expect(named(dialog(), 'Later')!.disabled).toBe(false);
  });

  it('and is over as the app locks. Once it is unlocked it goes on, without a password being asked for', async () => {
    const { go } = await joining();
    press('Hide');
    isLocked.set(true);
    keyManager.clearMasterKey();
    forgetMove();
    forgetAccount();
    forgetScreens();
    go();
    await lookAtAccount().catch(() => {});
    expect(banner()).toBeNull();
    await unlock(PASSWORD);
    isLocked.set(false);
    expect(await lookAtAccount(PASSWORD)).toEqual({ kind: 'none' });
    await syncService.syncNow();
    expect(await Promise.all([1, 2, 3, 4, 5].map(async index => (await noteService.getNote(ID(index)))?.content))).toEqual([1, 2, 3, 4, 5].map(index => `note ${index}`));
    // Why, and not only that the password here doesn't open it
    expect(get(passwordCase)).toBe('changedElsewhere');
  });

  it('and says from its start that the account has another password, so that nobody replaces that unawares', async () => {
    const { vault, go } = await joining();
    press('Hide');
    expect(get(passwordCase)).toBe('changedElsewhere');
    await changePassword(PASSWORD, THIRD_PASSWORD);
    go();
    await vi.waitFor(() => expect(textOf(banner())).toContain('Your notes are syncing again.'), { timeout: 3000 });
    expect(get(passwordCase)).toBeUndefined();
    await expect(unwrapSyncKey(vault.server.vaultOf(vault.account).wrappedKey, THIRD_PASSWORD, USER, 1)).resolves.toBeDefined();
  });

  it('and if the connection is lost, it still says why the two passwords differ', async () => {
    const { go } = await joining(() => { throw new TypeError('lost'); });
    press('Hide');
    go();
    await vi.waitFor(() => expect(textOf(banner())).not.toContain('Getting your synced notes'), { timeout: 3000 });
    await lookAtAccount(PASSWORD);
    expect(get(passwordCase)).toBe('changedElsewhere');
  });
});

describe('while a step begins, no way out closes the dialogue and lets it go on behind', () => {
  it('the upgrade', async () => {
    const world = await oldWorld();
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    type(PASSWORD);
    press('Upgrade');
    nothingCloses('Later');
    await shows('Your synced notes are upgraded');
    expect(world.server.vaultOf(world.account).state).toBe('ready');
  });

  it('the check before a new key, and its start', async () => {
    await sealedWorld();
    await lookAtAccount(PASSWORD);
    press('Replace encryption key', document.body);
    type(PASSWORD);
    press('Continue');
    nothingCloses('Cancel');
    await shows('Keep my current password');
    dialog()!.querySelector<HTMLInputElement>('input[value="keep"]')!.click();
    press('Replace key');
    nothingCloses('Cancel');
    await shows('Your encryption key is replaced');
  });

  it('carrying on with an upgrade', async () => {
    const world = await oldWorld();
    await plantBad(world);
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    type(PASSWORD);
    press('Upgrade');
    await shows('Some things can\'t be converted');
    press('Not now');
    await vi.waitFor(() => press('Carry on'));
    type(PASSWORD);
    press('Carry on');
    nothingCloses('Later');
    await shows('Some things can\'t be converted');
  });

  it('joining, and giving the account this device\'s password', async () => {
    const vault = await oldVault();
    vault.server.vaultOf(vault.account).wrappedKey = await wrappedFor(OTHER_PASSWORD);
    await lookAtAccount(PASSWORD);
    press('Enter password', banner());
    type(OTHER_PASSWORD);
    press('Carry on');
    expect(textOf(dialog())).toContain('Getting your synced notes');
    nothingCloses('Later'); // as it isn't known yet whether that is the password
    await isClosed();
    press('Use this device\'s password', document.body);
    type(PASSWORD);
    press('Use this device\'s password');
    expect(textOf(dialog())).toContain('Giving your account this device\'s password');
    nothingCloses('Later');
    await isClosed();
  });

  it('taking over from another device', async () => {
    const world = await oldWorld();
    world.server.beginMove(world.server.account(world.account));
    world.server.forgetActivity(world.account, 20 * 60_000);
    await lookAtAccount(PASSWORD);
    press('Upgrade', banner());
    type(PASSWORD);
    press('Upgrade');
    await shows('Another device is at work');
    type(PASSWORD);
    press('Take over');
    nothingCloses('Close');
    await shows('Your synced notes are upgraded');
  });
});

it('a second tap on the button of a notice doesn\'t close what it opened', async () => {
  await oldWorld();
  await lookAtAccount(PASSWORD);
  press('Upgrade', banner());
  flushSync();
  tapBeside(2);
  flushSync();
  expect(dialog()).not.toBeNull();
  tapBeside();
  await isClosed();
  // That is the answer "Later", which is stored behind the closed dialogue
  await vi.waitFor(() => expect(get(syncAccount.accountNeed)).toMatchObject({ kind: 'upgrade', isNew: false }));
});

it.each([
  ['the upgrade', oldWorld, 'Upgrade', ['Upgrade']],
  ['a new key', sealedWorld, 'Replace encryption key', ['Continue']],
] as const)('%s says so if something goes wrong that nobody thought of', async (_name, arrange, open, [go]) => {
  await arrange();
  await lookAtAccount(PASSWORD);
  press(open, document.body);
  vi.spyOn(initService, 'verifyUnlockPassword').mockRejectedValue(new Error('nobody thought of it'));
  type(PASSWORD);
  press(go);
  await shows('Something went wrong on this device');
  expect(named(dialog(), go)!.disabled).toBe(false);
});

it('the account\'s password says so too', async () => {
  const vault = await oldVault();
  vault.server.vaultOf(vault.account).wrappedKey = await wrappedFor(OTHER_PASSWORD);
  await lookAtAccount(PASSWORD);
  press('Enter password', banner());
  vi.spyOn(syncAccount, 'joinAccount').mockRejectedValue(new Error('nobody thought of it'));
  type(OTHER_PASSWORD);
  press('Carry on');
  await shows('Something went wrong on this device');
});

it('a hidden joining with this device\'s password says so if the account didn\'t get that, and doesn\'t just go', async () => {
  await oldVault();
  vi.spyOn(syncAccount, 'useOwnPassword').mockImplementation(async () => {
    joinView.set({ step: 'joining' }); // the person hides it here
    passwordCase.set('changedElsewhere'); // it is in, and then the connection is gone
    return { stopped: 'offline' };
  });
  expect(await startJoin(PASSWORD, true)).toEqual({ isOver: false, stop: 'offline' });
  expect(textOf(banner())).toContain('Your notes are syncing again. This device still unlocks with its own password.');
});

describe('an emptied server', () => {
  it('uploads only after the question, with Keep sync paused first', async () => {
    const vault = await sealedWorld();
    vault.server.empty(vault.account);
    await lookAtAccount(PASSWORD);
    expect(textOf(banner())).toContain('The notes on the server were deleted. Upload this device\'s notes?');
    expect(buttonsIn(banner()).map(({ textContent }) => textContent?.trim())).toEqual(['Keep sync paused', 'Upload']);
    press('Keep sync paused', banner());
    await vi.waitFor(() => expect(banner()).toBeNull());
    expect(vault.server.vaultOf(vault.account).state).toBe('empty');
    press('Upload', document.body);
    type(PASSWORD);
    press('Upload');
    await isClosed();
    expect(vault.server.vaultOf(vault.account).state).toBe('ready');
  });

  it('that another device was first with leads to its password', async () => {
    const vault = await sealedWorld();
    vault.server.empty(vault.account);
    await lookAtAccount(PASSWORD);
    press('Upload', banner());
    Object.assign(vault.server.vaultOf(vault.account), { state: 'ready', keyId: OTHER_KEY_ID, wrappedKey: await wrappedFor(OTHER_PASSWORD, undefined, 2) });
    type(PASSWORD);
    press('Upload');
    await vi.waitFor(() => { flushSync(); expect(named(dialog(), 'Carry on')).toBeDefined(); }, { timeout: 3000 });
  });
});

describe('a new encryption key', () => {
  it('offers to keep the password only after that was checked', async () => {
    const vault = await sealedWorld();
    await lookAtAccount(PASSWORD);
    press('Replace encryption key', document.body);
    await shows('Copies that someone already has can still be read, and each device\'s own storage keeps its key.');
    expect(textOf(dialog())).not.toContain('Keep my current password');
    type(OTHER_PASSWORD);
    press('Continue');
    await shows('That isn\'t the password that unlocks this device');
    type(PASSWORD);
    press('Continue');
    await shows('Keep my current password');
    expect(named(dialog(), 'Replace key')?.disabled).toBe(true);
    dialog()!.querySelector<HTMLInputElement>('input[value="keep"]')!.click();
    press('Replace key');
    await shows('Your encryption key is replaced');
    expect(vault.server.vaultOf(vault.account).generation).toBe(2);
  });

  it('has the link to the devices though the notes can\'t be counted', async () => {
    await sealedWorld();
    await lookAtAccount(PASSWORD);
    vi.spyOn(noteService, 'getStats').mockRejectedValue(new Error('storage'));
    press('Replace encryption key', document.body);
    await vi.waitFor(() => { flushSync(); expect(dialog()!.querySelector('a')?.href).toMatch(/\/user$/); });
  });

  it('takes a new password by the rules of changing it', async () => {
    const vault = await sealedWorld();
    await lookAtAccount(PASSWORD);
    press('Replace encryption key', document.body);
    type(PASSWORD);
    press('Continue');
    await shows('Choose a new password');
    dialog()!.querySelector<HTMLInputElement>('input[value="change"]')!.click();
    type('short');
    type('short', 1);
    expect(named(dialog(), 'Replace key')?.disabled).toBe(true);
    type(OTHER_PASSWORD);
    type(THIRD_PASSWORD, 1);
    expect(named(dialog(), 'Replace key')?.disabled).toBe(true);
    type(OTHER_PASSWORD, 1);
    press('Replace key');
    await shows('Your encryption key is replaced');
    await openAccount(vault.server, vault.account, OTHER_PASSWORD);
  });
});

it.each<[string, MoveView, string[], string[]]>([
  ['another device that has just done something', { purpose: 'upgrade', step: 'elsewhere', device: 'Phone', lastActivity: '2026-12-30T10:00:00Z', canTakeOver: false }, ['Phone is preparing your synced notes.', 'once it has done nothing for 15 minutes', 'Last heard of: '], ['Close']],
  ['another device that went quiet', { purpose: 'upgrade', step: 'elsewhere', device: null, lastActivity: 'nonsense', canTakeOver: true }, ['no longer on your account', 'the other one stops'], ['Close', 'Take over']],
  ['another device that took over', { purpose: 'upgrade', step: 'lost', device: null }, ['Another device is preparing your synced notes now. Nothing is lost here.'], ['Close']],
  ['a server that can\'t be reached', { purpose: 'upgrade', step: 'stopped', reason: 'offline', isKept: true }, ['The server can\'t be reached', 'Your notes are safe on this device.', 'Nothing has been switched over'], ['Close']],
  ['an end that isn\'t known', { purpose: 'replaceKey', step: 'stopped', reason: 'offline', mayBeDone: true }, ['It isn\'t certain yet'], ['Close']],
  ['an account that is upgraded already', { purpose: 'upgrade', step: 'stopped', reason: 'alreadyMoved' }, ['There\'s nothing left to do'], ['Close']],
  ['a switch that was made', { purpose: 'upgrade', step: 'stopped', reason: 'offline', isDone: true }, ['Your account has been switched over already'], ['Close']],
  ['a giving up that waits', { purpose: 'upgrade', step: 'givingUp', waiting: { seconds: 5 } }, ['Giving up', 'You can go on writing', 'Trying again in 5 seconds'], ['Stop', 'Hide']],
  ['a giving up that was stopped', { purpose: 'upgrade', step: 'stopped', reason: 'cancelled', isKept: true, wasGivingUp: true }, ['It isn\'t given up yet'], ['Close']],
  ['a new key that didn\'t come to it, after the password', { purpose: 'replaceKey', step: 'elsewhere', device: 'Phone', canTakeOver: false, passwordChanged: true }, ['Your notes password has changed already. Use the new one on this device.'], ['Close']],
  ['a full account', { purpose: 'upgrade', step: 'stopped', reason: 'overQuota', copyBytes: 5 * 1024 * 1024 }, ['Your account is full', 'So far it takes 5'], ['Close']],
  ['a move that waits for the server', { purpose: 'upgrade', step: 'running', progress: { read: 3, of: 12, sent: 2, files: 1 }, waiting: { seconds: 30 } }, ['Read: 3 of 12', 'Uploaded: 2', 'Files uploaded: 1', 'Trying again in 30 seconds', 'If Jottery locks itself meanwhile, enter your notes password', 'You can stop at any time'], ['Stop', 'Hide']],
  ['what was left behind', { purpose: 'upgrade', step: 'done', leftBehind: 4, mayHoldOldCopies: true, passwordDiffers: true }, ['Left behind: 4', 'still removing earlier copies', 'its own password'], ['Close']],
])('shows %s', async (_name, view, texts, buttons) => {
  const { accountDialog } = await import('../../services/accountScreens');
  moveView.set(view);
  accountDialog.set('move');
  flushSync();
  for (const text of texts) expect(textOf(dialog())).toContain(text);
  if (view.step === 'givingUp') expect(textOf(dialog())).not.toContain('Upgrading');
  // That is never said where it isn't so, or isn't known
  if (view.step !== 'stopped' || !view.isKept || view.wasGivingUp) expect(textOf(dialog())).not.toContain('Nothing has been switched');
  expect(buttonsIn(dialog()).map(({ textContent }) => textContent?.trim())).toEqual(buttons);
});

it('a reason that needs somebody is shown with the word that the notes are safe', () => {
  syncStopped.set({ reason: 'revoked' });
  expect(textOf(banner())).toContain('This device isn\'t connected any more');
  expect(textOf(banner())).toContain('Your notes are safe on this device.');
  expect(ID(1)).toBeTruthy();
});

it.each([['changedElsewhere', true], ['cannotOpen', false], ['damaged', false]] as const)('changing the password with one that %s: another one of the account is told of only where there is one', async (found, isTold) => {
  views.push(mount(ChangePasswordPanel, { target: document.body }));
  syncAccount.passwordCase.set(found);
  flushSync();
  [...document.querySelectorAll('button')].find(({ textContent }) => textContent?.includes('Change Password'))!.click();
  flushSync();
  expect(!!document.querySelector('[data-testid="password-takes-over"]')).toBe(isTold);
});

it.each([
  ['what is known of it can\'t be read', () => vi.spyOn(syncAccount, 'showPassword'), enGB.settings.syncTab.changePassword.success],
  ['the server\'s copy can\'t be looked at', () => vi.spyOn(syncRepository, 'getMetadata'), enGB.settings.syncTab.changePassword.serverKeyFailed],
])('a password that has changed isn\'t said to have failed as %s', async (_what, failing, said) => {
  await oldWorld();
  views.push(mount(ChangePasswordPanel, { target: document.body }));
  press('Change Password', document.body);
  for (const [id, value] of [['current', PASSWORD], ['new', THIRD_PASSWORD], ['confirm', THIRD_PASSWORD]]) {
    const input = document.querySelector<HTMLInputElement>(`#change-${id}-password`)!;
    input.value = value;
    input.dispatchEvent(new Event('input', { bubbles: true }));
  }
  // From the moment that the new password opens the vault
  const change = encryptionRepository.setMetadataIn.bind(encryptionRepository);
  vi.spyOn(encryptionRepository, 'setMetadataIn').mockImplementation(async (...args) => {
    await change(...args);
    failing().mockRejectedValue(new Error('the storage is gone'));
  });
  flushSync();
  [...document.querySelectorAll<HTMLButtonElement>('button')].filter(({ textContent }) => textContent?.trim() === enGB.settings.syncTab.changePassword.button).at(-1)!.click();

  await vi.waitFor(() => { flushSync(); expect(document.querySelector('#change-new-password')).toBeNull(); });
  expect([...vi.mocked(toast.success).mock.calls, ...vi.mocked(toast.error).mock.calls]).toEqual([[said]]);
  vi.mocked(syncRepository.getMetadata).mockRestore?.();
  expect(await initService.verifyUnlockPassword(THIRD_PASSWORD)).toBe(true);
});

it('the offer of the upgrade names the device that has begun it, in its dialogue too', async () => {
  const world = await oldWorld();
  const other = world.server.account(world.account);
  world.server.beginMove(other);
  await lookAtAccount(PASSWORD);
  const text = `Device ${other.apiKey} has already begun to upgrade them.`;
  expect(textOf(banner())).toContain(text);
  press('Upgrade', banner());
  await shows(text);
});
