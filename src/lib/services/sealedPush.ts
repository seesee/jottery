/**
 * What this device has that the server hasn't taken yet goes up: files, then deletions by
 * themselves, then notes with their versions, then searches. An answer is about what was sent,
 * and the item here may have changed since, so it is stored for that token and no other.
 *
 * Nothing says that a request was sent. If no answer comes, the next sync sends the same tokens
 * again, and the server takes them as what it has already.
 */

import { SYNC_PUSH_MAX_BYTES } from '../constants';
import type { DeletionRecord, HeldBackItem, Note, NoteSyncMetadata, NoteVersion, SavedSearch, SealedItem, SealedKind } from '../types';
import { flushBeforeSync } from '../utils/pendingSave';
import { repairChain } from './chain';
import { STORES } from './db';
import { applyNote, deletionsToHold } from './sealedNotes';
import { prepareChange } from './recordChange';
import type { DeletionBody, NoteBody, SearchBody, VersionBody } from './sealedBody';
import { countedSize, MAX_MISSING_BLOBS, pushItems, SealedSyncError, type PushOutcome, type RejectedItem } from './sealedClient';
import { filesToSend, noteMissing, sendFiles, sendNamed } from './sealedFiles';
import {
  bodyOfDeletion, bodyOfNote, bodyOfSearch, bodyOfVersion, isKnownKind, openSealed, sealBody, sealDeletion, UnwritableItem,
} from './sealedItems';
import { accuse, clearRecordsIn, giveUp, holdAccused, holdBack, isHeldNow, nameOf, requireSense } from './sealedRecords';
import { putRecords, storeIn, type RunTransaction, type SealedRun } from './sealedRun';
import { applySearch } from './sealedSearches';
import { asServers, change, noteAsServers, noteIn, putNote, putSearch, searchIn, SETTLED, tokenOf, type HeldNote, type HeldSearch } from './sealedState';
import { isUuid } from './syncValidation';
import { isOnlyHere, versionAccepted, withToken } from './sealedVersions';
import { acceptedTokenOf, heldKey, isInConflict, isUnsent, needsPush, sentKey, syncRepository, updateNoteStateIn } from './syncRepository';
import { deleteVersionsIn } from './versionRepository';

/** So that a crowd of small items isn't sealed all at once */
const MAX_ITEMS_AT_ONCE = 200;

/**
 * Something on its way, with what it was made from. The stored token is none for an item from
 * before there were any, and what it replaces is a bad copy that the person put this one over.
 */
export type Outgoing = { item: SealedItem; token: string; chain: string[]; storedToken?: string; replaces?: string } & (
  | { type: 'note'; note: Note }
  | { type: 'version'; version: NoteVersion }
  | { type: 'search' }
  | { type: 'deletion'; kind: 'note' | 'search' }
);

interface Work {
  deletions: DeletionRecord[];
  noteIds: string[];
  searchIds: string[];
  held: Map<string, HeldBackItem>;
  /** Heads that didn't open, and that the person chose to put this device's copy over */
  replaced: Map<string, string>;
}

const isQuota = (error: unknown) => error instanceof SealedSyncError && error.reason === 'storage_quota_exceeded';

/** @throws once the account is full, when even deleting made no room */
export async function push(run: SealedRun): Promise<void> {
  const work = await readWork(run);
  let isFull = false;
  try {
    await sendFiles(run, await filesToSend(run));
  } catch (error) {
    if (!isQuota(error)) throw error;
    isFull = true;
  }
  await send(run, sealDeletions(run, work));
  if (isFull) await sendFiles(run, await filesToSend(run));
  await send(run, sealNotes(run, work));
  await send(run, sealSearches(run, work));
}

