/**
 * What becomes of the items that this vault holds from before, as it joins a sealed account.
 * sealedJoinRules.ts decides, and this stores it. Three steps, each of which can be stopped
 * anywhere and done again:
 *
 * 1. `prepare`, before anything is sent or pulled: every unsent item gets a token of its own.
 * 2. The pull from the beginning (sealedPull.ts), by the rules of any pull. It writes down what it
 *    brought, and calls `settleFirst` before each item.
 * 3. `compare`, once that got to its end: what the account lacks is marked to go up.
 *
 * The person may go on writing all the while. That is an unsent edit as any other: each item is
 * stored only if it is still as it was read, and otherwise looked at again.
 */

import type { ConflictData, DeletionRecord, Note, SavedSearch } from '../types';
import { asTimestampString } from '../utils/timestamps';
import { apartFrom, storedTokens } from './chain';
import { conflictState, isServersWhole } from './conflictService';
import { STORES } from './db';
import { isOnlyBinned } from './noteRepository';
import { isToken, type DeletionBody, type NoteBody, type SearchBody } from './sealedBody';
import { newToken } from './sealedFormat';
import { afterFullPull, prepareToJoin, readOldDate, settleOldDeletion, tokenBeforeJoining, type ServerItem } from './sealedJoinRules';
import { lostSide } from './sealedNotes';
import { storeIn, type SealedRun } from './sealedRun';
import { change, changeEach, lackedByServer, noteIn, putNote, putSearch, searchIn, SETTLED, type Change, type HeldNote } from './sealedState';
import { namesUnder, noteIdsOf, searchIdsOf, waitingDeletionsOf } from './sealedWork';
import { acceptedTokenOf, broughtKey, isChanged, isInConflict, keysUnder, needsPush, saveProgressIn, standingAlone, updateNoteStateIn } from './syncRepository';
import { keepReplacedIn } from './versionRepository';

const MS_PER_DAY = 24 * 60 * 60 * 1000;

const isRealToken = (value: string | null | undefined): value is string => !!value && isToken(value);

/** As the shared rules want an item from before */
const asOld = <Kind extends 'note' | 'search'>(kind: Kind, { id, modifiedAt, contentHash, parentHash, hashChain }: Note | SavedSearch) =>
  ({ kind, id, date: asTimestampString(modifiedAt), contentHash, parentHash, hashChain });

// ---------------------------------------------------------------- Before the pull

type Marks = Partial<Pick<Note, 'contentHash' | 'parentHash' | 'hashChain' | 'needsSync' | 'serverHash' | 'syncedAt' | 'lackedToken'>>;

/**
 * What changes of an item before the pull, or undefined: nothing
 * @param conflict - That it waits in. Its other side's token stays out of this side's chain
 */
async function preparedMarks(run: SealedRun, kind: 'note' | 'search', item: Note | SavedSearch, unsent: boolean, accepted: string | null, conflict?: ConflictData): Promise<Marks | undefined> {
  const old = asOld(kind, item);
  if (!unsent) {
    if (isRealToken(item.contentHash)) return undefined;
    const contentHash = await tokenBeforeJoining(old, run.keys);
    if (contentHash) return { contentHash };
    // No device could make a token for it, so nobody has it under one. It goes on as a new item
  }
  const other = { contentHash: conflict?.serverContentHash, hashChain: storedTokens(conflict?.serverHashChain).filter(isToken) };
  const acceptedToken = isRealToken(accepted) && accepted !== other.contentHash ? accepted : undefined;
  const revision = (isRealToken(other.contentHash) && apartFrom({ ...old, hashChain: storedTokens(old.hashChain).filter(isToken) }, other, newToken()))
    || await prepareToJoin({ ...old, acceptedToken, unsent: true }, newToken(), run.keys);
  return { ...revision, needsSync: true, serverHash: acceptedToken, ...(!unsent && { lackedToken: revision?.contentHash }) };
}

