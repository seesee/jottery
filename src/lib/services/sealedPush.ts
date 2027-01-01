/**
 * What this device has that the server hasn't taken yet goes up: deletions by themselves, as
 * they make room, then files, then notes with their versions, then searches. An answer is about what was sent,
 * and the item here may have changed since, so it is stored for that token and no other.
 *
 * Nothing says that a request was sent. If no answer comes, the next sync sends the same tokens
 * again, and the server takes them as what it has already.
 */

import { SYNC_PUSH_MAX_BYTES } from '../constants';
import type { DeletionRecord, HeldBackItem, Note, NoteVersion, SavedSearch, SealedItem, SealedKind, UnverifiedItem } from '../types';
import { flushBeforeSync } from '../utils/pendingSave';
import { storedTokens } from './chain';
import { STORES } from './db';
import { applyNote, deletionsToHold } from './sealedNotes';
import { prepareChange } from './recordChange';
import { noteSkipped } from './sealedPull';
import type { DeletionBody, NoteBody, SearchBody, VersionBody } from './sealedBody';
import { countedSize, MAX_MISSING_BLOBS, pushItems, type PushOutcome, type RejectedItem } from './sealedClient';
import { noteMissing, sendFiles, sendNamed } from './sealedFiles';
import {
  bodyOfDeletion, bodyOfNote, bodyOfSearch, bodyOfVersion, isKnownKind, openSealed, sealBody, sealDeletion, UnwritableItem,
} from './sealedItems';
import { accuse, clearRecordsIn, giveUp, gotThrough, holdAccused, holdBack, isHeldNow, nameOf, requireSense } from './sealedRecords';
import { putRecords, readIn, storeIn, type ItemName, type ReadTransaction, type SealedRun } from './sealedRun';
import { applySearch } from './sealedSearches';
import { asServers, change, noteAsServers, noteIn, putNote, putSearch, searchIn, SETTLED, tokenOf, type HeldNote, type HeldSearch } from './sealedState';
import { isUuid } from './syncValidation';
import { isOnlyHere, versionAccepted, versionIn, withToken } from './sealedVersions';
import { filesToSend, isThere, readWork } from './sealedWork';
import { isInConflict, isUnsent, lostStateKey, needsPush, sentKey, syncRepository, unverifiedKey, updateNoteStateIn } from './syncRepository';
import { deleteVersionsIn } from './versionRepository';

/** So that a crowd of small items isn't sealed all at once */
const MAX_ITEMS_AT_ONCE = 200;

/** Something on its way, with what it was made from. The stored token is none for an item from before there were any */
type Outgoing = { item: SealedItem; token: string; chain: string[]; storedToken?: string } & (
  | { type: 'note'; note: Note }
  | { type: 'version'; version: NoteVersion }
  | { type: 'search' }
  | { type: 'deletion'; kind: 'note' | 'search' }
);

/** What the server refused before, by `kind id` */
type Held = Map<string, HeldBackItem>;
const readHeld = async (): Promise<Held> => new Map((await syncRepository.getHeldBack()).map(record => [nameOf(record), record]));

const itemOf = ({ item, token }: Outgoing): ItemName => ({ kind: item.kind as SealedKind, id: item.id, token });

export async function push(run: SealedRun): Promise<void> {
  const { deletions, noteIds, searchIds, named } = await readWork(run);
  const held = await readHeld();
  // Bad ones may be all that is there to go first. Whether the server makes sense is asked once others have an answer
  await send(run, sealDeletions(run, held, deletions), false);
  await sendFiles(run, await filesToSend(run, named));
  await send(run, sealNotes(run, held, noteIds));
  await send(run, sealSearches(run, held, searchIds));
  requireSense(run);
}

// ---------------------------------------------------------------- Sealing

/**
 * Seal an item, unless it is held back or this sync has given it up. One that no client could
 * read is held back at once: no server has to say so.
 */
