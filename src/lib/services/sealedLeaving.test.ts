/**
 * Leaving the account, and joining it again as another, at each point of a sync with every kind
 * of item in it. The points are counted in an undisturbed run, not listed here.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

import { agrees, allTexts, arrange, everything, undisturbed } from '../../test/busyVault';
import { actAt, reset, worthActingAt } from '../../test/points';
import { closeVault, synced, SYNC_KEY, type JoinedVault } from '../../test/sealedVault';
import { getDB, STORES } from './db';
import { syncSealed } from './sealedSync';
import { syncRepository } from './syncRepository';
import { joinAtOnce } from '../../test/joinAtOnce';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

afterEach(async () => {
  reset();
  await closeVault();
});

describe('an account that is left at any point of a sync', () => {
  const OWN = ['fresh', 'changed here', 'conflict here', 'rebased here', 'binned', 'lostFile here', 'version here'];

  it.each<[string, (vault: JoinedVault) => Promise<unknown>, boolean]>([
    ['gets nothing more', () => syncRepository.leave(), false],
    ['and joined as another gets nothing more of the first, and all of the second', async ({ account, server }) => {
      server.vaultOf(account).generation = 2;
      await joinAtOnce(SYNC_KEY, 2, account.keyId);
    }, true],
  ])('%s', async (_what, act, isJoined) => {
    const { all } = await undisturbed();
    for (const point of worthActingAt(all)) {
      const label = `after ${all[point - 1]} ${point} of ${all.length}`;
      const vault = await arrange();
      let before: unknown;
      actAt(point, async () => {
        await act(vault);
        before = [await everything(vault), await getDB().getAll(STORES.SEALED_SYNC)];
      });
      const { stopped, error } = await syncSealed(vault.account);
      if (error) throw error;
      // The server may be the first to say that the account is another. Only the records are read after the last write
      const reasons = isJoined ? ['left', 'needsKey', 'moving'] : ['left'];
      expect(point < all.lastIndexOf('writing') + 1 ? reasons : [undefined, ...reasons], label).toContain(stopped);
      const [local, records] = before as [{ server: unknown; serverFiles: unknown }, unknown[]];
      const now = await everything(vault) as typeof local;
      expect({ ...now, server: null, serverFiles: null }, label).toEqual({ ...local, server: null, serverFiles: null });
      expect(await getDB().getAll(STORES.SEALED_SYNC), label).toEqual(records);
      if (!isJoined) {
        expect(records, label).toEqual([]);
        await joinAtOnce(SYNC_KEY, 1, vault.account.keyId);
      }
      // Joined again, it comes to an end, with nothing lost that was written here
      await synced(vault);
      await synced(vault);
      expect(await allTexts(), label).toEqual(expect.arrayContaining(OWN));
      await agrees(vault, label);
      await closeVault();
    }
  }, 120_000);
});
