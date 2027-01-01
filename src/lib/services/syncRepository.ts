/**
 * Sync metadata repository for IndexedDB
 */

import type { IDBPObjectStore, IDBPTransaction, StoreNames } from 'idb';
import type {
  AccountNotes, Note, SyncMetadata, NoteSyncMetadata, SealedDevice, SealedKind, SeenAccount, SentKind, MoveRecord, UnverifiedItem, HeldBackItem,
} from '../types';
import { storedTokens } from './chain';
import { getDB, readTogether, STORES, writeTogether, type JotteryDB } from './db';
import { cryptoService } from './crypto';
import { requireMasterKey } from './keyManager';
import { CryptoError } from '../errors';

const METADATA_KEY = 'metadata';

/**
 * Whether a note waits for the person to choose between its two sides. The one here is then
 * the only copy of its text, though `needsSync` is off: the push that was refused cleared it.
 *
 * Go by this and not by the status alone. Versions up to 1.6.2 put `error` over `conflict`
 * when a later push of the note failed, and some vaults still hold that. They also left the
 * data of a settled conflict behind, but then the status is `synced`.
 */
export function isInConflict(syncState: NoteSyncMetadata | null | undefined): boolean {
  return syncState?.lastSyncStatus === 'conflict'
    || (!!syncState?.conflictData && syncState.lastSyncStatus !== 'synced');
}

/** Whether the server may not have this item as it is here, so that it needs a push */
export function needsPush(item: Pick<Note, 'needsSync' | 'syncedAt'>): boolean {
  // syncedAt counts as well, so a note is never lost if needsSync was cleared without a push
  return item.needsSync === true || item.syncedAt == null;
}

/**
 * Whether a note or a search holds something no server has accepted: it is marked as
 * changed, or in an unsettled conflict, or was never accepted at all.
 * @param syncState - The note's, without which a conflict can't be seen. A search has none
 */
export function isUnsent(item: Pick<Note, 'needsSync' | 'syncedAt'>, syncState?: NoteSyncMetadata): boolean {
  return isInConflict(syncState) || needsPush(item);
}

/**
 * Whether what is unsent of an item is a change that was made here, if only that the note was put in
 * the bin. One that goes up because the server lacks it is unsent without that: a deletion made
 * elsewhere, or another device's change, wins over it as over an item that the server has.
 */
export function isChanged(item: Pick<Note, 'needsSync' | 'syncedAt' | 'contentHash' | 'lackedToken'>, syncState?: NoteSyncMetadata): boolean {
  if (isInConflict(syncState)) return true;
  return needsPush(item) && !(item.lackedToken && item.lackedToken === item.contentHash);
}

/**
 * The last hash or token of a note or a search that a server accepted, or that was taken
 * from one. `serverHash` is kept only while something is unsent, and is out of date once
 * nothing is: the item's own hash is then the accepted one.
 *
 * In a conflict it can be wrong. A refused push clears `needsSync`, so the next edit takes
 * the refused hash for the server's, and binning the note takes its own. It counts only if
 * the server's side knows it, and isn't that side: what an editor saves over a pulled copy
 * isn't built on it, as the person is still to choose.
 */
export function acceptedTokenOf(
  item: Pick<Note, 'needsSync' | 'syncedAt' | 'contentHash' | 'serverHash'>,
  syncState?: NoteSyncMetadata
): string | null {
  if (!isInConflict(syncState)) {
    return (needsPush(item) ? item.serverHash : item.contentHash) ?? null;
  }

  const { serverContentHash, serverHashChain, ancestorHash, serverAcceptedHash } = syncState?.conflictData ?? {};
  // The other side isn't a server's, so what it knows proves nothing
  if (serverAcceptedHash !== undefined) return serverAcceptedHash;
  if (item.serverHash && item.serverHash !== serverContentHash && storedTokens(serverHashChain).includes(item.serverHash)) {
    return item.serverHash;
  }
  // The server's present hash would say that the note was built on it, and so that the
  // conflict is settled
  return ancestorHash && ancestorHash !== serverContentHash ? ancestorHash : null;
}

