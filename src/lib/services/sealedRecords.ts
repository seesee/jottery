/**
 * What isn't in step with the server and why: items from it that can't be verified, and items of
 * this device that it doesn't take. Both are kept, so that vault health can show them, and neither
 * stops anything else.
 */

import type { HeldBackItem, LostUploads, SealedKind, UnverifiedItem } from '../types';
import { STORES } from './db';
import { putRecords, storeIn, SyncStopped, type RunTransaction, type SealedRun } from './sealedRun';
import { heldKey, lostUploadsKey, syncRepository, unverifiedKey } from './syncRepository';

const DAY = 24 * 60 * 60 * 1000;

export const nameOf = ({ kind, id }: { kind: string; id: string }): string => `${kind} ${id}`;

/** Whether an item that was refused is still to wait: it is as it was, and it isn't a day later yet */
export function isHeldNow(record: HeldBackItem | undefined, token?: string): boolean {
  // The clock may have been put back since
  return !!record && record.token === token && Math.abs(Date.now() - Date.parse(record.at)) < DAY;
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

/** An item from the server isn't what it says, or the server contradicts itself. Nothing of it is stored */
export async function reportUnverified(run: SealedRun, item: UnverifiedItem): Promise<void> {
  await storeIn(run, async tx => {
    const key = unverifiedKey(item.kind, item.id);
    const known = await tx.objectStore(STORES.SEALED_SYNC).get(key) as UnverifiedItem | undefined;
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

/** The server took a request, so what it calls bad is */
export async function holdAccused(run: SealedRun): Promise<void> {
  run.makesSense = true;
  for (let item = run.accused.shift(); item; item = run.accused.shift()) await holdBack(run, item);
}

/**
 * @throws SyncStopped if it took nothing of all that it was sent. Nothing is held back then,
 * nor by what the pull that follows brings: that isn't taking anything.
 */
export function requireSense(run: SealedRun): void {
  if (run.accused.length <= 1) return;
  run.accused = [];
  throw new SyncStopped('unreadableReply');
}

/** What the outcome of every sync lists, whatever it found itself */
export async function readRecords(run: SealedRun): Promise<void> {
  run.outcome.unverified = await syncRepository.getUnverified();
  run.outcome.heldBack = await syncRepository.getHeldBack();
}
