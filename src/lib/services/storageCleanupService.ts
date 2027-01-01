/**
 * Storage cleanup service for finding and removing orphaned/duplicate attachments
 */

import type { Note, NoteSyncMetadata, NoteVersion } from '../types';
import { attachmentRepository } from './attachmentRepository';
import { getDB, STORES, writeTogether } from './db';

export interface StorageStats {
  totalAttachments: number;
  referencedAttachments: number;
  orphanedAttachments: number;
  orphanedIds: string[];
  totalSizeBytes: number;
  orphanedSizeBytes: number;
}

export interface CleanupResult {
  deletedCount: number;
  freedBytes: number;
  errors: string[];
}

/** Every attachment id that a note, a version, or the server's side of a waiting conflict lists, one that a disconnect left too */
function referencedBy(notes: Note[], versions: NoteVersion[], syncStates: Partial<NoteSyncMetadata>[]): Set<string> {
  const lists = [
    ...[...notes, ...versions].map(owner => owner.attachments),
    ...syncStates.flatMap(state => [state.conflictData?.serverAttachments, state.leftConflict?.serverAttachments]),
  ];
  return new Set(lists.flatMap(list => (list ?? []).map(attachment => attachment.id)));
}

/**
 * Collect all attachment IDs still in use, by deleted notes as well
 */
async function getReferencedAttachmentIds(): Promise<Set<string>> {
  const db = getDB();
  return referencedBy(
    await db.getAll(STORES.NOTES),
    await db.getAll(STORES.NOTE_VERSIONS),
    await db.getAll(STORES.SYNC_METADATA)
  );
}

/**
 * Delete the blobs for these attachments, unless something still refers to them. A blob can
 * be shared: combining notes reuses the originals' attachments, and version snapshots keep
 * theirs. Call this after the reference being dropped has been saved, or it will count as
 * still in use. One transaction, so a reference made meanwhile counts too.
 */
export async function deleteUnreferencedAttachments(ids: string[]): Promise<void> {
  if (ids.length === 0) return;

  const stores = [
    STORES.NOTES, STORES.NOTE_VERSIONS, STORES.SYNC_METADATA, STORES.ATTACHMENTS, STORES.THUMBNAILS,
  ];
  try {
    await writeTogether(stores, async tx => {
      const referenced = referencedBy(
        await tx.objectStore(STORES.NOTES).getAll(),
        await tx.objectStore(STORES.NOTE_VERSIONS).getAll(),
        await tx.objectStore(STORES.SYNC_METADATA).getAll()
      );
      for (const id of ids.filter(id => !referenced.has(id))) {
        await tx.objectStore(STORES.ATTACHMENTS).delete(id);
        await tx.objectStore(STORES.THUMBNAILS).delete(id);
      }
    });
  } catch (error) {
    console.error('Failed to delete attachment blobs:', error);
  }
}

/**
 * Get storage statistics including orphaned attachments
 */
export async function getStorageStats(): Promise<StorageStats> {
  const allAttachmentIds = await attachmentRepository.listAllIds();
  const referencedIds = await getReferencedAttachmentIds();

  const orphanedIds: string[] = [];
  for (const id of allAttachmentIds) {
    if (!referencedIds.has(id)) {
      orphanedIds.push(id);
    }
  }

  // Calculate sizes
  let totalSizeBytes = 0;
  let orphanedSizeBytes = 0;

  for (const id of allAttachmentIds) {
    const blob = await attachmentRepository.getBlob(id);
    const thumbnail = await attachmentRepository.getThumbnail(id);
    const size = (blob?.byteLength || 0) + (thumbnail?.byteLength || 0);
    totalSizeBytes += size;

    if (orphanedIds.includes(id)) {
      orphanedSizeBytes += size;
    }
  }

  return {
    totalAttachments: allAttachmentIds.length,
    referencedAttachments: referencedIds.size,
    orphanedAttachments: orphanedIds.length,
    orphanedIds,
    totalSizeBytes,
    orphanedSizeBytes,
  };
}

