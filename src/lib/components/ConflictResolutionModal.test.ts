/** The window that settles a conflict, with a server's side that changes while it is open */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import { addMessages, locale } from 'svelte-i18n';

vi.mock('uuid', () => ({ v4: () => crypto.randomUUID() }));
vi.mock('../utils/toast.svelte', () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

import enGB from '../../locales/en-GB.json';
import { BEFORE, fillVault, fixRandomness, MAIN, openVault, sealedFields } from '../../test/changedVault';
import { cleanupTestDB } from '../../test/db-utils';
import type { ConflictData } from '../types';
import { backupSchedulerService } from '../services/backupSchedulerService';
import { resolveKeepMine, storeConflict } from '../services/conflictService';
import { cryptoService } from '../services/crypto';
import { closeDB } from '../services/db';
import { keyManager } from '../services/keyManager';
import { noteRepository } from '../services/noteRepository';
import { syncRepository } from '../services/syncRepository';
import { toast } from '../utils/toast.svelte';
import ConflictResolutionModal from './ConflictResolutionModal.svelte';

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
  locale.set('en-GB');
  fixRandomness();
  vi.spyOn(backupSchedulerService, 'onNoteUpdated').mockResolvedValue();
  await openVault();
  await fillVault('in conflict', { sealed: await sealedFields() });
  await syncRepository.join(new Uint8Array(32).fill(9), 1, 'key-id');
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
  expect(toast.error).toHaveBeenCalledOnce();
  expect(onClose).not.toHaveBeenCalled();
  expect((await conflictOf())?.serverContentHash).toBe('server 2');

  await vi.waitFor(() => expect(button('Keep mine').disabled).toBe(false));
  button('Keep mine').click();
  await vi.waitFor(() => expect(onResolved).toHaveBeenCalledOnce());
  expect((await noteRepository.getById(MAIN))?.parentHash).toBe('server 2');
});

it('closes if the conflict was settled elsewhere', async () => {
  await open();
  await resolveKeepMine(MAIN);
  button('Keep mine').click();
  await vi.waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(toast.success).not.toHaveBeenCalled();
});

it('offers a deletion on the server though it has no text to read', async () => {
  await change({ serverDeletedAt: BEFORE, serverContent: '', serverContentHash: 'deletion', serverHashChain: ['deletion', 'server'] });
  await open();
  expect(button('Keep server').disabled).toBe(false);
  button('Keep server').click();
  await vi.waitFor(() => expect(onResolved).toHaveBeenCalledOnce());
  expect(await noteRepository.getById(MAIN)).toMatchObject({ deleted: true, deletionHeld: true, color: 'blue' });
});
