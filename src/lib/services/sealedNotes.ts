/**
 * What a sync does with a note that a server has, whether it was pulled, came back with a
 * refused push, or was asked for. `decidePull` decides, and this carries it out: the note, its
 * history, its conflict and its deletion change in one transaction.
 */

import { MASS_DELETION_MINIMUM, MASS_DELETION_SHARE } from '../constants';
import type { ConflictData, LostState, Note, NoteSyncMetadata, NoteVersion } from '../types';
import { filesIn } from '../utils/storedAttachments';
import { asServerSide, conflictState, serverCopyForHistory } from './conflictService';
import { STORES, getDB } from './db';
import { MAX_HASH_CHAIN_LENGTH } from './crypto';
import { requireMasterKey } from './keyManager';
import { decidePull, isSameNote } from './pullRules';
import { changeAnyway, revise } from './recordChange';
import { asRead, RefusedBody, type DeletionBody, type NoteBody, type VersionBody } from './sealedBody';
import { newToken } from './sealedFormat';
import { bodyOfNote, bodyOfVersion, deletionFrom, noteFrom, UnwritableItem, versionFrom } from './sealedItems';
import { putRecords, readIn, type SealedRun } from './sealedRun';
import {
  asRemote, change, hasChainOf, lackedByServer, markVersionsUnsent, noteAsLocal, noteAsServers, noteIn, putNote, removeNote, SETTLED,
  type Change, type HeldNote,
} from './sealedState';
import { countLive, filesOf } from './sealedWork';
import { acceptedTokenOf, isInConflict, lostStateKey, needsPush, sentKey, updateNoteStateIn } from './syncRepository';
import { storageToSync } from './tagConversionService';
import { deleteVersionsIn, keepReplacedIn } from './versionRepository';

export interface NoteArrival {
  /** A deletion puts the note in the bin instead, as too many go at once */
  isHeld?: boolean;
  /** The version that both sides were built on, as the server has it */
  ancestor?: VersionBody;
  /** It came as the answer to a push, so what is to go up again goes in another round */
  isAnswer?: boolean;
}

const synced = (): Partial<NoteSyncMetadata> => ({ ...SETTLED, lastSyncStatus: 'synced', syncedAt: new Date().toISOString() });

/** The conflict that a note waits in, if it has the other side's data */
const conflictOf = ({ state }: HeldNote): ConflictData | undefined => isInConflict(state) ? state?.conflictData : undefined;

/**
 * The other side of a conflict that is about to be replaced, or to end without anybody being
 * asked, for the note's history. Nothing if the server's copy was built on it: another device
 * then knew it. But its token can have stood for something else there, and proves nothing then:
 * - It once stood for this side too, and another device may have gone on from that.
 * - In an account that was emptied and filled again, another device had something else under it.
 * Such a side is kept unless its contents are somewhere already, and under a token of its own.
 * @param theirs - The server's copy, if it is a note
 */
export async function lostSide(run: SealedRun, { note, state }: HeldNote, remoteChain: string[], theirs?: NoteBody): Promise<Note[]> {
  const conflict = conflictOf({ state });
  if (!note || !conflict) return [];
  // One from before this device joined has a text whatever became of the note
  const isWhole = conflict.serverCreatedAt !== undefined;
  const sides = () => serverCopyForHistory(note, conflict, requireMasterKey(), isWhole);
  const token = conflict.serverContentHash;
  if (!token || !remoteChain.includes(token)) return sides();
  if (state?.tokenOfTwo !== token && theirs?.contentHash !== token) return [];

  const [side] = await sides();
  const body = side && await ownBody(run, side);
  if (!body) return side ? [{ ...side, contentHash: newToken() }] : [];
  // Version 1's says nothing of a colour, nor of fields that this client doesn't know
  const compared = (one: NoteBody | VersionBody) => contentsOf(isWhole ? one : { ...one, color: undefined, extra: {} });
  const mine = await ownBody(run, note);
  const isElsewhere = [mine, theirs].some(other => other && compared(other) === compared(body)) || await isInHistory(run, note.id, body, compared);
  return isElsewhere ? [] : [{ ...side, contentHash: newToken() }];
}

/** What a note's history keeps of a state, and so what would be lost with it */
const contentsOf = ({ content, tags, attachments, wordWrap, syntaxLanguage, color, extra }: NoteBody | VersionBody) =>
  JSON.stringify([content, tags, attachments.map(({ id }) => id), wordWrap, syntaxLanguage, color, extra]);

