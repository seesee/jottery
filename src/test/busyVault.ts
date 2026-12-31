/**
 * A vault and a server with everything that a sync can meet, waiting on both sides. A test that
 * uses it mocks db.ts with `watched` of points.ts, and goes through the points of a sync of it.
 */
import { expect } from 'vitest';
import { attachmentService } from '../lib/services/attachmentService';
import { getConflictInfo } from '../lib/services/conflictService';
import { cryptoService } from '../lib/services/crypto';
import { getDB, STORES } from '../lib/services/db';
import { requireMasterKey } from '../lib/services/keyManager';
import { noteService } from '../lib/services/noteService';
import * as savedSearches from '../lib/services/savedSearchRepository';
import { sealFile } from '../lib/services/sealedItems';
import { isInConflict, syncRepository } from '../lib/services/syncRepository';
import type { Attachment, DeletionRecord, Note, NoteSyncMetadata, NoteVersion, SavedSearch } from '../lib/types';
import { Closed, points, reset, type Point } from './points';
import { getSent } from './sealedRecords';
import {
  closeVault, EARLIER, encrypt, ID, joinedVault, noteBody, pushes, searchBody, sealed, sealedDeletion, serverBody, synced, token, versionBody, type JoinedVault,
} from './sealedVault';

export const NAMES = [
  'fresh', 'changed', 'deletedHere', 'conflict', 'rebased', 'resurrected', 'changedThere', 'deletedThere', 'binned', 'lostFile', 'collision', 'newThere', 'spoiled',
] as const;
export type Name = typeof NAMES[number];
export const at = (name: Name) => ID(NAMES.indexOf(name) + 1);
const S = { fresh: ID(51), both: ID(52), deletedHere: ID(53), deletedThere: ID(54), newThere: ID(55), bad: ID(56) };

export const noteOf = (id: string): Promise<Note> => getDB().get(STORES.NOTES, id);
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

export async function arrange(): Promise<JoinedVault> {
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
export async function everything(vault: JoinedVault): Promise<unknown> {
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
      files: await Promise.all(attachments.map(async each => {
        const isHere = await db.getKey(STORES.ATTACHMENTS, each.data) !== undefined;
        return isHere ? (await attachmentService.getAttachmentData(each)).text() : 'not here';
      })),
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

/** Whether a note is the same on both sides, or waits for the person with the server's side as it is there now */
export async function disagreement(vault: JoinedVault, id: string): Promise<string | undefined> {
  const note = await noteService.getNote(id);
  const state = (await syncRepository.getNoteSyncMetadata(id)) ?? undefined;
  const head = await serverBody<'note' | 'deletion'>(vault, 'note', id);
  if (!note) return !head || head.type === 'deletion' ? undefined : 'is only there';
  if (isInConflict(state)) return state?.conflictData?.serverContentHash === head?.contentHash ? undefined : 'is in a conflict with an old side';
  if (note.deletionHeld) return head?.type === 'deletion' ? undefined : 'is held, and not deleted there';
  if (head?.type !== 'note') return 'is only here';
  const isSame = head.content === note.content && head.deleted === note.deleted && head.pinned === note.pinned && head.contentHash === note.contentHash;
  return isSame && !note.needsSync ? undefined : 'differs';
}

/** Both sides agree about every note, and nothing is left to send */
export async function agrees(vault: JoinedVault, label: string): Promise<void> {
  const ids = new Set([...NAMES.filter(name => name !== 'spoiled').map(at), ...(await getDB().getAll(STORES.NOTES) as Note[]).map(({ id }) => id)]);
  for (const id of ids) expect(await disagreement(vault, id), `${NAMES.find(name => at(name) === id) ?? id}, ${label}`).toBeUndefined();
  vault.server.requests = [];
  await synced(vault);
  expect(pushes(vault), label).toEqual([]);
}

/** Every text that is anywhere in the vault: in a note, its history, or the other side of its conflict */
export async function allTexts(): Promise<string[]> {
  const open = (text: string) => cryptoService.decryptText(JSON.parse(text), requireMasterKey());
  const [notes, versions, states] = [await getDB().getAll(STORES.NOTES), await getDB().getAll(STORES.NOTE_VERSIONS), await getDB().getAll(STORES.SYNC_METADATA)];
  const other = states.flatMap(state => 'conflictData' in state && state.conflictData?.serverContent ? [state.conflictData.serverContent] : []);
  return Promise.all([...notes.map(({ content }) => content), ...versions.map(({ content }) => content), ...other].map(open));
}

/** The points of a sync that nothing comes in between of, and what both sides are after it */
export async function undisturbed(): Promise<{ all: Point[]; end: unknown }> {
  const vault = await arrange();
  const all: Point[] = [];
  points.pass = async point => { all.push(point); };
  await synced(vault);
  reset();
  const end = await everything(vault);
  await closeVault();
  return { all, end };
}
