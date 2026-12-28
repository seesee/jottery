/**
 * Conflict Resolution Service
 * Handles sync conflict resolution with five strategies:
 * - Keep Mine: Discard server version, push local
 * - Keep Server: Replace local with server version
 * - Keep Both: Create duplicate note from server version
 * - Keep Both Drawings: Keep the local text, with the pages of both
 * - Merge: Save merged content as new version
 */

import type { Note, ConflictData, Attachment } from '../types';
import { dateToOutlast, noteRepository } from './noteRepository';
import { syncRepository } from './syncRepository';
import { noteService } from './noteService';
import { advanceContentHash, cryptoService, encryptStringArray, updateHashChain } from './crypto';
import { keyManager } from './keyManager';
import { storageToSync, syncToStorage } from './tagConversionService';
import { attachmentRepository } from './attachmentRepository';
import { repairAttachment } from './vaultHealthService';
import { rewriteAttachmentReferences } from '../utils/attachmentMarkdown';
import { isInkFilename } from '../../../ink/src';
import { type DrawingIds, drawingIdsFrom, drawingsDiffer, mergeDrawingText, mergedAttachmentIds } from '../utils/drawingMerge';
import { DRAWING_LANGUAGE } from '../utils/drawingNote';
import { ApplicationLockedError, CryptoError, NotFoundError } from '../errors';

export type ConflictResolution = 'keep-mine' | 'keep-server' | 'keep-both' | 'keep-both-drawings' | 'merge';

/**
 * Decrypt server tags from sync format (each tag individually encrypted)
 */
async function decryptSyncFormatTags(encryptedTags: string[], key: CryptoKey): Promise<string[]> {
  const tags: string[] = [];
  for (const encryptedTagJson of encryptedTags) {
    try {
      const encryptedTag = JSON.parse(encryptedTagJson);
      const tagJson = await cryptoService.decryptText(encryptedTag, key);
      const tag = JSON.parse(tagJson); // Tags are JSON-encoded in sync format
      if (typeof tag === 'string' && tag.trim().length > 0) {
        tags.push(tag);
      }
    } catch (error) {
      console.warn('[ConflictService] Failed to decrypt server tag:', error);
    }
  }
  return tags;
}

export interface ConflictInfo {
  noteId: string;
  localNote: Note;
  serverContent: string | null;    // Decrypted server content, null if it won't decrypt
  serverTags: string[];            // Decrypted server tags
  serverModifiedAt: string;
  serverPinned: boolean;
  serverSyntaxLanguage?: string;
  serverWordWrap?: boolean;
  detectedAt: string;
  // Hash chain fields for git-like conflict detection
  serverContentHash?: string;
  serverParentHash?: string | null;
  // Ancestor data for 3-way merge
  ancestorHash?: string;
  ancestorContent?: string;        // Decrypted ancestor content
  ancestorTags?: string[];         // Decrypted ancestor tags
  /** Whether the two sides have different drawings, and both can be read */
  offersBothDrawings: boolean;
}

/**
 * Decrypt the server's copy of a note, or return null if it won't decrypt.
 *
 * A failure here is the one signal that proves the server altered the data, so it
 * is never read as "this must be plaintext": that would let a server write
 * whatever it liked into the vault.
 */
async function decryptServerContent(conflict: ConflictData, key: CryptoKey): Promise<string | null> {
  try {
    return await cryptoService.decryptText(JSON.parse(conflict.serverContent), key);
  } catch (error) {
    console.warn('[ConflictService] Server copy failed to decrypt:', error);
    return null;
  }
}

/** Decrypt the version that both sides started from, or return null if it isn't known or won't decrypt */
async function decryptAncestorContent(conflict: ConflictData, key: CryptoKey): Promise<string | null> {
  if (!conflict.ancestorContent) return null;
  try {
    return await cryptoService.decryptText(JSON.parse(conflict.ancestorContent), key);
  } catch {
    return null;
  }
}

/** Decrypt the note on this device, or return null if it won't decrypt */
async function decryptLocalContent(note: Note, key: CryptoKey): Promise<string | null> {
  try {
    return await cryptoService.decryptText(JSON.parse(note.content), key);
  } catch (error) {
    console.warn('[ConflictService] Local copy failed to decrypt:', error);
    return null;
  }
}

/**
 * Whether an attachment is named as a drawing. With the key of the resolution, not the
 * current one, which is gone if the app locks meanwhile: every name would then read as no
 * drawing. One that won't decrypt counts as none, so the merge leaves its lines as text.
 */
