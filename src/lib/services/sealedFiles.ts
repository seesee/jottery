/**
 * The files of a sealed sync. One never changes, so it goes up once, and before the items that
 * name it. They are read, sealed, sent and stored one at a time, as each can take 100 MB.
 */

import type { NoteVersion } from '../types';
import { flushBeforeSync } from '../utils/pendingSave';
import { filesIn } from '../utils/storedAttachments';
import { getDB, STORES } from './db';
import { getBlob, putBlob, SealedSyncError } from './sealedClient';
import { SealedDataError } from './sealedFormat';
import { fileFrom, sealFile, UnwritableItem } from './sealedItems';
import { accuse, clearRecordsIn, gotThrough, holdAccused, holdBack, isHeldNow, nameOf, reportUnverified } from './sealedRecords';
import { goOnWithout, isPassing, putRecords, readIn, stopFor, storeIn, type SealedRun, type SyncStopped } from './sealedRun';
import { noteIn } from './sealedState';
import { filesOf, filesToSend, lackingFiles, namedAmong, noteIdsOf, type Files } from './sealedWork';
import { heldKey, lostUploadsKey, sentKey } from './syncRepository';

/**
 * Send what the server lacks. A file that it doesn't take is held back, and one that has no
 * answer waits for the next sync. Neither stops the others, but two in a row without an answer
 * end the files of this sync, as do a server that is busy and an account that is full.
 */
export async function sendFiles(run: SealedRun, files: Files): Promise<number> {
  let sent = 0;
  let wasLost = false;
  for (const [id, key] of files) {
    if (run.hasEnded.sending) break;
    if (run.sentFiles.has(id) || run.givenUp.has(nameOf({ kind: 'file', id }))) continue;
    const held = await getDB().get(STORES.SEALED_SYNC, heldKey('file', id));
    if (isHeldNow(held as Parameters<typeof isHeldNow>[0])) continue;
    const end = await sendFile(run, id, key);
    if (end === 'sent') sent++;
    if (end === 'lost' && wasLost) run.hasEnded.sending = true;
    wasLost = end === 'lost';
  }
  return sent;
}

type UploadEnd = 'sent' | 'refused' | 'lost';

async function sendFile(run: SealedRun, id: string, key: string): Promise<UploadEnd> {
  const stored = await getDB().get(STORES.ATTACHMENTS, key) ?? await getDB().get(STORES.ATTACHMENTS, id);
  if (!stored) return 'refused'; // Deleted since
  try {
    await putBlob(run.server, run.vault, id, await sealFile(id, stored, run.keys));
  } catch (error) {
    if (error instanceof UnwritableItem) {
      await holdBack(run, { kind: 'file', id, reason: error.field });
      return 'refused';
    }
    return handleRefusal(run, id, error);
  }
  run.sentFiles.add(id);
  await storeIn(run, async tx => {
    await clearRecordsIn(tx, 'file', id);
    await putRecords(tx, { [sentKey('file', id)]: { sent: true }, [lostUploadsKey(id)]: undefined });
  });
  await gotThrough(run);
  await holdAccused(run);
  return 'sent';
}

/** @throws what is about the account or this device, and so ends the sync */
async function handleRefusal(run: SealedRun, id: string, error: unknown): Promise<UploadEnd> {
  const stop = stopFor(error);
  if (!(error instanceof SealedSyncError) || !stop) throw error;
  const { reason } = error;
  const isFull = reason === 'storage_quota_exceeded';
  if (isFull || reason === 'too_large' || reason === 'bad_request') {
    await gotThrough(run);
    if (reason === 'bad_request') await accuse(run, { kind: 'file', id, reason });
    else await holdBack(run, { kind: 'file', id, reason });
    if (isFull) endSending(run, stop);
    return 'refused';
  }
  if (!isPassing(stop)) throw error;
  if (reason === 'busy') {
    // That says nothing about the file
    endSending(run, stop);
    return 'refused';
  }
  goOnWithout(run, stop);
  run.givenUp.add(nameOf({ kind: 'file', id }));
  run.lostUploads.push({ id, reason });
  return 'lost';
}