/**
 * Delete orphaned attachments (not referenced by any note or version)
 */
export async function cleanupOrphanedAttachments(): Promise<CleanupResult> {
  console.log('[StorageCleanup] Starting orphaned attachment cleanup...');

  const stats = await getStorageStats();
  const errors: string[] = [];
  let deletedCount = 0;
  let freedBytes = 0;

  console.log(`[StorageCleanup] Found ${stats.orphanedAttachments} orphaned attachments (${formatBytes(stats.orphanedSizeBytes)})`);

  for (const id of stats.orphanedIds) {
    try {
      // Get size before deleting
      const blob = await attachmentRepository.getBlob(id);
      const thumbnail = await attachmentRepository.getThumbnail(id);
      const size = (blob?.byteLength || 0) + (thumbnail?.byteLength || 0);

      await attachmentRepository.deleteAll(id);
      deletedCount++;
      freedBytes += size;
    } catch (error) {
      const msg = `Failed to delete attachment ${id}: ${error instanceof Error ? error.message : 'Unknown error'}`;
      console.warn(`[StorageCleanup] ${msg}`);
      errors.push(msg);
    }
  }

  console.log(`[StorageCleanup] Cleanup complete: deleted ${deletedCount} attachments, freed ${formatBytes(freedBytes)}`);

  return {
    deletedCount,
    freedBytes,
    errors,
  };
}

/**
 * Format bytes to human-readable string
 */
function formatBytes(bytes: number): string {
  if (bytes === 0) return '0 B';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + ' ' + sizes[i];
}

/**
 * Compute SHA-256 hash of ArrayBuffer
 */
async function computeHash(data: ArrayBuffer): Promise<string> {
  const hashBuffer = await crypto.subtle.digest('SHA-256', data);
  const hashArray = Array.from(new Uint8Array(hashBuffer));
  return hashArray.map(b => b.toString(16).padStart(2, '0')).join('');
}

export interface DuplicateGroup {
  hash: string;
  ids: string[];
  sizeBytes: number;
}

export interface DuplicateStats {
  totalAttachments: number;
  uniqueByContent: number;
  duplicateGroups: DuplicateGroup[];
  potentialSavingsBytes: number;
}

/**
 * Find duplicate attachments by content hash
 * Note: This is computationally expensive for many attachments
 */
export async function findDuplicateAttachments(): Promise<DuplicateStats> {
  console.log('[StorageCleanup] Scanning for duplicate attachments...');

  const allAttachmentIds = await attachmentRepository.listAllIds();
  const hashToIds = new Map<string, { ids: string[]; size: number }>();

  for (const id of allAttachmentIds) {
    const blob = await attachmentRepository.getBlob(id);
    if (blob) {
      const hash = await computeHash(blob);
      const existing = hashToIds.get(hash);
      if (existing) {
        existing.ids.push(id);
      } else {
        hashToIds.set(hash, { ids: [id], size: blob.byteLength });
      }
    }
  }

  const duplicateGroups: DuplicateGroup[] = [];
  let potentialSavingsBytes = 0;

  for (const [hash, { ids, size }] of hashToIds.entries()) {
    if (ids.length > 1) {
      duplicateGroups.push({ hash, ids, sizeBytes: size });
      // We could save (n-1) * size bytes by deduplicating
      potentialSavingsBytes += (ids.length - 1) * size;
    }
  }

  console.log(`[StorageCleanup] Found ${duplicateGroups.length} groups of duplicates, potential savings: ${formatBytes(potentialSavingsBytes)}`);

  return {
    totalAttachments: allAttachmentIds.length,
    uniqueByContent: hashToIds.size,
    duplicateGroups,
    potentialSavingsBytes,
  };
}

export const storageCleanupService = {
  getStorageStats,
  cleanupOrphanedAttachments,
  deleteUnreferencedAttachments,
  findDuplicateAttachments,
};
