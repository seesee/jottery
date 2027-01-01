/** What isn't in step in a sealed account: what vault health shows of it, and what the person can do about it */
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { closeVault, ID, joinedVault, noteBody, NOW, pushes, searchBody, sealed, sealedDeletion, serverBody, synced, token, versionBody, type JoinedVault } from '../../test/sealedVault';
import VaultHealthPanel from '../components/settings/VaultHealthPanel.svelte';
import { isLocked, settings } from '../stores/appStore';
import type { ConflictData, Note } from '../types';
import { registerPendingSave } from '../utils/pendingSave';
import { getDB, STORES } from './db';
import { noteService } from './noteService';
import * as savedSearches from './savedSearchRepository';
import { canReplace, fetchAgain, replaceWithOwn } from './sealedRepair';
import { syncSealed } from './sealedSync';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { loadSealedProblems, resetVaultHealth, sealedProblems } from './vaultHealthService';

vi.mock('svelte-i18n', async importOriginal => ({
  ...await importOriginal<typeof import('svelte-i18n')>(),
  _: { subscribe: (run: (translate: (key: string) => string) => void) => { run(key => key); return () => {}; } },
}));

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  await closeVault();
  vi.restoreAllMocks();
  resetVaultHealth();
});

const noteOf = (id: string): Promise<Note | undefined> => getDB().get(STORES.NOTES, id);
const textOf = async (id: string) => (await noteService.getNote(id))?.content;

/** A note of this device's, over which the server has something that doesn't open */
async function spoiled(): Promise<Note> {
  const note = await noteService.createNote('mine');
  await synced(vault);
  vault.server.plant(vault.account, { ...await sealed(vault.keys, noteBody({ hashChain: [token('bad')] })), id: note.id });
  expect((await synced(vault)).unverified).toHaveLength(1);
  vault.server.requests = [];
  return (await noteOf(note.id))!;
}
const problem = async () => (await syncRepository.getUnverified())[0];

describe('putting this device\'s copy in the place of one that doesn\'t open', () => {
  it('sends it as a change that names the bad one, for every device to take', async () => {
    const note = await spoiled();
    expect(await replaceWithOwn(await problem())).toBe(true);
    expect(await problem()).toMatchObject({ isReplaced: true });
    expect(await noteOf(note.id)).toMatchObject({ needsSync: true, serverHash: note.contentHash });
    const outcome = await synced(vault);
    expect(outcome).toMatchObject({ pushed: 1, unverified: [] });
    const body = await serverBody(vault, 'note', note.id);
    expect(body).toMatchObject({ content: 'mine', parentHash: note.contentHash });
    expect(body!.contentHash).not.toBe(note.contentHash);
  });

  it('is still to be done after a pull from the beginning', async () => {
    await spoiled();
    expect(await replaceWithOwn(await problem())).toBe(true);
    vi.setSystemTime(new Date(Date.parse(NOW) + 31 * 24 * 60 * 60 * 1000));
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? new Response('{}', { status: 500 }) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError', hasPulled: true });
    expect((await syncRepository.getSealedDevice())!.lastFullPull).toBe(new Date().toISOString());
    expect(await problem()).toMatchObject({ isReplaced: true, rev: expect.any(String) });
    vault.server.before = undefined;
    expect(await synced(vault)).toMatchObject({ unverified: [] });
  });

  it('is still to be done after a pull that brings the bad one again', async () => {
    const note = await spoiled();
    await replaceWithOwn(await problem());
    vault.server.plant(vault.account, vault.server.held(vault.account, 'note', note.id)!);
    vault.server.before = async ({ path }) => path === '/api/v2/sync/push' ? new Response('{}', { status: 507 }) : undefined;
    await syncSealed(vault.account);
    expect(await problem()).toMatchObject({ isReplaced: true });
    vault.server.before = undefined;
    expect(await synced(vault)).toMatchObject({ pushed: 1, unverified: [] });
  });

  it('is done though the server first refuses it without saying for what', async () => {
    const note = await spoiled();
    await replaceWithOwn(await problem());
    let isFirst = true;
    vault.server.before = async ({ path }) => {
      if (path !== '/api/v2/sync/push' || !isFirst) return undefined;
      isFirst = false;
      return new Response(JSON.stringify({ accepted: [], rejected: [{ kind: 'note', id: note.id }], skipped: [], missingBlobs: [] }));
    };
    expect(await synced(vault)).toMatchObject({ pushed: 1, unverified: [] });
  });

  it('is to be chosen again if the server has another bad one by then', async () => {
    const note = await spoiled();
    await replaceWithOwn(await problem());
    vault.server.plant(vault.account, { ...await sealed(vault.keys, noteBody({ hashChain: [token('worse')] })), id: note.id });
    const outcome = await synced(vault);
    expect(outcome.unverified).toMatchObject([{ id: note.id, reason: 'sealed' }]);
    expect(outcome.unverified[0].isReplaced).toBeUndefined();
    expect(await replaceWithOwn(outcome.unverified[0])).toBe(true);
    expect(await synced(vault)).toMatchObject({ unverified: [] });
  });

  it('goes for a search too', async () => {
    const search = await savedSearches.create('Work', '#work');
    await synced(vault);
    vault.server.plant(vault.account, { ...await sealed(vault.keys, searchBody()), id: search.id });
    await synced(vault);
    expect(await replaceWithOwn(await problem())).toBe(true);
    expect(await synced(vault)).toMatchObject({ pushed: 1, unverified: [] });
    expect(await serverBody<'search'>(vault, 'search', search.id)).toMatchObject({ name: 'Work' });
  });

  it('is not possible without a copy, in a conflict, or for what never changes', async () => {
    const bad = { kind: 'note' as const, id: ID(5), rev: token('x'), reason: 'sealed' };
    expect(await replaceWithOwn(bad)).toBe(false);
    expect(canReplace({ ...bad, kind: 'version' })).toBe(false);
    expect(canReplace({ ...bad, kind: 'file' })).toBe(false);
    expect(canReplace({ ...bad, rev: undefined })).toBe(false);

    const note = await spoiled();
    const conflictData = { noteId: note.id, serverContentHash: token('y'), serverCreatedAt: NOW, detectedAt: NOW } as unknown as ConflictData;
    await syncRepository.updateNoteSyncMetadata(note.id, { lastSyncStatus: 'conflict', conflictData });
    expect(await replaceWithOwn(await problem())).toBe(false);
    expect(await noteOf(note.id)).toEqual(note);
  });
});

