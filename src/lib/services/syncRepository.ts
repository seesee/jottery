/**
 * Sync metadata repository for IndexedDB
 */

import type { IDBPObjectStore, IDBPTransaction, StoreNames } from 'idb';
import type {
  Note, SyncMetadata, NoteSyncMetadata, SealedDevice, SentKind, UnverifiedItem, HeldBackItem,
} from '../types';
import { getDB, STORES, writeTogether, type JotteryDB } from './db';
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
 * The last hash or token of a note or a search that a server accepted, or that was taken
 * from one. `serverHash` is kept only while something is unsent, and is out of date once
 * nothing is: the item's own hash is then the accepted one.
 *
 * In a conflict it can be wrong. A refused push clears `needsSync`, so the next edit takes
 * the refused hash for the server's, and binning the note takes its own. It counts only if
 * the server's side knows it.
 */
export function acceptedTokenOf(
  item: Pick<Note, 'needsSync' | 'syncedAt' | 'contentHash' | 'serverHash'>,
  syncState?: NoteSyncMetadata
): string | null {
  if (!isInConflict(syncState)) {
    return (needsPush(item) ? item.serverHash : item.contentHash) ?? null;
  }

  const { serverContentHash, serverHashChain = [], ancestorHash, serverAcceptedHash } = syncState?.conflictData ?? {};
  // The other side isn't a server's, so what it knows proves nothing
  if (serverAcceptedHash !== undefined) return serverAcceptedHash;
  if (item.serverHash && [serverContentHash, ...serverHashChain].includes(item.serverHash)) {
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
  return { ...note, needsSync: true, serverHash: acceptedTokenOf(note, syncState) ?? undefined };
}

/** Where the state of a joined device is, in the store for sealed sync */
const DEVICE_KEY = 'device';

/** Where that store says that the server has a version or a file */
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

type SealedTransaction = Pick<IDBPTransaction<JotteryDB, ['sealed_sync'], 'readwrite'>, 'objectStore'>;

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
export async function joiningIn(tx: { objectStore(name: 'sealed_sync'): Pick<IDBPObjectStore<JotteryDB, ArrayLike<StoreNames<JotteryDB>>, 'sealed_sync', 'readonly'>, 'get'> }): Promise<string | undefined> {
  const device = await tx.objectStore(STORES.SEALED_SYNC).get(DEVICE_KEY) as SealedDevice | undefined;
  return device?.wrappedSyncKey;
}

/** Store how far a pull has got. For the caller to know that this device is still joined */
export async function saveProgressIn(tx: SealedTransaction, progress: Pick<SealedDevice, 'cursor' | 'lastFullPull' | 'isPullingAll'>): Promise<void> {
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
  await store.put({ ...current, ...metadata }, `note:${noteId}`);
}

/** The stores that hold facts about one account, and the notes, which some of those are about */
const ACCOUNT_STORES: Array<'sync_metadata' | 'sealed_sync' | 'deletions' | 'notes'> = [
  STORES.SYNC_METADATA, STORES.SEALED_SYNC, STORES.DELETIONS, STORES.NOTES,
];

/**
 * Mark the conflicts that wait as being with no server's copy, as the next account or
 * generation needn't have it: keeping that side is then to send it.
 */
async function disownConflictsIn(tx: IDBPTransaction<JotteryDB, typeof ACCOUNT_STORES, 'readwrite'>): Promise<void> {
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
  // A device that never joined keeps its deletions when it disconnects, as it always has
  if (!wasJoined) return;

  // The ones the server had are a record of that server. The others are still to be sent
  const deletions = tx.objectStore(STORES.DELETIONS);
  for (let cursor = await deletions.openCursor(); cursor; cursor = await cursor.continue()) {
    if (cursor.value.synced) await cursor.delete();
  }

  await disownConflictsIn(tx);
}

/** Facts about one account on one server, so they can't outlive a change of either. */
const ACCOUNT_SCOPED_FIELDS: (keyof SyncMetadata)[] = [
  'lastSyncAt', 'pullCursor', 'cursorFullPullDone', 'serverKeyVerified', 'serverKeyStale', 'acceptedInboxIds',
];

function isDifferentAccount(current: SyncMetadata, next: Partial<SyncMetadata>): boolean {
  const moved = (from?: string, to?: string) => !!from && !!to && from !== to;
  return moved(current.syncEndpoint, next.syncEndpoint) || moved(current.userId, next.userId);
}

class IndexedDBSyncRepository {
  /** Remember an inbox item accepted here, until the server confirms deleting it */
  async addAcceptedInboxId(id: string): Promise<void> {
    const accepted = (await this.getMetadata())?.acceptedInboxIds ?? [];
    await this.updateMetadata({ acceptedInboxIds: [...new Set([...accepted, id])] });
  }

  async removeAcceptedInboxIds(ids: string[]): Promise<void> {
    const done = new Set(ids);
    const accepted = (await this.getMetadata())?.acceptedInboxIds ?? [];
    await this.updateMetadata({ acceptedInboxIds: accepted.filter(id => !done.has(id)) });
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

  /**
   * Update global sync metadata
   */
  async updateMetadata(metadata: Partial<SyncMetadata>): Promise<SyncMetadata> {
    try {
      return await writeTogether(ACCOUNT_STORES, async tx => {
        const store = tx.objectStore(STORES.SYNC_METADATA);
        const current: SyncMetadata = await store.get(METADATA_KEY) || {
          syncEnabled: false,
          syncEndpoint: '',
        };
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
   * and can't replace them.
   */
  async clearAll(): Promise<void> {
    await writeTogether(ACCOUNT_STORES, async tx => {
      const notes = tx.objectStore(STORES.NOTES);
      const rows = await tx.objectStore(STORES.SYNC_METADATA).getAll() as NoteSyncMetadata[];
      for (const row of rows.filter(isInConflict)) {
        const note = await notes.get(row.noteId);
        if (note) await notes.put(standingAlone(note, row));
      }
      await tx.objectStore(STORES.SYNC_METADATA).clear();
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
  // Sealed sync. Nothing in the app joins until it is switched on
  // (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md)
  // ===========================================================================

  /** Whether this device holds a sync key, which it can say while locked */
  async isJoined(): Promise<boolean> {
    return (await getDB().getKey(STORES.SEALED_SYNC, DEVICE_KEY)) !== undefined;
  }

  /**
   * Hold an account's sync key, encrypted under this vault's own. Whatever was known about
   * another key or generation goes, the cursor included, so the next pull is a full one.
   * A conflict that waits was with the server's copy of that generation, not of this one.
   */
  async join(syncKey: Uint8Array, generation: number, keyId: string): Promise<void> {
    const wrappedSyncKey = JSON.stringify(await cryptoService.wrapMasterKey(requireMasterKey(), syncKey));
    const device: SealedDevice = { wrappedSyncKey, generation, keyId };
    await writeTogether(ACCOUNT_STORES, async tx => {
      if (await isJoinedIn(tx)) await disownConflictsIn(tx);
      await tx.objectStore(STORES.SEALED_SYNC).clear();
      await tx.objectStore(STORES.SEALED_SYNC).put(device, DEVICE_KEY);
    });
  }

  /** Forget the sync key and everything about its account but the notes themselves */
  async leave(): Promise<void> {
    await writeTogether(ACCOUNT_STORES, leaveIn);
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
    if (!device) return null;

    const localKey = requireMasterKey();
    try {
      return { device, syncKey: await cryptoService.unwrapMasterKey(localKey, JSON.parse(device.wrappedSyncKey)) };
    } catch {
      throw new CryptoError('decrypt', 'the sync key does not open with the key of this vault');
    }
  }

  /** Remember how far a pull has got */
  async saveSealedProgress(progress: Pick<SealedDevice, 'cursor' | 'lastFullPull'>): Promise<void> {
    await this.whileJoined(async store => {
      const device = await store.get(DEVICE_KEY) as SealedDevice;
      await store.put({ ...device, ...progress }, DEVICE_KEY);
    });
  }

  async getUnverified(): Promise<UnverifiedItem[]> {
    return await getDB().getAll(STORES.SEALED_SYNC, keysUnder('unverified:')) as UnverifiedItem[];
  }

  async recordUnverified(item: UnverifiedItem): Promise<void> {
    await this.whileJoined(store => store.put(item, unverifiedKey(item.kind, item.id)));
  }

  async forgetUnverified(kind: UnverifiedItem['kind'], id: string): Promise<void> {
    await getDB().delete(STORES.SEALED_SYNC, unverifiedKey(kind, id));
  }

  async getHeldBack(): Promise<HeldBackItem[]> {
    return await getDB().getAll(STORES.SEALED_SYNC, keysUnder('held:')) as HeldBackItem[];
  }

  /** The files whose upload was lost and that aren't held back for it yet */
  async getLostUploads(): Promise<string[]> {
    const prefix = lostUploadsKey('');
    return (await getDB().getAllKeys(STORES.SEALED_SYNC, keysUnder(prefix))).map(key => String(key).slice(prefix.length));
  }

  async holdBack(item: HeldBackItem): Promise<void> {
    await this.whileJoined(store => store.put(item, heldKey(item.kind, item.id)));
  }

  async release(kind: HeldBackItem['kind'], id: string): Promise<void> {
    await getDB().delete(STORES.SEALED_SYNC, heldKey(kind, id));
  }

  /**
   * The versions, by key, or the files, by id, that the sealed account has. Kept here and
   * not with the item: a backup copies those whole, and the next account won't have them.
   */
  async getSent(kind: SentKind): Promise<Set<string>> {
    const prefix = sentKey(kind, '');
    const keys = await getDB().getAllKeys(STORES.SEALED_SYNC, keysUnder(prefix));
    return new Set(keys.map(key => String(key).slice(prefix.length)));
  }

  async markSent(kind: SentKind, ids: string[]): Promise<void> {
    await this.whileJoined(async store => {
      for (const id of ids) await store.put({ sent: true }, sentKey(kind, id));
    });
  }

  async markUnsent(kind: SentKind, ids: string[]): Promise<void> {
    await writeTogether([STORES.SEALED_SYNC], async tx => {
      for (const id of ids) await tx.objectStore(STORES.SEALED_SYNC).delete(sentKey(kind, id));
    });
  }

  private async readDevice(): Promise<SealedDevice | undefined> {
    return await getDB().get(STORES.SEALED_SYNC, DEVICE_KEY) as SealedDevice | undefined;
  }

  /** Write to the store for sealed sync, unless this device has left while a sync was running */
  private async whileJoined(
    write: (store: IDBPObjectStore<JotteryDB, StoreNames<JotteryDB>[], 'sealed_sync', 'readwrite'>) => Promise<unknown>
  ): Promise<void> {
    await writeTogether([STORES.SEALED_SYNC], async tx => {
      const store = tx.objectStore(STORES.SEALED_SYNC);
      if ((await store.getKey(DEVICE_KEY)) !== undefined) await write(store);
    });
  }
}

export const syncRepository = new IndexedDBSyncRepository();