/**
 * A note as it has to be where its sync state doesn't go with it: one in a conflict is
 * marked unsent, because nothing else would say so. Any other is returned as it is.
 */
export function standingAlone(note: Note, syncState: NoteSyncMetadata | undefined): Note {
  if (!isInConflict(syncState)) return note;
  // What is left to tell the accepted hash by, once the conflict is gone
  return { ...note, needsSync: true, serverHash: acceptedTokenOf(note, syncState) ?? undefined, lackedToken: undefined };
}

/** Where the state of a joined device is, in the store for sealed sync */
const DEVICE_KEY = 'device';

/**
 * Where that store says that the server has a version, by its key, or a file, by its id. It is
 * kept there and not with the item: a backup copies those whole, and the next account won't have them.
 */
export function sentKey(kind: SentKind, id: string): string {
  return `sent:${kind}:${id}`;
}

/** Every key that starts with a prefix ending in a colon */
export function keysUnder(prefix: string): IDBKeyRange {
  return IDBKeyRange.bound(prefix, `${prefix}\uffff`);
}

/** Where it says why an item isn't stored, or isn't sent, or how sending a file went */
export const unverifiedKey = (kind: UnverifiedItem['kind'], id: string) => `unverified:${kind}:${id}`;
export const heldKey = (kind: HeldBackItem['kind'], id: string) => `held:${kind}:${id}`;
export const lostUploadsKey = (fileId: string) => `lost:file:${fileId}`;
/** Where it says that the server had taken a note's state, and lost it */
export const lostStateKey = (noteId: string) => `lost:note:${noteId}`;
/** Where it says that the pull of this joining had a note or a search, or its deletion */
export const broughtKey = (kind: 'note' | 'search', id: string) => `brought:${kind}:${id}`;

/** Where the key that this device made for its account is, with what the move to it has got to, in the store for moves */
const MOVE_KEY = 'move';
/** Where that store says what became of an item, or of a file */
export const moveItemKey = (kind: SealedKind | 'file', id: string) => `item:${kind}:${id}`;

type SealedTransaction = Pick<IDBPTransaction<JotteryDB, ['sealed_sync'], 'readwrite'>, 'objectStore'>;
/** A transaction that can at least read these stores */
interface Reading<Store extends StoreNames<JotteryDB>> {
  objectStore<Name extends Store>(name: Name): Pick<IDBPObjectStore<JotteryDB, ArrayLike<StoreNames<JotteryDB>>, Name, 'readonly'>, 'get'>;
}

/** `isJoined`, within a transaction, so that what else it does can't come from before this device joined or left */
export async function isJoinedIn(tx: SealedTransaction): Promise<boolean> {
  return (await tx.objectStore(STORES.SEALED_SYNC).getKey(DEVICE_KEY)) !== undefined;
}

/** Whether a note with nothing unsent is what the sealed account has: it was pulled whole since this device joined */
export async function hasPulledAllIn(tx: SealedTransaction): Promise<boolean> {
  const device = await tx.objectStore(STORES.SEALED_SYNC).get(DEVICE_KEY) as SealedDevice | undefined;
  return !!device?.lastFullPull;
}

/**
 * What tells one joining from another, or undefined while this device hasn't joined. Every
 * joining encrypts the key afresh, so it differs even for the same account and generation.
 */
export async function joiningIn(tx: Reading<'sealed_sync'>): Promise<string | undefined> {
  return (await deviceIn(tx))?.wrappedSyncKey;
}

/** What is stored about a device that has joined, within a transaction */
export async function deviceIn(tx: Reading<'sealed_sync'>): Promise<SealedDevice | undefined> {
  return await tx.objectStore(STORES.SEALED_SYNC).get(DEVICE_KEY) as SealedDevice | undefined;
}

export async function putDeviceIn(tx: SealedTransaction, device: SealedDevice): Promise<void> {
  await tx.objectStore(STORES.SEALED_SYNC).put(device, DEVICE_KEY);
}

/**
 * What is stored about the account, if this is still the connection that something was started
 * with, or null. A joining is of one account, so for that the stored key of the server needn't be known.
 */
