/**
 * A sync with every kind of item in it, stopped after each of its requests and each of its
 * transactions, as if the app was closed there; and one that the person goes on working beside,
 * at each of the same points. The points are counted in an undisturbed run, not listed here.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  closeVault, EARLIER, encrypt, ID, joinedVault, noteBody, pushes, searchBody, sealed, sealedDeletion, serverBody, synced, token, versionBody,
  type JoinedVault,
} from '../../test/sealedVault';
import { getSent } from '../../test/sealedRecords';
import type { Attachment, DeletionRecord, Note, NoteSyncMetadata, NoteVersion, SavedSearch } from '../types';
import { attachmentService } from './attachmentService';
import { getConflictInfo, resolveKeepMine } from './conflictService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { requireMasterKey } from './keyManager';
import { noteService } from './noteService';
import * as savedSearches from './savedSearchRepository';
import { sealFile } from './sealedItems';
import { syncSealed } from './sealedSync';
import { isInConflict, syncRepository } from './syncRepository';

/** Told of each transaction once it is stored, and of each request once the server has answered it */
const points = vi.hoisted(() => ({ pass: undefined as undefined | ((point: string) => Promise<void>), isClosed: false }));
class Closed extends Error {}

vi.mock('./db', async importOriginal => {
  const db = await importOriginal<typeof import('./db')>();
  const writeTogether = async (...args: Parameters<typeof db.writeTogether>) => {
    if (points.isClosed) throw new Closed();
    const result = await db.writeTogether(...args);
    await points.pass?.('transaction');
    return result;
  };
  return { ...db, writeTogether };
});

afterEach(async () => {
  points.pass = undefined;
  points.isClosed = false;
  await closeVault();
});

const NAMES = [
  'fresh', 'changed', 'deletedHere', 'conflict', 'rebased', 'resurrected', 'changedThere', 'deletedThere', 'binned', 'lostFile', 'collision', 'newThere', 'spoiled',
] as const;
type Name = typeof NAMES[number];
const at = (name: Name) => ID(NAMES.indexOf(name) + 1);
const S = { fresh: ID(51), both: ID(52), deletedHere: ID(53), deletedThere: ID(54), newThere: ID(55), bad: ID(56) };

const noteOf = (id: string): Promise<Note> => getDB().get(STORES.NOTES, id);
const file = (text: string) => attachmentService.addAttachment(new File([text], `${text}.txt`, { type: 'text/plain' }));

async function putVersion(versionKey: string, noteId: string, text: string): Promise<void> {
  await getDB().put(STORES.NOTE_VERSIONS, {
    versionKey, noteId, version: 1, createdAt: EARLIER, syncedAt: EARLIER, content: await encrypt(text), tags: [], attachments: [], reason: 'sync',
    contentHash: token(text),
  } as NoteVersion);
}

async function putSearch(id: string, name: string): Promise<void> {
  const search = { id, name: await encrypt(name), query: await encrypt('q'), order: 1, createdAt: EARLIER, modifiedAt: EARLIER, deleted: false, version: 1 };
  await getDB().put(STORES.SAVED_SEARCHES, { ...search, needsSync: true, contentHash: token(name), hashChain: [token(name)] } as SavedSearch);
}