/** Give every unsent note and search a token that nothing else has: its hash may not have moved with the change */
export async function prepare(run: SealedRun): Promise<void> {
  await changeEach(run, await noteIdsOf(run), noteIn, async ({ note, state: stored }) => {
    if (!note) return undefined;
    // One that was open as this device was disconnected is open again, and goes the way of any from before
    const left = isInConflict(stored) || !isChanged(note) ? undefined : stored?.leftConflict;
    const state = stored && left ? { ...stored, ...conflictState(note.id, left) } : stored;
    const conflict = isInConflict(state) ? state?.conflictData : undefined;
    const marks = await preparedMarks(run, 'note', note, isChanged(note, state), acceptedTokenOf(note, state), conflict);
    const theirs = conflict?.serverContentHash;
    const tokenOfTwo = isRealToken(theirs) && [note.contentHash, ...storedTokens(note.hashChain)].includes(theirs) ? theirs : undefined;
    // Some releases left that on a note that was taken out of the bin again
    const isHeld = !!note.deletionHeld && note.deleted;
    if (!marks && isHeld === !!note.deletionHeld) return undefined;
    // That was told by the hashes, of which one is another now
    const onlyBinned = !isInConflict(state) && isChanged(note) && (note.onlyBinned || isOnlyBinned(note));
    return {
      write: async tx => {
        await putNote(tx, { ...note, ...marks, onlyBinned, deletionHeld: isHeld || undefined });
        if (left) await updateNoteStateIn(tx, note.id, conflictState(note.id, left));
        if (tokenOfTwo) await updateNoteStateIn(tx, note.id, { tokenOfTwo });
      },
    };
  });
  await changeEach(run, await searchIdsOf(run), searchIn, async ({ search }) => {
    const marks = search && await preparedMarks(run, 'search', search, isChanged(search), acceptedTokenOf(search));
    return marks && { write: tx => putSearch(tx, { ...search, ...marks }) };
  });
  await storeIn(run, tx => saveProgressIn(tx, { joinStage: 'pull' }));
}

// ---------------------------------------------------------------- As the pull brings an item

/**
 * Settle what waited here from before for an item that the pull brought, so that the rules of
 * any pull can go on with it. A deletion that goes up is then built on the item, which those pass over.
 */
export async function settleFirst(run: SealedRun, kind: 'note' | 'search', id: string, server: Exclude<ServerItem, { state: 'absent' }>, body?: NoteBody | SearchBody | DeletionBody): Promise<void> {
  if (kind === 'note') await change(run, noteIn(id), held => endingOldConflict(run, held, body));
  await settleDeletion(run, kind, id, server);
}

/**
 * End a conflict with a copy that isn't this account's. The note counts as unsent, and whether it
 * is in a conflict with what the account has is for the pull to say. The other side stays in the
 * note's history, unless the account's copy was built on it.
 * @param theirs - That copy, if there is one
 */
async function endingOldConflict(run: SealedRun, held: HeldNote, theirs?: NoteBody | SearchBody | DeletionBody): Promise<Change | undefined> {
  const { note, state } = held;
  if (!note || !isInConflict(state) || (state?.conflictData && isServersWhole(state.conflictData))) return undefined;
  const replaced = await lostSide(run, held, theirs?.hashChain ?? [], theirs?.type === 'note' ? theirs : undefined);
  return {
    write: async tx => {
      const alone = standingAlone(note, state);
      await keepReplacedIn(tx, alone, replaced, { syncedAt: new Date().toISOString(), reason: 'sync', joined: true });
      await putNote(tx, alone);
      await updateNoteStateIn(tx, note.id, { ...SETTLED, lastSyncStatus: 'pending' });
    },
    after: () => { run.outcome.changedNoteIds.push(note.id); },
  };
}

/** One with a token was made since this device joined, and goes by the rules of any sync */
const isOld = (deletion: DeletionRecord | undefined): deletion is DeletionRecord => !!deletion && !deletion.synced && !isRealToken(deletion.token);

/** By a clock that was wrong, as nothing else says when. It would win over every change that is made for as long */
function isOfTheFuture({ deletedAt }: DeletionRecord): boolean {
  const deleted = readOldDate(asTimestampString(deletedAt));
  return !!deleted && Date.parse(deleted) > Date.now() + MS_PER_DAY;
}

