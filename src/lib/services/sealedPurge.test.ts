/** The bin empties itself at an unlock, which mustn't delete for everybody what another device has taken out of it */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { hash, oldNote, oldVault, putRows } from '../../test/oldVault';
import { closeVault, EARLIER, ID, noteBody, NOW, sealed, synced, type JoinedVault } from '../../test/sealedVault';
import { PASSWORD } from '../../test/secrets';
import { oldNote as sentNote, oldWorld, plantOld, type OldWorld } from '../../test/movingVault';
import { settings } from '../stores/appStore';
import type { UserSettings } from '../types';
import { cryptoService } from './crypto';
import { requireMasterKey } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { join } from './sealedJoin';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { versionRepository } from './versionRepository';

const LONG_AGO = '2026-10-01T10:00:00.000Z';

describe('a note that has been in this bin for more than a month, and that another device has taken out', () => {
  let world: JoinedVault;
  const joins = async () => { expect(await join(PASSWORD)).toMatchObject({ state: 'joined' }); await synced(world); };
  const stopsHalfway = async () => {
    world.server.before = async ({ path }) => path.endsWith('/sync/pull') ? new Response('{}', { status: 500 }) : undefined;
    expect(await join(PASSWORD)).toMatchObject({ state: 'stopped', isIn: true });
    world.server.before = undefined;
  };
  const unlocks = () => noteService.purgeOldDeletedNotes();

  beforeEach(async () => {
    world = await oldVault();
    const note = await oldNote(1, { text: 'kept', deleted: true, deletedAt: LONG_AGO, binnedAt: LONG_AGO, modifiedAt: LONG_AGO });
    await putRows({ notes: [note] });
    // Version 1 moved no hash for that
    const token = note.contentHash!;
    world.server.plant(world.account, await sealed(world.keys, noteBody({ content: 'kept', modifiedAt: NOW, contentHash: token, hashChain: [token] })));
  });
  afterEach(async () => { await closeVault(); vi.restoreAllMocks(); });

  it.each([
    ['before this device joins', async () => { await unlocks(); await joins(); }],
    ['while it joins', async () => { await stopsHalfway(); await unlocks(); await joins(); }],
    ['once it has joined', async () => { await joins(); await unlocks(); }],
  ])('is still there if the bin is emptied %s', async (_when, act) => {
    await act();
    await synced(world);
    expect(world.server.vaultOf(world.account).items.get(`note ${ID(1)}`)!.item.gone).toBe(false);
    expect(await noteService.getNote(ID(1))).toMatchObject({ content: 'kept', deleted: false });
  });

  it('is still there if the joining begins just as it is purged', async () => {
    const { isJoined } = syncRepository;
    vi.spyOn(syncRepository, 'isJoined').mockImplementationOnce(async () => {
      const answer = await isJoined.call(syncRepository);
      await stopsHalfway();
      return answer;
    });
    expect(await unlocks()).toBe(0);
    await joins();
    expect(await noteService.getNote(ID(1))).toMatchObject({ content: 'kept', deleted: false });
  });

  it('is purged at the next unlock if it is still in the bin then', async () => {
    world.server.vaultOf(world.account).items.clear();
    await stopsHalfway();
    expect(await unlocks()).toBe(0);
    await joins();
    expect(await unlocks()).toBe(1);
    expect(await noteService.getNote(ID(1))).toBeNull();
  });
});

describe('a note that came back after it had been deleted for good', () => {
  let world: JoinedVault;
  beforeEach(async () => { world = await oldVault(); });
  afterEach(closeVault);

  // In version 1 another device deleted it, and a third one brought it back, in a state from before the one that is held here
  it('isn\'t deleted for everybody by the bin of a device that held it back and joins', async () => {
    const [before, last] = [hash('before'), hash('last')];
    await putRows({ notes: [await oldNote(1, { text: 'last text', contentHash: last, parentHash: before, hashChain: [last, before], deleted: true, deletedAt: LONG_AGO, deletionHeld: true })] });
    world.server.plant(world.account, await sealed(world.keys, noteBody({ content: 'back again', contentHash: before, hashChain: [before] })));
    expect(await join(PASSWORD)).toMatchObject({ state: 'joined' });
    await noteService.purgeOldDeletedNotes();
    await synced(world);
    expect(world.server.vaultOf(world.account).items.get(`note ${ID(1)}`)!.item.gone).toBe(false);
    expect(await noteService.getNote(ID(1))).toMatchObject({ content: 'back again', deleted: false });
    const versions = await versionRepository.getVersionsForNote(ID(1));
    const texts = await Promise.all(versions.map(({ content }) => cryptoService.decryptText(JSON.parse(content), requireMasterKey())));
    expect(texts).toContain('last text');
  });
});

describe('the bin of a device that hasn\'t joined, emptied at an unlock before its first sync', () => {
  let world: OldWorld;
  const BINNED = '2026-10-01T10:00:00.000Z';
  const syncs = async () => { expect(await syncService.syncNow()).toMatchObject({ success: true }); };
  /** Binned here or there for long enough, and both have it so */
  const isBinned = async (modifiedAt: string) => {
    await putRows({ notes: [await oldNote(1, { text: 'kept', deleted: true, deletedAt: BINNED, binnedAt: BINNED, modifiedAt })] });
    await plantOld(world, { notes: [await sentNote(1, { text: 'kept', deleted: true, deletedAt: BINNED, modifiedAt })] });
  };

  beforeEach(async () => {
    for (const level of ['log', 'warn'] as const) vi.spyOn(console, level).mockImplementation(() => {});
    world = await oldWorld();
    settings.set({ syncEnabled: true } as UserSettings);
  });
  afterEach(async () => { await closeVault(); vi.restoreAllMocks(); });

  it('leaves a note that another device has taken out of it, on both', async () => {
    await isBinned(BINNED);
    const there = world.old.notes.get(ID(1))!;
    Object.assign(there, { deleted: false, deletedAt: undefined, modifiedAt: EARLIER });
    world.old.touch(there);

    await noteService.purgeOldDeletedNotes();
    await syncs();
    await syncs();
    expect(world.old.notes.get(ID(1))).toMatchObject({ deleted: false });
    expect(await noteService.getNote(ID(1))).toMatchObject({ content: 'kept', deleted: false });
  });

  it.each([
    ['as it was binned', BINNED],
    ['changed in the bin since, which both know', EARLIER],
    ['binned by a client whose times are finer than this one\'s', '2026-10-01T10:00:00.123456789+00:00'],
  ])('deletes one for good everywhere that nobody has taken out: %s', async (_what, modifiedAt) => {
    await isBinned(modifiedAt);
    expect(await noteService.purgeOldDeletedNotes()).toBe(1);
    await syncs();
    await syncs();
    expect(world.old.notes.has(ID(1))).toBe(false);
    expect(world.old.tombstones.has(ID(1))).toBe(true);
    expect(await noteService.getNote(ID(1))).toBeNull();
  });

  it('takes no date from a server for it that is still to come', async () => {
    const ahead = '2027-06-01T10:00:00.000Z';
    await putRows({ notes: [await oldNote(1, { deleted: true, deletedAt: ahead, binnedAt: BINNED, modifiedAt: ahead })] });
    await noteService.purgeOldDeletedNotes();
    expect(await noteRepository.getPendingDeletions()).toEqual([{ id: ID(1), deletedAt: NOW }]);
  });
});