/** Everything that a sync can meet, waiting on both sides */
async function arrange(): Promise<JoinedVault> {
  const vault = await joinedVault();
  const { account, server, keys } = vault;
  const plant = async (item: ReturnType<typeof sealed>) => server.plant(account, await item);

  const shared: Name[] = ['changed', 'deletedHere', 'conflict', 'rebased', 'resurrected', 'changedThere', 'deletedThere', 'binned', 'collision'];
  for (const name of shared) await noteService.createNote(name, [name], { id: at(name) });
  const kept = await file('kept');
  await noteService.createNote('lostFile', [], { id: at('lostFile'), attachments: [kept] });
  for (const [name, id] of Object.entries(S)) if (!['fresh', 'newThere', 'bad'].includes(name)) await putSearch(id, name);
  await synced(vault);
  const headOf = async (name: Name) => (await noteOf(at(name))).contentHash!;

  // There
  await plant(sealed(keys, noteBody({ id: at('conflict'), content: 'conflict there', hashChain: [token('c'), await headOf('conflict')] })));
  await plant(sealedDeletion(keys, at('rebased'), [token('r'), await headOf('rebased')]));
  await plant(sealed(keys, noteBody({ id: at('resurrected'), content: 'resurrected there', hashChain: [token('s'), await headOf('resurrected')] })));
  await plant(sealed(keys, noteBody({ id: at('changedThere'), content: 'changed there', hashChain: [token('t'), await headOf('changedThere')] })));
  await plant(sealedDeletion(keys, at('deletedThere'), [token('d'), await headOf('deletedThere')]));
  await plant(sealed(keys, versionBody({ versionKey: `${at('collision')}:1`, noteId: at('collision'), content: 'version there', contentHash: token('v there') })));
  await plant(sealed(keys, versionBody({ versionKey: ID(80), noteId: at('newThere'), content: 'older there', contentHash: token('o') })));
  const theirs: Attachment = await file('their file');
  server.vaultOf(account).blobs.set(theirs.id, await sealFile(theirs.id, (await getDB().get(STORES.ATTACHMENTS, theirs.id))!, keys));
  await getDB().delete(STORES.ATTACHMENTS, theirs.id);
  const attachment = { id: theirs.id, filename: 'a.txt', mimeType: 'text/plain', size: 10, createdAt: EARLIER, extra: {} };
  await plant(sealed(keys, noteBody({ id: at('newThere'), content: 'new there', attachments: [attachment], hashChain: [token('n')] })));
  await plant(sealed(keys, noteBody()).then(item => ({ ...item, id: at('spoiled') })));
  const chainOf = async (id: string) => (await getDB().get(STORES.SAVED_SEARCHES, id) as SavedSearch).hashChain!;
  await plant(sealed(keys, searchBody({ id: S.both, name: 'both there', hashChain: [token('b'), ...await chainOf(S.both)] })));
  await plant(sealedDeletion(keys, S.deletedThere, [token('e'), ...await chainOf(S.deletedThere)], 'search'));
  await plant(sealed(keys, searchBody({ id: S.newThere, name: 'search there' })));
  server.vaultOf(account).blobs.delete(kept.id);

  // Here
  await noteService.createNote('fresh', [], { id: at('fresh'), attachments: [await file('my file')] });
  for (const name of ['changed', 'conflict', 'rebased', 'lostFile'] as const) await noteService.updateNote(at(name), { content: `${name} here` });
  await noteService.deleteNote(at('binned'));
  for (const name of ['deletedHere', 'resurrected'] as const) await noteService.permanentlyDeleteNote(at(name));
  await putVersion(`${at('collision')}:1`, at('collision'), 'version here');
  await putSearch(S.fresh, 'fresh');
  await putSearch(S.bad, 'bad');
  await savedSearches.update(S.both, { name: 'both here' });
  await savedSearches.permanentDelete(S.deletedHere);
  server.isBad = ({ id }) => id === S.bad;

  server.requests = [];
  server.before = async () => { if (points.isClosed) throw new Closed(); return undefined; };
  server.after = async () => { await points.pass?.('request'); return undefined; };
  return vault;
}

/** Everything on both sides that anybody could tell, without the tokens and times that are new in each run */
async function everything(vault: JoinedVault): Promise<unknown> {
  const db = getDB();
  const open = (sealedText: string) => cryptoService.decryptText(JSON.parse(sealedText), requireMasterKey());
  const sorted = <T>(all: T[]) => all.sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));
  const states = new Map((await db.getAll(STORES.SYNC_METADATA) as NoteSyncMetadata[]).map(state => [state.noteId, state]));
  const sent = await getSent('version');
  const { account, server } = vault;

  const notes = await Promise.all((await db.getAll(STORES.NOTES) as Note[]).map(async note => {
    const { content, tags, attachments } = (await noteService.getNote(note.id))!;
    return {
      id: note.id, content, tags, deleted: note.deleted, unsent: !!note.needsSync, isServers: note.contentHash === note.serverHash,
      conflict: isInConflict(states.get(note.id)) ? (await getConflictInfo(note.id))?.serverContent : undefined,
      files: await Promise.all(attachments.map(async each => (await attachmentService.getAttachmentData(each)).text())),
    };
  }));
  return {
    notes: sorted(notes),
    versions: sorted(await Promise.all((await db.getAll(STORES.NOTE_VERSIONS) as NoteVersion[]).map(async version =>
      ({ noteId: version.noteId, text: await open(version.content), isSent: sent.has(version.versionKey) })))),
    searches: sorted((await savedSearches.getAll()).map(({ id, name }) => ({ id, name }))),
    unsentSearches: (await db.getAll(STORES.SAVED_SEARCHES) as SavedSearch[]).filter(({ needsSync }) => needsSync).map(({ id }) => id),
    deletions: sorted((await db.getAll(STORES.DELETIONS) as DeletionRecord[]).map(({ id, kind, synced: isSynced }) => ({ id, kind, isSynced }))),
    files: await db.count(STORES.ATTACHMENTS),
    unverified: (await syncRepository.getUnverified()).map(({ kind, id, reason }) => ({ kind, id, reason })),
    heldBack: (await syncRepository.getHeldBack()).map(({ kind, id, reason }) => ({ kind, id, reason })),
    server: sorted(await Promise.all([...server.vaultOf(account).items.values()].map(async ({ item: { kind, id, gone, noteId } }) => {
      if (id === at('spoiled') || gone) return { kind, id, gone };
      const body = await serverBody<'note' | 'search' | 'version'>(vault, kind as 'note', id);
      return kind === 'version' ? { kind, noteId, body: 'content' in body! && body.content } : { kind, id, body: 'content' in body! ? body.content : 'name' in body! && body.name };
    }))),
    serverFiles: server.vaultOf(account).blobs.size,
  };
}

