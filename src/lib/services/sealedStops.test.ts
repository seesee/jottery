/**
 * A sync with every kind of item in it, stopped after each of its requests and each of its
 * transactions, as if the app was closed there, and locked at each point. The points are
 * counted in an undisturbed run, not listed here.
 */
import { afterEach, expect, it, vi } from 'vitest';

import { arrange, at, everything, NAMES, undisturbed, type Name } from '../../test/busyVault';
import { actAt, closeAt, points, reset, worthActingAt } from '../../test/points';
import { closeVault, pushes, synced, type JoinedVault } from '../../test/sealedVault';
import { getDB, STORES } from './db';
import { keyManager } from './keyManager';
import { noteService } from './noteService';
import { syncSealed } from './sealedSync';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

afterEach(async () => {
  reset();
  await closeVault();
});

/** The app starts again, and comes to where it would have been without the stop */
async function goesOn(vault: JoinedVault, end: unknown, label: string): Promise<void> {
  reset();
  await synced(vault);
  expect(await everything(vault), label).toEqual(end);
  vault.server.requests = [];
  await synced(vault);
  expect(pushes(vault), label).toEqual([]);
  await closeVault();
}

it('a sync with everything in it comes to the end that it should', async () => {
  const vault = await arrange();
  const outcome = await synced(vault);
  expect(outcome.conflictNoteIds).toContain(at('conflict'));
  const texts = async (names: Name[]) => Promise.all(names.map(async name => (await noteService.getNote(at(name)))?.content));
  expect(await texts([...NAMES])).toEqual([
    'fresh', 'changed here', undefined, 'conflict here', 'rebased here', 'resurrected there', 'changed there', undefined, 'binned', 'lostFile here', 'collision', 'new there', undefined,
  ]);
  expect(vault.server.vaultOf(vault.account).blobs.size).toBe(3);
  expect(await getDB().count(STORES.ATTACHMENTS)).toBe(3);
  vault.server.requests = [];
  await synced(vault);
  expect(pushes(vault)).toEqual([]);
}, 30_000);

it('a sync that is stopped at any point comes to the same end when the app starts again, even if it is stopped once more', async () => {
  const { all, end } = await undisturbed();
  const stops = all.filter(point => point !== 'reading');
  expect(stops.filter(point => point === 'request').length).toBeGreaterThan(10);
  expect(stops.filter(point => point === 'writing').length).toBeGreaterThan(40);

  for (let point = 1; point <= stops.length; point++) {
    // Not at all the second time, soon after the start, and anywhere
    for (const second of [0, point % 7 + 1, point * 31 % stops.length + 1]) {
      const label = `after ${stops[point - 1]} ${point} of ${stops.length}, and then ${second}`;
      const vault = await arrange();
      closeAt(point);
      expect((await syncSealed(vault.account)).stopped, label).toBeDefined();
      expect(points.isClosed).toBe(true);
      if (second) {
        points.isClosed = false;
        closeAt(second);
        await syncSealed(vault.account);
      }
      await goesOn(vault, end, label);
    }
  }
}, 120_000);

it('a sync that the app is locked in at any point comes to the same end once it is opened again', async () => {
  const { all, end } = await undisturbed();
  let locked = 0;
  const chosen = worthActingAt(all);
  for (const point of chosen) {
    const label = `after ${all[point - 1]} ${point} of ${all.length}`;
    const vault = await arrange();
    const key = keyManager.getMasterKey()!;
    actAt(point, async () => keyManager.clearMasterKey());
    const { stopped } = await syncSealed(vault.account);
    // Near the end nothing needs the key any more
    expect([undefined, 'locked'], label).toContain(stopped);
    if (stopped) locked++;
    keyManager.setMasterKey(key);
    await goesOn(vault, end, label);
  }
  expect(locked).toBeGreaterThan(chosen.length / 2);
}, 120_000);
