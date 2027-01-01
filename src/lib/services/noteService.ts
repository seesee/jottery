/**
 * Note service providing CRUD operations with encryption
 * This is the main business logic layer for notes
 */

import type { Note, DecryptedNote, SortOrder, Attachment, NoteVersion } from '../types';
import { DEFAULT_NOTE } from '../types';
import { STORES, writeTogether } from './db';
import { isSameSave, noteRepository } from './noteRepository';
import { attachmentRepository } from './attachmentRepository';
import { attachmentService } from './attachmentService';
import { deleteUnreferencedAttachments } from './storageCleanupService';
import { isKeyedByNumber, versionRepository } from './versionRepository';
import {
  forHistory, keepImported, keepReplaced, NOTE_CHANGE_STORES, prepareChange, prepareReplacing, readAgain, recordChange, recordNew, recordNewOver, recordVersion,
} from './recordChange';
import { cryptoService, encryptStringArray, decryptStringArray } from './crypto';
import { forgetRejectedRemoteRecord, recordDecryptFailure, repairAttachment } from './vaultHealthService';
import { keyManager } from './keyManager';
import {
  ApplicationLockedError,
  AttachmentNotOnNoteError,
  NoteChangedError,
  NoteReadOnlyError,
  NoteUnreadableError,
  NotFoundError,
  VersionAttachmentsMissingError,
} from '../errors';
import { syncToStorage } from './tagConversionService';
import { isJoinedIn, syncRepository } from './syncRepository';
import { backupSchedulerService } from './backupSchedulerService';
import { rewriteAttachmentReferences } from '../utils/attachmentMarkdown';
import { getNoteTitle } from '../utils/noteTitle';
import { localeIncludes, localeSort } from '../utils/stringUtils';
import { asTimestampString, compareTimestamps } from '../utils/timestamps';

/** Attachments that couldn't be had, by id: the server lacks them too, or couldn't be asked */
type MissingAttachments = Map<string, VersionAttachmentsMissingError['reason']>;

/** What restoring a version puts back */
type RestorableContents = Pick<Note, 'content' | 'tags' | 'attachments' | 'syntaxLanguage' | 'wordWrap'>;

/** What a save can change */
interface NoteUpdates {
  content?: string;
  tags?: string[];
  attachments?: Attachment[];
  pinned?: boolean;
  wordWrap?: boolean;
  syntaxLanguage?: string;
  showPreview?: boolean;
  color?: string; // Semantic color name (or undefined to remove)
}

/** What a new note can be given besides its text and tags */
interface NewNoteOptions {
  id?: string; // Optional: preserve ID during import
  createdAt?: string;
  modifiedAt?: string;
  pinned?: boolean;
  locked?: boolean;
  lockedAt?: string;
  archived?: boolean;
  archivedAt?: string; // Otherwise modifiedAt, or now
  wordWrap?: boolean;
  syntaxLanguage?: string;
  showPreview?: boolean;
  color?: string; // Semantic color name (e.g., 'red', 'blue')
  attachments?: Attachment[];
  extra?: string; // Of the note it is a copy of, as stored
}

/** The note a save was made from, as the caller loaded it */
export interface NoteBasis {
  contentHash?: string;
  attachmentIds: string[];
}

/** How many times a list refresh reads the notes, at most */
const MAX_LIST_READS = 5;

/** A note's attachment ids. One from an older import can have no list. */
const attachmentIdsOf = (note: Pick<Note | NoteVersion, 'attachments'>): string[] => (note.attachments ?? []).map(a => a.id);

/** Whether a stored note is still the one a save was made from. Order isn't a change, as in the hash. */
function isBasis(note: Note, basedOn: NoteBasis): boolean {
  const ids = attachmentIdsOf(note).sort();
  const basis = [...basedOn.attachmentIds].sort();
  return note.contentHash === basedOn.contentHash
    && ids.length === basis.length
    && ids.every((id, index) => id === basis[index]);
}

/**
 * Note service class
 */
class NoteService {
  /**
   * Create a new note
   */
  async createNote(content: string, tags: string[] = [], options?: NewNoteOptions): Promise<Note> {
    const createdNote = await recordNew(await this.buildNote(content, tags, options));

    // Notify backup scheduler of note creation (fire and forget)
    backupSchedulerService.onNoteUpdated().catch(() => {});

    return createdNote;
  }

  /** A new note, encrypted, without a hash or token: storing it gives it one */
  async buildNote(content: string, tags: string[], options?: NewNoteOptions): Promise<Note> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const now = new Date().toISOString();
    const id = options?.id || cryptoService.generateUUID();

    // Encrypt content and tags
    const encryptedContent = await cryptoService.encryptText(content, masterKey.key);
    const encryptedTags = await encryptStringArray(tags, masterKey.key);