/** What there is to send, by id only: each item is read again when its turn comes */
async function readWork(run: SealedRun): Promise<Work> {
  const { held, ...work } = await storeIn(run, async tx => {
    const notes = await tx.objectStore(STORES.NOTES).getAll();
    const searches = await tx.objectStore(STORES.SAVED_SEARCHES).getAll();
    const deletions: DeletionRecord[] = await tx.objectStore(STORES.DELETIONS).getAll();
    const states = new Map((await tx.objectStore(STORES.SYNC_METADATA).getAll() as NoteSyncMetadata[]).map(state => [state.noteId, state]));
    const sent = new Set((await tx.objectStore(STORES.SEALED_SYNC).getAllKeys()).map(String));
    const versions = new Set((await tx.objectStore(STORES.NOTE_VERSIONS).getAllKeys()).map(String));
    const withUnsentVersions = new Set<string>();
    for (const key of versions) {
      if (sent.has(sentKey('version', key))) continue;
      const version = await tx.objectStore(STORES.NOTE_VERSIONS).get(key);
      if (version && !isOnlyHere(version)) withUnsentVersions.add(version.noteId);
    }

    // What was held back and is gone has nothing left to say
    const isHere = { note: new Set(notes.map(({ id }) => id)), search: new Set(searches.map(({ id }) => id)), version: versions };
    const waiting = deletions.filter(({ id, synced, kind = 'note' }) => !synced && !isHere[kind].has(id));
    waiting.forEach(({ id, kind = 'note' }) => isHere[kind].add(id));
    const records = (await tx.objectStore(STORES.SEALED_SYNC).getAll(IDBKeyRange.bound('held:', 'held:\uffff'))) as HeldBackItem[];
    const kept = records.filter(({ kind, id }) => kind === 'file' || isHere[kind].has(id));
    await putRecords(tx, Object.fromEntries(records.filter(record => !kept.includes(record)).map(({ kind, id }) => [heldKey(kind, id), undefined])));

    return {
      deletions: waiting,
      noteIds: notes.filter(note => withUnsentVersions.has(note.id) || isUnsent(note, states.get(note.id))).map(({ id }) => id),
      searchIds: searches.filter(needsPush).map(({ id }) => id),
      held: kept,
    };
  });
  const replaced = (await syncRepository.getUnverified()).flatMap(({ kind, id, rev, isReplaced }): [string, string][] =>
    isReplaced && rev ? [[nameOf({ kind, id }), rev]] : []);
  return { ...work, held: new Map(held.map(record => [nameOf(record), record])), replaced: new Map(replaced) };
}

// ---------------------------------------------------------------- Sealing

/**
 * Seal an item, unless it is held back or this sync has given it up. One that no client could
 * read is held back at once: no server has to say so.
 */
async function* sealed(
  run: SealedRun,
  work: Work,
  name: { kind: SealedKind; id: string },
  token: string | undefined,
  seal: () => Promise<Outgoing>
): AsyncGenerator<Outgoing, void, undefined> {
  if (run.givenUp.has(nameOf(name)) || isHeldNow(work.held.get(nameOf(name)), token)) return;
  let outgoing: Outgoing;
  try {
    outgoing = await seal();
  } catch (error) {
    if (!(error instanceof UnwritableItem)) throw error;
    await holdBack(run, { ...name, token, reason: error.field });
    return;
  }
  yield replacing({ ...outgoing, storedToken: token }, work.replaced.get(nameOf(name)));
}

/** The server takes an item only over what it says that it follows */
function replacing(outgoing: Outgoing, bad: string | undefined): Outgoing {
  return bad ? { ...outgoing, replaces: bad, item: { ...outgoing.item, ancestors: [...outgoing.item.ancestors, bad] } } : outgoing;
}

async function* sealDeletions(run: SealedRun, work: Work): AsyncGenerator<Outgoing> {
  for (const deletion of work.deletions) {
    const { id, kind = 'note' } = deletion;
    if (!isUuid(id)) {
      // No other device can have an item with such an id, so there is nobody to tell
      await storeIn(run, async tx => {
        // An import may have brought it back meanwhile
        const current: DeletionRecord | undefined = await tx.objectStore(STORES.DELETIONS).get(id);
        if (current) await tx.objectStore(STORES.DELETIONS).put({ ...current, synced: true });
      });
      continue;
    }
    yield* sealed(run, work, { kind, id }, deletion.token, async () => {
      const { contentHash: token, hashChain: chain } = await bodyOfDeletion(deletion, run.keys);
      return { type: 'deletion', kind, token, chain, item: await sealDeletion(deletion, run.keys) };
    });
  }
}

