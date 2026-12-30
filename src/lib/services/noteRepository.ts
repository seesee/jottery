/**
 * Note repository implementation for IndexedDB
 */

import type { NoteRepository } from '../types';
import type { DeletionRecord, Note, NoteSyncMetadata, NoteVersion } from '../types';
import { getDB, STORES, writeTogether } from './db';
import { sentKey, syncRepository } from './syncRepository';
import { NOTE_CHANGE_STORES, prepareChange, readAgain, recordChange, recordNoteDeletion } from './recordChange';
import { NotFoundError } from '../errors';
import { compareTimestamps } from '../utils/timestamps';

const DAY_MS = 24 * 60 * 60 * 1000;

/**
 * Mark a note as changed, as every save does
 * @param updateModifiedAt - If false, preserves the existing modifiedAt timestamp (for UI-only changes)
 * @param skipSyncFlag - If true, doesn't set needsSync flag (used when clearing flag after sync)
 */
export function stampChange(note: Note, updateModifiedAt: boolean = true, skipSyncFlag: boolean = false): void {
  // Update modified timestamp only for content changes, not UI state changes
  if (updateModifiedAt) {
    note.modifiedAt = new Date().toISOString();
  }
  // Mark note as needing sync when any change is made (unless explicitly skipped)
  if (!skipSyncFlag) {
    note.needsSync = true;
  }
}

/**
 * The date for a note that is to come back after a permanent deletion on another device.
 * The server takes it only if it is later than the deletion, which this device's clock
 * may be behind. But never more than a day ahead, whatever time a server gave: a server
 * refuses a note dated further ahead of its clock than that.
 */
export function dateToOutlast(deletedAt: string | undefined): string {
  const now = Date.now();
  const earliest = Date.parse(deletedAt ?? '') + 1;
  return new Date(Math.min(Math.max(now, earliest || 0), now + DAY_MS)).toISOString();
}