    return {
      ...DEFAULT_NOTE,
      id,
      createdAt: options?.createdAt || now,
      modifiedAt: options?.modifiedAt || now,
      pinned: options?.pinned || false,
      locked: options?.locked || false,
      ...(options?.lockedAt && { lockedAt: options.lockedAt }),
      archived: options?.archived || false,
      archivedAt: options?.archived ? (options.archivedAt ?? options.modifiedAt ?? now) : undefined,
      wordWrap: options?.wordWrap ?? true,
      syntaxLanguage: options?.syntaxLanguage || 'markdown',
      showPreview: options?.showPreview ?? false,
      color: options?.color,
      content: JSON.stringify(encryptedContent),
      tags: [JSON.stringify(encryptedTags)],
      attachments: options?.attachments || [],
      ...(options?.extra && { extra: options.extra }),
      // Hash chain fields - new notes start with no parent
      parentHash: null,
      hashChain: [],
    };
  }

  /**
   * Put new contents in place of a note's, as an import does: all of what the note held
   * goes into its history, unless that has it, and so do the new contents, as the next edit
   * may be another device's. The note comes out of the bin. Not a locked one, nor one
   * whose text can't be read, which stay as they are.
   *
   * The result is a new note under the old id, which knows no sync of the old one. Once this
   * device has joined a sealed account it is a change to the note instead, which other
   * devices can follow, and what this client doesn't know about the note stays.
   *
   * @returns The files that something else may still name, or nothing. The caller looks, once
   *   for all that it replaces, as that reads the whole vault.
   */
  async replaceNote(id: string, content: string, tags: string[], options: NewNoteOptions): Promise<string[]> {
    const freed = await this.storeOver(await this.buildNote(content, tags, { ...options, id }));

    // Notify backup scheduler of note update (fire and forget)
    backupSchedulerService.onNoteUpdated().catch(() => {});

    return freed;
  }

  private async storeOver(replacement: Note): Promise<string[]> {
    const { id } = replacement;
    for (;;) {
      const joined = await syncRepository.isJoined();
      const read = await noteRepository.getById(id);
      if (!read) {
        await recordNew(replacement);
        return [];
      }
      if (read.locked) throw new NoteReadOnlyError(id);

      if (!joined) {
        if (await recordNewOver(read, replacement)) return [];
        continue;
      }

      const { contentHash: _hash, parentHash: _parent, hashChain: _chain, version: _version, ...contents } = replacement;
      const change = { deletedAt: undefined, binnedAt: undefined, lockedAt: undefined, ...contents };
      const prepared = await prepareChange(read, { ...read, ...change }, { joined });
      const replacing = await prepareReplacing(read, { ...read, ...change });
      const note = await writeTogether(NOTE_CHANGE_STORES, async tx => {
        const current = await readAgain(tx, read, prepared);
        const updated: Note | null = current && { ...current, ...change };
        if (!current || !updated || !(await keepReplaced(tx, forHistory(current, prepared), updated, replacing, joined))) return null;
        return keepImported(tx, await recordChange(tx, current, updated, prepared, replacement.modifiedAt), replacing, joined);
      });
      if (note) return attachmentIdsOf(read);
    }
  }

  /**
   * Get a decrypted note by ID
   */
  async getNote(id: string): Promise<DecryptedNote | null> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const note = await noteRepository.getById(id);
    if (!note) {
      return null;
    }

    return await this.decryptNote(note, masterKey.key);
  }

  /**
   * Get all active notes (decrypted)
   */
  async getAllNotes(sortOrder: SortOrder = 'recent'): Promise<DecryptedNote[]> {
    return this.decryptAndSort(await noteRepository.getAllActive(), sortOrder);
  }

  /**
   * Get everything the note list and search hold, which includes archived notes.
   * This is what the first load puts in the store, so a refresh has to use it too,
   * or the Archive view empties and archived notes drop out of search.
   */
  async getNotesForList(sortOrder: SortOrder = 'recent'): Promise<DecryptedNote[]> {
    const held = new Map<string, { stored: Note; decrypted: DecryptedNote | null }>();

    // Decrypting takes a while, and an editor saving from a copy older than storage would
    // undo what was saved meanwhile. So read again until nothing has changed. The last
    // wait is then for storage: a caller that uses the list at once has it as stored.
    // Notes that never stop changing must not hold up the list, so there is a limit, and
    // past it a note saved during the last pass is listed as it was just before.
    for (let reads = 1; ; reads++) {
      const stored = await noteRepository.getAllNonDeleted();
      const masterKey = keyManager.getMasterKey();
      if (!masterKey) {
        throw new ApplicationLockedError();
      }

      const stale = stored.filter(note => {
        const copy = held.get(note.id);
        return !copy || !isSameSave(copy.stored, note);
      });
      const redone = await this.decryptReadable(stale, masterKey.key);
      stale.forEach((note, i) => held.set(note.id, { stored: note, decrypted: redone[i] }));

      if (stale.length === 0 || reads === MAX_LIST_READS) {
        const decrypted = stored.map(note => held.get(note.id)?.decrypted);
        return this.sortNotes(decrypted.filter(note => !!note), sortOrder);
      }
    }
  }

  private async decryptAndSort(notes: Note[], sortOrder: SortOrder): Promise<DecryptedNote[]> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const decrypted = await this.decryptReadable(notes, masterKey.key);
    return this.sortNotes(decrypted.filter(note => !!note), sortOrder);
  }

  /** Decrypt notes, with null in the place of each that can't be, which is recorded */
  private async decryptReadable(notes: Note[], key: CryptoKey): Promise<(DecryptedNote | null)[]> {
    const results = await Promise.allSettled(notes.map(note => this.decryptNote(note, key)));
    return results.map((result, i) => {
      if (result.status === 'fulfilled') return result.value;

      console.error('[NoteService] Skipping undecryptable note:', result.reason);
      recordDecryptFailure(notes[i], result.reason);
      return null;
    });
  }

  /**
   * Get all active notes with batched decryption for better perceived performance
   * Decrypts first batch immediately, then continues in background
   * @param sortOrder - How to sort notes
   * @param batchSize - Number of notes in first batch (default: 50)
   * @param onProgress - Callback for subsequent batches
   * @param onComplete - Called once background decryption has finished (or when
   *   there was nothing left to decrypt). This is the reliable completion signal:
   *   callers must not infer completion by comparing note counts, because notes
   *   that fail to decrypt are skipped and would make counts never match.
   * @returns First batch of decrypted notes
   */
  async getAllNotesBatched(
    sortOrder: SortOrder = 'recent',
    batchSize: number = 50,
    onProgress?: (notes: DecryptedNote[]) => void,
    onComplete?: () => void
  ): Promise<DecryptedNote[]> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    // Get all non-deleted notes (includes archived for filtering)
    const notes = await noteRepository.getAllNonDeleted();

    // Sort encrypted notes first (by metadata) to maintain correct order
    const sortedNotes = this.sortEncryptedNotes(notes, sortOrder);

    // Decrypt first batch immediately (skip notes that fail to decrypt)
    const firstBatch = sortedNotes.slice(0, batchSize);
    const firstResults = await Promise.allSettled(
      firstBatch.map(note => this.decryptNote(note, masterKey.key))
    );
    const firstDecrypted: DecryptedNote[] = [];
    firstResults.forEach((result, i) => {
      if (result.status === 'fulfilled') {
        firstDecrypted.push(result.value);
      } else {
        console.error('[NoteService] Skipping undecryptable note:', result.reason);
        recordDecryptFailure(firstBatch[i], result.reason);
      }
    });

    // Decrypt remaining batches in background
    if (sortedNotes.length > batchSize && onProgress) {
      // Don't await - let this run in background
      this.decryptRemainingBatches(
        sortedNotes.slice(batchSize),
        masterKey.key,
        batchSize,
        onProgress
      )
        .catch(error => console.error('[NoteService] Background batch decryption failed:', error))
        .finally(() => onComplete?.());
    } else {
      onComplete?.();
    }

    return firstDecrypted;
  }

  /**
   * Decrypt remaining notes in batches (runs in background)
   */
  private async decryptRemainingBatches(
    notes: Note[],
    key: CryptoKey,
    batchSize: number,
    onProgress: (notes: DecryptedNote[]) => void
  ): Promise<void> {
    const totalBatches = Math.ceil(notes.length / batchSize);

    for (let i = 0; i < totalBatches; i++) {
      const start = i * batchSize;
      const end = Math.min(start + batchSize, notes.length);
      const batch = notes.slice(start, end);

      const results = await Promise.allSettled(
        batch.map(note => this.decryptNote(note, key))
      );
      const decrypted: DecryptedNote[] = [];
      results.forEach((result, j) => {
        if (result.status === 'fulfilled') {
          decrypted.push(result.value);
        } else {
          console.error(`[NoteService] Skipping undecryptable note in batch ${i + 1}/${totalBatches}:`, result.reason);
          recordDecryptFailure(batch[j], result.reason);
        }
      });

      if (decrypted.length > 0) {
        onProgress(decrypted);
      }

      // Small delay between batches to avoid blocking UI
      await new Promise(resolve => setTimeout(resolve, 10));
    }
  }

  /**
   * Sort encrypted notes by metadata (for batched decryption)
   */
  private sortEncryptedNotes(notes: Note[], sortOrder: SortOrder): Note[] {
    const sorted = [...notes];

    // Separate pinned and unpinned
    const pinned = sorted.filter(n => n.pinned);
    const unpinned = sorted.filter(n => !n.pinned);

    // Sort each group by metadata
    const sortFn = this.getEncryptedSortFunction(sortOrder);
    pinned.sort(sortFn);
    unpinned.sort(sortFn);

    // Pinned notes always come first
    return [...pinned, ...unpinned];
  }

  /**
   * Get sort function for encrypted notes (uses metadata only)
   */
  private getEncryptedSortFunction(sortOrder: SortOrder) {
    switch (sortOrder) {
      case 'recent':
        return (a: Note, b: Note) => compareTimestamps(b.modifiedAt, a.modifiedAt);
      case 'oldest':
        return (a: Note, b: Note) => compareTimestamps(a.modifiedAt, b.modifiedAt);
      case 'created':
        return (a: Note, b: Note) => compareTimestamps(b.createdAt, a.createdAt);
      case 'alpha':
        // For alpha sort, we need decrypted content, so just use modified for now
        // The final sort will happen after all notes are decrypted
        return (a: Note, b: Note) => compareTimestamps(b.modifiedAt, a.modifiedAt);
      default:
        return (a: Note, b: Note) => compareTimestamps(b.modifiedAt, a.modifiedAt);
    }
  }

  /**
   * Get pinned notes (decrypted)
   */
  async getPinnedNotes(): Promise<DecryptedNote[]> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const notes = await noteRepository.getPinned();
    const results = await Promise.allSettled(
      notes.map(note => this.decryptNote(note, masterKey.key))
    );
    const decrypted: DecryptedNote[] = [];
    for (const result of results) {
      if (result.status === 'fulfilled') {
        decrypted.push(result.value);
      } else {
        console.error('[NoteService] Skipping undecryptable pinned note:', result.reason);
      }
    }
    return decrypted;
  }

  /**
   * Update note content and/or tags
   *
   * The note is read and written in one transaction. IndexedDB closes a transaction that
   * waits for anything but its own requests, so everything is encrypted beforehand, and
   * again if another save lands meanwhile.
   *
   * Updates that change nothing write nothing: a note marked as changed outlasts its
   * deletion on another device.
   *
   * @param basedOn - The note as the caller loaded it. If the stored note's attachments or
   *   hash differ, this throws `NoteChangedError`, and if its text can't be read any more
   *   `NoteUnreadableError`, and writes nothing. Without it, the updates replace whatever
   *   is stored.
   */
  async updateNote(id: string, updates: NoteUpdates, basedOn?: NoteBasis): Promise<Note> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    for (;;) {
      const joined = await syncRepository.isJoined();
      const read = await noteRepository.getById(id);
      if (!read) {
        throw new NotFoundError('Note', id);
      }
      if (basedOn && !isBasis(read, basedOn)) {
        throw new NoteChangedError(id);
      }

      const changes = await this.prepareChanges(read, updates, masterKey.key, basedOn !== undefined);
      if (Object.keys(changes).length === 0) return read;
      const prepared = await prepareChange(read, { ...read, ...changes }, { joined });

      const note = await writeTogether(NOTE_CHANGE_STORES, async tx => {
        const current = await readAgain(tx, read, prepared);
        if (!current) return null;

        // From the note as it is now: a sync may have recorded something since it was read
        const updated: Note = { ...current, ...changes };

        // Before the first edit, keep the note as it was created, so it can be restored
        if (current.version === 0 && prepared.isChange) {
          updated.version = 1;
          const versions = tx.objectStore(STORES.NOTE_VERSIONS);
          const existing = await versions.index('noteId').getAll(id);
          const source = forHistory(current, prepared);
          // Another device's can have the number 0 too
          const isKept = existing.some(version =>
            isKeyedByNumber(version) ? version.version === 0 : version.contentHash === source.contentHash);
          if (!isKept) {
            const original = versionRepository.buildVersion(
              source,
              { syncedAt: current.syncedAt || new Date().toISOString(), reason: 'manual-sync', joined },
              existing
            );
            if (original) {
              await versions.add(original);
              // Past the number it got, or history would show it as the current one
              updated.version = original.version + 1;
            }
          }
        }

        // modifiedAt moves for any change (content or UI state) so it syncs properly
        return recordChange(tx, current, updated, prepared);
      });
      if (!note) continue;

      // After the save, so this note's old reference no longer counts. `read` listed what
      // the note did when it was written over.
      const kept = new Set(attachmentIdsOf(note));
      await deleteUnreferencedAttachments(attachmentIdsOf(read).filter(a => !kept.has(a)));

      // Notify backup scheduler of note update (fire and forget)
      backupSchedulerService.onNoteUpdated().catch(() => {});

      return note;
    }
  }

  /** The fields of a note that these updates change, encrypted. Empty if they change nothing. */
  private async prepareChanges(note: Note, updates: NoteUpdates, key: CryptoKey, mustBeReadable: boolean): Promise<Partial<Note>> {
    const changes: Partial<Note> = {};

    // Decrypt current content to compare
    let currentContent = '';
    let currentTags: string[] = [];
    let isTextRead = false;
    try {
      currentContent = await cryptoService.decryptText(JSON.parse(note.content), key);
      isTextRead = true;

      if (note.tags.length > 0 && note.tags[0]) {
        currentTags = await decryptStringArray(JSON.parse(note.tags[0]), key);
      }
    } catch (error) {
      if (mustBeReadable && !isTextRead) {
        throw new NoteUnreadableError(note.id, error instanceof Error ? error : undefined);
      }
      console.error('Failed to decrypt current note for comparison:', error);
    }

    if (updates.content !== undefined && updates.content !== currentContent) {
      changes.content = JSON.stringify(await cryptoService.encryptText(updates.content, key));
    }

    if (updates.tags !== undefined) {
      const tagsChanged =
        updates.tags.length !== currentTags.length ||
        updates.tags.some((tag, i) => tag !== currentTags[i]);

      if (tagsChanged) {
        changes.tags = [JSON.stringify(await encryptStringArray(updates.tags, key))];
      }
    }

    if (updates.attachments !== undefined) {
      const oldAttachmentIds = new Set(attachmentIdsOf(note));
      const newAttachmentIds = new Set(updates.attachments.map(a => a.id));
      const attachmentsChanged =
        oldAttachmentIds.size !== newAttachmentIds.size ||
        [...oldAttachmentIds].some(id => !newAttachmentIds.has(id));

      if (attachmentsChanged) {
        changes.attachments = updates.attachments;
      }
    }

    // The one place this is enforced: read-only is otherwise only a matter of which
    // controls the UI shows. A save that changes nothing, such as an autosave, is fine.
    if (Object.keys(changes).length > 0 && (note.locked || note.archived)) {
      throw new NoteReadOnlyError(note.id);
    }

    // The rest is UI state, which should sync too
    if (updates.pinned !== undefined && updates.pinned !== note.pinned) {
      changes.pinned = updates.pinned;
    }
    if (updates.wordWrap !== undefined && updates.wordWrap !== note.wordWrap) {
      changes.wordWrap = updates.wordWrap;
    }
    if (updates.syntaxLanguage !== undefined && updates.syntaxLanguage !== note.syntaxLanguage) {
      changes.syntaxLanguage = updates.syntaxLanguage;
    }
    if (updates.showPreview !== undefined && updates.showPreview !== note.showPreview) {
      changes.showPreview = updates.showPreview;
    }
    // An empty string removes the colour, as undefined does
    if ('color' in updates && (updates.color || undefined) !== (note.color || undefined)) {
      changes.color = updates.color || undefined;
    }

    return changes;
  }

  /**
   * Put a new file in place of one of a note's attachments, under a new id, and move the
   * references in its text to that id. The note as it was goes into history, so the old
   * file is kept.
   *
   * One transaction, so it all happens or none does. IndexedDB closes a transaction that
   * waits for anything but its own requests, so everything is encrypted beforehand. If the
   * note has changed by then, this throws `NoteChangedError`.
   */
  async replaceAttachment(
    noteId: string,
    oldAttachmentId: string,
    file: File
  ): Promise<{ note: Note; attachment: Attachment }> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const read = await this.getEditableNote(noteId);
    if (!read.attachments.some(a => a.id === oldAttachmentId)) {
      throw new AttachmentNotOnNoteError(noteId, oldAttachmentId);
    }

    const { attachment, blob, thumbnail } = await attachmentService.prepareAttachment(file);
    const text = rewriteAttachmentReferences(
      await cryptoService.decryptText(JSON.parse(read.content), masterKey.key),
      new Map([[oldAttachmentId, attachment.id]])
    );
    const swapped = {
      content: JSON.stringify(await cryptoService.encryptText(text, masterKey.key)),
      attachments: read.attachments.map(a => (a.id === oldAttachmentId ? attachment : a)),
    };
    const stores = [...NOTE_CHANGE_STORES, STORES.ATTACHMENTS, STORES.THUMBNAILS];
    for (;;) {
      const joined = await syncRepository.isJoined();
      const prepared = await prepareChange(read, { ...read, ...swapped }, { joined });

      const note = await writeTogether(stores, async tx => {
        if (await isJoinedIn(tx) !== joined) return null;
        const current = await tx.objectStore(STORES.NOTES).get(noteId);
        // The text as well, for a note from before there were hashes. The bin isn't hashed.
        if (!current || current.deleted || current.contentHash !== read.contentHash || current.content !== read.content) {
          throw new NoteChangedError(noteId);
        }

        const versions = tx.objectStore(STORES.NOTE_VERSIONS);
        const { version, noteVersion } = versionRepository.buildSnapshot(
          forHistory(current, prepared),
          { syncedAt: current.syncedAt || new Date().toISOString(), reason: 'manual-sync', joined },
          await versions.index('noteId').getAll(noteId)
        );
        if (version) {
          await versions.add(version);
        }

        await tx.objectStore(STORES.ATTACHMENTS).put(blob, attachment.id);
        if (thumbnail) {
          await tx.objectStore(STORES.THUMBNAILS).put(thumbnail, attachment.id);
        }

        // From the note as it is now: a sync may have recorded something since it was read
        return recordChange(tx, current, { ...current, ...swapped, version: noteVersion }, prepared);
      });
      if (!note) continue;

      // Notify backup scheduler of note update (fire and forget)
      backupSchedulerService.onNoteUpdated().catch(() => {});

      return { note, attachment };
    }
  }

  /**
   * Keep a note in history as the editor leaves it, unless the latest version already has
   * its text. The note takes the number its version was stored under.
   */
  async keepClosingVersion(noteId: string): Promise<void> {
    await recordVersion(noteId, (note, existing, joined) => versionRepository.buildClosingVersion(
      note, { syncedAt: new Date().toISOString(), reason: 'manual-sync', joined }, existing
    ));
  }

  /**
   * Fetch the attachments of a version that this device lacks.
   * @returns Those that couldn't be had, by id, with the reason
   */
  private async fetchVersionAttachments(version: Pick<Note, 'attachments'>): Promise<MissingAttachments> {
    const missing: MissingAttachments = new Map();
    for (const attachment of version.attachments ?? []) {
      if (await attachmentRepository.getBlob(attachment.data)) continue;

      const result = await repairAttachment(attachment.id);
      if (await attachmentRepository.getBlob(attachment.data)) continue;
      missing.set(attachment.id, result === 'failed' ? 'unreachable' : 'not-on-server');
    }
    return missing;
  }

  /**
   * Throw `VersionAttachmentsMissingError` if a restore would add a missing attachment to
   * the note. One the note lists already is no reason to refuse: a file lost for good
   * would otherwise keep every earlier text out of reach.
   */
  private refuseNewlyMissing(note: Note, missing: MissingAttachments): void {
    const listed = new Set(note.attachments.map(attachment => attachment.id));
    const reasons = [...missing].filter(([id]) => !listed.has(id)).map(([, reason]) => reason);
    if (reasons.length === 0) return;

    const reason = reasons.includes('not-on-server') ? 'not-on-server' : 'unreachable';
    throw new VersionAttachmentsMissingError(reasons.filter(r => r === reason).length, reason);
  }

  /** A note whose contents may be replaced: not in the bin, locked or archived */
  private async getEditableNote(id: string): Promise<Note> {
    const note = await noteRepository.getById(id);
    if (!note || note.deleted) {
      throw new NotFoundError('Note', id);
    }
    if (note.locked || note.archived) {
      throw new NoteReadOnlyError(id);
    }
    return note;
  }

  /**
   * Put a note back to a version in its history, and keep the note as it was there.
   * If this is refused, neither the note nor its history has changed.
   * @param versionKey - The version's own id, as two can have one number
   */
  async restoreNoteVersion(noteId: string, versionKey: string): Promise<Note> {
    if (!keyManager.getMasterKey()) {
      throw new ApplicationLockedError();
    }

    const stored = await versionRepository.getByKey(versionKey);
    if (stored?.noteId !== noteId) {
      throw new NotFoundError('Version', versionKey);
    }

    await this.getEditableNote(noteId);
    const missing = await this.fetchVersionAttachments(stored);

    return await this.writeVersion(noteId, stored, missing, 'keep-current');
  }

  /**
   * Replace a note's contents with a version's, unless that would add an attachment that
   * can't be had. This keeps nothing of the note as it was: `restoreNoteVersion` does.
   * @param noteVersion - The number `versionRepository.snapshot` gave when it kept the
   *   note's current state. Saved with the note, so its next snapshot has a free number.
   */
  async restoreVersion(id: string, version: RestorableContents, noteVersion?: number): Promise<Note> {
    if (!keyManager.getMasterKey()) {
      throw new ApplicationLockedError();
    }

    const missing = await this.fetchVersionAttachments(version);
    return await this.writeVersion(id, version, missing, noteVersion);
  }

  /**
   * The write of a restore. It counts as a new change: without a new hash, other devices
   * would treat the note as identical and keep what they have, and a later edit there
   * would undo the restore.
   *
   * A save that lands meanwhile is what the restore then replaces, so that history keeps it.
   * @param numbering - 'keep-current' puts the note as it was in its history, in the same
   *   transaction. Otherwise the number to save the note with, if it is to have a new one.
   */
  private async writeVersion(
    id: string,
    version: RestorableContents,
    missing: MissingAttachments,
    numbering?: 'keep-current' | number
  ): Promise<Note> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const contents = {
      content: version.content,
      // Versions pulled by older clients can hold the sync format
      tags: await syncToStorage(version.tags, masterKey.key),
      attachments: version.attachments,
      syntaxLanguage: version.syntaxLanguage,
      wordWrap: version.wordWrap,
    };

    for (;;) {
      const joined = await syncRepository.isJoined();
      // Read here, as the note may have been edited or locked while its files were fetched
      const read = await this.getEditableNote(id);
      this.refuseNewlyMissing(read, missing);
      const prepared = await prepareChange(read, { ...read, ...contents }, { joined });
      if (!prepared.isChange) return read;

      const saved = await writeTogether(NOTE_CHANGE_STORES, async tx => {
        const current = await readAgain(tx, read, prepared);
        if (!current) return null;

        const updated: Note = { ...current, ...contents };
        if (numbering === 'keep-current') {
          const versions = tx.objectStore(STORES.NOTE_VERSIONS);
          const snapshot = versionRepository.buildSnapshot(
            forHistory(current, prepared),
            { syncedAt: new Date().toISOString(), reason: 'manual-sync', joined },
            await versions.index('noteId').getAll(id)
          );
          if (snapshot.version) await versions.add(snapshot.version);
          updated.version = snapshot.noteVersion;
        } else if (numbering !== undefined) {
          updated.version = numbering;
        }

        return recordChange(tx, current, updated, prepared);
      });
      if (saved) return saved;
    }
  }

  /**
   * Toggle pin status
   */
  async togglePin(id: string): Promise<Note> {
    return await noteRepository.change(id, note => { note.pinned = !note.pinned; });
  }

  /**
   * Soft delete a note
   */
  async deleteNote(id: string): Promise<void> {
    console.log('[noteService] deleteNote called with ID:', id);
    await noteRepository.softDelete(id);
    console.log('[noteService] deleteNote completed');
  }

  /**
   * Restore a deleted note
   */
  async restoreNote(id: string): Promise<void> {
    await noteRepository.restore(id);
  }

  /**
   * Archive a note
   */
  async archiveNote(id: string): Promise<void> {
    await noteRepository.archive(id);
  }

  /**
   * Unarchive a note
   */
  async unarchiveNote(id: string): Promise<void> {
    await noteRepository.unarchive(id);
  }

  /**
   * Lock a note (prevent editing)
   */
  async lockNote(id: string): Promise<void> {
    await noteRepository.lock(id);
  }

  /**
   * Unlock a note (allow editing)
   */
  async unlockNote(id: string): Promise<void> {
    await noteRepository.unlock(id);
  }

  /**
   * Get archived notes
   */
  async getArchivedNotes(): Promise<DecryptedNote[]> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const notes = await noteRepository.getArchived();
    const results = await Promise.allSettled(
      notes.map(note => this.decryptNote(note, masterKey.key))
    );
    const decrypted: DecryptedNote[] = [];
    for (const result of results) {
      if (result.status === 'fulfilled') {
        decrypted.push(result.value);
      } else {
        console.error('[NoteService] Skipping undecryptable archived note:', result.reason);
      }
    }
    return decrypted;
  }

  /**
   * Duplicate an existing note
   * Creates a copy with new ID and timestamps, preserving all content and settings.
   * Attachments are copied too, and the copy's text points at them, so the two notes
   * can be deleted independently.
   */
  async duplicateNote(id: string): Promise<Note> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    // Get the original note (decrypted)
    const original = await this.getNote(id);
    if (!original) {
      throw new NotFoundError('Note', id);
    }

    const attachments = await attachmentService.copyAttachments(original.attachments, repairAttachment);
    const content = original.attachments.reduce(
      (text, attachment, index) => text.replaceAll(`attachment:${attachment.id}`, `attachment:${attachments[index].id}`),
      original.content
    );

    // Create a new note with the same content and settings
    return await this.createNote(content, original.tags, {
      pinned: false, // Don't duplicate pinned status
      wordWrap: original.wordWrap,
      syntaxLanguage: original.syntaxLanguage,
      showPreview: original.showPreview,
      color: original.color,
      attachments,
      extra: original.extra,
    });
  }

  /**
   * Permanently delete a note and its attachments
   */
  async permanentlyDeleteNote(id: string): Promise<void> {
    await this.deleteForGood(id, false);
  }

  private async deleteForGood(id: string, isPurge: boolean): Promise<boolean> {
    const note = await noteRepository.getById(id);
    const versions = await versionRepository.getVersionsForNote(id);
    // The other side of a conflict that it waits in goes with it, and has files too
    const theirs = (await syncRepository.getNoteSyncMetadata(id))?.conflictData?.serverAttachments ?? [];

    // With its versions, which can't be reached once the note has gone, and which would
    // keep its attachments in use for good
    if (!await noteRepository.permanentDelete(id, { isPurge })) return false;
    forgetRejectedRemoteRecord('note', id);

    await deleteUnreferencedAttachments([...[...(note ? [note] : []), ...versions].flatMap(attachmentIdsOf), ...theirs.map(file => file.id)]);
    return true;
  }

  /**
   * Get deleted notes (recycle bin)
   */
  async getDeletedNotes(): Promise<DecryptedNote[]> {
    const masterKey = keyManager.getMasterKey();
    if (!masterKey) {
      throw new ApplicationLockedError();
    }

    const notes = await noteRepository.getDeleted();
    const results = await Promise.allSettled(
      notes.map(note => this.decryptNote(note, masterKey.key))
    );
    const decrypted: DecryptedNote[] = [];
    for (const result of results) {
      if (result.status === 'fulfilled') {
        decrypted.push(result.value);
      } else {
        console.error('[NoteService] Skipping undecryptable deleted note:', result.reason);
      }
    }
    return decrypted;
  }

  /**
   * Purge notes that have been in the bin on this device for the given number of days.
   *
   * The time is this device's own. deletedAt can come from a server, which could then
   * have a note purged at the next unlock without it ever sitting in the bin. So a
   * note's time starts when this first finds it there, and a note already in the bin
   * gets its full time.
   *
   * None goes while this device joins a sealed account: the next unlock does it.
   */
  async purgeOldDeletedNotes(daysOld: number = 30): Promise<number> {
    const now = new Date();
    const cutoff = now.getTime() - daysOld * 24 * 60 * 60 * 1000;

    let purgedCount = 0;
    for (const note of await noteRepository.getDeleted()) {
      if (!note.binnedAt) {
        await noteRepository.amend(note.id, stored => { stored.binnedAt ??= now.toISOString(); });
      } else if (Date.parse(note.binnedAt) < cutoff) {
        if (await this.deleteForGood(note.id, true)) purgedCount++;
      }
    }

    return purgedCount;
  }

  /**
   * Search notes by content or tags
   */
  async searchNotes(query: string): Promise<DecryptedNote[]> {
    const allNotes = await this.getAllNotes();

    return allNotes.filter(note => {
      const contentMatch = localeIncludes(note.content, query);
      const tagsMatch = note.tags.some(tag =>
        localeIncludes(tag, query)
      );
      return contentMatch || tagsMatch;
    });
  }

  /**
   * Get notes statistics
   */
  async getStats(): Promise<{
    total: number;
    active: number;
    deleted: number;
    pinned: number;
  }> {
    const [active, deleted, pinned] = await Promise.all([
      noteRepository.countActive(),
      noteRepository.countDeleted(),
      noteRepository.getPinned().then(notes => notes.length),
    ]);

    return {
      total: active + deleted,
      active,
      deleted,
      pinned,
    };
  }

  /**
   * Decrypt a note (private helper)
   */
  private async decryptNote(note: Note, key: CryptoKey): Promise<DecryptedNote> {
    try {
      const encryptedContent = JSON.parse(note.content);
      const content = await cryptoService.decryptText(encryptedContent, key);

      let tags: string[] = [];

      // Defensive check: ensure note.tags is an array
      if (!Array.isArray(note.tags)) {
        console.error(`[NoteService] Note ${note.id} has invalid tags type:`, typeof note.tags, note.tags);
        // Force it to be an empty array
        note.tags = [];
      }

      if (note.tags.length > 0) {
        try {
          // Check format: single blob (length 1) vs individual tags (length > 1)
          if (note.tags.length === 1) {
            // NEW FORMAT: Single encrypted blob containing all tags
            const encryptedTags = JSON.parse(note.tags[0]);
            const decryptedTags = await decryptStringArray(encryptedTags, key);

            // Defensive check: ensure decrypted tags is an array
            // (handles edge cases from malformed data or format mismatches)
            if (!Array.isArray(decryptedTags)) {
              console.warn(`[NoteService] Note ${note.id} decrypted tags is not an array:`, typeof decryptedTags);
              // Try to salvage: if it's a non-empty string, wrap in array
              const tagsValue = decryptedTags as unknown;
              if (typeof tagsValue === 'string' && (tagsValue as string).trim()) {
                tags = [(tagsValue as string).trim()];
              } else {
                tags = [];
              }
            } else {
              tags = decryptedTags;
            }
          } else {
            // OLD/TUI FORMAT: Multiple individually encrypted tags (from before conversion was added)
            const decryptedTags: string[] = [];

            for (let i = 0; i < note.tags.length; i++) {
              try {
                const encryptedTag = JSON.parse(note.tags[i]);
                const tagJson = await cryptoService.decryptText(encryptedTag, key);
                const tag = JSON.parse(tagJson);

                if (typeof tag === 'string' && tag.trim().length > 0) {
                  decryptedTags.push(tag);
                }
              } catch (error) {
                console.error(`[NoteService] Note ${note.id} failed to decrypt tag[${i}]:`, error);
              }
            }

            tags = decryptedTags;
          }
        } catch (error) {
          console.error(`[NoteService] Failed to decrypt tags for note ${note.id}:`, error);
          tags = [];
        }
      }

      // A bad value in a stored note must not break the list, which is the only way
      // to reach the note. Tags and dates from older imports can be anything.
      return {
        ...note,
        content,
        tags: tags.filter(tag => typeof tag === 'string' && tag.trim().length > 0),
        createdAt: asTimestampString(note.createdAt),
        modifiedAt: asTimestampString(note.modifiedAt),
        decryptedAt: Date.now(),
      };
    } catch (error) {
      throw new NoteUnreadableError(note.id, error instanceof Error ? error : undefined);
    }
  }

  /**
   * Sort notes by specified order
   */
  private sortNotes(notes: DecryptedNote[], sortOrder: SortOrder): DecryptedNote[] {
    const sorted = [...notes];

    // Separate pinned and unpinned
    const pinned = sorted.filter(n => n.pinned);
    const unpinned = sorted.filter(n => !n.pinned);

    // Sort each group
    const sortFn = this.getSortFunction(sortOrder);
    pinned.sort(sortFn);
    unpinned.sort(sortFn);

    // Pinned notes always come first
    return [...pinned, ...unpinned];
  }

  /**
   * Get sort function for specified order
   */
  private getSortFunction(sortOrder: SortOrder) {
    switch (sortOrder) {
      case 'recent':
        return (a: DecryptedNote, b: DecryptedNote) =>
          compareTimestamps(b.modifiedAt, a.modifiedAt);

      case 'oldest':
        return (a: DecryptedNote, b: DecryptedNote) =>
          compareTimestamps(a.modifiedAt, b.modifiedAt);

      case 'created':
        return (a: DecryptedNote, b: DecryptedNote) =>
          compareTimestamps(b.createdAt, a.createdAt);

      case 'alpha':
        // Sort alphabetically by title (custom t: tag or first line)
        return (a: DecryptedNote, b: DecryptedNote) =>
          localeSort(getNoteTitle(a), getNoteTitle(b));

      default:
        return (a: DecryptedNote, b: DecryptedNote) =>
          compareTimestamps(b.modifiedAt, a.modifiedAt);
    }
  }
}

/**
 * Singleton instance
 */
export const noteService = new NoteService();
