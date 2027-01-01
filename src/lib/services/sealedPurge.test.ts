/** The bin empties itself at an unlock, which mustn't delete for everybody what another device has taken out of it */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { oldNote, oldVault, putRows } from '../../test/oldVault';
import { closeVault, ID, noteBody, NOW, sealed, synced, type JoinedVault } from '../../test/sealedVault';
import { PASSWORD } from '../../test/secrets';
import { noteService } from './noteService';
import { join } from './sealedJoin';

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
  afterEach(closeVault);

  it.each([
    ['while it joins', async () => { await stopsHalfway(); await unlocks(); await joins(); }],
    ['once it has joined', async () => { await joins(); await unlocks(); }],
  ])('is still there if the bin is emptied %s', async (_when, act) => {
    await act();
    await synced(world);
    expect(world.server.vaultOf(world.account).items.get(`note ${ID(1)}`)!.item.gone).toBe(false);
    expect(await noteService.getNote(ID(1))).toMatchObject({ content: 'kept', deleted: false });
  });

  it('goes if the bin is emptied before this device joins, as version 1 lets a deletion of that moment win', async () => {
    await unlocks();
    await joins();
    expect(world.server.vaultOf(world.account).items.get(`note ${ID(1)}`)!.item.gone).toBe(true);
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
