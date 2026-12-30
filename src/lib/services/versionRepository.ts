/**
 * Version repository for managing note version history
 * Versions are created during sync events to maintain historical snapshots
 */

import type { Note, NoteVersion } from '../types';
import { getDB, STORES, writeTogether } from './db';
import { sentKey } from './syncRepository';
import { compareTimestamps } from '../utils/timestamps';

interface SnapshotMetadata {
  syncedAt: string;
  reason: 'sync' | 'manual-sync';
}

interface Snapshot {
  /** What there is to store, or null if history already has it */
  version: NoteVersion | null;
  /** The number the note must be saved with, so that its next snapshot has one of its own */
  noteVersion: number;
}

/** Whether a stored version already holds what restoring it is meant to bring back */
function holdsSameContents(version: NoteVersion, note: Note): boolean {
  const same = (held: string[], wanted: string[]) =>
    held.length === wanted.length && held.every((value, index) => value === wanted[index]);
  const ids = (attachments: Note['attachments'] | undefined) => (attachments ?? []).map(a => a.id);

  // Ciphertexts, which change only when what they hold does. Tags are encrypted again
  // when a version is pulled, so one of those can be kept twice, but nothing is lost.
  return version.content === note.content
    && version.syntaxLanguage === note.syntaxLanguage
    && same(version.tags ?? [], note.tags ?? [])
    && same(ids(version.attachments), ids(note.attachments));
}

/** Newest first, always in the same order: two devices can have given one number */
export function byNewest(a: NoteVersion, b: NoteVersion): number {
  return b.version - a.version
    || compareTimestamps(b.createdAt, a.createdAt)
    || compareTimestamps(a.versionKey, b.versionKey);
}

function latestOf(versions: NoteVersion[]): NoteVersion | null {
  return [...versions].sort(byNewest)[0] ?? null;
}

/** The first number from the note's own that none of its stored versions uses */
function firstFreeNumber(note: Note, existing: NoteVersion[]): number {
  const used = new Set(existing.map(version => version.version));
  let number = note.version;
  while (used.has(number)) number++;
  return number;
}

function versionOf(note: Note, number: number, metadata: SnapshotMetadata): NoteVersion {
  return {
    versionKey: `${note.id}:${number}`,
    noteId: note.id,
    version: number,
    createdAt: new Date().toISOString(),
    syncedAt: metadata.syncedAt,
    content: note.content,
    tags: note.tags,
    attachments: note.attachments,
    syntaxLanguage: note.syntaxLanguage,
    wordWrap: note.wordWrap,
    showPreview: note.showPreview,
    color: note.color,
    reason: metadata.reason,
    contentHash: note.contentHash,
    parentHash: note.parentHash,
    extra: note.extra,
  };
}

class VersionRepository {
  /**
   * Create a new version snapshot of a note, skipped if its content is unchanged from
   * the latest version. A stored version is never replaced: if the note's number is
   * taken, the snapshot goes under the next free one.
   */
  async createVersion(note: Note, metadata: SnapshotMetadata): Promise<NoteVersion | null> {
    return this.store(note.id, existing => this.buildVersion(note, metadata, existing));
  }

  /**
   * What `createVersion` would store, given all the note's stored versions. For a caller
   * that writes it in a transaction of its own.
   */
  buildVersion(note: Note, metadata: SnapshotMetadata, existing: NoteVersion[]): NoteVersion | null {
    if (latestOf(existing)?.content === note.content) return null;

    const atSameNumber = existing.find(version => version.version === note.version);
    if (atSameNumber && holdsSameContents(atSameNumber, note)) return null;

    return versionOf(note, firstFreeNumber(note, existing), metadata);
  }

  /**
   * Keep a note as it is now, before something replaces its contents. The caller must
   * save the note with `version` set to the returned `noteVersion`.
   */
  async snapshot(note: Note, metadata: SnapshotMetadata): Promise<Snapshot> {
    let result: Snapshot = { version: null, noteVersion: note.version };
    await this.store(note.id, existing => {
      result = this.buildSnapshot(note, metadata, existing);
      return result.version;
    });
    return result;
  }

