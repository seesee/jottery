/**
 * The files of a sealed sync. One never changes, so it goes up once, and before the items that
 * name it. They are read, sealed, sent and stored one at a time, as each can take 100 MB.
 */

import type { Attachment, LostUploads, Note, NoteSyncMetadata, NoteVersion } from '../types';
import { getDB, STORES } from './db';
import { getBlob, putBlob, SealedSyncError } from './sealedClient';
import { SealedDataError } from './sealedFormat';
import { fileFrom, sealFile, UnwritableItem } from './sealedItems';
import { accuse, clearRecordsIn, holdAccused, holdBack, isHeldNow, nameOf, reportUnverified } from './sealedRecords';
import { putRecords, storeIn, type RunTransaction, type SealedRun } from './sealedRun';
import { isOnlyHere } from './sealedVersions';
import { heldKey, isInConflict, isUnsent, lostUploadsKey, sentKey } from './syncRepository';

/** The connection may be lost because the server closed it on a file that is too large, before its answer could be read */
const MAX_LOST_UPLOADS = 3;

/** Files by id, each with the name that this device keeps it under */
export type Files = Map<string, string>;

const addTo = (files: Files, attachments: Attachment[] | undefined) => {
  for (const { id, data } of attachments ?? []) files.set(id, data ?? id);
};

/** Whether the server has a note, or is to have it, so that its files belong there */
const belongsThere = (note: Note, state: NoteSyncMetadata | undefined) =>
  !isInConflict(state) && !(note.deletionHeld && !isUnsent(note, state));

/** The files that notes and their versions name, that this device has, and that the server isn't known to have */
export async function filesToSend(run: SealedRun): Promise<Files> {
  const isLocal = new Set((await getDB().getAllKeys(STORES.ATTACHMENTS)).map(String));
  return storeIn(run, async tx => {
    const sent = new Set((await tx.objectStore(STORES.SEALED_SYNC).getAllKeys()).map(String));
    const states = new Map((await tx.objectStore(STORES.SYNC_METADATA).getAll() as NoteSyncMetadata[]).map(state => [state.noteId, state]));
    const notes = (await tx.objectStore(STORES.NOTES).getAll()).filter(note => belongsThere(note, states.get(note.id)));
    const lacking = (files: Files) =>
      new Map([...files].filter(([id, key]) => !sent.has(sentKey('file', id)) && (isLocal.has(key) || isLocal.has(id))));

    const named: Files = new Map();
    notes.forEach(note => addTo(named, note.attachments));
    // Only old versions may name the others. Reading them all is worth it only if there are some
    const keys = new Set([...named].flat());
    const isOther = [...isLocal].some(id => !keys.has(id) && !sent.has(sentKey('file', id)));
    if (isOther) {
      const ids = new Set(notes.map(note => note.id));
      for (const version of await tx.objectStore(STORES.NOTE_VERSIONS).getAll() as NoteVersion[]) {
        if (ids.has(version.noteId) && !isOnlyHere(version)) addTo(named, version.attachments);
      }
    }
    return lacking(named);
  });
}

/** Send what the server lacks. A file that it doesn't take is held back, and doesn't stop the others */
export async function sendFiles(run: SealedRun, files: Files): Promise<number> {
  let sent = 0;
  for (const [id, key] of files) {
    if (run.sentFiles.has(id) || run.givenUp.has(nameOf({ kind: 'file', id }))) continue;
    const held = await getDB().get(STORES.SEALED_SYNC, heldKey('file', id));
    if (isHeldNow(held as Parameters<typeof isHeldNow>[0])) continue;
    if (await sendFile(run, id, key)) sent++;
  }
  return sent;
}

async function sendFile(run: SealedRun, id: string, key: string): Promise<boolean> {
  const stored = await getDB().get(STORES.ATTACHMENTS, key) ?? await getDB().get(STORES.ATTACHMENTS, id);
  if (!stored) return false; // Deleted since
  try {
    await putBlob(run.server, run.vault, id, await sealFile(id, stored, run.keys));
  } catch (error) {
    if (error instanceof UnwritableItem) {
      await holdBack(run, { kind: 'file', id, reason: error.field });
      return false;
    }
    return handleRefusal(run, id, error);
  }
  run.sentFiles.add(id);
  await storeIn(run, async tx => {
    await clearRecordsIn(tx, 'file', id);
    await putRecords(tx, { [sentKey('file', id)]: { sent: true }, [lostUploadsKey(id)]: undefined });
  });
  await holdAccused(run);
  return true;
}

/** @returns False if the sync can go on without the file. Anything else is thrown */
async function handleRefusal(run: SealedRun, id: string, error: unknown): Promise<false> {
  const reason = error instanceof SealedSyncError ? error.reason : undefined;
  const lostBefore = (await getDB().get(STORES.SEALED_SYNC, lostUploadsKey(id)) as LostUploads | undefined)?.lost ?? 0;
  if (reason === 'offline') {
    if (lostBefore + 1 >= MAX_LOST_UPLOADS) {
      await holdBack(run, { kind: 'file', id, reason });
      return false; // If there is no connection at all, the next request says so
    }
    await storeIn(run, tx => putRecords(tx, { [lostUploadsKey(id)]: { lost: lostBefore + 1 } }));
    throw error;
  }
  // Any other end isn't one in a row
  if (lostBefore > 0) await storeIn(run, tx => putRecords(tx, { [lostUploadsKey(id)]: undefined }));
  if (reason === 'too_large') {
    await holdBack(run, { kind: 'file', id, reason });
    return false;
  }
  if (reason === 'bad_request') {
    await accuse(run, { kind: 'file', id, reason });
    return false;
  }
  throw error;
}

