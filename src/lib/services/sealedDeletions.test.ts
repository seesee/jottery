/** Deletions that come down: what they read, and what becomes of the files of the notes that they take away */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { actAt, points, reset, type Point } from '../../test/points';
import { closeVault, EARLIER, encrypt, ID, joinedVault, noteBody, NOW, sealed, sealedDeletion, serverBody, synced, token, type JoinedVault } from '../../test/sealedVault';
import { isLocked } from '../stores/appStore';
import type { Attachment, Note, NoteVersion } from '../types';
import { createSaveQueue, EditorSession, stateOf } from '../utils/editorSession';
import { registerPendingSave } from '../utils/pendingSave';
import { toast } from '../utils/toast.svelte';
import { attachmentService } from './attachmentService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import { syncSealed } from './sealedSync';
import { isInConflict, syncRepository } from './syncRepository';

vi.mock('./db', async importOriginal => (await import('../../test/points')).watched(await importOriginal<typeof import('./db')>()));

let vault: JoinedVault;
beforeEach(async () => { vault = await joinedVault(); });
afterEach(async () => {
  reset();
  isLocked.set(true);
  await closeVault();
  vi.restoreAllMocks();
});

const noteOf = (id: string): Promise<Note | undefined> => getDB().get(STORES.NOTES, id);
const isHere = async (id: string) => await getDB().getKey(STORES.ATTACHMENTS, id) !== undefined;
const file = (name: string) => attachmentService.addAttachment(new File([name], `${name}.txt`, { type: 'text/plain' }));

/** Notes with a file each that both sides have, and that another device then deletes for good */
async function deletedElsewhere(count: number): Promise<{ note: Note; attachment: Attachment }[]> {
  const all = [];
  for (let n = 0; n < count; n++) {
    const attachment = await file(`file ${n}`);
    all.push({ note: await noteService.createNote(`note ${n}`, [], { attachments: [attachment] }), attachment });
  }
  await synced(vault);
  for (const { note } of all) {
    const head = (await serverBody<'note'>(vault, 'note', note.id))!;
    vault.server.plant(vault.account, await sealedDeletion(vault.keys, note.id, [token(`gone ${note.id.slice(0, 8)}`), ...head.hashChain]));
  }
  return all;
}

/** Notes that fill the vault */
async function many(count: number): Promise<void> {
  const note = await noteService.createNote('one of many');
  await synced(vault);
  const clean = (await noteOf(note.id))!;
  for (let n = 0; n < count; n++) await getDB().put(STORES.NOTES, { ...clean, id: ID(100 + n), modifiedAt: EARLIER });
}

it('a page of them reads the vault in parts and once, and holds up no save for it', async () => {
  await many(700);
  const all = await deletedElsewhere(8);
  const reads: { store: string; mode: IDBTransactionMode; count?: number; found: number }[] = [];
  for (const [of, storeOf] of [[IDBObjectStore, (it: IDBObjectStore) => it], [IDBIndex, (it: IDBIndex) => it.objectStore]] as const) {
    const { prototype } = of as unknown as { prototype: { getAll: (range?: unknown, count?: number) => IDBRequest<unknown[]> } };
    const original = prototype.getAll;
    vi.spyOn(prototype, 'getAll').mockImplementation(function (this: unknown, range?: unknown, count?: number) {
      const request = original.call(this as never, range, count);
      const store = (storeOf as (it: unknown) => IDBObjectStore)(this);
      const read = { store: store.name, mode: store.transaction.mode, count, found: 0 };
      reads.push(read);
      request.addEventListener('success', () => { read.found = request.result.length; });
      return request;
    });
  }
  await synced(vault);
  vi.restoreAllMocks();

  for (const { note, attachment } of all) {
    expect(await noteOf(note.id)).toBeUndefined();
    expect(await isHere(attachment.id)).toBe(false);
  }
  const ofVault = reads.filter(({ store }) => [STORES.NOTES, STORES.NOTE_VERSIONS, STORES.SYNC_METADATA].includes(store as never));
  for (const { store, mode, found } of ofVault) expect(found, `${mode} of ${store}`).toBeLessThanOrEqual(mode === 'readwrite' ? 10 : 100);
  // What is to be sent, the guard's count, whether anything names the files, and what is lacking
  const notes = ofVault.filter(({ store }) => store === STORES.NOTES).reduce((sum, { found }) => sum + found, 0);
  expect(notes).toBeLessThanOrEqual(5 * 710);
}, 60_000);