async function* sealed(
  run: SealedRun,
  held: Held,
  name: { kind: SealedKind; id: string },
  token: string | undefined,
  seal: () => Promise<Outgoing>
): AsyncGenerator<Outgoing, void, undefined> {
  if (run.givenUp.has(nameOf(name)) || isHeldNow(held.get(nameOf(name)), token)) return;
  let outgoing: Outgoing;
  try {
    outgoing = await seal();
  } catch (error) {
    if (!(error instanceof UnwritableItem)) throw error;
    await holdBack(run, { ...name, token, reason: error.field });
    return;
  }
  // The person chose to put this device's copy over one that didn't open. The server takes an item only over what it says that it follows
  const bad = await readIn(run, tx => tx.objectStore(STORES.SEALED_SYNC).get(unverifiedKey(name.kind, name.id))) as UnverifiedItem | undefined;
  if (bad?.isReplaced && bad.rev) outgoing.item.ancestors.push(bad.rev);
  yield { ...outgoing, storedToken: token };
}

async function* sealDeletions(run: SealedRun, held: Held, deletions: DeletionRecord[]): AsyncGenerator<Outgoing> {
  for (const { id, kind = 'note' } of deletions) {
    if (isUuid(id)) {
      yield* sealNow(run, held, { kind, id });
      continue;
    }
    // No other device can have an item with such an id, so there is nobody to tell
    await storeIn(run, async tx => {
      const current: DeletionRecord | undefined = await tx.objectStore(STORES.DELETIONS).get(id);
      if (current) await tx.objectStore(STORES.DELETIONS).put({ ...current, synced: true });
    });
  }
}

const unsentVersionsIn = (noteId: string) => async (tx: ReadTransaction): Promise<NoteVersion[]> => {
  const unsent: NoteVersion[] = [];
  for (const version of await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAll(noteId)) {
    const isSent = (await tx.objectStore(STORES.SEALED_SYNC).getKey(sentKey('version', version.versionKey))) !== undefined;
    if (!isSent && !isOnlyHere(version)) unsent.push(version);
  }
  return unsent;
};

async function* sealNotes(run: SealedRun, held: Held, ids: string[]): AsyncGenerator<Outgoing> {
  for (const id of ids) {
    const { note, state, versions } = await readIn(run, async tx => ({ ...await noteIn(id)(tx), versions: await unsentVersionsIn(id)(tx) }));
    if (!note) continue;

    // One that waits for the person, or for another device's deletion, isn't sent
    let goes = false;
    if (isUnsent(note, state) && !isInConflict(state)) {
      for await (const outgoing of sealNote(run, held, note)) {
        goes = true;
        yield outgoing;
      }
    }
    if (!goes && !isThere({ note, state })) continue;
    for (const version of versions) yield* sealVersion(run, held, version);
  }
}

async function* sealSearches(run: SealedRun, held: Held, ids: string[]): AsyncGenerator<Outgoing> {
  for (const id of ids) yield* sealNow(run, held, { kind: 'search', id });
}

const sealNote = (run: SealedRun, held: Held, note: Note) => sealed(run, held, { kind: 'note', id: note.id }, note.contentHash, async () => {
  const body = await bodyOfNote(note, run.keys);
  return { type: 'note', note, token: body.contentHash, chain: body.hashChain, item: await sealBody(body, run.keys) };
});

const sealVersion = (run: SealedRun, held: Held, stored: NoteVersion) =>
  sealed(run, held, { kind: 'version', id: stored.versionKey }, stored.contentHash, async () => {
    const version = await withToken(run.keys, stored);
    return { type: 'version', version, token: version.contentHash!, chain: [], item: await sealBody(await bodyOfVersion(version, run.keys), run.keys) };
  });

const sealSearch = (run: SealedRun, held: Held, search: SavedSearch) =>
  sealed(run, held, { kind: 'search', id: search.id }, search.contentHash, async () => {
    const body = await bodyOfSearch(search, run.keys);
    return { type: 'search', token: body.contentHash, chain: body.hashChain, item: await sealBody(body, run.keys) };
  });