/** Close the app at a point, by its number, and see to it that nothing of it goes on */
function closeAt(point: number): void {
  let passed = 0;
  points.pass = async () => {
    if (++passed < point) return;
    points.isClosed = true;
    points.pass = undefined;
    throw new Closed();
  };
}

async function countPoints(): Promise<{ all: string[]; end: unknown }> {
  const vault = await arrange();
  const all: string[] = [];
  points.pass = async point => { all.push(point); };
  await synced(vault);
  points.pass = undefined;
  const end = await everything(vault);
  await closeVault();
  return { all, end };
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
});

describe('stopped at any point,', () => {
  it('a sync comes to the same end when the app starts again', async () => {
    const { all, end } = await countPoints();
    expect(all.filter(point => point === 'request').length).toBeGreaterThan(10);
    expect(all.filter(point => point === 'transaction').length).toBeGreaterThan(40);

    for (let point = 1; point <= all.length; point++) {
      const vault = await arrange();
      closeAt(point);
      const { stopped } = await syncSealed(vault.account);
      expect(stopped, `${all[point - 1]} ${point}`).toBeDefined();
      expect(points.isClosed).toBe(true);

      points.isClosed = false;
      await synced(vault);
      expect(await everything(vault), `after ${all[point - 1]} ${point} of ${all.length}`).toEqual(end);
      vault.server.requests = [];
      await synced(vault);
      expect(pushes(vault), `after ${all[point - 1]} ${point}`).toEqual([]);
      await closeVault();
    }
  }, 120_000);
});

describe('with the person at work at any point,', () => {
  const type = async (name: Name) => {
    if (await noteOf(at(name))) await noteService.updateNote(at(name), { content: 'typed meanwhile' });
  };
  const TYPED_IN: Name[] = ['fresh', 'changed', 'conflict', 'rebased', 'changedThere', 'deletedThere', 'binned'];

  // Each act is on a note of its own, so all are done at the same point
  it.each<[string, Name[], () => Promise<void>, 'typed meanwhile' | undefined]>([
    ['typing', TYPED_IN, async () => { for (const name of TYPED_IN) await type(name); }, 'typed meanwhile'],
    ['binning, restoring, deleting and settling a conflict', ['changed', 'binned', 'fresh', 'conflict'], async () => {
      await noteService.deleteNote(at('changed'));
      await noteService.restoreNote(at('binned'));
      await noteService.permanentlyDeleteNote(at('fresh'));
      if (isInConflict((await syncRepository.getNoteSyncMetadata(at('conflict'))) ?? undefined)) await resolveKeepMine(at('conflict'));
    }, undefined],
  ])('%s is not lost, and both sides agree in the end', async (_what, names, act, text) => {
    const { all } = await countPoints();
    for (let point = 1; point <= all.length; point++) {
      const vault = await arrange();
      let passed = 0;
      const wasHere = new Set<Name>(names);
      points.pass = async () => {
        if (++passed !== point) return;
        points.pass = undefined;
        for (const name of names) if (!await noteOf(at(name))) wasHere.delete(name);
        await act();
      };
      const first = await syncSealed(vault.account);
      expect(first.error, `${all[point - 1]} ${point}`).toBeUndefined();
      await synced(vault);
      await synced(vault);

      for (const name of names) {
        const label = `${name}, after ${all[point - 1]} ${point} of ${all.length}`;
        const note = await noteService.getNote(at(name));
        if (text && wasHere.has(name)) expect(note?.content, label).toBe(text);
        const state = (await syncRepository.getNoteSyncMetadata(at(name))) ?? undefined;
        const head = await serverBody<'note' | 'deletion'>(vault, 'note', at(name));
        if (note && isInConflict(state)) {
          expect(state?.conflictData?.serverContentHash, label).toBe(head?.contentHash);
        } else if (note) {
          expect(head, label).toMatchObject({ type: 'note', content: note.content, deleted: note.deleted, contentHash: note.contentHash });
        } else {
          expect(head?.type, label).toBe('deletion');
        }
      }
      vault.server.requests = [];
      await synced(vault);
      expect(pushes(vault), `${all[point - 1]} ${point}`).toEqual([]);
      await closeVault();
    }
  }, 120_000);
});