export async function connectedIn(tx: Reading<'sync_metadata' | 'sealed_sync'>, { apiKey, joining }: Connection): Promise<SyncMetadata | null> {
  const metadata = await tx.objectStore(STORES.SYNC_METADATA).get(METADATA_KEY) as SyncMetadata | undefined;
  if (!metadata || await joiningIn(tx) !== joining) return null;
  return joining !== undefined || metadata.apiKey === apiKey ? metadata : null;
}

type SeenTransaction = Pick<IDBPTransaction<JotteryDB, ['seen_accounts'], 'readwrite'>, 'objectStore'>;

/** Remember what was seen of an account. The generation only ever goes up, and what was once so stays so */
export async function seeIn(tx: SeenTransaction, userId: string | undefined, { generation, hasJoined }: SeenAccount): Promise<SeenAccount> {
  if (!userId) return { generation };
  const store = tx.objectStore(STORES.SEEN_ACCOUNTS);
  const before: SeenAccount = await store.get(userId) ?? { generation: 0 };
  const seen: SeenAccount = { ...before, generation: Math.max(before.generation, generation), ...(hasJoined && { hasJoined }) };
  if (seen.generation !== before.generation || seen.hasJoined !== before.hasJoined) await store.put(seen, userId);
  return seen;
}

type MoveTransaction = Pick<IDBPTransaction<JotteryDB, ['sealed_move'], 'readwrite'>, 'objectStore'>;

export async function moveIn(tx: MoveTransaction): Promise<MoveRecord | undefined> {
  return await tx.objectStore(STORES.SEALED_MOVE).get(MOVE_KEY) as MoveRecord | undefined;
}

/** Start another move, or a first key: what was known of the one before goes */
export async function startMoveIn(tx: MoveTransaction, record: MoveRecord): Promise<void> {
  await tx.objectStore(STORES.SEALED_MOVE).clear();
  await putMoveIn(tx, record);
}

/** Change what is known of the move that is under way */
export async function putMoveIn(tx: MoveTransaction, record: MoveRecord): Promise<void> {
  await tx.objectStore(STORES.SEALED_MOVE).put(record, MOVE_KEY);
}

/** Count an item that couldn't be verified, and for which there is no room */
export async function countUnverifiedIn(tx: SealedTransaction): Promise<void> {
  const store = tx.objectStore(STORES.SEALED_SYNC);
  const device = await store.get(DEVICE_KEY) as SealedDevice;
  await store.put({ ...device, unverifiedMore: (device.unverifiedMore ?? 0) + 1 }, DEVICE_KEY);
}

/** Store how far a pull has got. For the caller to know that this device is still joined */
export async function saveProgressIn(tx: SealedTransaction, progress: Pick<SealedDevice, 'cursor' | 'lastFullPull' | 'isPullingAll' | 'unverifiedMore' | 'joinStage'>): Promise<void> {
  const store = tx.objectStore(STORES.SEALED_SYNC);
  await store.put({ ...await store.get(DEVICE_KEY) as SealedDevice, ...progress }, DEVICE_KEY);
}

/** `updateNoteSyncMetadata`, within a transaction */
export async function updateNoteStateIn(
  tx: Pick<IDBPTransaction<JotteryDB, ['sync_metadata'], 'readwrite'>, 'objectStore'>,
  noteId: string,
  metadata: Partial<NoteSyncMetadata>
): Promise<void> {
  const store = tx.objectStore(STORES.SYNC_METADATA);
  const current = await store.get(`note:${noteId}`) as NoteSyncMetadata | undefined ?? {
    noteId,
    syncedAt: new Date().toISOString(),
    syncHash: '',
    serverVersion: 1,
    lastSyncStatus: 'pending' as const,
  };
  const isDealtWith = metadata.lastSyncStatus !== undefined && current.leftConflict !== undefined;
  await store.put({ ...current, ...(isDealtWith && { leftConflict: undefined }), ...metadata }, `note:${noteId}`);
}

/**
 * What stays of a note's sync state as this device is disconnected: what its tokens prove nothing
 * of (`tokenOfTwo`, `leftConflict`). Undefined if there is no such thing, as with nearly every note.
 */