describe('the files of a note that is deleted', () => {
  it.each<[string, (note: Note, attachment: Attachment) => Promise<unknown>]>([
    ['another note', (_, attachment) => noteService.createNote('another', [], { attachments: [attachment] })],
    ['a version of another note', async (_, attachment) => {
      const other = await noteService.createNote('another');
      await getDB().put(STORES.NOTE_VERSIONS, {
        versionKey: ID(30), noteId: other.id, version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt('was'), tags: [], attachments: [attachment],
        reason: 'sync', contentHash: token('was'),
      } as NoteVersion);
    }],
  ])('stay if %s names them', async (_who, name) => {
    const [{ note, attachment }] = await deletedElsewhere(1);
    await name(note, attachment);
    await synced(vault);
    expect(await noteOf(note.id)).toBeUndefined();
    expect(await isHere(attachment.id)).toBe(true);
  });

  it('go even if the sync ends before its end, and their thumbnails with them', async () => {
    const [{ note, attachment }] = await deletedElsewhere(1);
    await getDB().put(STORES.THUMBNAILS, new ArrayBuffer(1), attachment.id);
    for (let n = 0; n < 120; n++) vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ id: ID(500 + n) })));
    let pulls = 0;
    vault.server.before = async ({ path }) => path === '/api/v2/sync/pull' && ++pulls === 2 ? new Response('{}', { status: 500 }) : undefined;
    expect(await syncSealed(vault.account)).toMatchObject({ stopped: 'serverError' });
    expect(await noteOf(note.id)).toBeUndefined();
    expect(await isHere(attachment.id)).toBe(false);
    expect(await getDB().getKey(STORES.THUMBNAILS, attachment.id)).toBeUndefined();
  });

  it('are never taken from a note that the person makes with them meanwhile', async () => {
    const all: Point[] = [];
    await deletedElsewhere(1);
    points.pass = async point => { all.push(point); };
    await synced(vault);
    reset();
    let kept = 0;
    let isLateEnough = false;
    for (let point = 1; point <= all.length; point++) {
      await closeVault();
      vault = await joinedVault();
      const [{ note, attachment }] = await deletedElsewhere(1);
      let made: Note | undefined;
      actAt(point, async () => {
        // As the editor does that still shows the note. Once the file is gone there is nothing to name
        if (!(await isHere(attachment.id))) return;
        isLateEnough ||= !(await noteOf(note.id));
        made = await noteService.createNote('again', [], { attachments: [attachment] });
      });
      await synced(vault);
      reset();
      if (!made) continue;
      kept++;
      expect(await isHere(attachment.id), `at ${point} of ${all.length}`).toBe(true);
    }
    expect(kept).toBeGreaterThan(5);
    expect(isLateEnough).toBe(true);
  }, 60_000);

  it('are never taken from a note that was begun with them before it went, whenever it is stored', async () => {
    /** Begin the note as the page comes, which dates it, and let it be stored at a point */
    const beginning = async (point: number | undefined) => {
      const [{ attachment }] = await deletedElsewhere(1);
      const encryptText = cryptoService.encryptText.bind(cryptoService);
      let release = () => {};
      const isReleased = new Promise<void>(resolve => { release = resolve; });
      vi.spyOn(cryptoService, 'encryptText').mockImplementation(async (text, key) => {
        if (text === 'begun before') await isReleased;
        return encryptText(text, key);
      });
      let making: Promise<Note> | undefined;
      vault.server.after = async ({ path }) => {
        if (path === '/api/v2/sync/pull' && !making) {
          making = noteService.createNote('begun before', [], { attachments: [attachment] });
          vi.setSystemTime(new Date(Date.parse(NOW) + 1000));
        }
        await points.pass?.('request');
        return undefined;
      };
      const all: Point[] = [];
      let isStored = false;
      points.pass = async kind => {
        if (all.push(kind) !== point) return;
        points.pass = undefined;
        if (!making || !(await isHere(attachment.id))) return;
        release();
        await making;
        isStored = true;
      };
      await synced(vault);
      reset();
      release();
      await making;
      const isKept = !isStored || await isHere(attachment.id);
      vi.restoreAllMocks();
      return { count: all.length, isStored, isKept };
    };

    const { count } = await beginning(undefined);
    let stored = 0;
    for (let point = 1; point <= count; point++) {
      await closeVault();
      vault = await joinedVault();
      const { isStored, isKept } = await beginning(point);
      if (isStored) stored++;
      expect(isKept, `at ${point} of ${count}`).toBe(true);
    }
    expect(stored).toBeGreaterThan(5);
  }, 60_000);

  it('stay if something typed into the note is still to be saved in a new one', async () => {
    vi.spyOn(toast, 'info').mockImplementation(() => {});
    isLocked.set(false);
    const [{ note, attachment }] = await deletedElsewhere(1);
    const shown = (await noteService.getNote(note.id))!;
    let held = stateOf(shown);
    const session = new EditorSession(shown, { read: () => held, write: state => { held = state; } });
    const queue = createSaveQueue();
    const stop = registerPendingSave(() => queue(async () => { await session.save(); }));
    let isTyped = false;
    points.pass = async () => {
      if (isTyped || await noteOf(note.id)) return;
      isTyped = true;
      held = { ...held, content: 'typed as it went' };
    };
    await synced(vault);
    reset();
    await queue(() => session.save()); // The editor's pause is over
    stop();
    expect(isTyped).toBe(true);
    expect(session.noteId).not.toBe(note.id);
    expect((await noteOf(session.noteId))!.attachments.map(({ id }) => id)).toEqual([attachment.id]);
    expect(await isHere(attachment.id)).toBe(true);
  });
});