  /**
   * What `snapshot` would store, given all the note's stored versions. For a caller that
   * writes it in a transaction of its own.
   */
  buildSnapshot(note: Note, metadata: SnapshotMetadata, existing: NoteVersion[]): Snapshot {
    const number = firstFreeNumber(note, existing);
    if (existing.some(version => holdsSameContents(version, note))) {
      // Often under the note's own number, which it has to leave behind: its contents are
      // about to change, and history marks the version with its number as the current one
      return { version: null, noteVersion: number };
    }

    return { version: versionOf(note, number, metadata), noteVersion: number + 1 };
  }

  /**
   * What to store when the editor leaves a note, or null if the latest version already has
   * its text. The caller must save the note with the version's number. That is always a
   * new one, so the note never shares it with a version that holds something else.
   */
  buildClosingVersion(note: Note, metadata: SnapshotMetadata, existing: NoteVersion[]): NoteVersion | null {
    if (latestOf(existing)?.content === note.content) return null;

    const moved = { ...note, version: (note.version || 0) + 1 };
    return versionOf(moved, firstFreeNumber(moved, existing), metadata);
  }

  /** Read a note's versions and add one in the same transaction, so two writers can't pick the same number */
  private async store(
    noteId: string,
    choose: (existing: NoteVersion[]) => NoteVersion | null
  ): Promise<NoteVersion | null> {
    const tx = getDB().transaction(STORES.NOTE_VERSIONS, 'readwrite');
    const version = choose(await tx.store.index('noteId').getAll(noteId));
    if (version) await tx.store.add(version);
    await tx.done;
    return version;
  }

  /**
   * Store a version pulled from a server, as it came, unless this device has one with its
   * number. Anything left out here would be missing when this device pushes the version again.
   */
  async storeRemoteVersion(version: NoteVersion): Promise<void> {
    await this.store(version.noteId, existing =>
      existing.some(held => held.version === version.version)
        ? null
        : { ...version, versionKey: `${version.noteId}:${version.version}` }
    );
  }

  /** Every stored version of every note, as stored: for backups and storage cleanup */
  async getAll(): Promise<NoteVersion[]> {
    return await getDB().getAll(STORES.NOTE_VERSIONS);
  }

  /**
   * Get all versions for a note, sorted by version number (newest first), and by date
   * where two have the same one
   */
  async getVersionsForNote(noteId: string): Promise<NoteVersion[]> {
    const db = getDB();
    const tx = db.transaction(STORES.NOTE_VERSIONS, 'readonly');
    const versions = await tx.store.index('noteId').getAll(noteId);
    await tx.done;
    return versions.sort(byNewest);
  }

  /**
   * Get a version of a note by its number: the first that `getVersionsForNote` lists, if
   * several have it
   */
  async getVersion(noteId: string, version: number): Promise<NoteVersion | null> {
    return latestOf(await getDB().getAllFromIndex(STORES.NOTE_VERSIONS, 'noteId-version', [noteId, version]));
  }

  /**
   * Get the latest version for a note
   */
  async getLatestVersion(noteId: string): Promise<NoteVersion | null> {
    const versions = await this.getVersionsForNote(noteId);
    return versions[0] || null;
  }

  /**
   * Delete all versions for a note (cascade delete when note is permanently deleted)
   */
  async deleteVersionsForNote(noteId: string): Promise<void> {
    const versions = await this.getVersionsForNote(noteId);
    await writeTogether([STORES.NOTE_VERSIONS, STORES.SEALED_SYNC], async tx => {
      for (const { versionKey } of versions) {
        await tx.objectStore(STORES.NOTE_VERSIONS).delete(versionKey);
        await tx.objectStore(STORES.SEALED_SYNC).delete(sentKey('version', versionKey));
      }
    });
    console.log(`[versionRepository] Deleted ${versions.length} versions for note ${noteId}`);
  }

  /**
   * Count total versions for a note
   */
  async countVersionsForNote(noteId: string): Promise<number> {
    const versions = await this.getVersionsForNote(noteId);
    return versions.length;
  }
}

/**
 * Singleton instance
 */
export const versionRepository = new VersionRepository();