function leftOf(note: Note, row: NoteSyncMetadata): NoteSyncMetadata | undefined {
  const waiting = isInConflict(row) ? row.conflictData : undefined;
  const theirs = waiting?.serverContentHash;
  const isOfTwo = !!theirs && [row.tokenOfTwo, note.contentHash, ...storedTokens(note.hashChain)].includes(theirs);
  // The next account needn't have that side
  const leftConflict = waiting && isOfTwo ? { ...waiting, serverAcceptedHash: acceptedTokenOf(note, row) }
    : waiting ? undefined : row.leftConflict;
  if (!leftConflict && !row.tokenOfTwo) return undefined;
  return {
    noteId: row.noteId, syncedAt: row.syncedAt, syncHash: '', serverVersion: 1,
    lastSyncStatus: isInConflict(row) || leftConflict ? 'pending' : row.lastSyncStatus, leftConflict, tokenOfTwo: row.tokenOfTwo,
  };
}

/** The stores that hold facts about one account, and the notes, which some of those are about */
const ACCOUNT_STORES: Array<'sync_metadata' | 'sealed_sync' | 'sealed_move' | 'deletions' | 'notes'> = [
  STORES.SYNC_METADATA, STORES.SEALED_SYNC, STORES.SEALED_MOVE, STORES.DELETIONS, STORES.NOTES,
];

/**
 * Mark the conflicts that wait as being with no server's copy, as the next account or
 * generation needn't have it: keeping that side is then to send it.
 */
async function disownConflictsIn(tx: Pick<IDBPTransaction<JotteryDB, typeof ACCOUNT_STORES, 'readwrite'>, 'objectStore'>): Promise<void> {
  const states = tx.objectStore(STORES.SYNC_METADATA);
  for (const row of await states.getAll() as NoteSyncMetadata[]) {
    if (!row.conflictData || row.conflictData.serverAcceptedHash !== undefined || !isInConflict(row)) continue;
    const note = await tx.objectStore(STORES.NOTES).get(row.noteId);
    if (!note) continue;
    const conflictData = { ...row.conflictData, serverAcceptedHash: acceptedTokenOf(note, row) };
    await states.put({ ...row, conflictData }, `note:${row.noteId}`);
  }
}

/**
 * Leave the sealed account, in the transaction that forgets the rest about it. Notes,
 * searches and versions keep everything, so that joining again builds on their chains.
 */
async function leaveIn(tx: IDBPTransaction<JotteryDB, typeof ACCOUNT_STORES, 'readwrite'>): Promise<void> {
  const sealed = tx.objectStore(STORES.SEALED_SYNC);
  const wasJoined = (await sealed.getKey(DEVICE_KEY)) !== undefined;
  await sealed.clear();
  await tx.objectStore(STORES.SEALED_MOVE).clear();
  // A device that never joined keeps its deletions when it disconnects, as it always has
  if (!wasJoined) return;

  // The ones the server had are a record of that server. The others are still to be sent
  const deletions = tx.objectStore(STORES.DELETIONS);
  for (let cursor = await deletions.openCursor(); cursor; cursor = await cursor.continue()) {
    if (cursor.value.synced) await cursor.delete();
  }

  await disownConflictsIn(tx);
}

/** What `joinIn` needs in its transaction */
export const JOINING_STORES: Array<typeof ACCOUNT_STORES[number] | 'seen_accounts'> = [...ACCOUNT_STORES, STORES.SEEN_ACCOUNTS];

/**
 * Hold an account's sync key. Whatever was known about another key or generation goes, the
 * cursor included, so the next pull is a full one. A conflict that waits was with the server's
 * copy of that generation, not of this one. Only for `alone` in syncLock.ts to run, as a sync of
 * version 1 may be under way.
 * @param device - With the step of joining that comes next, if this vault holds anything
 */