async function* sealNotes(run: SealedRun, work: Work): AsyncGenerator<Outgoing> {
  for (const id of work.noteIds) {
    const { note, state, versions } = await storeIn(run, async tx => {
      const all = await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAll(id);
      const unsent: NoteVersion[] = [];
      for (const version of all) {
        const isSent = (await tx.objectStore(STORES.SEALED_SYNC).getKey(sentKey('version', version.versionKey))) !== undefined;
        if (!isSent && !isOnlyHere(version)) unsent.push(version);
      }
      return { ...await noteIn(id)(tx), versions: unsent };
    });
    if (!note) continue;

    // One that waits for the person, or for another device's deletion, isn't sent
    const isWaiting = isInConflict(state);
    let goes = false;
    if (isUnsent(note, state) && !isWaiting) {
      for await (const outgoing of sealed(run, work, { kind: 'note', id }, note.contentHash, () => outgoingNote(run, note))) {
        goes = true;
        yield outgoing;
      }
    }
    // A version whose note the server doesn't have is only skipped there
    const theirs = isWaiting ? state?.conflictData : undefined;
    const isServers = theirs?.serverCreatedAt !== undefined && theirs.serverAcceptedHash === undefined;
    const isGone = !!note.deletionHeld || theirs?.serverDeletedAt !== undefined;
    const isThere = !isGone && (isServers || acceptedTokenOf(note, state) !== null);
    if (!goes && !isThere) continue;
    for (const stored of versions) {
      yield* sealed(run, work, { kind: 'version', id: stored.versionKey }, stored.contentHash, async () => {
        const version = await withToken(run.keys, stored);
        return { type: 'version', version, token: version.contentHash!, chain: [], item: await sealBody(await bodyOfVersion(version, run.keys), run.keys) };
      });
    }
  }
}

async function outgoingNote(run: SealedRun, note: Note): Promise<Outgoing> {
  const body = await bodyOfNote(note, run.keys);
  return { type: 'note', note, token: body.contentHash, chain: body.hashChain, item: await sealBody(body, run.keys) };
}

async function* sealSearches(run: SealedRun, work: Work): AsyncGenerator<Outgoing> {
  for (const id of work.searchIds) {
    const { search } = await storeIn(run, searchIn(id));
    if (search && needsPush(search)) yield* sealed(run, work, { kind: 'search', id }, search.contentHash, () => outgoingSearch(run, search));
  }
}

async function outgoingSearch(run: SealedRun, search: SavedSearch): Promise<Outgoing> {
  const body = await bodyOfSearch(search, run.keys);
  return { type: 'search', token: body.contentHash, chain: body.hashChain, item: await sealBody(body, run.keys) };
}

// ---------------------------------------------------------------- Sending

/** Send what is sealed, a request's worth at a time, so that neither all of it nor all answers are held at once */
async function send(run: SealedRun, all: AsyncGenerator<Outgoing>): Promise<void> {
  let batch: Outgoing[] = [];
  let size = 0;
  for await (const outgoing of all) {
    const itsSize = countedSize(outgoing.item);
    if (batch.length > 0 && (size + itsSize > SYNC_PUSH_MAX_BYTES || batch.length >= MAX_ITEMS_AT_ONCE)) {
      await sendBatch(run, batch);
      [batch, size] = [[], 0];
    }
    batch.push(outgoing);
    size += itsSize;
  }
  if (batch.length > 0) await sendBatch(run, batch);
}

async function sendBatch(run: SealedRun, batch: Outgoing[]): Promise<void> {
  const sent = new Map(batch.map(outgoing => [nameOf(outgoing.item), outgoing]));
  const headless: Outgoing[] = [];
  for await (const outcome of pushItems(run.server, run.vault, batch.map(({ item }) => item))) {
    headless.push(...await settle(run, sent, outcome));
  }
  requireSense(run);

  // Their answer had no room for the server's copy. By itself each has
  for (const outgoing of headless) {
    const again = await readAgain(run, outgoing);
    if (!again) continue;
    for await (const outcome of pushItems(run.server, run.vault, [again.item])) {
      const [still] = await settle(run, new Map([[nameOf(again.item), again]]), outcome);
      if (still) await giveUp(run, { kind: still.item.kind as SealedKind, id: still.item.id, reason: 'noHead' });
    }
  }
}

/** An item as it is now, if it is still to be sent */
async function readAgain(run: SealedRun, outgoing: Outgoing): Promise<Outgoing | undefined> {
  const { type, item: { id } } = outgoing;
  if (type === 'note') {
    const { note, state } = await storeIn(run, noteIn(id));
    if (!note || !isUnsent(note, state) || isInConflict(state)) return undefined;
    return { ...replacing(await outgoingNote(run, note), outgoing.replaces), storedToken: note.contentHash };
  }
  if (type === 'search') {
    const { search } = await storeIn(run, searchIn(id));
    if (!search || !needsPush(search)) return undefined;
    return { ...replacing(await outgoingSearch(run, search), outgoing.replaces), storedToken: search.contentHash };
  }
  return outgoing;
}