it('what is typed as the note goes is saved: in the note, or in a new one, and the person is told', async () => {
  const told = vi.spyOn(toast, 'info').mockImplementation(() => {});
  isLocked.set(false);
  const all: Point[] = [];
  await deletedElsewhere(1);
  points.pass = async point => { all.push(point); };
  await synced(vault);
  reset();
  let inNew = 0;
  for (let point = 1; point <= all.length; point++) {
    await closeVault();
    vault = await joinedVault();
    told.mockClear();
    const [{ note, attachment }] = await deletedElsewhere(1);
    const shown = (await noteService.getNote(note.id))!;
    let held = stateOf(shown);
    const session = new EditorSession(shown, { read: () => held, write: state => { held = state; } });
    const queue = createSaveQueue();
    const stop = registerPendingSave(() => queue(async () => { await session.save(); }));
    actAt(point, async () => { held = { ...held, content: 'typed as it went' }; });
    await synced(vault);
    reset();
    await queue(() => session.save()); // The editor's pause is over
    stop();
    await synced(vault);

    const label = `at ${point} of ${all.length}`;
    const stored = (await noteService.getNote(session.noteId))!;
    expect(stored, label).toMatchObject({ content: 'typed as it went', deleted: false, needsSync: false });
    expect(await serverBody<'note'>(vault, 'note', session.noteId), label).toMatchObject({ content: 'typed as it went' });
    for (const { id } of stored.attachments) expect(await isHere(id), label).toBe(true);
    const isNew = session.noteId !== note.id;
    expect(told, label).toHaveBeenCalledTimes(isNew ? 1 : 0);
    if (isNew) {
      inNew++;
      expect(await noteOf(note.id), label).toBeUndefined();
    } else {
      expect(stored.attachments.map(({ id }) => id), label).toEqual([attachment.id]);
    }
  }
  expect(inNew).toBeGreaterThan(0);
  expect(inNew).toBeLessThan(all.length);
}, 60_000);

it.each([['locked', { locked: true }], ['archived', { archived: true }]])('what is typed as a note comes that is %s goes into it or into a new one, never nowhere', async (_state, flags) => {
  const told = vi.spyOn(toast, 'info').mockImplementation(() => {});
  isLocked.set(false);
  const closedElsewhere = async () => {
    const attachment = await file('a file');
    const note = await noteService.createNote('base', ['tag'], { attachments: [attachment] });
    await synced(vault);
    const head = (await serverBody<'note'>(vault, 'note', note.id))!;
    vault.server.plant(vault.account, await sealed(vault.keys, noteBody({ ...head, ...flags, hashChain: [token('closed'), ...head.hashChain] })));
    return { note, attachment };
  };
  const all: Point[] = [];
  await closedElsewhere();
  points.pass = async point => { all.push(point); };
  await synced(vault);
  reset();
  let inNew = 0;
  for (let point = 1; point <= all.length; point++) {
    await closeVault();
    vault = await joinedVault();
    told.mockClear();
    const { note, attachment } = await closedElsewhere();
    const shown = (await noteService.getNote(note.id))!;
    let held = stateOf(shown);
    const session = new EditorSession(shown, { read: () => held, write: state => { held = state; } });
    const queue = createSaveQueue();
    const stop = registerPendingSave(() => queue(async () => { await session.save(); }));
    actAt(point, async () => { held = { ...held, content: 'typed meanwhile' }; });
    await synced(vault);
    reset();
    await queue(() => session.save()); // The editor's pause is over
    stop();
    await synced(vault);

    const label = `at ${point} of ${all.length}`;
    const isNew = session.noteId !== note.id;
    expect(told, label).toHaveBeenCalledTimes(isNew ? 1 : 0);
    if (!isNew) {
      // It was saved before the other state came, which is a conflict as always
      const state = await syncRepository.getNoteSyncMetadata(note.id);
      const texts = [(await noteOf(note.id))!, ...await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', note.id) as NoteVersion[]].map(({ content }) => content);
      if (isInConflict(state)) texts.push(state!.conflictData!.serverContent);
      expect(await Promise.all(texts.map(text => cryptoService.decryptText(JSON.parse(text), requireMasterKey()))), label).toContain('typed meanwhile');
      continue;
    }
    inNew++;
    expect(await noteService.getNote(note.id), label).toMatchObject({ content: 'base', needsSync: false, ...flags });
    expect(await serverBody<'note'>(vault, 'note', note.id), label).toMatchObject({ content: 'base', ...flags });
    expect(await serverBody<'note'>(vault, 'note', session.noteId), label).toMatchObject({ content: 'typed meanwhile', tags: ['tag'], locked: false, archived: false });
    expect((await noteOf(session.noteId))!.attachments.map(({ id }) => id), label).toEqual([attachment.id]);
    expect(await isHere(attachment.id), label).toBe(true);
  }
  expect(inNew).toBeGreaterThan(0);
});
