/**
 * What isn't in step with the server and why: items from it that can't be verified, and items of
 * this device that it doesn't take. Both are kept, so that vault health can show them, and neither
 * stops anything else.
 */

import { MS_PER_DAY } from '../constants';
import type { HeldBackItem, LostUploads, SealedKind, UnverifiedItem } from '../types';
import { STORES } from './db';
import { putRecords, readIn, storeIn, SyncStopped, type ReadTransaction, type RunTransaction, type SealedRun } from './sealedRun';
import { noteIn, searchIn, type HeldNote, type HeldSearch } from './sealedState';
import { namedAmong } from './sealedWork';
import { countUnverifiedIn, heldKey, isUnsent, keysUnder, lostUploadsKey, needsPush, sentKey, syncRepository, unverifiedKey } from './syncRepository';

export const nameOf = ({ kind, id }: { kind: string; id: string }): string => `${kind} ${id}`;

/** Whether an item that was refused is still to wait: it is as it was, and it isn't a day later yet */
export function isHeldNow(record: HeldBackItem | undefined, token?: string): boolean {
  // The clock may have been put back since
  return !!record && record.token === token && Math.abs(Date.now() - Date.parse(record.at)) < MS_PER_DAY;
}

/** The connection may be lost because the server closed it on a file that is too large, before its answer could be read */
const MAX_LOST_UPLOADS = 3;

const holdBackIn = (tx: RunTransaction, item: Omit<HeldBackItem, 'at'>): Promise<void> =>
  putRecords(tx, {
    [heldKey(item.kind, item.id)]: { ...item, at: new Date().toISOString() },
    ...(item.kind === 'file' && { [lostUploadsKey(item.id)]: undefined }),
  });

export const holdBack = (run: SealedRun, item: Omit<HeldBackItem, 'at'>): Promise<void> => storeIn(run, tx => holdBackIn(tx, item));

/**
 * A request got through, so the connection is there, and the uploads that were lost before it
 * were lost for the files themselves. A file for which that happens three times in a row waits.
 */
export async function gotThrough(run: SealedRun): Promise<void> {
  for (let upload = run.lostUploads.shift(); upload; upload = run.lostUploads.shift()) {
    const { id, reason } = upload;
    await storeIn(run, async tx => {
      const before = await tx.objectStore(STORES.SEALED_SYNC).get(lostUploadsKey(id)) as LostUploads | undefined;
      const lost = (before?.lost ?? 0) + 1;
      if (lost < MAX_LOST_UPLOADS) await putRecords(tx, { [lostUploadsKey(id)]: { lost } });
      else await holdBackIn(tx, { kind: 'file', id, reason });
    });
  }
}

/** A server can send bad items without end. Beyond these there is nothing more to learn from one than that it is there */
const MAX_UNVERIFIED = 1000;

/** An item from the server isn't what it says, or the server contradicts itself. Nothing of it is stored */
export async function reportUnverified(run: SealedRun, item: UnverifiedItem): Promise<void> {
  await storeIn(run, async tx => {
    const store = tx.objectStore(STORES.SEALED_SYNC);
    const key = unverifiedKey(item.kind, item.id);
    const known = await store.get(key) as UnverifiedItem | undefined;
    if (!known && await store.count(keysUnder('unverified:')) >= MAX_UNVERIFIED) {
      // What the server says of a push, it says again in every sync. Of the others, a pull only brings each once
      if (isAboutPush(item)) run.outcome.unverifiedMore++;
      else await countUnverifiedIn(tx);
      return;
    }
    // The person has chosen what to do about this very one, and it is still to go up
    const isReplaced = !!known?.isReplaced && known.rev === item.rev;
    await putRecords(tx, { [key]: { ...item, ...(isReplaced && { isReplaced }) } });
  });
}

/** The same of an answer to a push. The item isn't pushed again in this sync, and a pull that finds nothing wrong doesn't settle it */
export async function giveUp(run: SealedRun, item: UnverifiedItem): Promise<void> {
  run.givenUp.add(nameOf(item));
  await reportUnverified(run, item);
}

/** An item is in step again */
export const clearRecordsIn = (tx: RunTransaction, kind: SealedKind | 'file', id: string): Promise<void> =>
  putRecords(tx, { [unverifiedKey(kind, id)]: undefined, [heldKey(kind, id)]: undefined });

/**
 * The server called an item bad, by itself. That is held against the item only once the server
 * takes something else: one that calls everything bad says nothing about any of it.
 */
export async function accuse(run: SealedRun, item: Omit<HeldBackItem, 'at'>): Promise<void> {
  run.givenUp.add(nameOf(item));
  if (run.makesSense) await holdBack(run, item);
  else run.accused.push({ ...item, at: '' });
}

/** The server took something, so what it calls bad is */
export async function holdAccused(run: SealedRun): Promise<void> {
  run.makesSense = true;
  for (let item = run.accused.shift(); item; item = run.accused.shift()) await holdBack(run, item);
}