/** @returns What was refused without saying for what */
async function settle(run: SealedRun, sent: Map<string, Outgoing>, outcome: PushOutcome): Promise<Outgoing[]> {
  const outgoingOf = (item: SealedItem) => sent.get(nameOf(item))!;
  for (const { item, reason } of outcome.refused) {
    const { kind, id } = item as SealedItem & { kind: SealedKind };
    const token = outgoingOf(item).storedToken;
    if (reason === 'too_large') await holdBack(run, { kind, id, token, reason });
    else await accuse(run, { kind, id, token, reason });
  }
  if (outcome.accepted.length + outcome.rejected.length + outcome.skipped.length > 0) await holdAccused(run);

  // First, as nothing says it again once the items that name the files are marked as taken
  await noteMissing(run, outcome.missingBlobs);
  for (const { item, rev } of outcome.accepted) {
    // A version that lost its id to another says nothing about its own files
    if (outcome.missingBlobs.length >= MAX_MISSING_BLOBS && item.blobs.length > 0 && rev === item.rev) {
      run.askAgain.push(outgoingOf(item));
    } else {
      await accepted(run, outgoingOf(item), rev !== item.rev);
    }
  }

  const headless: Outgoing[] = [];
  // What was typed since the push has to count before the server's side is stored
  if (outcome.rejected.some(({ head }) => head)) await flushBeforeSync();
  for (const rejected of outcome.rejected) {
    if (!rejected.head && !rejected.isUnreadable) headless.push(outgoingOf(rejected.item));
    else await applyHead(run, outgoingOf(rejected.item), rejected);
  }
  return headless;
}

/**
 * Send the files that the answers to the pushes named. If an answer had no room for all, the
 * same items are pushed again, which changes nothing there, and say the rest, until nothing
 * is left that this device can send. Until then they aren't marked as taken.
 */
export async function sendMissing(run: SealedRun): Promise<void> {
  for (let isFirst = true; ; isFirst = false) {
    const sent = await sendNamed(run);
    const batch = run.askAgain;
    run.askAgain = [];
    if (batch.length === 0) return;
    // At first in any case, as files that went up before the push may have been among them
    if (sent > 0 || isFirst) {
      await sendBatch(run, batch);
    } else {
      for (const outgoing of batch) await accepted(run, outgoing);
    }
  }
}

// ---------------------------------------------------------------- Taken by the server

async function accepted(run: SealedRun, outgoing: Outgoing, isAnother = false): Promise<void> {
  const { token, chain, item: { id } } = outgoing;
  run.outcome.pushed++;
  switch (outgoing.type) {
    case 'note':
      return noteAccepted(run, id, outgoing.note, token);
    case 'version':
      await versionAccepted(run, outgoing.version, isAnother);
      return storeIn(run, tx => clearRecordsIn(tx, 'version', id));
    case 'search':
      return searchAccepted(run, id, token);
    case 'deletion':
      return deletionAccepted(run, outgoing.kind, id, token, chain);
  }
}

/** Whether an item is the state that was pushed */
const isStill = async (run: SealedRun, kind: 'note' | 'search', item: Note | SavedSearch, token: string) => await tokenOf(run.keys, kind, item) === token;

function searchAccepted(run: SealedRun, id: string, token: string): Promise<void> {
  return change(run, searchIn(id), async ({ search, deletion }) => {
    const isSame = !!search && await isStill(run, 'search', search, token);
    return {
      write: async tx => {
        await clearRecordsIn(tx, 'search', id);
        if (search && isSame) await putSearch(tx, { ...search, ...asServers(token, repairChain({ ...search, contentHash: token })) });
        else if (search && needsPush(search)) await putSearch(tx, { ...search, serverHash: token, syncedAt: new Date().toISOString() });
        else if (!search && deletion && !deletion.synced) await tx.objectStore(STORES.DELETIONS).put({ ...deletion, acceptedToken: token });
      },
    };
  });
}

