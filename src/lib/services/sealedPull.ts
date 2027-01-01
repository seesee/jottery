/**
 * What the server has that this device doesn't, page by page. Each page is opened, applied and
 * let go before the next is asked for, and the cursor moves on once its page is stored: a sync
 * that ends in between gets that page again, which changes nothing.
 */

import { MS_PER_MONTH } from '../constants';
import { flushBeforeSync } from '../utils/pendingSave';
import type { NoteVersion, SealedItem, SealedKind } from '../types';
import type { Body, DeletionBody, NoteBody, SearchBody } from './sealedBody';
import { getItem, pullItems } from './sealedClient';
import { mayHaveArrived } from './sealedFiles';
import { isKnownKind, openSealed } from './sealedItems';
import { applyNote, deletionsToHold } from './sealedNotes';
import { settleFirst } from './sealedOldItems';
import { giveUp, isAboutPush, nameOf, pullAnswered, reportUnverified } from './sealedRecords';
import { putRecords, readIn, storeIn, SyncStopped, type SealedRun } from './sealedRun';
import { applySearch } from './sealedSearches';
import { asRemote, change, lackedByServer, markVersionsUnsent, noteAsLocal, noteIn, putNote, type HeldNote } from './sealedState';
import { applyVersion } from './sealedVersions';
import { broughtKey, isUnsent, lostStateKey, saveProgressIn, syncRepository, unverifiedKey } from './syncRepository';

/** A server says at first how much is left. It may get more meanwhile, but a pull ends, whatever it says later */
export const itemsAtMost = (remaining: number) => 2 * remaining + 10_000;

/** How long a device goes by its cursor alone. What it has missed, for whatever reason, it then finds */
const FULL_PULL_EVERY_MS = MS_PER_MONTH;

type Opened = { item: SealedItem & { kind: SealedKind }; body: Body };

/** Where to go on from. A pull from the beginning, once begun, goes on from its own cursor until it reaches the end */
async function begin(run: SealedRun): Promise<{ cursor: string; isWhole: boolean }> {
  const device = await syncRepository.getSealedDevice();
  if (!device) throw new SyncStopped('left');
  const { cursor = '', lastFullPull, isPullingAll } = device;
  if (!lastFullPull || isPullingAll) return { cursor, isWhole: true };
  // The clock may have been wrong then, or be now
  if (Math.abs(Date.now() - Date.parse(lastFullPull)) < FULL_PULL_EVERY_MS) return { cursor, isWhole: false };

  // Everything the server has comes again, so a copy that still can't be verified is found again. What it said of a push isn't
  const unverified = (await syncRepository.getUnverified()).filter(item => !item.isReplaced && !isAboutPush(item));
  await storeIn(run, async tx => {
    await saveProgressIn(tx, { cursor: '', isPullingAll: true, unverifiedMore: undefined });
    await putRecords(tx, Object.fromEntries(unverified.map(({ kind, id }) => [unverifiedKey(kind, id), undefined])));
  });
  return { cursor: '', isWhole: true };
}

export async function pull(run: SealedRun, onPage?: (applied: number, remaining: number) => void): Promise<void> {
  const { cursor: start, isWhole } = await begin(run);
  let cursor = start;
  const followed = new Set<string>();
  let seen = 0;
  let limit: number | undefined;
  run.hasAll = false;
  for (let hasMore = true; hasMore;) {
    followed.add(cursor);
    const page = await pullItems(run.server, run.vault, cursor);
    // Each page may look right by itself while the server goes round in a circle
    if (page.hasMore && followed.has(page.nextCursor)) throw new SyncStopped('unreadableReply');
    limit ??= itemsAtMost(page.remaining);
    seen += page.items.length + page.unreadable.length;
    if (seen > limit) throw new SyncStopped('unreadableReply');
    await pullAnswered(run);
    run.outcome.inboxCount = page.inboxCount;
    await applyPage(run, page.items);
    for (const { kind, id, rev, noteId } of page.unreadable) {
      if (id && (kind === 'note' || kind === 'version' || kind === 'search')) await reportUnverified(run, { kind, id, rev, ...noteOf(kind, noteId), reason: 'unreadable' });
      else run.outcome.nameless++;
    }
    ({ nextCursor: cursor, hasMore } = page);
    const isDone = isWhole && !hasMore;
    // Of a joining, it isn't all done yet: what the account lacks is still to be found
    const done = run.isJoining ? { joinStage: 'compare' } as const : { lastFullPull: new Date().toISOString(), isPullingAll: undefined };
    await storeIn(run, async tx => {
      if (run.isJoining) await putRecords(tx, broughtBy([...page.items, ...page.unreadable]));
      await saveProgressIn(tx, { cursor, ...(isDone && done) });
    });
    onPage?.(page.items.length, page.remaining);
  }
  run.hasAll = true;
}

/** What a joining has to know later: what the account has something of, were it a deletion or what nobody can open */
const broughtBy = (items: { kind?: unknown; id?: unknown }[]) => Object.fromEntries(items.flatMap(({ kind, id }) =>
  typeof id === 'string' && (kind === 'note' || kind === 'search') ? [[broughtKey(kind, id), { brought: true } as const]] : []));

/** The record of a version goes with its note, so it says which that is */
const noteOf = (kind: SealedKind, noteId: string | null | undefined) => kind === 'version' && noteId ? { noteId } : {};

