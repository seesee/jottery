/**
 * What the server has that this device doesn't, page by page. Each page is opened, applied and
 * let go before the next is asked for, and the cursor moves on once its page is stored: a sync
 * that ends in between gets that page again, which changes nothing.
 */

import { flushBeforeSync } from '../utils/pendingSave';
import type { SealedItem, SealedKind } from '../types';
import type { Body, DeletionBody, NoteBody, SearchBody } from './sealedBody';
import { pullItems } from './sealedClient';
import { mayHaveArrived } from './sealedFiles';
import { isKnownKind, openSealed } from './sealedItems';
import { applyNote, deletionsToHold } from './sealedNotes';
import { gotThrough, holdAccused, nameOf, reportUnverified } from './sealedRecords';
import { putRecords, storeIn, SyncStopped, type SealedRun } from './sealedRun';
import { applySearch } from './sealedSearches';
import { applyVersion } from './sealedVersions';
import { saveProgressIn, syncRepository, unverifiedKey } from './syncRepository';

/** How long a device goes by its cursor alone. What it has missed, for whatever reason, it then finds */
const FULL_PULL_EVERY_MS = 30 * 24 * 60 * 60 * 1000;

type Opened = { item: SealedItem & { kind: SealedKind }; body: Body };

/** Where to go on from. A pull from the beginning, once begun, goes on from its own cursor until it reaches the end */
async function begin(run: SealedRun): Promise<{ cursor: string; isWhole: boolean }> {
  const device = await syncRepository.getSealedDevice();
  if (!device) throw new SyncStopped('left');
  const { cursor = '', lastFullPull, isPullingAll } = device;
  if (!lastFullPull || isPullingAll) return { cursor, isWhole: true };
  // The clock may have been wrong then, or be now
  if (Math.abs(Date.now() - Date.parse(lastFullPull)) < FULL_PULL_EVERY_MS) return { cursor, isWhole: false };

  // Everything the server has comes again, so what still can't be verified is found again
  const unverified = (await syncRepository.getUnverified()).filter(({ isReplaced }) => !isReplaced);
  await storeIn(run, async tx => {
    await saveProgressIn(tx, { cursor: '', isPullingAll: true });
    await putRecords(tx, Object.fromEntries(unverified.map(({ kind, id }) => [unverifiedKey(kind, id), undefined])));
  });
  return { cursor: '', isWhole: true };
}

export async function pull(run: SealedRun, onPage?: (applied: number, remaining: number) => void): Promise<void> {
  const { cursor: start, isWhole } = await begin(run);
  let cursor = start;
  const followed = new Set<string>();
  for (let hasMore = true; hasMore;) {
    followed.add(cursor);
    const page = await pullItems(run.server, run.vault, cursor);
    // Each page may look right by itself while the server goes round in a circle
    if (page.hasMore && followed.has(page.nextCursor)) throw new SyncStopped('unreadableReply');
    await gotThrough(run);
    await holdAccused(run);
    run.outcome.inboxCount = page.inboxCount;
    await applyPage(run, page.items);
    for (const { kind, id, rev } of page.unreadable) {
      if (id && (kind === 'note' || kind === 'version' || kind === 'search')) await reportUnverified(run, { kind, id, rev, reason: 'unreadable' });
      else run.outcome.nameless++;
    }
    ({ nextCursor: cursor, hasMore } = page);
    const isDone = isWhole && !hasMore;
    await storeIn(run, tx => saveProgressIn(tx, { cursor, ...(isDone && { lastFullPull: new Date().toISOString(), isPullingAll: undefined }) }));
    onPage?.(page.items.length, page.remaining);
  }
}

async function applyPage(run: SealedRun, items: SealedItem[]): Promise<void> {
  const opened: Opened[] = [];
  for (const item of items) {
    // One that a later client has added means nothing here, and is no fault
    if (!isKnownKind(item)) continue;
    const result = await openSealed(item, run.keys);
    if (result.ok) opened.push({ item, body: result.body });
    else await reportUnverified(run, { kind: item.kind, id: item.id, rev: item.rev, reason: result.refusal.reason });
  }
  if (opened.length === 0) return;

  // What was typed since the push is unsaved text here, and has to count as this device's side
  await flushBeforeSync();
  const deletions = opened.flatMap(({ item, body }) => item.kind === 'note' && body.type === 'deletion' ? [{ id: item.id, body }] : []);
  const toHold = await deletionsToHold(run, deletions);
  const reported = new Set((await syncRepository.getUnverified()).map(nameOf));
  for (const { item, body } of opened) {
    await applyOpened(run, item, body, toHold.has(item.id));
    const name = nameOf(item);
    if (reported.has(name) && !run.givenUp.has(name)) await storeIn(run, tx => putRecords(tx, { [unverifiedKey(item.kind, item.id)]: undefined }));
  }
}

/** Store an item that a server has, by the rules for its kind */
export async function applyOpened(run: SealedRun, { id, kind }: Opened['item'], body: Body, isHeld: boolean): Promise<void> {
  if (body.type === 'version') return applyVersion(run, body);
  if (kind === 'search') return applySearch(run, id, body as SearchBody | DeletionBody);
  if (body.type === 'note') mayHaveArrived(run, body.attachments.map(attachment => attachment.id));
  await applyNote(run, id, body as NoteBody | DeletionBody, { isHeld });
}