export async function joinIn(tx: Pick<IDBPTransaction<JotteryDB, typeof JOINING_STORES, 'readwrite'>, 'objectStore'>, device: SealedDevice): Promise<void> {
  if (await isJoinedIn(tx)) await disownConflictsIn(tx);
  const { generation, keyId } = device;
  const move = await moveIn(tx);
  // What this device sent of that key is known to be its own from here on too
  const ownKeys = device.ownKeys ?? (move?.keyId === keyId ? move.ownKeys : undefined);
  await tx.objectStore(STORES.SEALED_SYNC).clear();
  await putDeviceIn(tx, { ...device, ...(ownKeys && { ownKeys }) });
  // A key that this device had made for this generation is that of the account now, or never will be
  if (move && move.generation <= generation) await tx.objectStore(STORES.SEALED_MOVE).clear();
  const metadata = await tx.objectStore(STORES.SYNC_METADATA).get(METADATA_KEY) as SyncMetadata | undefined;
  await seeIn(tx, metadata?.userId, { generation, hasJoined: true });
}

/** A sync key as it is stored here: under this vault's own key */
export async function storedKeyOf(syncKey: Uint8Array): Promise<string> {
  return JSON.stringify(await cryptoService.wrapMasterKey(requireMasterKey(), syncKey));
}

export async function openStoredKey(stored: string): Promise<Uint8Array> {
  const localKey = requireMasterKey();
  try {
    return await cryptoService.unwrapMasterKey(localKey, JSON.parse(stored));
  } catch {
    throw new CryptoError('decrypt', 'the sync key does not open with the key of this vault');
  }
}

/** Facts about one account on one server, so they can't outlive a change of either. */
const ACCOUNT_SCOPED_FIELDS: (keyof SyncMetadata)[] = [
  'lastSyncAt', 'pullCursor', 'cursorFullPullDone', 'serverKeyVerified', 'serverKeyStale', 'serverKeySeen', 'acceptedInboxIds', 'account',
];

/**
 * What a sync was started with, to tell whether that is still so: the stored key of the server,
 * which is encrypted afresh for every connection, and the joining if there is one
 */
export interface Connection {
  apiKey?: string;
  joining?: string;
}

function isDifferentAccount(current: SyncMetadata, next: Partial<SyncMetadata>): boolean {
  const moved = (from?: string, to?: string) => !!from && !!to && from !== to;
  return moved(current.syncEndpoint, next.syncEndpoint) || moved(current.userId, next.userId);
}

class IndexedDBSyncRepository {
  /** Remember an inbox item accepted here, until the server confirms deleting it */
  async addAcceptedInboxId(id: string): Promise<void> {
    await this.changeAcceptedInboxIds(accepted => [...new Set([...accepted, id])]);
  }

  async removeAcceptedInboxIds(ids: string[]): Promise<void> {
    const done = new Set(ids);
    await this.changeAcceptedInboxIds(accepted => accepted.filter(id => !done.has(id)));
  }

  /** In one transaction, and only while there is an account: the answer can come after this device has disconnected */
  private async changeAcceptedInboxIds(change: (accepted: string[]) => string[]): Promise<void> {
    await writeTogether([STORES.SYNC_METADATA], async tx => {
      const store = tx.objectStore(STORES.SYNC_METADATA);
      const metadata = await store.get(METADATA_KEY) as SyncMetadata | undefined;
      if (metadata) await store.put({ ...metadata, acceptedInboxIds: change(metadata.acceptedInboxIds ?? []) }, METADATA_KEY);
    });
  }

  /**
   * Change what was seen and answered here of the account, in one transaction. Nothing is written
   * if nothing changes, or if this device has left the account since
   * @returns What is stored now
   */
  async changeAccountNotes(change: (notes: AccountNotes) => AccountNotes, { apiKey }: Pick<Connection, 'apiKey'>): Promise<AccountNotes> {
    return writeTogether([STORES.SYNC_METADATA], async tx => {
      const store = tx.objectStore(STORES.SYNC_METADATA);
      const metadata = await store.get(METADATA_KEY) as SyncMetadata | undefined;
      const before = metadata?.account ?? {};
      if (!metadata || metadata.apiKey !== apiKey) return before;
      const after = Object.fromEntries(Object.entries(change(before)).filter(([, value]) => value !== undefined)) as AccountNotes;
      const names = Object.keys({ ...before, ...after }) as (keyof AccountNotes)[];
      if (names.every(name => before[name] === after[name])) return before;
      const { account: _before, ...rest } = metadata;
      await store.put({ ...rest, ...(Object.keys(after).length > 0 && { account: after }) }, METADATA_KEY);
      return after;
    });
  }