function endSending(run: SealedRun, stop: SyncStopped): void {
  run.hasEnded.sending = true;
  goOnWithout(run, stop);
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

function absent({ joining }: SealedRun): Set<string> {
  if (notThere?.joining !== joining) notThere = { joining, ids: new Set() };
  return notThere.ids;
}

/** An item that names files came again, which is how the server says that one has arrived */
export const mayHaveArrived = (run: SealedRun, ids: string[]): void => ids.forEach(id => absent(run).delete(id));

/**
 * Fetch the files that notes name and this device lacks. What no one has is only told. One that
 * can't be fetched for now doesn't keep the others from coming, but two in a row are taken for
 * the server or the connection. Either is named in the outcome, and the sync goes on.
 */
export async function fetchFiles(run: SealedRun): Promise<void> {
  const lacking = await lackingFiles(run);
  const missing = new Map<string, string[]>();
  let hasJustFailed = false;
  for (const { id, key, noteIds } of lacking.sort((a, b) => Number(failedLast.has(a.id)) - Number(failedLast.has(b.id)))) {
    if (!absent(run).has(id)) {
      const name = nameOf({ kind: 'file', id });
      if (run.hasEnded.fetching || run.givenUp.has(name)) continue;
      try {
        const found = await fetchFile(run, id, key, noteIds);
        hasJustFailed = false;
        failedLast.delete(id);
        if (found === 'stored') continue;
      } catch (error) {
        const stop = stopFor(error);
        if (!stop || !isPassing(stop)) throw error;
        goOnWithout(run, stop);
        failedLast.add(id);
        run.givenUp.add(name);
        if (hasJustFailed || stop.reason === 'busy') run.hasEnded.fetching = true;
        hasJustFailed = true;
        continue;
      }
    }
    noteIds.forEach(noteId => missing.set(noteId, [...missing.get(noteId) ?? [], id]));
  }
  run.outcome.lackingFiles = [...missing].map(([noteId, attachmentIds]) => ({ noteId, attachmentIds }));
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
      return [...filesOf(await noteIn(noteId)(tx)), ...versions.flatMap(version => filesIn(version.attachments))];
    }));
    if (!attachments.flat().some(attachment => attachment.id === id)) return;
    await tx.objectStore(STORES.ATTACHMENTS).put(file, key);
    await clearRecordsIn(tx, 'file', id);
    await putRecords(tx, { [sentKey('file', id)]: { sent: true } });
    run.outcome.arrivedFiles.push(key);
  }, { withFiles: true });
  return 'stored';
}

// ---------------------------------------------------------------- Removing

/**
 * Those that other devices took out of their notes. The server has to have them, and this device
 * everything of the server's: a version that is still to come may name one, and this could be
 * the only copy. If not, they stay, as after a save that was interrupted.
 */
async function droppedForGood(run: SealedRun): Promise<string[]> {
  const dropped = [...run.dropped];
  run.dropped.clear();
  if (!run.hasAll || dropped.length === 0) return [];
  return readIn(run, async tx => {
    const all = [];
    for (const id of dropped) if (await tx.objectStore(STORES.SEALED_SYNC).getKey(sentKey('file', id)) !== undefined) all.push(id);
    return all;
  });
}

/**
 * Remove the files of notes that another device deleted, and those that it took out of one,
 * unless something still names them. That takes a look at the whole vault, so it is done once,
 * and in parts. What the person has done meanwhile is looked at again as the files go: a change is
 * dated as it is stored, but a new note before it is made ready, so those are told by not
 * having been there.
 */
export async function removeFreed(run: SealedRun): Promise<void> {
  const freed = [...new Set([...run.freed, ...await droppedForGood(run)])];
  run.freed.clear();
  if (freed.length === 0) return;
  // An editor that still shows a note that went saves what was typed in a new one, with the files that are there
  await flushBeforeSync();
  const since = new Date().toISOString();
  const known = new Set(await noteIdsOf(run));
  const named = await namedAmong(run, freed);
  const free = freed.filter(id => !named.has(id));
  if (free.length === 0) return;
  await storeIn(run, async tx => {
    const changed = (await tx.objectStore(STORES.NOTES).index('modifiedAt').getAll(IDBKeyRange.lowerBound(since))).map(({ id }) => id);
    const added = (await tx.objectStore(STORES.NOTES).getAllKeys()).map(String).filter(id => !known.has(id));
    const inUse = new Set<string>();
    for (const id of new Set([...changed, ...added])) {
      const versions = await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAll(id);
      for (const { id: file } of [...filesOf(await noteIn(id)(tx)), ...versions.flatMap(({ attachments }) => filesIn(attachments))]) inUse.add(file);
    }
    for (const id of free) {
      if (inUse.has(id)) continue;
      await tx.objectStore(STORES.ATTACHMENTS).delete(id);
      await tx.objectStore(STORES.THUMBNAILS).delete(id);
    }
  }, { withFiles: true });
}