function noteAccepted(run: SealedRun, id: string, pushed: Note, token: string): Promise<void> {
  return change(run, noteIn(id), async ({ note, state, deletion }) => {
    const isSame = !!note && await isStill(run, 'note', note, token);
    // Changed since. A deletion made elsewhere may take it along only if binning it is all that was done to what the server took
    const isBinning = !!note && !isSame && (await prepareChange(pushed, note, { joined: true })).isBinning;
    return {
      write: async tx => {
        await clearRecordsIn(tx, 'note', id);
        if (!note) {
          if (deletion && !deletion.synced) await tx.objectStore(STORES.DELETIONS).put({ ...deletion, acceptedToken: token });
          return;
        }
        const conflict = isInConflict(state) ? state?.conflictData : undefined;
        if (isInConflict(state)) {
          // The editor met another tab's copy meanwhile. If that is what went up, it is the server's side now
          if (conflict?.serverAcceptedHash === undefined) return;
          const { serverAcceptedHash: _mark, ...theirs } = conflict;
          await updateNoteStateIn(tx, id, { conflictData: conflict.serverContentHash === token ? theirs : { ...theirs, serverAcceptedHash: token } });
        } else if (isSame) {
          await putNote(tx, { ...note, ...noteAsServers(token, repairChain({ ...note, contentHash: token })) });
          await updateNoteStateIn(tx, id, { ...SETTLED, lastSyncStatus: 'synced', syncedAt: new Date().toISOString() });
        } else if (needsPush(note)) {
          await putNote(tx, { ...note, serverHash: token, syncedAt: new Date().toISOString(), onlyBinned: isBinning });
        }
      },
    };
  });
}

async function deletionAccepted(run: SealedRun, kind: 'note' | 'search', id: string, token: string, chain: string[]): Promise<void> {
  const read = async (tx: RunTransaction): Promise<{ item?: Note | SavedSearch; deletion?: DeletionRecord }> => {
    const held: HeldNote & HeldSearch = await (kind === 'note' ? noteIn(id)(tx) : searchIn(id)(tx));
    return { item: held.note ?? held.search, deletion: held.deletion };
  };
  await change(run, read, async ({ item, deletion }) => {
    const isSame = !!deletion && await tokenOf(run.keys, kind, { id, contentHash: deletion.token, modifiedAt: deletion.deletedAt }) === token;
    return {
      write: async tx => {
        await clearRecordsIn(tx, kind, id);
        if (item) {
          // An import brought it back meanwhile, on top of the deletion
          if (!needsPush(item) || !item.hashChain?.includes(token)) return;
          if (kind === 'note') await putNote(tx, { ...item as Note, serverHash: token });
          else await putSearch(tx, { ...item as SavedSearch, serverHash: token });
        } else if (isSame) {
          await tx.objectStore(STORES.DELETIONS).put({ ...deletion, kind, token, chain, synced: true });
          if (kind === 'note') await deleteVersionsIn(tx, id);
        } else if (deletion && !deletion.synced) {
          await tx.objectStore(STORES.DELETIONS).put({ ...deletion, acceptedToken: token });
        }
      },
    };
  });
}

// ---------------------------------------------------------------- Refused for what the server has

/** The server's copy goes through the same rules as one that is pulled */
async function applyHead(run: SealedRun, { token, chain, item }: Outgoing, { head, ancestor }: RejectedItem): Promise<void> {
  const { kind, id } = item as SealedItem & { kind: 'note' | 'search' };
  if (!head || !isKnownKind(head)) return giveUp(run, { kind, id, reason: 'unreadable' });
  const opened = await openSealed(head, run.keys);
  if (!opened.ok) return giveUp(run, { kind, id, rev: head.rev, reason: opened.refusal.reason });
  const body = opened.body as NoteBody | SearchBody | DeletionBody;
  // It was told that the push builds on this very state, and refused it all the same
  if (body.contentHash === token || chain.includes(body.contentHash)) return giveUp(run, { kind, id, rev: head.rev, reason: 'contradiction' });

  if (kind === 'search') {
    await applySearch(run, id, body as SearchBody | DeletionBody, { isAnswer: true });
  } else {
    const isHeld = body.type === 'deletion' && (await deletionsToHold(run, [{ id, body }])).has(id);
    const version = ancestor && isKnownKind(ancestor) ? await openSealed(ancestor, run.keys) : undefined;
    await applyNote(run, id, body as NoteBody | DeletionBody, {
      isHeld, isAnswer: true, ancestor: version?.ok ? version.body as VersionBody : undefined,
    });
  }
  await storeIn(run, tx => clearRecordsIn(tx, kind, id));
}
