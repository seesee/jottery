/**
 * What the person does to notes while a sync goes on, at each point of a sync with every kind
 * of item in it. The points are counted in an undisturbed run, not listed here.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

import { agrees, allTexts, arrange, at, noteOf, undisturbed, type Name } from '../../test/busyVault';
import { actAt, points, reset, worthActingAt } from '../../test/points';
import { closeVault, EARLIER, synced, type JoinedVault } from '../../test/sealedVault';
import { isLocked } from '../stores/appStore';
import type { ExportData } from '../types';
import { registerPendingSave } from '../utils/pendingSave';
import { resolveKeepBoth, resolveKeepMine, resolveKeepServer } from './conflictService';
import { importNotes } from './exportService';
import { noteService } from './noteService';
import { syncSealed } from './sealedSync';
import { isInConflict, syncRepository } from './syncRepository';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

afterEach(async () => {
  reset();
  await closeVault();
});

const isWaiting = async (name: Name) => isInConflict((await syncRepository.getNoteSyncMetadata(at(name))) ?? undefined);
const importOver = (...names: Name[]) => importNotes({
  version: '1.0', exportDate: EARLIER,
  notes: names.map(name => ({ id: at(name), createdAt: EARLIER, modifiedAt: EARLIER, content: 'imported', tags: [], attachments: [], pinned: false })),
} as unknown as ExportData, 'replace');

describe('with the person at work at any point of a sync,', () => {
  interface Acts {
    act: (vault: JoinedVault) => Promise<unknown>;
    /** What has to be true once both sides have synced */
    check?: (label: string) => Promise<void>;
  }
  const contentOf = async (name: Name) => (await noteService.getNote(at(name)))?.content;

  // Each act is on a note of its own, so all are done at the same point
  it.each<[string, () => Acts]>([
    ['typing', () => {
      const names: Name[] = ['fresh', 'changed', 'conflict', 'rebased', 'changedThere', 'deletedThere', 'binned'];
      const typed = new Set<Name>();
      return {
        act: async () => {
          for (const name of names) {
            if (!await noteOf(at(name))) continue;
            await noteService.updateNote(at(name), { content: 'typed meanwhile' });
            typed.add(name);
          }
        },
        check: async label => { for (const name of typed) expect(await contentOf(name), `${name}, ${label}`).toBe('typed meanwhile'); },
      };
    }],
    ['binning, restoring, deleting, pinning, and keeping mine', () => ({
      act: async () => {
        await noteService.deleteNote(at('changed'));
        await noteService.restoreNote(at('binned'));
        await noteService.permanentlyDeleteNote(at('fresh'));
        await noteService.togglePin(at('changedThere'));
        await noteService.togglePin(at('lostFile'));
        if (await isWaiting('conflict')) await resolveKeepMine(at('conflict'));
      },
      check: async label => {
        for (const name of ['changedThere', 'lostFile'] as const) expect(await noteOf(at(name)), `${name}, ${label}`).toMatchObject({ pinned: true });
        expect(await contentOf('conflict'), label).toBe('conflict here');
      },
    })],
    ['importing over what is here, and keeping the server\'s', () => {
      let isKept = false;
      return {
        act: async () => {
          expect(await importOver('changed', 'changedThere', 'deletedThere', 'rebased')).toMatchObject({ imported: 4, errors: [] });
          isKept = await isWaiting('conflict');
          if (isKept) await resolveKeepServer(at('conflict'));
        },
        check: async label => {
          for (const name of ['changed', 'changedThere', 'deletedThere', 'rebased'] as const) expect(await contentOf(name), `${name}, ${label}`).toBe('imported');
          expect(await contentOf('conflict'), label).toBe(isKept ? 'conflict there' : 'conflict here');
        },
      };
    }],
    ['text that the editor hasn\'t saved yet, and keeping both', () => {
      const names: Name[] = ['fresh', 'changed', 'rebased', 'changedThere', 'binned'];
      let isTyped = false;
      const save = async () => {
        if (!isTyped) return;
        isTyped = false;
        for (const name of names) await noteService.updateNote(at(name), { content: 'not saved yet' });
      };
      isLocked.set(false);
      const release = registerPendingSave(save);
      return {
        act: async () => {
          isTyped = true;
          if (await isWaiting('conflict')) await resolveKeepBoth(at('conflict'));
        },
        check: async label => {
          release();
          for (const name of names) expect(await contentOf(name), `${name}, ${label}`).toBe('not saved yet');
          expect(await contentOf('conflict'), label).toBe('conflict here');
        },
      };
    }],
  ])('%s is not lost, and both sides agree in the end', async (_what, acts) => {
    const { all } = await undisturbed();
    for (const point of worthActingAt(all)) {
      const label = `after ${all[point - 1]} ${point} of ${all.length}`;
      const vault = await arrange();
      const { act, check } = acts();
      actAt(point, () => act(vault));
      const { error } = await syncSealed(vault.account);
      if (error) throw error;
      expect(points.pass, label).toBeUndefined();
      await synced(vault);
      await synced(vault);
      await check?.(label);
      expect(await allTexts(), label).toContain('conflict there');
      await agrees(vault, label);
      await closeVault();
    }
  }, 120_000);
});
