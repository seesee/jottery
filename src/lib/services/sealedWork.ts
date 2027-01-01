/**
 * What a sync has to do, found by going through the whole vault. That is read a part at a time
 * and never locked for writing: a vault can hold tens of thousands of notes, and whatever the
 * person saves meanwhile goes in between two parts.
 */

import type { Attachment, DeletionRecord, Note, NoteSyncMetadata, NoteVersion } from '../types';
import { filesIn } from '../utils/storedAttachments';
import { STORES } from './db';
import { readIn, type ReadTransaction, type SealedRun } from './sealedRun';
import { isOnlyHere } from './sealedVersions';
import { acceptedTokenOf, isInConflict, isUnsent, keysUnder, needsPush, sentKey } from './syncRepository';

/** Records at a time. They come with their text, which the browser copies in one go */
const PART = 100;
const KEYS_PART = 5000;

type Read<Row> = (tx: ReadTransaction, range: IDBKeyRange | undefined, count: number) => Promise<Row[]>;

/** Everything that a read gives, a part at a time, by the keys that it is stored under */
async function* inParts<Row>(run: SealedRun, count: number, keyOf: (row: Row) => string, read: Read<Row>, within?: IDBKeyRange): AsyncGenerator<Row[]> {
  let range = within;
  for (;;) {
    const part = await readIn(run, tx => read(tx, range, count));
    yield part;
    if (part.length < count) return;
    const last = keyOf(part[part.length - 1]);
    range = within ? IDBKeyRange.bound(last, within.upper, true, within.upperOpen) : IDBKeyRange.lowerBound(last, true);
  }
}

export interface NoteWithState {
  note: Note;
  state?: NoteSyncMetadata;
}

const notesInParts = (run: SealedRun) => inParts<NoteWithState>(run, PART, ({ note }) => note.id, async (tx, range, count) => {
  const notes: Note[] = await tx.objectStore(STORES.NOTES).getAll(range, count);
  if (notes.length === 0) return [];
  const between = IDBKeyRange.bound(`note:${notes[0].id}`, `note:${notes[notes.length - 1].id}`);
  const states = new Map((await tx.objectStore(STORES.SYNC_METADATA).getAll(between) as NoteSyncMetadata[]).map(state => [state.noteId, state]));
  return notes.map(note => ({ note, state: states.get(note.id) }));
});

const versionsInParts = (run: SealedRun) => inParts<NoteVersion>(run, PART, ({ versionKey }) => versionKey, (tx, range, count) =>
  tx.objectStore(STORES.NOTE_VERSIONS).getAll(range, count));

const deletionsInParts = (run: SealedRun) => inParts<DeletionRecord>(run, KEYS_PART, ({ id }) => id, (tx, range, count) =>
  tx.objectStore(STORES.DELETIONS).getAll(range, count));

async function keysOf(run: SealedRun, store: 'attachments' | 'notes' | 'note_versions' | 'saved_searches' | 'sealed_sync', prefix = ''): Promise<string[]> {
  const keys: string[] = [];
  const parts = inParts<string>(run, KEYS_PART, key => key, async (tx, range, count) =>
    (await tx.objectStore(store).getAllKeys(range, count)).map(String), prefix ? keysUnder(prefix) : undefined);
  for await (const part of parts) for (const key of part) keys.push(key.slice(prefix.length));
  return keys;
}

export const noteIdsOf = (run: SealedRun): Promise<string[]> => keysOf(run, STORES.NOTES);
export const searchIdsOf = (run: SealedRun): Promise<string[]> => keysOf(run, STORES.SAVED_SEARCHES);
/** What the sync has recorded under a prefix, without that */
export const namesUnder = (run: SealedRun, prefix: string): Promise<string[]> => keysOf(run, STORES.SEALED_SYNC, prefix);

/** How many notes aren't in the bin. Counted in parts, it is as good as exact: only a guard asks */
export async function countLive(run: SealedRun): Promise<number> {
  let count = 0;
  for await (const part of notesInParts(run)) count += part.filter(({ note }) => !note.deleted).length;
  return count;
}

// ---------------------------------------------------------------- What is to go up

/** Files by id, each with the name that this device keeps it under */
export type Files = Map<string, string>;

const addTo = (files: Files, attachments: Attachment[] | undefined) => {
  for (const { id, data } of filesIn(attachments)) files.set(id, data ?? id);
};

/** The files of notes that the server has or is to have, and all the notes whose versions go up */
export interface Named {
  files: Files;
  noteIds: Set<string>;
}

/** Whether the server has a note as one that isn't deleted. It only skips a version of any other */
export function isThere({ note, state }: NoteWithState): boolean {
  const theirs = isInConflict(state) ? state?.conflictData : undefined;
  if (note.deletionHeld || theirs?.serverDeletedAt !== undefined) return false;
  const isServers = theirs?.serverCreatedAt !== undefined && theirs.serverAcceptedHash === undefined;
  return isServers || acceptedTokenOf(note, state) !== null;
}

/** Whether the server has a note, or is to have it, so that its files belong there */
const belongsThere = ({ note, state }: NoteWithState) => !isInConflict(state) && !(note.deletionHeld && !isUnsent(note, state));

