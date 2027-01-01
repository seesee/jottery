/**
 * The rules for applying a pulled item, shared with the other clients through
 * docs/sync-rules-fixture.json. A wrong row loses someone's notes, so every
 * client has to decide each case the same way.
 */
import { describe, it, expect } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { caseBodies, type SameNoteCase } from '../../test/sameNote';
import { decidePull, isSameNote, type LocalItem, type PullAction, type RemoteItem } from './pullRules';

interface Case { name: string; local: LocalItem; remote: RemoteItem; action: PullAction }

const fixture = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/sync-rules-fixture.json'), 'utf-8')
) as {
  cases: Case[];
  casesWhileJoining: Case[];
  casesOfSameNote: SameNoteCase[];
};
const all = [...fixture.cases, ...fixture.casesWhileJoining];

// A record, so that a new action doesn't type-check until it is listed here
const ACTIONS: Record<PullAction, true> = {
  ignore: true,
  report: true,
  take: true,
  push: true,
  conflict: true,
  delete: true,
  rebase: true,
  resendDeletion: true,
};

describe('pull rules fixture', () => {
  it.each(fixture.cases)('$name: $action', ({ local, remote, action }) => {
    expect(decidePull(local, remote)).toBe(action);
  });

  it.each(fixture.casesWhileJoining)('$name: $action', ({ local, remote, action }) => {
    expect(decidePull(local, remote, { isJoining: true })).toBe(action);
  });

  it.each(fixture.casesOfSameNote)('$name: $action', async given => {
    const decided = decidePull(given.local, given.remote);
    expect(decided).toBe('conflict'); // or the exception wouldn't come into it
    const { own, theirs } = await caseBodies(given);
    expect(isSameNote(own, theirs) ? 'take' : decided).toBe(given.action);
  });

  it('decides everything but row 15 in the same way while joining', () => {
    for (const { name, local, remote, action } of fixture.cases) {
      if (!name.startsWith('row 15: ')) expect(decidePull(local, remote, { isJoining: true }), name).toBe(action);
    }
  });

  it('has a case for every row of the table', () => {
    const rows = new Set(fixture.cases.map(c => Number(/^row (\d+): /.exec(c.name)?.[1])));

    expect([...rows].sort((a, b) => a - b)).toEqual(Array.from({ length: 20 }, (_, i) => i + 1));
  });

  it('expects every action somewhere', () => {
    const expected = new Set(fixture.cases.map(c => c.action));

    expect([...expected].sort()).toEqual(Object.keys(ACTIONS).sort());
  });

  it('describes only items that can arise', () => {
    for (const { name, local } of all) {
      if (local.state === 'deleted') expect(local.token, name).toBeTruthy();
      if (local.state === 'live' && local.onlyBinned) expect(local.unsent, name).toBe(true);
    }
  });

  it('gives each item a chain that starts with its token, or none without one', () => {
    for (const { name, local, remote } of all) {
      for (const item of [local, remote]) {
        if ('token' in item) {
          expect(item.chain[0] ?? null, name).toBe(item.token);
        }
      }
    }
  });
});
