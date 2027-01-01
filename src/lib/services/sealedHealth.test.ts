/** What Vault Health shows of a sealed account, and its buttons, against a server in memory */
import 'fake-indexeddb/auto';
import { get } from 'svelte/store';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { quickPasswords, sealedWorld } from '../../test/movingVault';
import { closeVault, ID, noteBody, NOW, sealed, serverBody, synced, token, type JoinedVault } from '../../test/sealedVault';
import { isLocked, notes } from '../stores/appStore';
import type { UnverifiedItem } from '../types';
import { noteService } from './noteService';
import { fetchItemAgain, replaceItem, sealedHealth, unsentNotes } from './sealedHealth';
import { syncService } from './syncService';
import { lostNotes, resetVaultHealth, sealedProblems } from './vaultHealthService';

let vault: JoinedVault;
let pushed: ReturnType<typeof vi.spyOn>;
beforeEach(async () => {
  quickPasswords();
  isLocked.set(false);
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
  pushed = vi.spyOn(syncService, 'triggerBackgroundSync').mockImplementation(async () => {});
  vault = await sealedWorld();
  await synced(vault);
  notes.set(await noteService.getAllNotes());
});
afterEach(async () => {
  resetVaultHealth();
  notes.set([]);
  await closeVault();
  vi.restoreAllMocks();
});

/** The server has something else under the name of note 1, and the next sync finds that */
async function spoil(): Promise<UnverifiedItem> {
  const other = await sealed(vault.keys, noteBody({ id: ID(70), content: 'of another note' }));
  vault.server.plant(vault.account, { ...other, id: ID(1), rev: 'spoilt'.padEnd(22, '_') });
  await syncService.showOutcome(await synced(vault));
  return get(sealedHealth).unverified[0].item;
}

it('names the note whose copy on the server isn\'t what it should be, and says so in the note', async () => {
  await spoil();
  const { unverified, held, lost, more } = get(sealedHealth);
  expect(unverified).toMatchObject([{ title: 'first', noteId: ID(1), reason: 'accountSync.health.unverified.unreadable', canReplace: true }]);
  expect({ held, lost, more }).toEqual({ held: [], lost: [], more: 0 });
  expect([...get(unsentNotes)]).toEqual([ID(1)]);
  expect((await noteService.getNote(ID(1)))!.content).toBe('first');
});

it('fetches it again, and nothing of it is left to show', async () => {
  const item = await spoil();
  vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ content: 'mended', hashChain: [token('mended'), token('now')] })));
  expect(await fetchItemAgain(item)).toBe('accountSync.health.fetched');
  expect(get(sealedHealth).unverified).toEqual([]);
  expect(get(unsentNotes).size).toBe(0);
  expect((await noteService.getNote(ID(1)))!.content).toBe('mended');
});

it('says that it didn\'t help, and keeps the note in the list', async () => {
  const item = await spoil();
  expect(await fetchItemAgain(item)).toBe('accountSync.health.notFetched');
  vi.stubGlobal('fetch', async () => { throw new TypeError('offline'); });
  expect(await fetchItemAgain(item)).toBe('accountSync.health.notFetched');
  expect(get(sealedHealth).unverified).toHaveLength(1);
});

it('puts this device\'s copy in its place with the next sync, for everybody', async () => {
  const item = await spoil();
  expect(await replaceItem(item)).toBe('accountSync.health.replaced');
  expect(pushed).toHaveBeenCalledOnce();
  expect(get(sealedHealth).unverified).toEqual([]);
  expect(get(unsentNotes).size).toBe(0);
  await synced(vault);
  expect(await serverBody(vault, 'note', ID(1))).toMatchObject({ content: 'first' });
});

it('replaces nothing without a copy of its own to put there', async () => {
  const item = await spoil();
  expect(await replaceItem({ ...item, id: ID(77) })).toBe('accountSync.health.noCopy');
  expect(pushed).not.toHaveBeenCalled();
  expect(get(sealedHealth).unverified).toHaveLength(1);
});

it('puts what the server doesn\'t take together by reason, and names lost notes that are still here', () => {
  sealedProblems.set({
    unverified: [], more: 3,
    heldBack: [
      { kind: 'note', id: ID(1), reason: 'too_large', stamp: '1', at: NOW }, { kind: 'file', id: ID(40), reason: 'too_large', stamp: '1', at: NOW },
      { kind: 'note', id: ID(9), reason: 'createdAt', stamp: '1', at: NOW },
    ] as never,
  });
  lostNotes.set([ID(1), ID(8)]);
  const { held, lost, more } = get(sealedHealth);
  expect(held.map(({ reason, rows }) => [reason, rows.map(({ title }) => title)])).toEqual([
    ['accountSync.health.held.tooLarge', ['first', undefined]], ['accountSync.health.held.value', [undefined]],
  ]);
  expect(lost).toEqual([{ id: ID(1), title: 'first' }, { id: ID(8) }]);
  expect(more).toBe(3);
});