function addNote(named: Named, held: NoteWithState): void {
  const belongs = belongsThere(held);
  // One that waits in a conflict doesn't go up, but its versions do, and their files with them
  if (belongs || (isInConflict(held.state) && isThere(held))) named.noteIds.add(held.note.id);
  if (belongs) addTo(named.files, held.note.attachments);
}

export interface Work {
  deletions: DeletionRecord[];
  noteIds: string[];
  searchIds: string[];
  named: Named;
}

export async function waitingDeletionsOf(run: SealedRun): Promise<DeletionRecord[]> {
  const waiting: DeletionRecord[] = [];
  for await (const part of deletionsInParts(run)) waiting.push(...part.filter(({ synced }) => !synced));
  return waiting;
}

/** What there is to send, by id only: each item is read again when its turn comes */
export async function readWork(run: SealedRun): Promise<Work> {
  const sent = new Set(await keysOf(run, STORES.SEALED_SYNC, sentKey('version', '')));
  const unsent = (await keysOf(run, STORES.NOTE_VERSIONS)).filter(key => !sent.has(key));
  const withUnsentVersions = new Set<string>();
  for (let from = 0; from < unsent.length; from += PART) {
    const versions = await readIn(run, tx => Promise.all(unsent.slice(from, from + PART).map(key => tx.objectStore(STORES.NOTE_VERSIONS).get(key))));
    for (const version of versions) if (version && !isOnlyHere(version)) withUnsentVersions.add(version.noteId);
  }

  const named: Named = { files: new Map(), noteIds: new Set() };
  const noteIds: string[] = [];
  for await (const part of notesInParts(run)) {
    for (const held of part) {
      addNote(named, held);
      if (withUnsentVersions.has(held.note.id) || isUnsent(held.note, held.state)) noteIds.push(held.note.id);
    }
  }

  const deletions = await waitingDeletionsOf(run);
  const searches = await readIn(run, tx => tx.objectStore(STORES.SAVED_SEARCHES).getAll());
  return { deletions, noteIds, searchIds: searches.filter(needsPush).map(({ id }) => id), named };
}

/** The files that notes and their versions name, that this device has, and that the server isn't known to have */
export async function filesToSend(run: SealedRun, named?: Named): Promise<Files> {
  const isLocal = new Set(await keysOf(run, STORES.ATTACHMENTS));
  if (isLocal.size === 0) return new Map();
  const sent = new Set(await keysOf(run, STORES.SEALED_SYNC, sentKey('file', '')));
  let of = named;
  if (!of) {
    of = { files: new Map(), noteIds: new Set() };
    for await (const part of notesInParts(run)) for (const held of part) addNote(of, held);
  }
  const files = new Map(of.files);
  // Only old versions may name the others. Reading them all is worth it only if there are some
  const keys = new Set([...files].flat());
  if ([...isLocal].some(id => !keys.has(id) && !sent.has(id))) {
    for await (const part of versionsInParts(run)) {
      for (const version of part) if (of.noteIds.has(version.noteId) && !isOnlyHere(version)) addTo(files, version.attachments);
    }
  }
  return new Map([...files].filter(([id, key]) => !sent.has(id) && (isLocal.has(key) || isLocal.has(id))));
}

// ---------------------------------------------------------------- What is to come down

/** The files that a note names, or the other side of the conflict that it waits in, which the person may keep */
export const filesOf = ({ note, state }: Partial<NoteWithState>): Attachment[] =>
  note ? [...filesIn(note.attachments), ...filesIn(isInConflict(state) && state?.conflictData?.serverAttachments)] : [];

export interface LackingFile {
  id: string;
  key: string;
  noteIds: string[];
}

/** The files that notes name and this device lacks */
export async function lackingFiles(run: SealedRun): Promise<LackingFile[]> {
  const isLocal = new Set(await keysOf(run, STORES.ATTACHMENTS));
  const lacking = new Map<string, LackingFile>();
  for await (const part of notesInParts(run)) {
    for (const held of part) {
      for (const { id, data } of filesOf(held)) {
        if (isLocal.has(data) || isLocal.has(id)) continue;
        const file = lacking.get(id) ?? { id, key: data ?? id, noteIds: [] };
        if (!file.noteIds.includes(held.note.id)) file.noteIds.push(held.note.id);
        lacking.set(id, file);
      }
    }
  }
  return [...lacking.values()];
}

/** Those of some files that a note, a version or the other side of a conflict names */
export async function namedAmong(run: SealedRun, ids: string[]): Promise<Set<string>> {
  const wanted = new Set(ids);
  const found = new Set<string>();
  const look = (attachments: Attachment[] | undefined) => filesIn(attachments).forEach(({ id }) => { if (wanted.has(id)) found.add(id); });
  if (wanted.size === 0) return found;
  for await (const part of notesInParts(run)) part.forEach(held => look(filesOf(held)));
  if (found.size === wanted.size) return found;
  for await (const part of versionsInParts(run)) part.forEach(({ attachments }) => look(attachments));
  return found;
}
