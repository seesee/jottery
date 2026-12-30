/**
 * Sync metadata repository for IndexedDB
 */

import type { Note, SyncMetadata, NoteSyncMetadata } from '../types';
import { getDB, STORES, writeTogether } from './db';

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

/**
 * A note as it has to be where its sync state doesn't go with it: one in a conflict is
 * marked unsent, because nothing else would say so. Any other is returned as it is.
 */
export function standingAlone(note: Note, syncState: NoteSyncMetadata | undefined): Note {
  if (!isInConflict(syncState)) return note;
  // Binning a note in a conflict records its own hash as the server's, which it isn't
  const serverHash = note.serverHash === note.contentHash ? undefined : note.serverHash;
  return { ...note, needsSync: true, serverHash };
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
    const db = getDB();
    const current = await this.getMetadata() || {
      syncEnabled: false,
      syncEndpoint: '',
    };
    const kept = { ...current };
    if (isDifferentAccount(current, metadata)) {
      for (const field of ACCOUNT_SCOPED_FIELDS) {
        delete kept[field];
      }
    }
    const updated = { ...kept, ...metadata };

    try {
      await db.put(STORES.SYNC_METADATA, updated, METADATA_KEY);
      return updated;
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
    await writeTogether([STORES.SYNC_METADATA], async tx => {
      const store = tx.objectStore(STORES.SYNC_METADATA);
      const current = await store.get(`note:${noteId}`) as NoteSyncMetadata | undefined ?? {
        noteId,
        syncedAt: new Date().toISOString(),
        syncHash: '',
        serverVersion: 1,
        lastSyncStatus: 'pending' as const,
      };
      await store.put({ ...current, ...metadata }, `note:${noteId}`);
    });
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
   * Clear all sync metadata (for reset/re-registration). Notes in a conflict are marked
   * unsent, so that the next account or connection is offered them and can't replace them.
   */
  async clearAll(): Promise<void> {
    await writeTogether([STORES.NOTES, STORES.SYNC_METADATA], async tx => {
      const notes = tx.objectStore(STORES.NOTES);
      const rows = await tx.objectStore(STORES.SYNC_METADATA).getAll() as NoteSyncMetadata[];
      for (const row of rows.filter(isInConflict)) {
        const note = await notes.get(row.noteId);
        if (note) await notes.put(standingAlone(note, row));
      }
      await tx.objectStore(STORES.SYNC_METADATA).clear();
    });
  }

  /**
   * Delete sync metadata for a specific note
   */
  async deleteNoteSyncMetadata(noteId: string): Promise<void> {
    const db = getDB();
    await db.delete(STORES.SYNC_METADATA, `note:${noteId}`);
  }
}

export const syncRepository = new IndexedDBSyncRepository();