async function isNamedAsDrawing(attachment: Attachment, key: CryptoKey): Promise<boolean> {
  try {
    return isInkFilename(await cryptoService.decryptText(JSON.parse(attachment.filename), key));
  } catch (error) {
    console.warn(`[ConflictService] The name of attachment ${attachment.id} failed to decrypt, so it counts as no drawing:`, error);
    return false;
  }
}

/** The ids that are drawings, as docs/drawing-merge-fixture.json has it (rule 3) */
async function drawingIdsOf(
  note: Note,
  conflict: ConflictData,
  ancestor: string | null,
  key: CryptoKey
): Promise<DrawingIds> {
  if (note.syntaxLanguage === DRAWING_LANGUAGE || conflict.serverSyntaxLanguage === DRAWING_LANGUAGE) {
    return 'all';
  }
  const attached = { drawings: [] as string[], others: [] as string[] };
  for (const attachment of [...note.attachments, ...(conflict.serverAttachments as Attachment[])]) {
    (await isNamedAsDrawing(attachment, key) ? attached.drawings : attached.others).push(attachment.id);
  }
  return drawingIdsFrom(ancestor, attached);
}

/**
 * Get all notes currently in conflict state
 */
export async function getConflicts(): Promise<string[]> {
  const conflictIds: string[] = [];
  const notes = await noteRepository.getAllActive();

  for (const note of notes) {
    const syncMeta = await syncRepository.getNoteSyncMetadata(note.id);
    if (syncMeta?.lastSyncStatus === 'conflict' && syncMeta.conflictData) {
      conflictIds.push(note.id);
    }
  }

  return conflictIds;
}

/**
 * Get detailed conflict info for a specific note
 * Returns decrypted content for both local and server versions
 */
export async function getConflictInfo(noteId: string): Promise<ConflictInfo | null> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  const localNote = await noteRepository.getById(noteId);
  if (!localNote) {
    return null;
  }

  const syncMeta = await syncRepository.getNoteSyncMetadata(noteId);
  if (!syncMeta?.conflictData) {
    return null;
  }

  const conflict = syncMeta.conflictData;

  const serverContent = await decryptServerContent(conflict, masterKey.key);

  // Decrypt server tags (sync format: each tag individually encrypted)
  const serverTags = await decryptSyncFormatTags(conflict.serverTags, masterKey.key);

  // Decrypt ancestor content if available (for 3-way merge)
  const ancestorContent = await decryptAncestorContent(conflict, masterKey.key);
  let ancestorTags: string[] | undefined;

  if (conflict.ancestorTags) {
    ancestorTags = await decryptSyncFormatTags(conflict.ancestorTags, masterKey.key);
  }

  const localContent = await decryptLocalContent(localNote, masterKey.key);
  const offersBothDrawings = localContent !== null && serverContent !== null
    && drawingsDiffer(localContent, serverContent, await drawingIdsOf(localNote, conflict, ancestorContent, masterKey.key));

  return {
    noteId,
    localNote,
    serverContent,
    serverTags,
    serverModifiedAt: conflict.serverModifiedAt,
    serverPinned: conflict.serverPinned,
    serverSyntaxLanguage: conflict.serverSyntaxLanguage,
    serverWordWrap: conflict.serverWordWrap,
    detectedAt: conflict.detectedAt,
    // Hash chain fields
    serverContentHash: conflict.serverContentHash,
    serverParentHash: conflict.serverParentHash,
    // Ancestor data for 3-way merge
    ancestorHash: conflict.ancestorHash,
    ancestorContent: ancestorContent ?? undefined,
    ancestorTags,
    offersBothDrawings,
  };
}

/**
 * The note's attachments plus any the server's copy added. A push now states a note's
 * complete list, so what another device added would be removed by resolving this
 * conflict. Choosing a version of the text isn't a decision to delete a photo.
 */
function withServerAttachments(note: Note, conflict: ConflictData | undefined): Attachment[] {
  const held = new Set(note.attachments.map(attachment => attachment.id));
  const added = (conflict?.serverAttachments ?? []).filter(attachment => !held.has(attachment.id));
  return [...note.attachments, ...(added as Attachment[])];
}

/**
 * Copy the server's attachments under new ids, so that the two notes don't share a
 * blob and deleting one can't damage the other. Fetches what this device never had.
 * Runs before anything changes, because a missing blob must stop the resolution.
 * The map takes each old id and blob key to the new id, for references in the text.
 */