  /**
   * Get global sync metadata
   */
  async getMetadata(): Promise<SyncMetadata | null> {
    const db = getDB();

    try {
      const metadata = await db.get(STORES.SYNC_METADATA, METADATA_KEY);
      return metadata || null;
    } catch (error) {
      console.error('[SyncRepo] Error getting metadata:', error);
      throw error;
    }
  }

  /** Whether this is still the connection that a sync was started with */
  async isStill({ apiKey, joining }: Connection): Promise<boolean> {
    return readTogether([STORES.SYNC_METADATA, STORES.SEALED_SYNC], async tx => {
      const current = await tx.objectStore(STORES.SYNC_METADATA).get(METADATA_KEY) as SyncMetadata | undefined;
      return current?.apiKey === apiKey && await joiningIn(tx) === joining;
    });
  }

  /**
   * Update global sync metadata
   * @param ifStill - For what a sync found out: store it only if this is still the connection, as
   * the next one would go on from it
   * @returns Null if it isn't, and nothing was stored
   */
  async updateMetadata(metadata: Partial<SyncMetadata>, ifStill?: Connection): Promise<SyncMetadata | null> {
    try {
      return await writeTogether(ACCOUNT_STORES, async tx => {
        const store = tx.objectStore(STORES.SYNC_METADATA);
        const current: SyncMetadata = await store.get(METADATA_KEY) || {
          syncEnabled: false,
          syncEndpoint: '',
        };
        if (ifStill && (current.apiKey !== ifStill.apiKey || await joiningIn(tx) !== ifStill.joining)) return null;
        const kept = { ...current };
        if (isDifferentAccount(current, metadata)) {
          for (const field of ACCOUNT_SCOPED_FIELDS) {
            delete kept[field];
          }
          await leaveIn(tx);
        }
        const updated = { ...kept, ...metadata };
        await store.put(updated, METADATA_KEY);
        return updated;
      });
    } catch (error) {
      console.error('[SyncRepo] Error updating metadata:', error);
      throw error;
    }
  }

  /**
   * Get sync metadata for a specific note
   */
  async getNoteSyncMetadata(noteId: string): Promise<NoteSyncMetadata | null> {
    const db = getDB();
    const metadata = await db.get(STORES.SYNC_METADATA, `note:${noteId}`);
    return metadata || null;
  }

  /**
   * Update sync metadata for a specific note
   */
  async updateNoteSyncMetadata(noteId: string, metadata: Partial<NoteSyncMetadata>): Promise<void> {
    // In one transaction, or it could put back a conflict settled since it was read
    await writeTogether([STORES.SYNC_METADATA], tx => updateNoteStateIn(tx, noteId, metadata));
  }

  /** The server has a note again that it had deleted. Nothing to do if its conflict is settled. */
  async forgetServerDeletion(noteId: string): Promise<void> {
    await writeTogether([STORES.SYNC_METADATA], async tx => {
      const store = tx.objectStore(STORES.SYNC_METADATA);
      const current = await store.get(`note:${noteId}`) as NoteSyncMetadata | undefined;
      if (!current?.conflictData?.serverDeletedAt) return;

      const conflictData = { ...current.conflictData, serverDeletedAt: undefined };
      await store.put({ ...current, conflictData }, `note:${noteId}`);
    });
  }

  /**
   * Record why a note couldn't be pushed. One in a conflict stays in it: an error in its
   * place would let the next pull take the server's side, or a deletion remove the note.
   */
  async recordPushFailure(noteId: string, errorMessage: string): Promise<void> {
    await writeTogether([STORES.SYNC_METADATA], async tx => {
      const store = tx.objectStore(STORES.SYNC_METADATA);
      const current = await store.get(`note:${noteId}`) as NoteSyncMetadata | undefined;
      const waiting = isInConflict(current);
      await store.put({
        syncedAt: new Date().toISOString(),
        syncHash: '',
        serverVersion: 1,
        ...current,
        noteId,
        lastSyncStatus: waiting ? 'conflict' : 'error',
        errorMessage,
        conflictData: waiting ? current?.conflictData : undefined,
      }, `note:${noteId}`);
    });
  }