/** The server named files that it lacks, which it may have been known to have */
export async function noteMissing(run: SealedRun, ids: string[]): Promise<void> {
  if (ids.length === 0) return;
  await storeIn(run, tx => putRecords(tx, Object.fromEntries(ids.map(id => [sentKey('file', id), undefined]))));
  ids.forEach(id => run.missing.add(id));
}

/** Send those of the files so named that this device has */
export async function sendNamed(run: SealedRun): Promise<number> {
  if (run.missing.size === 0) return 0;
  const known = await filesToSend(run);
  const sent = await sendFiles(run, new Map([...known].filter(([id]) => run.missing.has(id))));
  run.missing.clear();
  return sent;
}

// ---------------------------------------------------------------- Fetching

/** Files that the server didn't have, in this joining. Asked for again once an item that names one is pulled again, or the app starts */
let notThere: { joining: string; ids: Set<string> } | undefined;

/** Files that couldn't be fetched for now. They come last the next time, so that no file waits for ever behind them */
const failedLast = new Set<string>();

/** The server may fail for one file alone. Twice in a row, it is taken for the server or the connection */
const canGoOn = (error: unknown) => error instanceof SealedSyncError && (error.reason === 'server_error' || error.reason === 'timed_out');

function absent({ joining }: SealedRun): Set<string> {
  if (notThere?.joining !== joining) notThere = { joining, ids: new Set() };
  return notThere.ids;
}

/** An item that names files came again, which is how the server says that one has arrived */
export const mayHaveArrived = (run: SealedRun, ids: string[]): void => ids.forEach(id => absent(run).delete(id));

/** The files that a note names, or the other side of the conflict that it waits in, which the person may keep */
async function namedIn(tx: RunTransaction, noteId: string): Promise<Attachment[]> {
  const note: Note | undefined = await tx.objectStore(STORES.NOTES).get(noteId);
  const state = await tx.objectStore(STORES.SYNC_METADATA).get(`note:${noteId}`) as NoteSyncMetadata | undefined;
  return note ? [...note.attachments ?? [], ...(isInConflict(state) && state?.conflictData?.serverAttachments as Attachment[] | undefined) || []] : [];
}

/**
 * Fetch the files that notes name and this device lacks. What no one has is only told.
 * @throws what kept one from being fetched, after the others if they could be
 */
export async function fetchFiles(run: SealedRun): Promise<void> {
  const isLocal = new Set((await getDB().getAllKeys(STORES.ATTACHMENTS)).map(String));
  const named = await storeIn(run, async tx => {
    const ids = (await tx.objectStore(STORES.NOTES).getAllKeys()).map(String);
    return Promise.all(ids.map(async noteId => ({ noteId, attachments: await namedIn(tx, noteId) })));
  });
  const lacking = new Map<string, { key: string; noteIds: string[] }>();
  for (const { noteId, attachments } of named) {
    for (const { id, data } of attachments) {
      if (isLocal.has(data) || isLocal.has(id)) continue;
      const file = lacking.get(id) ?? { key: data ?? id, noteIds: [] };
      file.noteIds.push(noteId);
      lacking.set(id, file);
    }
  }

  const missing = new Map<string, string[]>();
  let failure: unknown;
  let hasJustFailed = false;
  for (const [id, { key, noteIds }] of [...lacking].sort(([a], [b]) => Number(failedLast.has(a)) - Number(failedLast.has(b)))) {
    if (!absent(run).has(id)) {
      try {
        const found = await fetchFile(run, id, key, noteIds);
        hasJustFailed = false;
        failedLast.delete(id);
        if (found === 'stored') continue;
      } catch (error) {
        failedLast.add(id);
        if (hasJustFailed || !canGoOn(error)) throw error;
        hasJustFailed = true;
        failure ??= error;
      }
    }
    noteIds.forEach(noteId => missing.set(noteId, [...missing.get(noteId) ?? [], id]));
  }
  run.outcome.lackingFiles = [...missing].map(([noteId, attachmentIds]) => ({ noteId, attachmentIds }));
  if (failure) throw failure;
}

export async function fetchFile(run: SealedRun, id: string, key: string, noteIds: string[]): Promise<'stored' | 'absent' | 'unverified'> {
  const refuse = async (reason: string) => {
    absent(run).add(id); // Or it would be fetched again and again
    await reportUnverified(run, { kind: 'file', id, reason });
    return 'unverified' as const;
  };
  let sealed: Uint8Array | null;
  try {
    sealed = await getBlob(run.server, run.vault, id);
  } catch (error) {
    // Too short to be a file, or more than this client reads
    if (error instanceof SealedSyncError && (error.reason === 'unreadable_reply' || error.reason === 'reply_too_large')) return refuse(error.reason);
    throw error;
  }
  if (!sealed) {
    absent(run).add(id);
    return 'absent';
  }
  let file: ArrayBuffer;
  try {
    file = await fileFrom(id, sealed, run.keys);
  } catch (error) {
    if (!(error instanceof SealedDataError)) throw error;
    return refuse('sealed');
  }
  await storeIn(run, async tx => {
    // The person may have removed it meanwhile
    const attachments = await Promise.all(noteIds.map(async noteId => {
      const versions: NoteVersion[] = await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAll(noteId);
      return [...await namedIn(tx, noteId), ...versions.flatMap(version => version.attachments ?? [])];
    }));
    if (!attachments.flat().some(attachment => attachment.id === id)) return;
    await tx.objectStore(STORES.ATTACHMENTS).put(file, key);
    await clearRecordsIn(tx, 'file', id);
    await putRecords(tx, { [sentKey('file', id)]: { sent: true } });
    run.outcome.arrivedFiles.push(key);
  }, { withFiles: true });
  return 'stored';
}