async function copyServerAttachments(
  conflict: ConflictData
): Promise<{ attachments: Attachment[]; idMap: Map<string, string> }> {
  const attachments: Attachment[] = [];
  const idMap = new Map<string, string>();

  for (const reference of conflict.serverAttachments as Attachment[]) {
    let blob = await attachmentRepository.getBlob(reference.data);
    if (!blob && (await repairAttachment(reference.id)) === 'repaired') {
      blob = await attachmentRepository.getBlob(reference.id);
    }
    if (!blob) {
      throw new Error('An attachment on the server copy could not be fetched');
    }

    const id = crypto.randomUUID();
    await attachmentRepository.storeBlob(id, blob);
    attachments.push({ ...reference, id, data: id });
    idMap.set(reference.id, id);
    idMap.set(reference.data, id);
  }

  return { attachments, idMap };
}

/**
 * Resolve conflict by keeping the local version
 * Clears conflict status and marks note for sync with updated timestamp
 */
export async function resolveKeepMine(noteId: string): Promise<void> {
  const note = await noteRepository.getById(noteId);
  if (!note) {
    throw new NotFoundError('Note', noteId);
  }

  // Get conflict data for server's hash info
  const syncMeta = await syncRepository.getNoteSyncMetadata(noteId);
  const conflict = syncMeta?.conflictData;
  note.attachments = withServerAttachments(note, conflict);

  // Recompute content hash for current local content
  const contentHash = await cryptoService.computeContentHash(note);

  // Set parentHash to server's contentHash (acknowledges server version)
  // This makes the next push a fast-forward from the server's perspective
  const serverChain = conflict?.serverHashChain || [];
  const parentHash = conflict?.serverContentHash || note.parentHash;

  // Merge hash chains: local content hash + server hash + server chain
  const hashChain = updateHashChain(contentHash,
    [conflict?.serverContentHash, ...serverChain].filter((h): h is string => !!h)
  );

  // Update note with current timestamp and corrected hash chain
  await noteRepository.update({
    ...note,
    modifiedAt: dateToOutlast(conflict?.serverDeletedAt),
    needsSync: true,
    contentHash,
    parentHash,
    hashChain,
  }, false);

  // Clear conflict status
  await syncRepository.updateNoteSyncMetadata(noteId, {
    noteId,
    lastSyncStatus: 'pending',
    errorMessage: undefined,
    conflictData: undefined,
  });
}

/**
 * Resolve conflict by keeping the server version
 * Replaces local note with server data
 */
export async function resolveKeepServer(noteId: string): Promise<void> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  const syncMeta = await syncRepository.getNoteSyncMetadata(noteId);
  if (!syncMeta?.conflictData) {
    throw new NotFoundError('ConflictData', noteId);
  }

  const conflict = syncMeta.conflictData;
  const existingNote = await noteRepository.getById(noteId);
  if (!existingNote) {
    throw new NotFoundError('Note', noteId);
  }

  if ((await decryptServerContent(conflict, masterKey.key)) === null) {
    throw new CryptoError('decrypt', 'the server copy of this note is unreadable');
  }

  // The server may have deleted the note since. The person chose to keep it, so it has to
  // go up again, dated to come back. Not from the bin, though: another device's bin
  // needn't have it back.
  const goneFromServer = conflict.serverDeletedAt !== undefined && !existingNote.deleted;

  // Update note with server data, including hash chain fields. Otherwise it now matches
  // the server, so it keeps the server's time and isn't marked for sync. Conflict data
  // holds tags in the sync format, which a stored note can't.
  await noteRepository.update({
    ...existingNote,
    content: conflict.serverContent,
    tags: await syncToStorage(conflict.serverTags, masterKey.key),
    modifiedAt: goneFromServer ? dateToOutlast(conflict.serverDeletedAt) : conflict.serverModifiedAt,
    pinned: conflict.serverPinned,
    syntaxLanguage: conflict.serverSyntaxLanguage,
    wordWrap: conflict.serverWordWrap,
    attachments: conflict.serverAttachments as Attachment[],
    needsSync: goneFromServer,
    contentHash: conflict.serverContentHash,
    parentHash: conflict.serverParentHash,
    hashChain: conflict.serverHashChain || [],
  }, false, true);

  // Clear conflict and mark as synced with matching syncHash
  await syncRepository.updateNoteSyncMetadata(noteId, {
    noteId,
    syncedAt: new Date().toISOString(),
    syncHash: conflict.serverContentHash || '',
    serverVersion: conflict.serverVersion,
    lastSyncStatus: goneFromServer ? 'pending' : 'synced',
    errorMessage: undefined,
    conflictData: undefined,
  });
}

/**
 * Resolve conflict by keeping both versions
 * Creates a new note from server version, keeps local as-is
 */