  /**
   * Attachments whose note the server has, but whose blob it still has to be sent
   */
  async getOwedAttachmentIds(): Promise<string[]> {
    const rows: Partial<NoteSyncMetadata>[] = await getDB().getAll(STORES.SYNC_METADATA);
    return [...new Set(rows.flatMap(row => row.pendingAttachmentIds ?? []))];
  }

  /** Remember blobs to send for a note the server already has */
  async oweAttachments(noteId: string, ids: string[]): Promise<void> {
    const owed = (await this.getNoteSyncMetadata(noteId))?.pendingAttachmentIds ?? [];
    await this.updateNoteSyncMetadata(noteId, { pendingAttachmentIds: [...new Set([...owed, ...ids])] });
  }

  /** Stop owing blobs, for every note that does: they were uploaded, or can't be */
  async settleOwedAttachments(ids: string[], uploaded: boolean): Promise<void> {
    const settled = new Set(ids);
    const tx = getDB().transaction(STORES.SYNC_METADATA, 'readwrite');

    for (let cursor = await tx.store.openCursor(); cursor; cursor = await cursor.continue()) {
      const row: NoteSyncMetadata = cursor.value;
      const done = row.pendingAttachmentIds?.filter(id => settled.has(id)) ?? [];
      if (done.length === 0) continue;

      await cursor.update({
        ...row,
        pendingAttachmentIds: row.pendingAttachmentIds?.filter(id => !settled.has(id)),
        uploadedAttachmentIds: uploaded
          ? [...new Set([...(row.uploadedAttachmentIds ?? []), ...done])]
          : row.uploadedAttachmentIds,
      });
    }
    await tx.done;
  }

  /**
   * Get all notes with pending sync
   */
  async getPendingNotes(): Promise<string[]> {
    const db = getDB();
    const tx = db.transaction(STORES.SYNC_METADATA, 'readonly');
    const allKeys = await tx.store.getAllKeys();
    const noteKeys = allKeys.filter(key => typeof key === 'string' && key.startsWith('note:'));

    const pendingIds: string[] = [];
    for (const key of noteKeys) {
      const metadata = await db.get(STORES.SYNC_METADATA, key);
      if (metadata && metadata.lastSyncStatus === 'pending') {
        pendingIds.push(metadata.noteId);
      }
    }

    return pendingIds;
  }

  /**
   * Get count of notes with conflicts
   */
  async getConflictCount(): Promise<number> {
    const db = getDB();
    const tx = db.transaction(STORES.SYNC_METADATA, 'readonly');
    const allKeys = await tx.store.getAllKeys();
    const noteKeys = allKeys.filter(key => typeof key === 'string' && key.startsWith('note:'));

    let count = 0;
    for (const key of noteKeys) {
      const metadata = await db.get(STORES.SYNC_METADATA, key);
      if (isInConflict(metadata as NoteSyncMetadata | undefined)) {
        count++;
      }
    }

    return count;
  }

  /**
   * Clear all sync metadata (for reset/re-registration), and leave the sealed account. Notes
   * in a conflict are marked unsent, so that the next account or connection is offered them
   * and can't replace them. Of some, `leftOf` says what has to be known once it joins again.
   */
  async clearAll(): Promise<void> {
    await writeTogether(ACCOUNT_STORES, async tx => {
      const notes = tx.objectStore(STORES.NOTES);
      const states = tx.objectStore(STORES.SYNC_METADATA);
      const left: NoteSyncMetadata[] = [];
      for (const row of await states.getAll() as NoteSyncMetadata[]) {
        if (!isInConflict(row) && !row.leftConflict && !row.tokenOfTwo) continue;
        const note = await notes.get(row.noteId);
        if (!note) continue;
        const stays = leftOf(note, row);
        if (stays) left.push(stays);
        if (isInConflict(row)) await notes.put(standingAlone(note, row));
      }
      await states.clear();
      for (const row of left) await states.put(row, `note:${row.noteId}`);
      await leaveIn(tx);
    });
  }

  /**
   * Delete sync metadata for a specific note
   */
  async deleteNoteSyncMetadata(noteId: string): Promise<void> {
    const db = getDB();
    await db.delete(STORES.SYNC_METADATA, `note:${noteId}`);
  }

