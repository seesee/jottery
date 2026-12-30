/**
 * Every way a note or a saved search changes, and what is recorded about it: exactly what
 * it always was, until this device joins a sealed account, and a new token after that
 * (docs/superpowers/plans/2026-12-30-sealed-sync-3-clients.md).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('uuid', () => ({ v4: () => crypto.randomUUID() }));
vi.mock('./syncClient', async original => ({ ...await original<object>(), deleteInboxItem: vi.fn() }));
vi.mock('../utils/toast.svelte', () => ({ toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() } }));
// The message key is what matters here, not its translation
vi.mock('svelte-i18n', async original => ({
  ...await original<object>(),
  _: { subscribe: (run: (format: (key: string) => string) => void) => { run(key => key); return () => undefined; } },
}));

import { cleanupTestDB } from '../../test/db-utils';
import {
  differences, fillVault, fixRandomness, NOTE_CHANGES, NOW, openVault, readRows, SEARCH_CHANGES, type Start,
} from '../../test/changedVault';
import { closeDB } from './db';
import { keyManager } from './keyManager';

beforeEach(async () => {
  fixRandomness();
  await openVault();
});

afterEach(async () => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  keyManager.clearMasterKey();
  closeDB();
  await cleanupTestDB();
});

// The snapshots were made by the code from before tokens (8b17db30). They change only if
// what today's sync relies on is meant to change
describe('not joined, what is stored is what it always was:', () => {
  const STARTS: Start[] = ['clean', 'unsent', 'without a hash'];
  const cases = [
    ...NOTE_CHANGES.flatMap(change => (change.start ? [change.start] : STARTS).map(start => ({ ...change, start }))),
    ...NOTE_CHANGES.filter(({ name }) => ['edit the text', 'put in the bin', 'delete for good'].includes(name))
      .map(change => ({ ...change, start: 'never sent' as Start })),
  ];

  it.each(cases)('$name, a note that is $start', async ({ run, start, drawing }) => {
    await fillVault(start, { drawing });
    const before = await readRows();
    vi.setSystemTime(new Date(NOW));

    await run();

    expect(JSON.stringify(await differences(before, await readRows()), null, 1)).toMatchSnapshot();
  });

  it.each(SEARCH_CHANGES.flatMap(change => (['clean', 'unsent'] as const).map(start => ({ ...change, start }))))(
    '$name, $start', async ({ run, start }) => {
      await fillVault(start);
      const before = await readRows();
      vi.setSystemTime(new Date(NOW));

      await run();

      expect(JSON.stringify(await differences(before, await readRows()), null, 1)).toMatchSnapshot();
    });
});
