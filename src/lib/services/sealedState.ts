/**
 * What is stored here of an item, as the shared rules look at it (pullRules.ts), and the way to
 * change it: read, decide, make ready, and store only if nothing has moved meanwhile.
 */

import type { DeletionRecord, Note, NoteSyncMetadata, SavedSearch } from '../types';
import { asTimestampString } from '../utils/timestamps';
import { repairChain } from './chain';
import { STORES } from './db';
import type { LocalItem, RemoteItem } from './pullRules';
import { legacyDate, type DeletionBody, type NoteBody, type SearchBody } from './sealedBody';
import { legacyToken, type SyncKeys } from './sealedFormat';
import { readIn, storeIn, type ReadTransaction, type RunTransaction, type SealedRun } from './sealedRun';
import { acceptedTokenOf, isChanged, isInConflict, sentKey } from './syncRepository';

/** What is known here under a note's id */
export interface HeldNote {
  note?: Note;
  state?: NoteSyncMetadata;
  deletion?: DeletionRecord;
}

export interface HeldSearch {
  search?: SavedSearch;
  deletion?: DeletionRecord;
}

/** Ids can be anything that a server or an old vault has, so the kind counts too */
async function deletionIn(tx: ReadTransaction, kind: 'note' | 'search', id: string): Promise<DeletionRecord | undefined> {
  const deletion = await tx.objectStore(STORES.DELETIONS).get(id);
  return deletion && (deletion.kind ?? 'note') === kind ? deletion : undefined;
}

export const noteIn = (id: string) => async (tx: ReadTransaction): Promise<HeldNote> => ({
  note: await tx.objectStore(STORES.NOTES).get(id),
  state: await tx.objectStore(STORES.SYNC_METADATA).get(`note:${id}`) as NoteSyncMetadata | undefined,
  deletion: await deletionIn(tx, 'note', id),
});

export const searchIn = (id: string) => async (tx: ReadTransaction): Promise<HeldSearch> => ({
  search: await tx.objectStore(STORES.SAVED_SEARCHES).get(id),
  deletion: await deletionIn(tx, 'search', id),
});

/** What to store, and what to remember once it is stored. Nothing at all if there is nothing to do */
export interface Change {
  write: (tx: RunTransaction) => Promise<void>;
  after?: () => void | Promise<void>;
}

/**
 * Read, decide, and store what was decided if the same is still there. If not, decide again:
 * the person may have typed, or another tab saved, while this made something ready.
 */
export async function change<Held>(
  run: SealedRun,
  read: (tx: ReadTransaction) => Promise<Held>,
  decide: (held: Held) => Promise<Change | undefined>
): Promise<void> {
  for (;;) {
    const held = await readIn(run, read);
    const before = JSON.stringify(held);
    const decided = await decide(held);
    if (!decided) return;
    const isStored = await storeIn(run, async tx => {
      if (JSON.stringify(await read(tx)) !== before) return false;
      await decided.write(tx);
      return true;
    });
    if (isStored) {
      await decided.after?.();
      return;
    }
  }
}

/** So many items at a time, as they come with their text */
const EACH_AT_ONCE = 100;

/** `change` for many items, a part of them in one transaction. Whatever has moved meanwhile is decided again by itself */
export async function changeEach<Held>(
  run: SealedRun,
  ids: string[],
  readOne: (id: string) => (tx: ReadTransaction) => Promise<Held>,
  decide: (held: Held) => Promise<Change | undefined>
): Promise<void> {
  for (let from = 0; from < ids.length; from += EACH_AT_ONCE) {
    const part = ids.slice(from, from + EACH_AT_ONCE);
    const held = await readIn(run, tx => Promise.all(part.map(id => readOne(id)(tx))));
    const decided: { id: string; before: string; change: Change }[] = [];
    for (const [index, id] of part.entries()) {
      const before = JSON.stringify(held[index]);
      const change = await decide(held[index]);
      if (change) decided.push({ id, before, change });
    }
    if (decided.length === 0) continue;
    const moved = await storeIn(run, async tx => {
      const left: string[] = [];
      for (const { id, before, change } of decided) {
        if (JSON.stringify(await readOne(id)(tx)) === before) await change.write(tx);
        else left.push(id);
      }
      return left;
    });
    for (const { id, change } of decided) if (!moved.includes(id)) await change.after?.();
    for (const id of moved) await change(run, readOne(id), decide);
  }
}

// ---------------------------------------------------------------- As the rules look at it

/** An item's token. One from before there were hashes has the one that every device makes for it */
export async function tokenOf(keys: SyncKeys, kind: 'note' | 'search', { id, contentHash, modifiedAt }: Pick<Note, 'id' | 'contentHash' | 'modifiedAt'>): Promise<string> {
  return contentHash || legacyToken(keys, kind, id, legacyDate(asTimestampString(modifiedAt)));
}