  // ===========================================================================
  // Sealed sync. Only an account on a server that is run with SEALED_SYNC can be joined
  // ===========================================================================

  /** Whether this device holds a sync key, which it can say while locked */
  async isJoined(): Promise<boolean> {
    return (await getDB().getKey(STORES.SEALED_SYNC, DEVICE_KEY)) !== undefined;
  }

  /** See `SeenAccount`. Of an account that was never seen, generation 0 */
  async getSeenAccount(userId: string): Promise<SeenAccount> {
    return await getDB().get(STORES.SEEN_ACCOUNTS, userId) ?? { generation: 0 };
  }

  /** What was seen of every account, to be put back where the vault itself is replaced */
  async getSeenAccounts(): Promise<[userId: string, seen: SeenAccount][]> {
    return readTogether([STORES.SEEN_ACCOUNTS], async tx => {
      const store = tx.objectStore(STORES.SEEN_ACCOUNTS);
      const [ids, rows] = await Promise.all([store.getAllKeys(), store.getAll()]);
      return ids.map((id, index) => [String(id), rows[index]]);
    });
  }

  async putSeenAccounts(accounts: [userId: string, seen: SeenAccount][]): Promise<void> {
    await writeTogether([STORES.SEEN_ACCOUNTS], async tx => {
      for (const [userId, seen] of accounts) await seeIn(tx, userId, seen);
    });
  }

  async getMove(): Promise<MoveRecord | undefined> {
    return await getDB().get(STORES.SEALED_MOVE, MOVE_KEY) as MoveRecord | undefined;
  }

  /** The key that this device has made for its account and hasn't joined with yet, and what is known of it. Only while unlocked */
  async openMove(): Promise<{ record: MoveRecord; syncKey: Uint8Array } | null> {
    const record = await this.getMove();
    return record ? { record, syncKey: await openStoredKey(record.wrappedPendingKey) } : null;
  }

  /** Forget the sync key and everything about its account but the notes themselves */
  async leave(): Promise<void> {
    await writeTogether(ACCOUNT_STORES, leaveIn);
  }

  /** See `joiningIn` */
  async getJoining(): Promise<string | undefined> {
    return (await this.readDevice())?.wrappedSyncKey;
  }

  /** What a joined device knows about its account, apart from the key. Null if it hasn't joined */
  async getSealedDevice(): Promise<Omit<SealedDevice, 'wrappedSyncKey'> | null> {
    const device = await this.readDevice();
    if (!device) return null;
    const { wrappedSyncKey: _key, ...rest } = device;
    return rest;
  }

  /** The sync key, or null if this device hasn't joined. Only while unlocked */
  async getSyncKey(): Promise<Uint8Array | null> {
    return (await this.openDevice())?.syncKey ?? null;
  }

  /** What is stored about this device's joining, with the key of that very joining. Null if it hasn't joined. Only while unlocked */
  async openDevice(): Promise<{ device: SealedDevice; syncKey: Uint8Array } | null> {
    const device = await this.readDevice();
    return device ? { device, syncKey: await openStoredKey(device.wrappedSyncKey) } : null;
  }

  async getUnverified(): Promise<UnverifiedItem[]> {
    return await getDB().getAll(STORES.SEALED_SYNC, keysUnder('unverified:')) as UnverifiedItem[];
  }

  async getHeldBack(): Promise<HeldBackItem[]> {
    return await getDB().getAll(STORES.SEALED_SYNC, keysUnder('held:')) as HeldBackItem[];
  }

  /** The files whose upload was lost and that aren't held back for it yet */
  async getLostUploads(): Promise<string[]> {
    const prefix = lostUploadsKey('');
    return (await getDB().getAllKeys(STORES.SEALED_SYNC, keysUnder(prefix))).map(key => String(key).slice(prefix.length));
  }

  private async readDevice(): Promise<SealedDevice | undefined> {
    return await getDB().get(STORES.SEALED_SYNC, DEVICE_KEY) as SealedDevice | undefined;
  }
}

export const syncRepository = new IndexedDBSyncRepository();