export async function resolveKeepBoth(noteId: string): Promise<string> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  const syncMeta = await syncRepository.getNoteSyncMetadata(noteId);
  if (!syncMeta?.conflictData) {
    throw new NotFoundError('ConflictData', noteId);
  }

  const conflict = syncMeta.conflictData;

  // Decrypt server content for creating new note
  const serverContent = await decryptServerContent(conflict, masterKey.key);
  if (serverContent === null) {
    throw new CryptoError('decrypt', 'the server copy of this note is unreadable');
  }

  // Decrypt server tags (sync format: each tag individually encrypted)
  const serverTags = await decryptSyncFormatTags(conflict.serverTags, masterKey.key);

  // Add a tag to indicate this is a conflict copy
  serverTags.push('conflict-copy');

  const { attachments, idMap } = await copyServerAttachments(conflict);

  // Create new note from server version
  const newNote = await noteService.createNote(rewriteAttachmentReferences(serverContent, idMap), serverTags, {
    pinned: conflict.serverPinned,
    syntaxLanguage: conflict.serverSyntaxLanguage as 'markdown' | 'javascript' | 'python' | 'json' | 'css' | 'bash' | 'sql' | 'plain' | 'html' | undefined,
    wordWrap: conflict.serverWordWrap,
  });

  const copy = await noteRepository.getById(newNote.id);
  if (copy && attachments.length > 0) {
    copy.attachments = attachments;
    await advanceContentHash(copy);
    await noteRepository.update(copy);
  }

  // Update original note's hash chain to acknowledge server version
  const originalNote = await noteRepository.getById(noteId);
  if (originalNote) {
    const contentHash = await cryptoService.computeContentHash(originalNote);
    const serverChain = conflict.serverHashChain || [];
    const parentHash = conflict.serverContentHash || originalNote.parentHash;
    const hashChain = updateHashChain(contentHash,
      [conflict.serverContentHash, ...serverChain].filter((h): h is string => !!h)
    );

    await noteRepository.update({
      ...originalNote,
      modifiedAt: dateToOutlast(conflict.serverDeletedAt),
      needsSync: true,
      contentHash,
      parentHash,
      hashChain,
    }, false);
  }

  await syncRepository.updateNoteSyncMetadata(noteId, {
    noteId,
    lastSyncStatus: 'pending',
    errorMessage: undefined,
    conflictData: undefined,
  });

  return newNote.id;
}

/**
 * Resolve conflict with merged content
 * Saves the provided merged content as the new version
 */
export async function resolveMerge(
  noteId: string,
  mergedContent: string,
  mergedTags: string[]
): Promise<void> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  const note = await noteRepository.getById(noteId);
  if (!note) {
    throw new NotFoundError('Note', noteId);
  }

  // Get conflict data for server's hash info
  const syncMeta = await syncRepository.getNoteSyncMetadata(noteId);
  const conflict = syncMeta?.conflictData;

  const encryptedContent = await cryptoService.encryptText(mergedContent, masterKey.key);
  const encryptedTags = await encryptStringArray(mergedTags, masterKey.key);

  await saveMerged({
    ...note,
    content: JSON.stringify(encryptedContent),
    tags: [JSON.stringify(encryptedTags)],
    attachments: withServerAttachments(note, conflict),
  }, conflict);
}

/**
 * Resolve conflict by keeping the local text, with every page that either side drew.
 * Merges the note as it is now, which can be newer than what the user was shown.
 *
 * A drawing that only the server has is listed though its file isn't here: it comes with
 * the next pull, as the file of any note does.
 */
export async function resolveKeepBothDrawings(noteId: string): Promise<void> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  const note = await noteRepository.getById(noteId);
  if (!note) {
    throw new NotFoundError('Note', noteId);
  }

  const conflict = (await syncRepository.getNoteSyncMetadata(noteId))?.conflictData;
  if (!conflict) {
    throw new NotFoundError('ConflictData', noteId);
  }

  const local = await decryptLocalContent(note, masterKey.key);
  if (local === null) {
    throw new CryptoError('decrypt', 'the copy of this note on this device is unreadable');
  }
  const server = await decryptServerContent(conflict, masterKey.key);
  if (server === null) {
    throw new CryptoError('decrypt', 'the server copy of this note is unreadable');
  }
  const ancestor = await decryptAncestorContent(conflict, masterKey.key);

  const drawingIds = await drawingIdsOf(note, conflict, ancestor, masterKey.key);
  const merged = mergeDrawingText(local, server, ancestor, drawingIds);

  const serverAttachments = conflict.serverAttachments as Attachment[];
  const attachments = new Map<string, Attachment>();
  // An attachment that both sides have is the local one
  for (const attachment of [...serverAttachments, ...note.attachments]) {
    attachments.set(attachment.id.toLowerCase(), attachment);
  }
  const keptIds = mergedAttachmentIds({
    merged, local, server, drawingIds,
    localIds: note.attachments.map(({ id }) => id),
    serverIds: serverAttachments.map(({ id }) => id),
  });

  await saveMerged({
    ...note,
    content: JSON.stringify(await cryptoService.encryptText(merged, masterKey.key)),
    attachments: keptIds.map(id => attachments.get(id.toLowerCase())!),
  }, conflict);
}