const sealGone = (run: SealedRun, held: Held, kind: 'note' | 'search', deletion: DeletionRecord) =>
  sealed(run, held, { kind, id: deletion.id }, deletion.token, async () => {
    const { contentHash: token, hashChain: chain } = await bodyOfDeletion(deletion, run.keys);
    return { type: 'deletion', kind, token, chain, item: await sealDeletion(deletion, run.keys) };
  });

/** An item or its deletion as it is now, if it is still to be sent */
async function* sealNow(run: SealedRun, held: Held, { kind, id }: Omit<ItemName, 'token'>): AsyncGenerator<Outgoing> {
  if (kind === 'version') {
    const { version, isSent } = await readIn(run, versionIn(id));
    if (version && !isSent) yield* sealVersion(run, held, version);
    return;
  }
  const { note, state, search, deletion }: HeldNote & HeldSearch = await readIn<HeldNote & HeldSearch>(run, kind === 'note' ? noteIn(id) : searchIn(id));
  if (note) {
    if (isUnsent(note, state) && !isInConflict(state)) yield* sealNote(run, held, note);
  } else if (search) {
    if (needsPush(search)) yield* sealSearch(run, held, search);
  } else if (deletion && !deletion.synced) {
    yield* sealGone(run, held, kind, deletion);
  }
}

/**
 * The same of several that went up before in this sync, and so aren't held back. A note that was
 * saved since takes its new versions along: what it was in between is nowhere else.
 */
async function* sealAgain(run: SealedRun, names: ItemName[]): AsyncGenerator<Outgoing> {
  const isNamed = new Set(names.map(nameOf));
  for (const name of names) {
    let isChanged = false;
    for await (const outgoing of sealNow(run, new Map(), name)) {
      isChanged = outgoing.type === 'note' && outgoing.token !== name.token;
      yield outgoing;
    }
    if (!isChanged) continue;
    const versions = await readIn(run, unsentVersionsIn(name.id));
    const held = await readHeld();
    for (const version of versions) if (!isNamed.has(`version ${version.versionKey}`)) yield* sealVersion(run, held, version);
  }
}

// ---------------------------------------------------------------- Sending

/** Send what is sealed, a request's worth at a time, so that neither all of it nor all answers are held at once */
async function send(run: SealedRun, all: AsyncGenerator<Outgoing>, isJudged = true): Promise<void> {
  let batch: Outgoing[] = [];
  let size = 0;
  for await (const outgoing of all) {
    const itsSize = countedSize(outgoing.item);
    if (batch.length > 0 && (size + itsSize > SYNC_PUSH_MAX_BYTES || batch.length >= MAX_ITEMS_AT_ONCE)) {
      await sendBatch(run, batch, isJudged);
      [batch, size] = [[], 0];
    }
    batch.push(outgoing);
    size += itsSize;
  }
  if (batch.length > 0) await sendBatch(run, batch, isJudged);
}

async function sendBatch(run: SealedRun, batch: Outgoing[], isJudged: boolean): Promise<void> {
  const headless = await sendOnce(run, batch);
  if (isJudged) requireSense(run);

  // Their answer had no room for the server's copy. By itself each has
  for await (const again of sealAgain(run, headless)) {
    const [still] = await sendOnce(run, [again]);
    if (still) await giveUp(run, { kind: still.kind, id: still.id, reason: 'noHead' });
  }
}

/** @returns What was refused without saying for what */
async function sendOnce(run: SealedRun, batch: Outgoing[]): Promise<ItemName[]> {
  const sent = new Map(batch.map(outgoing => [nameOf(outgoing.item), outgoing]));
  const headless: ItemName[] = [];
  for await (const outcome of pushItems(run.server, run.vault, batch.map(({ item }) => item))) {
    headless.push(...await settle(run, sent, outcome));
  }
  return headless;
}