describe('fetching one again', () => {
  it('stores it if it is what it says by now', async () => {
    const note = await spoiled();
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id, hashChain: [token('good'), note.contentHash!] })));
    const { result, outcome } = await fetchAgain('note', note.id);
    expect(result).toBe('repaired');
    expect(outcome?.changedNoteIds).toEqual([note.id]);
    expect(await textOf(note.id)).toBe('theirs');
    expect(await syncRepository.getUnverified()).toEqual([]);
  });

  it('leaves everything if it isn\'t', async () => {
    const note = await spoiled();
    expect((await fetchAgain('note', note.id)).result).toBe('failed');
    expect(await noteOf(note.id)).toEqual(note);
    expect(await syncRepository.getUnverified()).toHaveLength(1);
  });

  it('forgets one that the server has no longer', async () => {
    const note = await spoiled();
    vault.server.vaultOf(vault.account).items.clear();
    expect((await fetchAgain('note', note.id)).result).toBe('not-on-server');
    expect(await syncRepository.getUnverified()).toEqual([]);
    expect(await noteOf(note.id)).toEqual(note);
  });

  it('says nothing about a push that was refused', async () => {
    const note = await noteService.createNote('mine');
    await synced(vault);
    await noteService.updateNote(note.id, { content: 'changed here' });
    const told = { kind: 'note' as const, id: note.id, reason: 'noHead' };
    await getDB().put(STORES.SEALED_SYNC, told, `unverified:note:${note.id}`);
    expect((await fetchAgain('note', note.id)).outcome?.unverified).toEqual([told]);
    expect((await synced(vault)).unverified).toEqual([]);
  });

  it('counts what is being typed', async () => {
    const note = await spoiled();
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: note.id })));
    isLocked.set(false);
    const release = registerPendingSave(async () => { await noteService.updateNote(note.id, { content: 'typed' }); });
    const { outcome } = await fetchAgain('note', note.id);
    release();
    expect(await textOf(note.id)).toBe('typed');
    expect(outcome?.conflictNoteIds).toEqual([note.id]);
  });

  it('goes by the same rules as a pull', async () => {
    const note = await spoiled();
    await noteService.updateNote(note.id, { content: 'changed here' });
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token('gone'), note.contentHash!]));
    expect((await fetchAgain('note', note.id)).result).toBe('repaired');
    expect(await textOf(note.id)).toBe('changed here');
    vault.server.plant(vault.account, await sealed(vault.keys, versionBody({ noteId: note.id })));
    expect((await fetchAgain('version', ID(30))).result).toBe('repaired');
    expect(await getDB().get(STORES.NOTE_VERSIONS, ID(30))).toMatchObject({ contentHash: token('was') });
  });

  it('asks nothing of an account that isn\'t the one that was joined', async () => {
    const note = await spoiled();
    vault.server.vaultOf(vault.account).generation = 9;
    expect((await fetchAgain('note', note.id)).result).toBe('failed');
    expect(vault.server.requests.map(({ path }) => path)).toEqual(['/api/v2/vault']);
    expect(pushes(vault)).toEqual([]);
  });
});

describe('vault health', () => {
  it('shows what can\'t be verified, and fetches it again from there', async () => {
    await spoiled();
    const panel = mount(VaultHealthPanel, { target: document.body });
    try {
      await vi.waitFor(() => {
        flushSync();
        expect(document.querySelector('[data-testid="vault-health-unverified"]')).not.toBeNull();
      });
      vault.server.requests = [];
      document.querySelector<HTMLButtonElement>('[data-testid="vault-health-unverified"] li div button')!.click();
      await vi.waitFor(() => expect(vault.server.requests).not.toEqual([]));
      await vi.waitFor(() => { flushSync(); expect(document.querySelector('[role="status"]')?.textContent).not.toBe(''); });
    } finally {
      await unmount(panel);
    }
  });

  it('has everything of the last sync, and of the records after a start', async () => {
    const note = await spoiled();
    const search = await savedSearches.create('Work', '#work');
    vault.server.isBad = ({ kind }) => kind === 'search';
    await noteService.createNote('another');
    settings.set({ ...get(settings), syncEnabled: true });
    await syncService.syncNow();
    const problems = get(sealedProblems);
    expect(problems.unverified).toMatchObject([{ kind: 'note', id: note.id }]);
    expect(problems.heldBack).toMatchObject([{ kind: 'search', id: search.id, reason: 'bad_request' }]);
    resetVaultHealth();
    await loadSealedProblems();
    expect(get(sealedProblems)).toEqual(problems);
  });
});