/** It answered a pull. That isn't taking anything, so it is enough against one item, but not against several */
export async function pullAnswered(run: SealedRun): Promise<void> {
  await gotThrough(run);
  const { accused } = run;
  run.accused = [];
  if (accused.length === 1) await holdBack(run, accused[0]);
}

/** @throws SyncStopped if it took nothing of all that it was sent. Nothing is held back then */
export function requireSense(run: SealedRun): void {
  if (run.accused.length > 1) throw new SyncStopped('unreadableReply');
}

/** Answers that say nothing about a copy of the server's, but only that this device's wasn't taken */
const WITHOUT_COPY = new Set(['noHead', 'contradiction']);
export const isAboutPush = ({ reason }: UnverifiedItem): boolean => WITHOUT_COPY.has(reason);

/**
 * Drop the records whose reason is gone. What the server refused is over once the item has
 * nothing to send, and a file once it was sent or nothing names it. A copy that doesn't open is
 * still there though, whatever this device has: that is over only when a good one comes, or for
 * a version, when its note is gone.
 */
async function dropSettled(run: SealedRun): Promise<void> {
  const unverified = await syncRepository.getUnverified();
  // A note may be still to come, or be there in a copy that doesn't open either
  const badNotes = new Set(unverified.filter(({ kind }) => kind === 'note').map(({ id }) => id));
  const badVersions = unverified.filter(({ kind, noteId }) => run.hasAll && kind === 'version' && noteId && !badNotes.has(noteId));
  const records: { kind: SealedKind | 'file'; id: string; key: string; noteId?: string }[] = [
    ...badVersions.map(({ kind, id, noteId }) => ({ kind, id, noteId, key: unverifiedKey(kind, id) })),
    ...(await syncRepository.getHeldBack()).map(({ kind, id }) => ({ kind, id, key: heldKey(kind, id) })),
    ...(await syncRepository.getLostUploads()).map(id => ({ kind: 'file' as const, id, key: lostUploadsKey(id) })),
    ...unverified.filter(item => item.kind !== 'file' && (item.isReplaced || isAboutPush(item)))
      .map(({ kind, id }) => ({ kind, id, key: unverifiedKey(kind, id) })),
  ];
  const badFiles = unverified.filter(({ kind }) => kind === 'file').map(({ id }) => ({ id, key: unverifiedKey('file', id) }));
  const named = await namedAmong(run, [...records.filter(({ kind }) => kind === 'file'), ...badFiles].map(({ id }) => id));

  const isOver = async (tx: ReadTransaction, { kind, id, noteId }: typeof records[number]) => {
    if (noteId) return await tx.objectStore(STORES.NOTES).getKey(noteId) === undefined;
    return (kind === 'file' && !named.has(id)) || hasNothingToSend(tx, kind, id);
  };
  const over = badFiles.filter(({ id }) => !named.has(id)).map(({ key }) => key);
  const settled = await readIn(run, async tx => {
    const all = [];
    for (const record of records) if (await isOver(tx, record)) all.push(record);
    return all;
  });
  if (over.length + settled.length === 0) return;
  await storeIn(run, async tx => {
    // The item may have been changed since
    for (const record of settled) if (await isOver(tx, record)) over.push(record.key);
    await putRecords(tx, Object.fromEntries(over.map(key => [key, undefined])));
  });
}

async function hasNothingToSend(tx: ReadTransaction, kind: SealedKind | 'file', id: string): Promise<boolean> {
  if (kind === 'file' || kind === 'version') {
    if (await tx.objectStore(STORES.SEALED_SYNC).getKey(sentKey(kind, id)) !== undefined) return true;
    if (kind === 'file') return false;
    const version = await tx.objectStore(STORES.NOTE_VERSIONS).get(id);
    if (!version) return true;
    // Those of a note that is held in the bin wait with it
    const { note, state } = await noteIn(version.noteId)(tx);
    return !!note?.deletionHeld && !isUnsent(note, state);
  }
  const { note, state, search, deletion }: HeldNote & HeldSearch = await (kind === 'note' ? noteIn(id)(tx) : searchIn(id)(tx));
  if (note || search) return !(note ? isUnsent(note, state) : needsPush(search!));
  return !deletion || deletion.synced;
}

/** What the outcome of every sync lists, whatever it found itself */
export async function readRecords(run: SealedRun): Promise<void> {
  await dropSettled(run);
  run.outcome.unverified = await syncRepository.getUnverified();
  const device = await syncRepository.getSealedDevice();
  run.outcome.unverifiedMore += device?.unverifiedMore ?? 0;
  if (device?.passwordChangedElsewhere) run.outcome.passwordChangedElsewhere = true;
  run.outcome.heldBack = await syncRepository.getHeldBack();
}