/** Equal, or read from the same stored value: one from an older import can be a Date, say */
export function isSameValue(a: unknown, b: unknown): boolean {
  return a === b || JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Whether two copies of a note are the same save of it. The text and attachments are
 * compared as well as the hash, for a note from before there were hashes. Two reads of
 * one stored note always match, whatever it holds.
 */
export function isSameSave(a: Note, b: Note): boolean {
  const ids = (note: Note) => (note.attachments ?? []).map(attachment => attachment.id);
  return isSameValue(a.modifiedAt, b.modifiedAt)
    && isSameValue(a.contentHash, b.contentHash)
    && isSameValue(a.content, b.content)
    && isSameValue(ids(a), ids(b));
}

/** Whether the server may not have this item as it is here, so that it needs a push */
function needsPush(item: Pick<Note, 'needsSync' | 'syncedAt'>): boolean {
  // syncedAt counts as well, so a note is never lost if needsSync was cleared without a push
  return item.needsSync === true || item.syncedAt == null;
}

/**
 * Whether a note has a conflict that isn't settled. A later push of it that fails puts
 * `error` over the status, and only the conflict's data still tells.
 *
 * Resolving a conflict removes the data. A push or a pull that settles one leaves it, with
 * the status `synced`. If `error` follows that, the old conflict looks like a waiting one:
 * the note then counts as unsent, and an older hash as the accepted one, which can raise a
 * conflict that isn't one but hides none.
 */
function isInConflict(syncState: NoteSyncMetadata | undefined): boolean {
  return syncState?.lastSyncStatus === 'conflict'
    || (!!syncState?.conflictData && syncState.lastSyncStatus !== 'synced');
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
 * the refused hash for the server's. It counts only if the server's side knows it.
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
 * Whether a note holds something the server never took, which a deletion made on another
 * device would lose. A refused push clears needsSync, so a conflict waiting to be
 * resolved counts. Being put in the bin doesn't, if that is all that is unsent.
 */
function hasUnsentChange(note: Note, syncState: NoteSyncMetadata | undefined): boolean {
  // Not isUnsent, which would change what version 1's sync does with a deletion
  if (syncState?.lastSyncStatus === 'conflict') return true;
  if (!needsPush(note)) return false;

  const onlyBinned = note.deleted && note.syncedAt != null
    && note.contentHash !== undefined && note.contentHash === note.serverHash;
  return !onlyBinned;
}

/** Keep the hash the server holds, before a change that doesn't alter the hash marks the note */
function rememberServerHash(note: Note): void {
  if (!note.needsSync && note.contentHash) {
    note.serverHash = note.contentHash;
  }
}

class IndexedDBNoteRepository implements NoteRepository {
  /**
   * Get all notes (including deleted)
   */
  async getAll(): Promise<Note[]> {
    const db = getDB();
    return await db.getAll(STORES.NOTES);
  }

  /**
   * Get note by ID
   */
  async getById(id: string): Promise<Note | null> {
    const db = getDB();
    const note = await db.get(STORES.NOTES, id);
    return note || null;
  }

  /**
   * Get multiple notes by IDs
   */
  async getByIds(ids: string[]): Promise<Note[]> {
    const db = getDB();
    const tx = db.transaction(STORES.NOTES, 'readonly');
    const promises = ids.map(id => tx.store.get(id));
    const results = await Promise.all(promises);
    await tx.done;
    return results.filter((note): note is Note => note !== undefined);
  }

  /**
   * Add a note exactly as given. A new one is made with `recordNew`, which gives it a hash
   * or a token.
   */
  async create(note: Note): Promise<Note> {
    const db = getDB();
    await db.add(STORES.NOTES, note);
    return note;
  }

  /**
   * Create a note from a pull, unless it was permanently deleted here and the server
   * hasn't been told. A pull returns this device's own pushes, so it can hold a note
   * deleted since it was sent, and creating that would also cancel the deletion.
   * @returns Whether it was created
   */
  async createUnlessDeleted(note: Note): Promise<boolean> {
    return writeTogether([STORES.NOTES, STORES.DELETIONS], async tx => {
      const deletion = await tx.objectStore(STORES.DELETIONS).get(note.id);
      if (deletion && !deletion.synced) return false;

      await tx.objectStore(STORES.NOTES).add(note);
      return true;
    });
  }

  /**
   * Write a note over the stored one, stamped as an edit but with the hash it comes with.
   * For setting up tests: the app changes notes with `change`, or through `recordChange`.
   * @param updateModifiedAt - If false, preserves the existing modifiedAt timestamp (for UI-only changes)
   * @param skipSyncFlag - If true, doesn't set needsSync flag (used when clearing flag after sync)
   */
  async update(note: Note, updateModifiedAt: boolean = true, skipSyncFlag: boolean = false): Promise<Note> {
    const db = getDB();
    stampChange(note, updateModifiedAt, skipSyncFlag);
    // Note: version is NOT incremented here - only when creating version snapshots
    await db.put(STORES.NOTES, note);
    return note;
  }

  /**
   * Change a note as it is now, reading and writing it in one transaction so that no
   * other save can land in between. It isn't stamped as an edit: this is for what a sync
   * records about a note.
   * @returns The note as written, or null if it has gone, which writes nothing
   */
  async amend(id: string, change: (note: Note) => void): Promise<Note | null> {
    return writeTogether([STORES.NOTES], async tx => {
      const note = await tx.objectStore(STORES.NOTES).get(id);
      if (!note) return null;

      change(note);
      await tx.objectStore(STORES.NOTES).put(note);
      return note;
    });
  }

  /**
   * Put a note in place of the copy read earlier, unless it has been saved or deleted
   * since. As with `amend`, the note isn't stamped as an edit.
   * @returns Whether it was written
   */
  async replaceIfUnchanged(read: Note, replacement: Note): Promise<boolean> {
    return writeTogether([STORES.NOTES], async tx => {
      const current = await tx.objectStore(STORES.NOTES).get(read.id);
      if (!current || !isSameSave(current, read) || !!current.needsSync !== !!read.needsSync) {
        return false;
      }

      await tx.objectStore(STORES.NOTES).put(replacement);
      return true;
    });
  }

  /** Whether a note has a change that a deletion made on another device mustn't remove */
  async hasUnsentChange(id: string): Promise<boolean> {
    return writeTogether([STORES.NOTES, STORES.SYNC_METADATA], async tx => {
      const note = await tx.objectStore(STORES.NOTES).get(id);
      const syncState = await tx.objectStore(STORES.SYNC_METADATA).get(`note:${id}`) as NoteSyncMetadata | undefined;
      return !!note && hasUnsentChange(note, syncState);
    });
  }

  /**
   * Apply a permanent deletion from another device: delete the note with its versions and
   * sync state, unless it has an unsent change. One transaction, so a change made while
   * the sync ran counts. The deletion isn't recorded, as the server has it.
   *
   * The server takes back only a note modified later than its deletion, so one that is
   * kept is given a later date if it isn't. That is all that changes: with no copy to
   * compare with, the server doesn't look at the hash. A conflict is left for the person
   * to resolve, and remembers the deletion, so that whichever side they keep comes back.
   * @param deletedAt - When it was deleted, or a time known to be no later than that
   * @returns The note as it was deleted, if it was; the ids of the attachments that it and
   * its deleted versions had; and whether it was kept with a new date
   */
  async deleteUnlessUnsent(
    id: string,
    deletedAt: string
  ): Promise<{ deleted: Note | null; attachmentIds: string[]; redated: boolean }> {
    return writeTogether([STORES.NOTES, STORES.NOTE_VERSIONS, STORES.SYNC_METADATA, STORES.SEALED_SYNC], async tx => {
      const note = await tx.objectStore(STORES.NOTES).get(id);
      const syncState = await tx.objectStore(STORES.SYNC_METADATA).get(`note:${id}`) as NoteSyncMetadata | undefined;
      if (note && hasUnsentChange(note, syncState)) {
        if (syncState?.lastSyncStatus === 'conflict') {
          const conflict = syncState.conflictData;
          if (conflict && !(Date.parse(conflict.serverDeletedAt ?? '') >= Date.parse(deletedAt))) {
            conflict.serverDeletedAt = deletedAt;
            await tx.objectStore(STORES.SYNC_METADATA).put(syncState, `note:${id}`);
          }
          return { deleted: null, attachmentIds: [], redated: false };
        }
        if (Date.parse(note.modifiedAt) > Date.parse(deletedAt)) return { deleted: null, attachmentIds: [], redated: false };

        note.modifiedAt = dateToOutlast(deletedAt);
        note.needsSync = true;
        await tx.objectStore(STORES.NOTES).put(note);
        return { deleted: null, attachmentIds: [], redated: true };
      }

      // What belonged to the note goes even if the note has already gone
      const versions = await tx.objectStore(STORES.NOTE_VERSIONS).index('noteId').getAll(id) as NoteVersion[];
      for (const { versionKey } of versions) {
        await tx.objectStore(STORES.NOTE_VERSIONS).delete(versionKey);
        await tx.objectStore(STORES.SEALED_SYNC).delete(sentKey('version', versionKey));
      }
      await tx.objectStore(STORES.SYNC_METADATA).delete(`note:${id}`);
      await tx.objectStore(STORES.NOTES).delete(id);
      const attachments = [note, ...versions].flatMap(owner => owner?.attachments ?? []);
      return { deleted: note ?? null, attachmentIds: attachments.map(attachment => attachment.id), redated: false };
    });
  }

  /**
   * Put a note in the bin for the person to decide about, as `deleteUnlessUnsent` would
   * have deleted it.
   * @returns Whether it went there
   */
  async holdUnlessUnsent(id: string): Promise<boolean> {
    return writeTogether([STORES.NOTES, STORES.SYNC_METADATA], async tx => {
      const note = await tx.objectStore(STORES.NOTES).get(id);
      const syncState = await tx.objectStore(STORES.SYNC_METADATA).get(`note:${id}`) as NoteSyncMetadata | undefined;
      if (!note || hasUnsentChange(note, syncState)) return false;

      const now = new Date().toISOString();
      await tx.objectStore(STORES.NOTES).put({ ...note, deleted: true, deletedAt: now, deletionHeld: true });
      return true;
    });
  }

  /**
   * Delete a note permanently
   */
  async delete(id: string): Promise<void> {
    const db = getDB();
    await db.delete(STORES.NOTES, id);
  }

  /**
   * Get all active (non-deleted, non-archived) notes
   */
  async getAllActive(): Promise<Note[]> {
    const db = getDB();
    const notes = await db.getAll(STORES.NOTES);
    return notes.filter((note) => !note.deleted && !note.archived);
  }

  /**
   * Get all non-deleted notes (includes archived)
   */
  async getAllNonDeleted(): Promise<Note[]> {
    const db = getDB();
    const notes = await db.getAll(STORES.NOTES);
    return notes.filter((note) => !note.deleted);
  }

  /**
   * Get deleted notes (recycle bin)
   */
  async getDeleted(): Promise<Note[]> {
    const db = getDB();
    const notes = await db.getAll(STORES.NOTES);
    return notes.filter((note) => note.deleted);
  }

  /**
   * Get archived notes
   */
  async getArchived(): Promise<Note[]> {
    const db = getDB();
    const notes = await db.getAll(STORES.NOTES);
    return notes.filter((note) => note.archived && !note.deleted);
  }

  /**
   * Get pinned notes (active only)
   */
  async getPinned(): Promise<Note[]> {
    const db = getDB();
    const notes = await db.getAll(STORES.NOTES);
    return notes.filter((note) => note.pinned && !note.deleted && !note.archived);
  }

  /**
   * Make a change to a note and record it as one, without undoing a save that lands
   * meanwhile: if one does, the change is made again to what it stored.
   * @param edit - Must give the same result each time it is run on the same note. Told
   *   whether this device has joined a sealed account, where only a real change counts
   * @param rehash - False for a change that the content hash of version 1 doesn't cover
   */
  async change(id: string, edit: (note: Note, joined: boolean) => void, rehash: boolean = true): Promise<Note> {
    for (;;) {
      const joined = await syncRepository.isJoined();
      const read = await this.getById(id);
      if (!read) {
        throw new NotFoundError('Note', id);
      }

      const edited = { ...read };
      edit(edited, joined);
      const prepared = await prepareChange(read, edited, { joined, rehash });

      const saved = await writeTogether(NOTE_CHANGE_STORES, async tx => {
        const current = await readAgain(tx, read, prepared);
        if (!current) return null;

        const updated = { ...current };
        edit(updated, joined);
        return recordChange(tx, current, updated, prepared);
      });
      if (saved) return saved;
    }
  }

  // Setting a flag that is set moves its date. Once joined, that is no change to send

  /**
   * Soft delete a note
   */
  async softDelete(id: string): Promise<void> {
    const now = new Date().toISOString();
    await this.change(id, (note, joined) => {
      if (joined && note.deleted) return;
      rememberServerHash(note);
      note.deleted = true;
      note.deletedAt = now;
    }, false);
  }

  /**
   * Restore a soft-deleted note
   */
  async restore(id: string): Promise<void> {
    await this.change(id, (note, joined) => {
      rememberServerHash(note);
      note.deleted = false;
      note.deletedAt = undefined;
      // Joined, its chain is the deletion's until a server takes the note back
      if (!joined) note.deletionHeld = undefined;
      note.binnedAt = undefined;
    }, false);
  }

  /**
   * Archive a note
   */
  async archive(id: string): Promise<void> {
    const now = new Date().toISOString();
    await this.change(id, (note, joined) => {
      if (joined && note.archived) return;
      note.archived = true;
      note.archivedAt = now;
    });
  }

  /**
   * Unarchive a note
   */
  async unarchive(id: string): Promise<void> {
    await this.change(id, note => {
      note.archived = false;
      note.archivedAt = undefined;
    });
  }

  /**
   * Lock a note (prevent editing)
   */
  async lock(id: string): Promise<void> {
    const now = new Date().toISOString();
    await this.change(id, (note, joined) => {
      if (joined && note.locked) return;
      note.locked = true;
      note.lockedAt = now;
    });
  }

  /**
   * Unlock a note (allow editing)
   */
  async unlock(id: string): Promise<void> {
    await this.change(id, note => {
      note.locked = false;
      note.lockedAt = undefined;
    });
  }

  /**
   * Permanently delete a note, with its history and sync state (records deletion for sync)
   */
  async permanentDelete(id: string): Promise<void> {
    await recordNoteDeletion(id);
  }

  /**
   * Get pending deletions of notes that need to be synced to a server of version 1, which
   * would take that of a search for a note's
   */
  async getPendingDeletions(): Promise<Array<{ id: string; deletedAt: string }>> {
    const db = getDB();
    const all = await db.getAll(STORES.DELETIONS);
    const pending = all.filter((d: DeletionRecord) => !d.synced && d.kind !== 'search');

    // A hard delete removes the note, so a deletion whose note exists again is
    // stale: the note came back from a backup or an import, and sending it would
    // delete the note again, on every device.
    const stillGone = await Promise.all(
      pending.map(async d => (await db.get(STORES.NOTES, d.id)) === undefined)
    );

    return pending
      .filter((_, index) => stillGone[index])
      .map(d => ({ id: d.id, deletedAt: d.deletedAt }));
  }

  /**
   * Mark deletions as synced after successful push
   */
  async markDeletionsSynced(ids: string[]): Promise<void> {
    const db = getDB();
    const tx = db.transaction(STORES.DELETIONS, 'readwrite');

    for (const id of ids) {
      const deletion = await tx.store.get(id);
      if (deletion) {
        deletion.synced = true;
        await tx.store.put(deletion);
      }
    }

    await tx.done;
  }

  /**
   * Stop sending deletions the server refused. The note has a newer edit, and comes
   * back through the next pull.
   */
  async forgetDeletions(ids: string[]): Promise<void> {
    const db = getDB();
    const tx = db.transaction(STORES.DELETIONS, 'readwrite');

    for (const id of ids) {
      await tx.store.delete(id);
    }

    await tx.done;
  }

  /**
   * Clean up old synced deletions (older than 30 days)
   */
  async cleanupOldDeletions(): Promise<number> {
    const db = getDB();
    const thirtyDaysAgo = new Date();
    thirtyDaysAgo.setDate(thirtyDaysAgo.getDate() - 30);
    const cutoff = thirtyDaysAgo.toISOString();

    const all = await db.getAll(STORES.DELETIONS);
    let count = 0;

    const tx = db.transaction(STORES.DELETIONS, 'readwrite');
    for (const deletion of all) {
      if (deletion.synced && deletion.deletedAt < cutoff) {
        await tx.store.delete(deletion.id);
        count++;
      }
    }
    await tx.done;

    return count;
  }

  /**
   * Update note's modified timestamp
   */
  async touch(id: string): Promise<void> {
    await this.change(id, () => {}, false);
  }

  /**
   * Get notes modified after a timestamp (for sync)
   * @deprecated Use getNotesNeedingSync() instead for more reliable sync tracking
   */
  async getModifiedAfter(timestamp: string): Promise<Note[]> {
    const db = getDB();
    const tx = db.transaction(STORES.NOTES, 'readonly');
    const index = tx.store.index('modifiedAt');
    const range = IDBKeyRange.lowerBound(timestamp, true); // Exclude the timestamp itself
    const notes = await index.getAll(range);
    await tx.done;
    return notes;
  }

  /**
   * Get all notes that need to be synced
   * Returns notes that either:
   * - Have needsSync flag set to true (modified locally)
   * - Have never been synced (syncedAt is null/undefined)
   * This ensures notes are never "lost" if needsSync was cleared without successful sync
   */
  async getNotesNeedingSync(): Promise<Note[]> {
    const db = getDB();
    const tx = db.transaction(STORES.NOTES, 'readonly');

    try {
      const allNotes = await tx.store.getAll();
      await tx.done;
      // Include notes with needsSync=true OR notes that have never been synced
      return allNotes.filter(needsPush);
    } catch (error) {
      // Fallback to full scan if index doesn't exist yet (during migration)
      console.warn('[noteRepository] needsSync index not available, using full scan');
      const allNotes = await db.getAll(STORES.NOTES);
      return allNotes.filter(needsPush);
    }
  }

  /**
   * Get notes sorted by modified date (most recent first)
   */
  async getAllActiveByModified(): Promise<Note[]> {
    const db = getDB();
    const notes = await db.getAll(STORES.NOTES);
    return notes
      .filter((note) => !note.deleted)
      .sort((a, b) => compareTimestamps(b.modifiedAt, a.modifiedAt));
  }

  /**
   * Count all active notes
   */
  async countActive(): Promise<number> {
    return this.countWhere((note) => !note.deleted);
  }

  /**
   * Count deleted notes
   */
  async countDeleted(): Promise<number> {
    return this.countWhere((note) => note.deleted);
  }

  /** Count with a cursor, so that counting doesn't hold every note's text at once */
  private async countWhere(matches: (note: Note) => boolean): Promise<number> {
    let count = 0;
    let cursor = await getDB().transaction(STORES.NOTES, 'readonly').store.openCursor();
    while (cursor) {
      if (matches(cursor.value)) count++;
      cursor = await cursor.continue();
    }
    return count;
  }
}

/**
 * Singleton instance
 */
export const noteRepository = new IndexedDBNoteRepository();