/** @returns What was refused without saying for what */
async function settle(run: SealedRun, sent: Map<string, Outgoing>, outcome: PushOutcome): Promise<ItemName[]> {
  const outgoingOf = (item: SealedItem) => sent.get(nameOf(item))!;
  await gotThrough(run);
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
      run.askAgain.push(itemOf(outgoingOf(item)));
    } else {
      await accepted(run, outgoingOf(item), rev !== item.rev);
    }
  }

  for (const item of outcome.skipped) {
    const outgoing = outgoingOf(item);
    if (outgoing.type === 'version') await noteSkipped(run, outgoing.version);
  }

  const headless: ItemName[] = [];
  // What was typed since the push has to count before the server's side is stored
  if (outcome.rejected.some(({ head }) => head)) await flushBeforeSync();
  for (const rejected of outcome.rejected) {
    if (!rejected.head && !rejected.isUnreadable) headless.push(itemOf(outgoingOf(rejected.item)));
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
    const names = run.askAgain;
    run.askAgain = [];
    if (names.length === 0) return;
    // At first in any case, as files that went up before the push may have been among them
    if (sent > 0 || isFirst) {
      await send(run, sealAgain(run, names));
      continue;
    }
    const tokens = new Map(names.map(name => [nameOf(name), name.token]));
    for await (const outgoing of sealAgain(run, names)) {
      // One that was changed since goes up as such
      if (tokens.get(nameOf(outgoing.item)) === outgoing.token) await accepted(run, outgoing);
    }
  }
}

// ---------------------------------------------------------------- Taken by the server

async function accepted(run: SealedRun, outgoing: Outgoing, isAnother = false): Promise<void> {
  const { token, chain, item: { id } } = outgoing;
  run.outcome.pushed++;
  switch (outgoing.type) {
    case 'note':
      return noteAccepted(run, id, outgoing.note, token, chain);
    case 'version':
      await versionAccepted(run, outgoing.version, isAnother);
      return storeIn(run, tx => clearRecordsIn(tx, 'version', id));
    case 'search':
      return searchAccepted(run, id, token, chain);
    case 'deletion':
      return deletionAccepted(run, outgoing.kind, id, token, chain);
  }
}

/** Whether an item is the state that was pushed */
const isStill = async (run: SealedRun, kind: 'note' | 'search', item: Note | SavedSearch, token: string) => await tokenOf(run.keys, kind, item) === token;

function searchAccepted(run: SealedRun, id: string, token: string, chain: string[]): Promise<void> {
  return change(run, searchIn(id), async ({ search, deletion }) => {
    const isSame = !!search && await isStill(run, 'search', search, token);
    return {
      write: async tx => {
        await clearRecordsIn(tx, 'search', id);
        if (search && isSame) await putSearch(tx, { ...search, ...asServers(token, chain) });
        else if (search && needsPush(search)) await putSearch(tx, { ...search, serverHash: token, lackedToken: undefined, syncedAt: new Date().toISOString() });
        else if (!search && deletion && !deletion.synced) await tx.objectStore(STORES.DELETIONS).put({ ...deletion, acceptedToken: token });
      },
    };
  });
}

function noteAccepted(run: SealedRun, id: string, pushed: Note, token: string, chain: string[]): Promise<void> {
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
          await putNote(tx, { ...note, ...noteAsServers(token, chain) });
          await updateNoteStateIn(tx, id, { ...SETTLED, lastSyncStatus: 'synced', syncedAt: new Date().toISOString() });
          await putRecords(tx, { [lostStateKey(id)]: undefined });
        } else if (needsPush(note)) {
          await putNote(tx, { ...note, serverHash: token, lackedToken: undefined, syncedAt: new Date().toISOString(), onlyBinned: isBinning });
        }
      },
    };
  });
}

async function deletionAccepted(run: SealedRun, kind: 'note' | 'search', id: string, token: string, chain: string[]): Promise<void> {
  const read = async (tx: ReadTransaction): Promise<{ item?: Note | SavedSearch; deletion?: DeletionRecord }> => {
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
          if (!needsPush(item) || !storedTokens(item.hashChain).includes(token)) return;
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