/** Save a note that includes what the server has, and clear its conflict */
async function saveMerged(note: Note, conflict: ConflictData | undefined): Promise<void> {
  const contentHash = await cryptoService.computeContentHash(note);

  // Set parentHash to server's hash (acknowledges both versions)
  const serverChain = conflict?.serverHashChain || [];
  const parentHash = conflict?.serverContentHash || note.parentHash;
  const hashChain = updateHashChain(contentHash,
    [conflict?.serverContentHash, ...serverChain].filter((h): h is string => !!h)
  );

  await noteRepository.update({
    ...note,
    modifiedAt: dateToOutlast(conflict?.serverDeletedAt),
    needsSync: true,
    contentHash,
    parentHash,
    hashChain,
  }, false);

  await syncRepository.updateNoteSyncMetadata(note.id, {
    noteId: note.id,
    lastSyncStatus: 'pending',
    errorMessage: undefined,
    conflictData: undefined,
  });
}

/**
 * Record a conflict with the copy of a note now in storage. For a pull that lands
 * while the editor holds unsaved text: the text is about to be saved over the pulled
 * note, so this keeps the pulled copy as the version the user can choose instead.
 */
export async function raiseConflictWithStoredNote(noteId: string): Promise<void> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  const note = await noteRepository.getById(noteId);
  if (!note) {
    return;
  }

  await storeConflict(noteId, {
    serverContent: note.content,
    serverTags: await storageToSync(note.tags, masterKey.key),
    serverModifiedAt: note.modifiedAt,
    serverVersion: note.version,
    serverAttachments: note.attachments,
    serverPinned: note.pinned,
    serverSyntaxLanguage: note.syntaxLanguage,
    serverWordWrap: note.wordWrap,
    serverContentHash: note.contentHash,
    serverParentHash: note.parentHash,
    serverHashChain: note.hashChain,
  });
}

/**
 * Store conflict data when a push is rejected
 */
export async function storeConflict(
  noteId: string,
  rejected: {
    serverContent: string;
    serverTags: string[];
    serverModifiedAt: string;
    serverVersion: number;
    serverAttachments: { id: string; filename: string; mimeType: string; size: number; data: string }[];
    serverPinned: boolean;
    serverSyntaxLanguage?: string;
    serverWordWrap?: boolean;
    // Hash chain fields for git-like conflict detection
    serverContentHash?: string;
    serverParentHash?: string | null;
    serverHashChain?: string[];
    // Ancestor data for 3-way merge
    ancestorHash?: string;
    ancestorContent?: string;
    ancestorTags?: string[];
  }
): Promise<void> {
  const conflictData: ConflictData = {
    noteId,
    serverContent: rejected.serverContent,
    serverTags: rejected.serverTags,
    serverModifiedAt: rejected.serverModifiedAt,
    serverVersion: rejected.serverVersion,
    serverAttachments: rejected.serverAttachments,
    serverPinned: rejected.serverPinned,
    serverSyntaxLanguage: rejected.serverSyntaxLanguage,
    serverWordWrap: rejected.serverWordWrap,
    detectedAt: new Date().toISOString(),
    // Hash chain fields
    serverContentHash: rejected.serverContentHash,
    serverParentHash: rejected.serverParentHash,
    serverHashChain: rejected.serverHashChain,
    // Ancestor data for 3-way merge
    ancestorHash: rejected.ancestorHash,
    ancestorContent: rejected.ancestorContent,
    ancestorTags: rejected.ancestorTags,
  };

  await syncRepository.updateNoteSyncMetadata(noteId, {
    noteId,
    lastSyncStatus: 'conflict',
    errorMessage: 'Conflict: diverged from common ancestor - manual resolution required',
    conflictData,
  });
}

export const conflictService = {
  getConflicts,
  getConflictInfo,
  resolveKeepMine,
  resolveKeepServer,
  resolveKeepBoth,
  resolveKeepBothDrawings,
  resolveMerge,
  storeConflict,
  raiseConflictWithStoredNote,
};
