/**
 * What seed 2250 of the random devices comes down to: one text in two notes, each deleted for
 * good on another device, with no sync in between.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Household, type Device } from '../../test/devices';
import { getDB, STORES } from './db';
import { noteService } from './noteService';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

/** The parts of a household that a random run picks from */
interface Inside {
  acts: Record<string, () => Promise<unknown>>;
  type(editor: unknown, saves: number): Promise<void>;
  purge(ids: string[], act: () => Promise<unknown>): Promise<void>;
  lookAtTexts(): Promise<void>;
}

let home: Household;
let inside: Inside;
let a: Device;
let b: Device;
let first: string;
let copy: string;

const ids = async () => (await getDB().getAllKeys(STORES.NOTES)).map(String);
const purge = async (id: string) => {
  await inside.purge([id], () => noteService.permanentlyDeleteNote(id));
  await inside.lookAtTexts();
};
const syncAll = async () => {
  for (let round = 0; round < 3; round++) for (const device of [a, b]) { await home.use(device); await home.syncInPeace(); }
};

beforeEach(async () => {
  for (const level of ['log', 'warn', 'error'] as const) vi.spyOn(console, level).mockImplementation(() => {});
  home = new Household(1);
  inside = home as unknown as Inside;
  await home.open(2);
  [a, b] = home.devices;
  // Written, left (so it's in the history), duplicated, and both notes binned; both devices have all that
  await home.use(a);
  await inside.acts.write();
  [first] = await ids();
  await inside.acts.retag();
  await home.leaveEditor();
  await inside.lookAtTexts();
  await noteService.duplicateNote(first);
  copy = (await ids()).find(id => id !== first)!;
  for (const id of [first, copy]) await noteService.deleteNote(id);
  await syncAll();
});
afterEach(() => home.close());

it('has no lost text when each of its two notes was deleted for good on another device', async () => {
  expect([...home.typed[0].inHistoryOf]).toContain(first);
  await home.use(a);
  await purge(first);
  await home.use(b);
  await purge(copy);
  await syncAll();
  expect(await home.lostTexts()).toEqual([]);
});

it('has none when both were deleted on one device', async () => {
  await home.use(a);
  await purge(first);
  await purge(copy);
  await syncAll();
  expect(await home.lostTexts()).toEqual([]);
});

/** A fault: a note goes from everywhere, with its history, though nobody deleted it */
const lose = async (id: string) => {
  const { items } = home.server.vaultOf(a.account);
  for (const [name, body] of await home.onServer()) if (name === `note ${id}` || body.type === 'version' && body.noteId === id) items.delete(name);
  for (const device of [a, b]) {
    await home.use(device);
    await getDB().delete(STORES.NOTES, id);
    for (const version of await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', id)) await getDB().delete(STORES.NOTE_VERSIONS, version.versionKey);
    await inside.lookAtTexts();
  }
};

it('has a lost one when one note was deleted, and the other went without that', async () => {
  await home.use(a);
  await purge(first);
  await syncAll();
  expect(await home.lostTexts()).toEqual([]);
  await lose(copy);
  expect(await home.lostTexts()).toHaveLength(1);
});

it('has a lost one when the first note came back, and then went without being deleted', async () => {
  await home.use(a);
  await purge(first);
  await home.use(b);
  await noteService.restoreNote(first);
  await purge(copy);
  await home.syncInPeace();
  await syncAll();
  expect((await home.onServer()).get(`note ${first}`)?.type).toBe('note');
  expect(await home.lostTexts()).toEqual([]);
  await lose(first);
  expect(await home.lostTexts()).toHaveLength(1);
});