const flagsOf = ({ pinned, archived, locked, deleted }: NoteBody) => JSON.stringify([pinned, archived, locked, deleted]);
const datesOf = ({ createdAt, modifiedAt, archivedAt, lockedAt, deletedAt }: NoteBody) => JSON.stringify([createdAt, modifiedAt, archivedAt, lockedAt, deletedAt]);

/**
 * A note as it would come back from a server, without what every client drops in reading.
 * Nothing for one that is stored in a way no body can have, which is then like no other.
 */
const ownBody = (run: SealedRun, note: Note) => readBack(() => bodyOfNote(note, run.keys));

async function readBack<Own extends NoteBody | VersionBody>(make: () => Promise<Own>): Promise<Own | undefined> {
  try {
    return asRead(await make());
  } catch (error) {
    if (error instanceof UnwritableItem || error instanceof RefusedBody) return undefined;
    throw error;
  }
}

/** Whether a note's history holds the same as a body, however it is encrypted there */
async function isInHistory(run: SealedRun, id: string, body: NoteBody, compared: (body: NoteBody | VersionBody) => string = contentsOf): Promise<boolean> {
  const wanted = compared(body);
  for (const version of await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', id)) {
    const held = await readBack(() => bodyOfVersion(version, run.keys));
    if (held && compared(held) === wanted) return true;
  }
  return false;
}

/**
 * Whether the server may have had a state of which nothing is left in a chain: only so many are
 * kept, and every save makes one, so a device that was away can find none of its own. The last
 * place says nothing: a device that changed or settled the note keeps there what it had from the
 * server, however old that is and whatever was cut before it (`cut` and `placeOn` in chain.ts).
 */
const isCut = (chain: string[], ours: string[]): boolean =>
  chain.length >= MAX_HASH_CHAIN_LENGTH && !chain.slice(0, MAX_HASH_CHAIN_LENGTH - 1).some(token => ours.includes(token));

/** Whether both have the other side's data of the very same state, a deletion or not */
const isSameSide = (conflict: ConflictData | undefined, { state, token }: { state: 'live' | 'gone'; token: string }): boolean =>
  // A mark says that it is no copy of this account's server
  conflict?.serverContentHash === token && conflict.serverCreatedAt !== undefined && conflict.serverAcceptedHash === undefined
  && (conflict.serverDeletedAt !== undefined) === (state === 'gone');

/** What the server had taken of a note and lost since, if it did */
const lostStateOf = async (id: string) => (await getDB().get(STORES.SEALED_SYNC, lostStateKey(id)) as LostState | undefined)?.token;