async function deletedItem(keys: SyncKeys, kind: 'note' | 'search', deletion: DeletionRecord): Promise<LocalItem & { state: 'deleted' }> {
  const token = await tokenOf(keys, kind, { id: deletion.id, contentHash: deletion.token, modifiedAt: deletion.deletedAt });
  return { state: 'deleted', token, chain: repairChain({ contentHash: token, hashChain: deletion.chain, acceptedToken: deletion.acceptedToken }) };
}

/** A note that is here counts, whatever deletion was recorded of an earlier one */
export async function noteAsLocal(keys: SyncKeys, { note, state, deletion }: HeldNote): Promise<LocalItem> {
  if (!note) return deletion ? deletedItem(keys, 'note', deletion) : { state: 'none' };
  const token = await tokenOf(keys, 'note', note);
  return {
    state: 'live',
    token,
    chain: repairChain({ ...note, contentHash: token, acceptedToken: acceptedTokenOf({ ...note, contentHash: token }, state) }),
    unsent: isChanged(note, state),
    onlyBinned: !!note.onlyBinned && !isInConflict(state),
    deletedElsewhere: !!note.deletionHeld,
  };
}

export async function searchAsLocal(keys: SyncKeys, { search, deletion }: HeldSearch): Promise<LocalItem> {
  if (!search) return deletion ? deletedItem(keys, 'search', deletion) : { state: 'none' };
  const token = await tokenOf(keys, 'search', search);
  return {
    state: 'live',
    token,
    chain: repairChain({ ...search, contentHash: token, acceptedToken: acceptedTokenOf({ ...search, contentHash: token }) }),
    unsent: isChanged(search),
    onlyBinned: false,
    deletedElsewhere: false,
  };
}

/**
 * Whether an item under the server's own token was also built on the same as there. Version 1 left
 * devices with one hash and different chains, and the next change on each would carry that on.
 */
export const hasChainOf = ({ hashChain }: Pick<Note, 'hashChain'>, local: { chain: string[] }, { chain }: { chain: string[] }): boolean =>
  [hashChain, local.chain].some(own => own?.join() === chain.join());

/** What the server has, by the opened body alone */
export function asRemote(body: NoteBody | SearchBody | DeletionBody): RemoteItem & { state: 'live' | 'gone' } {
  return {
    state: body.type === 'deletion' ? 'gone' : 'live',
    token: body.contentHash,
    chain: repairChain({ contentHash: body.contentHash, hashChain: body.hashChain }),
  };
}

// ---------------------------------------------------------------- Storing it

/** The marks of an item that is as a server has it */
export const asServers = (token: string, chain: string[]) => ({
  contentHash: token,
  hashChain: chain,
  serverHash: token,
  needsSync: false,
  lackedToken: undefined,
  syncedAt: new Date().toISOString(),
}) satisfies Partial<Note & SavedSearch>;

/** And of a note, which can be held or only binned */
export const noteAsServers = (token: string, chain: string[]) => ({
  ...asServers(token, chain), onlyBinned: false, deletionHeld: undefined,
}) satisfies Partial<Note>;

/**
 * The marks of a note that the server lacks as it is here, so that it goes up. That alone is no change
 * of it: what was unchanged, or only put in the bin, still gives way to a deletion that comes first.
 * @param accepted - What a server had of it last
 */
export function lackedByServer(
  note: Pick<Note, 'lackedToken'>, token: string, accepted: string | null, { unsent, onlyBinned }: { unsent: boolean; onlyBinned: boolean }
): Partial<Note> {
  const isBinned = unsent && onlyBinned;
  const before = isBinned ? note.lackedToken ?? accepted ?? undefined : undefined;
  return { contentHash: token, needsSync: true, onlyBinned: isBinned, lackedToken: unsent ? before : token };
}

/** The sync state of a note that has no conflict */
export const SETTLED = { errorMessage: undefined, conflictData: undefined } satisfies Partial<NoteSyncMetadata>;

/** Every note that a sync stores goes through here, and every search through `putSearch`: they are no changes of the person's */
export async function putNote(tx: RunTransaction, note: Note): Promise<void> {
  await tx.objectStore(STORES.NOTES).put(note);
}

export async function putSearch(tx: RunTransaction, search: SavedSearch): Promise<void> {
  await tx.objectStore(STORES.SAVED_SEARCHES).put(search);
}

export async function removeNote(tx: RunTransaction, id: string): Promise<void> {
  await tx.objectStore(STORES.NOTES).delete(id);
  await tx.objectStore(STORES.SYNC_METADATA).delete(`note:${id}`);
}

export async function removeSearch(tx: RunTransaction, id: string): Promise<void> {
  await tx.objectStore(STORES.SAVED_SEARCHES).delete(id);
}

/** The server dropped a note's versions with the note, or is from before it had them. They go up again with it */
export async function markVersionsUnsent(tx: RunTransaction, noteId: string): Promise<void> {
  for (const key of await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAllKeys(noteId)) {
    await tx.objectStore(STORES.SEALED_SYNC).delete(sentKey('version', String(key)));
  }
}
