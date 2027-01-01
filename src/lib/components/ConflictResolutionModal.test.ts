/** The window that settles a conflict, with a server's side that changes while it is open */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushSync, mount, tick, unmount } from 'svelte';
import { addMessages, locale } from 'svelte-i18n';

vi.mock('uuid', () => ({ v4: () => crypto.randomUUID() }));
vi.mock('../utils/toast.svelte', () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

import enGB from '../../locales/en-GB.json';
import { BEFORE, fillVault, fixRandomness, MAIN, openVault, sealedFields } from '../../test/changedVault';
import { cleanupTestDB } from '../../test/db-utils';
import { KEY_ID, SYNC_KEY } from '../../test/secrets';
import type { ConflictData } from '../types';
import { backupSchedulerService } from '../services/backupSchedulerService';
import { conflictService, resolveKeepMine, storeConflict } from '../services/conflictService';
import { cryptoService } from '../services/crypto';
import { closeDB } from '../services/db';
import { keyManager } from '../services/keyManager';
import { noteRepository } from '../services/noteRepository';
import { syncRepository } from '../services/syncRepository';
import { toast } from '../utils/toast.svelte';
import ConflictResolutionModal from './ConflictResolutionModal.svelte';
import { joinAtOnce } from '../../test/joinAtOnce';

let view: ReturnType<typeof mount> | undefined;
const onClose = vi.fn();
const onResolved = vi.fn();
const text = () => document.body.textContent ?? '';
const button = (name: string) => [...document.querySelectorAll('button')].find(({ textContent }) => textContent?.includes(name))!;
const conflictOf = async () => (await syncRepository.getNoteSyncMetadata(MAIN))?.conflictData;
const change = async (over: Partial<ConflictData>) => storeConflict(MAIN, { ...(await conflictOf())!, ...over });
const encrypt = async (value: string) => JSON.stringify(await cryptoService.encryptText(value, keyManager.getMasterKey()!.key));

beforeEach(async () => {
  addMessages('en-GB', enGB);
  await locale.set('en-GB');
  fixRandomness();
  vi.spyOn(backupSchedulerService, 'onNoteUpdated').mockResolvedValue();
  await openVault();
  await fillVault('in conflict', { sealed: await sealedFields() });
  await joinAtOnce(SYNC_KEY, 1, KEY_ID);
});

afterEach(async () => {
  if (view) await unmount(view);
  view = undefined;
  document.body.replaceChildren();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  keyManager.clearMasterKey();
  closeDB();
  await cleanupTestDB();
});

async function open() {
  view = mount(ConflictResolutionModal, { target: document.body, props: { show: true, noteId: MAIN, onClose, onResolved } });
  await vi.waitFor(() => expect(button('Keep mine').disabled).toBe(false));
}

it('shows the new server\'s side instead of settling with one that nobody saw', async () => {
  await open();
  expect(text()).toContain('theirs');
  await change({ serverContent: await encrypt('a newer text'), serverContentHash: 'server 2', serverHashChain: ['server 2', 'server'] });

  button('Keep mine').click();
  await vi.waitFor(() => expect(text()).toContain('a newer text'));
  expect(toast.error).toHaveBeenCalledExactlyOnceWith(expect.stringContaining('nothing was done'));
  expect(onClose).not.toHaveBeenCalled();
  expect((await conflictOf())?.serverContentHash).toBe('server 2');

  await vi.waitFor(() => expect(button('Keep mine').disabled).toBe(false));
  button('Keep mine').click();
  await vi.waitFor(() => expect(onResolved).toHaveBeenCalledOnce());
  expect((await noteRepository.getById(MAIN))?.parentHash).toBe('server 2');
});

it('offers no choice before both sides are shown', async () => {
  const decrypt = cryptoService.decryptText.bind(cryptoService);
  const read = conflictService.getConflictInfo;
  let release = () => {};
  const held = new Promise<void>(resolve => { release = resolve; });
  let isAsked = false;
  // The conflict is known, and the window still has to read this device's own text
  vi.spyOn(conflictService, 'getConflictInfo').mockImplementation(async id => {
    const info = await read(id);
    vi.spyOn(cryptoService, 'decryptText').mockImplementation(async (data, key) => {
      isAsked = true;
      await held;
      return decrypt(data, key);
    });
    return info;
  });
  view = mount(ConflictResolutionModal, { target: document.body, props: { show: true, noteId: MAIN, onClose, onResolved } });
  await vi.waitFor(() => expect(isAsked).toBe(true));
  await tick();
  expect(text()).not.toContain('theirs');
  for (const name of ['Keep mine', 'Keep server', 'Keep both']) expect(button(name).disabled).toBe(true);
  release();
  await vi.waitFor(() => expect(button('Keep mine').disabled).toBe(false));
  expect(text()).toContain('theirs');
});

it('closes if the conflict was settled elsewhere', async () => {
  await open();
  await resolveKeepMine(MAIN);
  button('Keep mine').click();
  await vi.waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(toast.success).not.toHaveBeenCalled();
});

it.each<[string, () => unknown, () => Promise<unknown>]>([
  ['that can\'t be read', () => ({ serverContent: 'nonsense', serverTags: ['nonsense'], serverAttachments: [{ id: 'x', filename: 'nonsense' }] }), async () => {}],
  ['that has no date', () => ({ serverContent: 'nonsense', serverModifiedAt: undefined }), async () => {}],
  ['whose date is none, before joining', () => ({ serverContent: 'nonsense', serverModifiedAt: 'soon' }), () => syncRepository.leave()],
])('opens with a server\'s side %s, and keeps mine', async (_what, over, first) => {
  await first();
  await change(over() as Partial<ConflictData>);
  await open();
  expect(document.querySelector('[data-testid="conflict-server-unreadable"]')).not.toBeNull();
  for (const name of ['Keep server', 'Keep both']) expect(button(name)).toBeUndefined();
  button('Keep mine').click();
  await vi.waitFor(() => expect(onResolved).toHaveBeenCalledOnce());
  expect(await conflictOf()).toBeUndefined();
});

it('offers a deletion on the server though it has no text to read', async () => {
  await change({ serverDeletedAt: BEFORE, serverContent: '', serverContentHash: 'deletion', serverHashChain: ['deletion', 'server'] });
  await open();
  expect(text()).toContain('deleted on the other side');
  expect(button('Keep server')).toBeUndefined();
  expect(button('Keep both')).toBeUndefined();
  button('Delete it here too').click();
  await vi.waitFor(() => expect(onResolved).toHaveBeenCalledOnce());
  expect(await noteRepository.getById(MAIN)).toMatchObject({ deleted: true, deletionHeld: true, color: 'blue' });
});

it('takes no second tap, nor a key that is held down, for an answer', async () => {
  await open();
  const mine = button('Keep mine');
  mine.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 2 }));
  flushSync(); // an answer under way disables the buttons
  expect(mine.disabled).toBe(false);
  // Without this the browser makes a click of every repeat
  const held = new KeyboardEvent('keydown', { key: 'Enter', repeat: true, bubbles: true, cancelable: true });
  mine.dispatchEvent(held);
  expect(held.defaultPrevented).toBe(true);
  const pressed = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  mine.dispatchEvent(pressed);
  expect(pressed.defaultPrevented).toBe(false);
  expect(await conflictOf()).toBeDefined();
});