export async function applyNote(run: SealedRun, id: string, body: NoteBody | DeletionBody, arrival: NoteArrival = {}): Promise<void> {
  const remote = asRemote(body);
  const { changedNoteIds, conflictNoteIds, lostByServer } = run.outcome;
  let dropped: string[] = [];

  await change(run, noteIn(id), async (held): Promise<Change | undefined> => {
    const local = await noteAsLocal(run.keys, held);
    const { note, state, deletion } = held;
    const decided = decidePull(local, remote, run);
    // Two devices can have made the same of a note, as with the copies of a move. There is nothing to choose between then
    const mine = decided === 'conflict' && note && body.type === 'note' ? await ownBody(run, note) : undefined;
    const isSettled = !!mine && body.type === 'note' && isSameNote(mine, body);
    const action = isSettled ? 'take' : decided;
    const conflict = conflictOf(held);
    const isWaiting = isInConflict(state);
    const shown = () => { changedNoteIds.push(id); };

    /** Store the note, with what it replaces in its history, some of it on this device only, and its sync state */
    const store = async (updated: Note, replaced: Note[], syncState: Partial<NoteSyncMetadata>, tx: Parameters<Change['write']>[0], onlyHere: Note[] = []) => {
      const stored = { ...updated };
      const metadata = { syncedAt: new Date().toISOString(), reason: 'sync', joined: true } as const;
      await keepReplacedIn(tx, stored, replaced, metadata);
      await keepReplacedIn(tx, stored, onlyHere, { ...metadata, isOnlyHere: true });
      await putNote(tx, stored);
      await updateNoteStateIn(tx, id, syncState);
      await putRecords(tx, { [lostStateKey(id)]: undefined });
      const kept = new Set(filesOf(await noteIn(id)(tx)).map(file => file.id));
      dropped = filesOf(held).map(file => file.id).filter(file => !kept.has(file));
    };
    const keeps = (replaced: Note[]) => { run.hasMoreToPush ||= replaced.length > 0; };

    if (local.state === 'live' && note && local.token === remote.token) {
      if (remote.state === 'gone') return undefined;
      if (isWaiting) {
        // The server took this side, so the other one is over.
        // Both have one token only while the editor holds text that it is about to save over this one
        const replaced = conflict?.serverContentHash === local.token
          ? await serverCopyForHistory(note, conflict, requireMasterKey(), true)
          : await lostSide(run, held, remote.chain, body.type === 'note' ? body : undefined);
        return {
          write: tx => store({ ...note, ...noteAsServers(remote.token, remote.chain) }, replaced, synced(), tx),
          after: () => { keeps(replaced); shown(); },
        };
      }
      // A flag from before there were tokens can differ under the same one, and so can its chain.
      // And one that was lacked there has arrived since, with the answer lost
      const own = action === 'take' ? await ownBody(run, note) : undefined;
      const isSame = own && !note.lackedToken && hasChainOf(note, local, remote) && body.type === 'note' && contentsOf(own) === contentsOf(body) && flagsOf(own) === flagsOf(body)
        && !(run.isJoining && datesOf(own) !== datesOf(body)); // Nor did it move with every date
      if (action !== 'take' || body.type !== 'note' || isSame) {
        // Restored from a backup, it has no sync state. From here on the server is known to have had it
        return state || local.unsent ? undefined : { write: tx => updateNoteStateIn(tx, id, synced()) };
      }
    }

    // What the server had taken last. If the other side doesn't know it though it should, the server lost it since: it lied, or was put back to a backup.
    // One that knows this very state is built on it. The server took that then, and its answer was lost
    const accepted = note && local.state === 'live' ? acceptedTokenOf({ ...note, contentHash: local.token ?? undefined }, state) : null;
    // The state that nobody here has changed but by putting it in the bin. The server may lack that, and have an older one
    const unchanged = local.state === 'live' && local.unsent ? note?.lackedToken ?? accepted : null;
    const isUnknown = local.state === 'live' && (!local.unsent || local.onlyBinned)
      && ![unchanged, local.token].some(token => token && remote.chain.includes(token));
    const isLost = isUnknown && !isCut(remote.chain, local.chain);
    // A note from a backup counts as clean, but comes without a sync state: this account may never have had it.
    // Nor need it have had what another server took, before this device joined
    // One that the server lacks is only its loss if it was known to have it
    const isToTell = isLost && !!state && !run.isJoining && (!note?.lackedToken || note.lackedToken === await lostStateOf(id));

    switch (action) {
      case 'report':
        return undefined; // Only for what didn't open

      case 'ignore': {
        // The server has a deletion already, and it does as well as this one
        if (local.state === 'deleted' && arrival.isAnswer && body.type === 'deletion') {
          return {
            write: async tx => {
              await tx.objectStore(STORES.DELETIONS).put(deletionFrom({ kind: 'note', id }, body));
              await deleteVersionsIn(tx, id);
            },
          };
        }
        // It is gone on both sides, so versions that came by themselves belong to nobody
        if (note || remote.state !== 'gone') return undefined;
        const hasHistory = await getDB().countFromIndex(STORES.NOTE_VERSIONS, 'noteId', id) > 0;
        return hasHistory ? { write: tx => deleteVersionsIn(tx, id) } : undefined;
      }

      case 'take': {
        if (body.type === 'deletion') return undefined;
        const taken = { ...await noteFrom(body, note), ...noteAsServers(remote.token, remote.chain) };
        const replaced = await lostSide(run, held, remote.chain, body.type === 'note' ? body : undefined);
        const onlyHere: Note[] = [];
        let isKept = false;
        // The person once chose this over what another device has under its token, and that may have gone on from there
        const isOfTwo = local.state === 'live' && !!local.token && state?.tokenOfTwo === local.token;
        if (note && local.state === 'live' && (isUnknown || isOfTwo || note.deletionHeld || local.token === remote.token)) {
          const own = await ownBody(run, note);
          isKept = !own || contentsOf(own) !== contentsOf(body);
          if (isKept && !(own && await isInHistory(run, id, own))) {
            // Under the token of another state, a version that has it already would hide this one. A held note has the deletion's
            const isAnothers = isOfTwo || note.deletionHeld || local.token === remote.token;
            const kept = { ...note, contentHash: isAnothers ? newToken() : local.token ?? undefined };
            // If the chain was cut, the server most likely had it, so there is nothing to send
            (isUnknown && !isLost ? onlyHere : replaced).push(kept);
          }
        }
        // Whoever pushes a note is told which of its files the server lacks, and this one isn't pushed.
        // It can have removed one that this device sent, if nothing there named it while the note waited
        const files = isSettled ? filesIn(note?.attachments).map(({ id: file }) => file).filter(file => !run.sentFiles.has(file)) : [];
        return {
          write: async tx => {
            await store(taken, replaced, synced(), tx, onlyHere);
            await putRecords(tx, Object.fromEntries(files.map(file => [sentKey('file', file), undefined])));
            // It may have lost those too
            if (isLost) await markVersionsUnsent(tx, id);
            if (deletion) await tx.objectStore(STORES.DELETIONS).delete(id);
          },
          after: () => {
            keeps(replaced);
            run.hasMoreToPush ||= files.length > 0;
            shown();
            run.outcome.pulled++;
            if (isToTell && isKept) lostByServer.push(id);
          },
        };
      }

      case 'push': {
        // What is chosen in a conflict goes up on top of the side it was with
        if (!note || local.state !== 'live' || isWaiting) return undefined;
        if (needsPush(note) && accepted === remote.token) {
          if (arrival.isAnswer) run.hasMoreToPush = true;
          return undefined;
        }
        const updated: Note = { ...note, ...(local.token && lackedByServer(note, local.token, accepted, local)), serverHash: remote.token };
        // It had taken this, if the note was in step with it
        const lost = !note.lackedToken && !run.isJoining && state ? updated.lackedToken : undefined;
        return {
          write: async tx => {
            await putNote(tx, updated);
            if (lost) await putRecords(tx, { [lostStateKey(id)]: { token: lost } });
            await markVersionsUnsent(tx, id);
          },
          after: () => { run.hasMoreToPush = true; },
        };
      }

      case 'conflict': {
        if (!note || local.state !== 'live' || body.type === 'deletion') return undefined;
        if (isSameSide(conflict, remote)) return undefined;
        const key = requireMasterKey();
        const theirs = { ...await noteFrom(body, note), hashChain: remote.chain };
        const waiting = conflictState(id, {
          ...await asServerSide(theirs, key, true),
          ...await commonAncestor(id, local.chain, remote.chain, conflict, arrival.ancestor),
        });
        const replaced = await lostSide(run, held, remote.chain, body.type === 'note' ? body : undefined);
        return {
          write: tx => store({ ...note, contentHash: local.token ?? undefined, serverHash: accepted ?? undefined, needsSync: true }, replaced, waiting, tx),
          after: () => { keeps(replaced); shown(); conflictNoteIds.push(id); },
        };
      }

      case 'rebase': {
        if (!note || local.state !== 'live' || body.type !== 'deletion') return undefined;
        const theirs = {
          serverContentHash: remote.token, serverParentHash: remote.chain[1] ?? null, serverHashChain: remote.chain, serverDeletedAt: body.deletedAt,
        };
        if (isWaiting) {
          // The person is still to choose, now between this side and the deletion
          if (isSameSide(conflict, remote)) return undefined;
          const { serverAcceptedHash: _mark, ...last } = conflict ?? await asServerSide(note, requireMasterKey(), true);
          const waiting = conflictState(id, { ...last, serverCreatedAt: last.serverCreatedAt ?? note.createdAt, ...theirs });
          const replaced = await lostSide(run, held, remote.chain);
          return {
            write: async tx => {
              await store({ ...note, contentHash: local.token ?? undefined, needsSync: true }, replaced, waiting, tx);
              await markVersionsUnsent(tx, id);
            },
            after: () => { shown(); conflictNoteIds.push(id); },
          };
        }
        const rebased: Note = { ...note, ...revise(note, changeAnyway(local.token), state, theirs as ConflictData), onlyBinned: false, deletionHeld: undefined };
        return {
          write: async tx => {
            await putNote(tx, rebased);
            await markVersionsUnsent(tx, id);
          },
          after: () => { run.hasMoreToPush = true; shown(); },
        };
      }

      case 'delete': {
        if (!note || body.type !== 'deletion') return undefined;
        const wasHeld = !!note.deletionHeld && note.deleted;
        // One that knows no state of the note's is from before 50 changes, or an old one that is sent again
        if (arrival.isHeld || wasHeld || isUnknown) {
          // The person decides, for 30 days from when it came into the bin
          const now = new Date().toISOString();
          const since = wasHeld ? { deletedAt: note.deletedAt } : { deletedAt: now, binnedAt: undefined };
          const kept: Note = {
            ...note, ...noteAsServers(remote.token, remote.chain), parentHash: remote.chain[1] ?? null, ...since, deleted: true, deletionHeld: true,
          };
          return {
            write: async tx => {
              await putNote(tx, kept);
              await updateNoteStateIn(tx, id, synced());
              await putRecords(tx, { [lostStateKey(id)]: undefined });
              await markVersionsUnsent(tx, id);
            },
            after: () => {
              shown();
              if (wasHeld) return;
              if (isToTell) lostByServer.push(id);
              else if (arrival.isHeld) run.outcome.heldDeletions++;
            },
          };
        }
        let files: string[] = [];
        return {
          write: async tx => {
            const versions = await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAll(id);
            files = [note, ...versions].flatMap(({ attachments }) => filesIn(attachments).map(({ id: fileId }) => fileId));
            await deleteVersionsIn(tx, id);
            await removeNote(tx, id);
            await tx.objectStore(STORES.DELETIONS).put(deletionFrom({ kind: 'note', id }, body));
          },
          // If the app closes before they are removed, nothing names them, as after an interrupted save
          after: () => { shown(); run.outcome.pulled++; files.forEach(file => run.freed.add(file)); },
        };
      }

      case 'resendDeletion': {
        if (!deletion || local.state !== 'deleted') return undefined;
        const isKnown = !deletion.synced && deletion.acceptedToken === remote.token;
        if (isKnown && !arrival.isAnswer) return undefined;
        return {
          write: async tx => {
            await tx.objectStore(STORES.DELETIONS).put({
              ...deletion, kind: 'note', token: local.token, chain: local.chain, synced: false, acceptedToken: remote.token,
            });
          },
          after: () => { run.hasMoreToPush = true; },
        };
      }
    }
  });
  dropped.forEach(file => run.dropped.add(file));
}