async function settleDeletion(run: SealedRun, kind: 'note' | 'search', id: string, server: ServerItem): Promise<void> {
  await change(run, async tx => {
    const held: { note?: Note; search?: SavedSearch; deletion?: DeletionRecord } = await (kind === 'note' ? noteIn(id) : searchIn(id))(tx);
    return { isHere: !!(held.note ?? held.search), deletion: held.deletion };
  }, async ({ isHere, deletion }) => {
    if (!isOld(deletion)) return undefined;
    const settled = isHere || isOfTheFuture(deletion)
      ? { outcome: 'drop' } as const
      : await settleOldDeletion({ kind, id, deletedAt: asTimestampString(deletion.deletedAt) }, server, run.keys);
    if (settled.outcome === 'drop') return { write: async tx => { await tx.objectStore(STORES.DELETIONS).delete(id); } };
    const [token] = settled.chain;
    const acceptedToken = server.state === 'live' ? server.chain[0] : undefined;
    return { write: async tx => { await tx.objectStore(STORES.DELETIONS).put({ ...deletion, kind, token, chain: settled.chain, acceptedToken }); } };
  });
}

// ---------------------------------------------------------------- After the pull

/** Mark what the account lacks to go up, and with that this device has joined */
export async function compare(run: SealedRun): Promise<void> {
  const brought = { note: new Set(await namesUnder(run, broughtKey('note', ''))), search: new Set(await namesUnder(run, broughtKey('search', ''))) };

  const notes = (await noteIdsOf(run)).filter(id => !brought.note.has(id));
  await changeEach(run, notes, noteIn, held => endingOldConflict(run, held));
  await changeEach(run, notes, noteIn, async ({ note, state }) => {
    if (!note || isInConflict(state)) return undefined;
    const changed = { unsent: isChanged(note), onlyBinned: !!note.onlyBinned };
    if (afterFullPull({ ...changed, brought: false, deletedElsewhere: !!note.deletionHeld }) === 'leave') {
      // It was put into the bin here too, which is all that the other device's deletion asks for
      const settled = { needsSync: false, syncedAt: new Date().toISOString(), onlyBinned: false, lackedToken: undefined };
      return needsPush(note) ? { write: tx => putNote(tx, { ...note, ...settled }) } : undefined;
    }
    if (isMarked(note)) return undefined;
    const marks = lackedByServer(note, await tokenToSend(run, 'note', note), acceptedTokenOf(note), changed);
    return { write: tx => putNote(tx, { ...note, ...marks, serverHash: undefined }) };
  });
  await changeEach(run, (await searchIdsOf(run)).filter(id => !brought.search.has(id)), searchIn, async ({ search }) => {
    if (!search || isMarked(search)) return undefined;
    const contentHash = await tokenToSend(run, 'search', search);
    const lackedToken = isChanged(search) ? undefined : contentHash;
    return { write: tx => putSearch(tx, { ...search, contentHash, lackedToken, needsSync: true, serverHash: undefined }) };
  });

  for (const deletion of await waitingDeletionsOf(run)) {
    // What the pull brought has settled the others, unless that couldn't be verified
    const { id, kind = 'note' } = deletion;
    if (isOld(deletion)) await settleDeletion(run, kind, id, { state: brought[kind].has(id) ? 'unverified' : 'absent' });
  }

  await storeIn(run, async tx => {
    await tx.objectStore(STORES.SEALED_SYNC).delete(keysUnder('brought:'));
    await saveProgressIn(tx, { joinStage: undefined, lastFullPull: new Date().toISOString() });
  });
  run.isJoining = false;
}

/** Whether an item goes up already as one that no server has */
const isMarked = ({ needsSync, serverHash, contentHash }: Note | SavedSearch) => !!needsSync && !serverHash && isRealToken(contentHash);

/** The token under which an item goes up that no server has */
const tokenToSend = async (run: SealedRun, kind: 'note' | 'search', item: Note | SavedSearch): Promise<string> =>
  isRealToken(item.contentHash) ? item.contentHash : await tokenBeforeJoining(asOld(kind, item), run.keys) ?? newToken();