async function applyPage(run: SealedRun, items: SealedItem[]): Promise<void> {
  const opened: Opened[] = [];
  for (const item of items) {
    // One that a later client has added means nothing here, and is no fault
    if (!isKnownKind(item)) continue;
    const result = await openSealed(item, run.keys);
    if (result.ok) opened.push({ item, body: result.body });
    else await reportUnverified(run, { kind: item.kind, id: item.id, rev: item.rev, ...noteOf(item.kind, item.noteId), reason: result.refusal.reason });
  }
  if (opened.length === 0) return;

  // What was typed since the push is unsaved text here, and has to count as this device's side
  await flushBeforeSync();
  const deletions = opened.flatMap(({ item, body }) => item.kind === 'note' && body.type === 'deletion' ? [{ id: item.id, body }] : []);
  const toHold = await deletionsToHold(run, deletions);
  // What the server said of a push is over only once nothing is unsent
  const reported = new Set((await syncRepository.getUnverified()).filter(item => !isAboutPush(item)).map(nameOf));
  for (const { item, body } of opened) {
    await applyOpened(run, item, body, toHold.has(item.id));
    const name = nameOf(item);
    if (reported.has(name) && !run.givenUp.has(name)) await storeIn(run, tx => putRecords(tx, { [unverifiedKey(item.kind, item.id)]: undefined }));
  }
}

const serverItem = (body: NoteBody | SearchBody | DeletionBody) =>
  body.type === 'deletion' ? { state: 'gone' } as const : { state: 'live', modifiedAt: body.modifiedAt, chain: asRemote(body).chain } as const;

/** Store an item that a server has, by the rules for its kind */
async function applyOpened(run: SealedRun, { id, kind }: Opened['item'], body: Body, isHeld: boolean): Promise<void> {
  if (body.type === 'version') return applyVersion(run, body);
  if (run.isJoining && kind !== 'version') await settleFirst(run, kind, id, serverItem(body), body.hashChain);
  if (kind === 'search') return applySearch(run, id, body as SearchBody | DeletionBody);
  if (body.type === 'note') mayHaveArrived(run, body.attachments.map(attachment => attachment.id));
  await applyNote(run, id, body as NoteBody | DeletionBody, { isHeld });
}


/** Ask for one item, which is then stored by the same rules as if it had come in a pull */
export async function pullOne(run: SealedRun, kind: SealedKind, id: string): Promise<'stored' | 'absent' | 'unverified'> {
  const item = await getItem(run.server, run.vault, kind, id);
  if (!item) return 'absent';
  if (!isKnownKind(item)) return 'unverified';
  const opened = await openSealed(item, run.keys);
  if (!opened.ok) {
    await reportUnverified(run, { kind, id, rev: item.rev, ...noteOf(kind, item.noteId), reason: opened.refusal.reason });
    return 'unverified';
  }
  const { body } = opened;
  await flushBeforeSync();
  const isHeld = kind === 'note' && body.type === 'deletion' && (await deletionsToHold(run, [{ id, body }])).has(id);
  await applyOpened(run, item, body, isHeld);
  return 'stored';
}

// ---------------------------------------------------------------- Notes that a server lost

/** The token of a note that is as the server took it, by what is stored here */
async function cleanToken(run: SealedRun, held: HeldNote): Promise<string | undefined> {
  if (!held.note || isUnsent(held.note, held.state)) return undefined;
  const local = await noteAsLocal(run.keys, held);
  return local.state === 'live' && !local.deletedElsewhere ? local.token ?? undefined : undefined;
}

/** The server skipped a version, which it does if it lacks the note or holds its deletion */
export async function noteSkipped(run: SealedRun, { noteId, versionKey }: NoteVersion): Promise<void> {
  const token = await cleanToken(run, await readIn(run, noteIn(noteId)));
  if (!token) return;
  if (run.askedFor.has(noteId)) await tellSkipped(run, [versionKey]);
  else run.skipped.set(noteId, { token, versions: [...run.skipped.get(noteId)?.versions ?? [], versionKey] });
}

/** Versions that the server doesn't take though it has their note. They are tried again in the next sync */
async function tellSkipped(run: SealedRun, versions: string[]): Promise<void> {
  for (const id of versions) await giveUp(run, { kind: 'version', id, reason: 'noHead' });
}

/**
 * Ask for those notes. One that the server doesn't have goes up again as it is. This comes
 * after the pull, as that brings the deletion if there is one: marked as unsent before, a note
 * that was deleted elsewhere would come back.
 *
 * One that another device deletes just after the server's 404 does come back, on top of that
 * deletion. That is accepted: no text is lost by it, and the note can be deleted again.
 */
export async function askForSkipped(run: SealedRun): Promise<void> {
  const skipped = [...run.skipped];
  run.skipped.clear();
  for (const [id, { token, versions }] of skipped) {
    if (await cleanToken(run, await readIn(run, noteIn(id))) !== token) continue;
    run.askedFor.add(id);
    if (await pullOne(run, 'note', id) !== 'absent') {
      // Of a note that was changed meanwhile, here or by that, the next push says more. A deletion took the versions, or they wait with the note
      if (await cleanToken(run, await readIn(run, noteIn(id))) === token) await tellSkipped(run, versions);
      continue;
    }
    await change(run, noteIn(id), async held => {
      if (!held.note || await cleanToken(run, held) !== token) return undefined;
      const unsent = { ...held.note, ...lackedByServer(held.note, token, null, { unsent: false, onlyBinned: false }), serverHash: undefined };
      return {
        write: async tx => {
          await putNote(tx, unsent);
          if (held.state) await putRecords(tx, { [lostStateKey(id)]: { token } });
          await markVersionsUnsent(tx, id);
        },
        after: () => { run.hasMoreToPush = true; },
      };
    });
  }
}