/**
 * Which of these deletions put their note in the bin instead. Only a device of this account can
 * make one that opens, but it can be a lost device, or one with a fault. As in version 1's sync:
 * judged by the page, so that one which is suspicious as a whole is held as a whole, and counted
 * over the whole sync. What is in the bin here already doesn't count.
 */
export async function deletionsToHold(run: SealedRun, deletions: { id: string; body: DeletionBody }[]): Promise<Set<string>> {
  const live: string[] = [];
  for (const { id, body } of deletions) {
    const held = await readIn(run, noteIn(id));
    if (held.note && !held.note.deleted && decidePull(await noteAsLocal(run.keys, held), asRemote(body)) === 'delete') live.push(id);
  }
  const budget = run.deletions;
  if (budget.limit === null && live.length > 0) {
    budget.limit = Math.max(MASS_DELETION_MINIMUM, Math.floor(await countLive(run) * MASS_DELETION_SHARE));
  }
  budget.used += live.length;
  return new Set(budget.limit !== null && budget.used > budget.limit ? live : []);
}

/**
 * The newest state that both sides were built on, of those whose text is known: from the server,
 * from the history here, or from the conflict before this one. It only helps the person to
 * compare, so none is no fault.
 */
async function commonAncestor(
  noteId: string,
  localChain: string[],
  remoteChain: string[],
  conflict: ConflictData | undefined,
  given: VersionBody | undefined
): Promise<Pick<ConflictData, 'ancestorHash' | 'ancestorContent' | 'ancestorTags'>> {
  const key = requireMasterKey();
  const versions: Pick<NoteVersion, 'contentHash' | 'content' | 'tags'>[] = [
    ...(given && given.noteId === noteId ? [await versionFrom(given)] : []),
    ...await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId', noteId),
  ];
  const place = (hash: string | undefined) => hash && remoteChain.includes(hash) ? localChain.indexOf(hash) : -1;
  const [nearest] = versions.filter(({ contentHash }) => place(contentHash) !== -1)
    .sort((a, b) => place(a.contentHash) - place(b.contentHash));
  const before = place(conflict?.ancestorHash);
  if (conflict?.ancestorContent && before !== -1 && (!nearest || before <= place(nearest.contentHash))) {
    const { ancestorHash, ancestorContent, ancestorTags } = conflict;
    return { ancestorHash, ancestorContent, ancestorTags };
  }
  if (!nearest) return {};
  // An old version whose tags can't be read is still worth showing
  const ancestorTags = await storageToSync(nearest.tags, key).catch(() => undefined);
  return { ancestorHash: nearest.contentHash, ancestorContent: nearest.content, ancestorTags };
}
