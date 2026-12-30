/**
 * Conflict Resolution Service
 * Handles sync conflict resolution with five strategies:
 * - Keep Mine: Discard server version, push local
 * - Keep Server: Replace local with server version
 * - Keep Both: Create duplicate note from server version
 * - Keep Both Drawings: Keep the local text, with the pages of both
 * - Merge: Save merged content as new version
 */

import type { Note, ConflictData, Attachment, NoteSyncMetadata } from '../types';
import { repairChain } from './chain';
import { STORES, writeTogether } from './db';
import { acceptedTokenOf, dateToOutlast, isSameValue, isUnsent, noteRepository } from './noteRepository';
import { addNew, forHistory, NOTE_CHANGE_STORES, ownTokenOf, prepareChange, prepareNew, readAgain, recordSettled } from './recordChange';
import { hasPulledAllIn, isInConflict, joiningIn, syncRepository, updateNoteStateIn } from './syncRepository';
import { backupSchedulerService } from './backupSchedulerService';
import { deleteUnreferencedAttachments } from './storageCleanupService';
import { noteService } from './noteService';
import { cryptoService, encryptStringArray, updateHashChain } from './crypto';
import { keyManager } from './keyManager';
import { storageToSync, syncToStorage } from './tagConversionService';
import { attachmentRepository } from './attachmentRepository';
import { repairAttachment } from './vaultHealthService';
import { versionRepository } from './versionRepository';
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
    if (isInConflict(syncMeta) && syncMeta?.conflictData) {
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

/** What a resolution makes of the note and conflict it was given */
interface Resolution {
  changes: Partial<Note>;
  syncState: Partial<NoteSyncMetadata>;
  /** What this replaces, which goes into the note's history */
  replaced: Note[];
  /** Whether that is what the server of a sealed account has, whole, so that there is nothing to send */
  isServerSide?: boolean;
  /** A new note to store with it, as `buildNote` made it */
  copy?: Note;
}

/**
 * Save the resolution of a conflict, the note and its conflict in one transaction, so that
 * neither a save nor a sync that lands meanwhile is undone. If one does, `resolve` is asked
 * again with what is stored then.
 *
 * Once this device has joined a sealed account, `recordSettled` builds the note on the
 * server's side, so `resolve` has only its contents and date to say.
 */
async function saveResolution(
  noteId: string,
  resolve: (note: Note, conflict: ConflictData | undefined, joined: boolean) => Promise<Resolution>
): Promise<void> {
  for (;;) {
    const joined = await syncRepository.isJoined();
    const read = await noteRepository.getById(noteId);
    if (!read) {
      throw new NotFoundError('Note', noteId);
    }
    const conflict = (await syncRepository.getNoteSyncMetadata(noteId))?.conflictData;
    const { changes, syncState, replaced, isServerSide = false, copy } = await resolve(read, conflict, joined);
    const prepared = await prepareChange(read, { ...read, ...changes }, { joined, rehash: false });
    const preparedCopy = copy && await prepareNew(copy, joined);
    // Settled already, with nothing of the note to change
    if (joined && !conflict && !prepared.isChange) return;

    const saved = await writeTogether([...NOTE_CHANGE_STORES, STORES.DELETIONS], async tx => {
      const current = await readAgain(tx, read, prepared);
      const state = await tx.objectStore(STORES.SYNC_METADATA).get(`note:${noteId}`) as NoteSyncMetadata | undefined;
      const isSameConflict = JSON.stringify(state?.conflictData) === JSON.stringify(conflict);
      if (!current || !isSameConflict) return false;

      const updated: Note = { ...current, ...changes };
      const versions = tx.objectStore(STORES.NOTE_VERSIONS);
      for (const side of replaced) {
        const { version, noteVersion } = versionRepository.buildSnapshot(
          { ...(side === read ? forHistory(read, prepared) : side), version: updated.version },
          { syncedAt: new Date().toISOString(), reason: 'manual-sync', joined },
          await versions.index('noteId').getAll(noteId)
        );
        if (version) await versions.add(version);
        updated.version = noteVersion;
      }

      await recordSettled(tx, current, updated, prepared, conflict, isServerSide);
      if (copy && preparedCopy) await addNew(tx, copy, preparedCopy);
      await tx.objectStore(STORES.SYNC_METADATA).put({
        syncedAt: new Date().toISOString(),
        syncHash: '',
        serverVersion: 1,
        ...state,
        ...syncState,
        noteId,
      }, `note:${noteId}`);
      return true;
    });
    if (saved) return;
  }
}

/** The conflict is over, and the note is to be sent */
const TO_BE_PUSHED = {
  lastSyncStatus: 'pending',
  errorMessage: undefined,
  conflictData: undefined,
} satisfies Partial<NoteSyncMetadata>;

/**
 * What makes the next push of a note build on the server's copy: the server's hash becomes
 * its parent, and it is dated to outlast a deletion there.
 */
async function buildingOnServer(note: Note, conflict: ConflictData | undefined, joined: boolean): Promise<Partial<Note>> {
  const modifiedAt = dateToOutlast(conflict?.serverDeletedAt);
  if (joined) return { modifiedAt };

  const contentHash = await cryptoService.computeContentHash(note);
  const serverHashes = [conflict?.serverContentHash, ...(conflict?.serverHashChain ?? [])];
  return {
    modifiedAt,
    needsSync: true,
    contentHash,
    parentHash: conflict?.serverContentHash || note.parentHash,
    hashChain: updateHashChain(contentHash, serverHashes.filter((h): h is string => !!h)),
  };
}

/**
 * The rest of the server's copy, which only a sealed account gives. A conflict from before
 * this device joined one doesn't say, and then the note keeps its own.
 */
function sealedServerSide(conflict: ConflictData, joined: boolean): Partial<Note> {
  if (!joined || !conflict.serverCreatedAt) return {};
  return {
    createdAt: conflict.serverCreatedAt,
    archived: !!conflict.serverArchived,
    archivedAt: conflict.serverArchivedAt,
    locked: !!conflict.serverLocked,
    lockedAt: conflict.serverLockedAt,
    deleted: !!conflict.serverDeleted,
    deletedAt: conflict.serverBinnedAt,
    binnedAt: undefined,
    color: conflict.serverColor,
    extra: conflict.serverExtra,
  };
}

/**
 * Whether the other side of a conflict is what the server of a sealed account has, with
 * every field of it. It isn't if the conflict is from before this device joined, or from an
 * account it has left, or is with a copy that this device had stored.
 */
function isServersWhole(conflict: ConflictData): boolean {
  return conflict.serverCreatedAt !== undefined && conflict.serverAcceptedHash === undefined;
}

/**
 * What makes the server's side, taken whole in a sealed account, leave nothing to send. If
 * that side is a deletion, the note is held in the bin with the deletion's token, as one
 * that another device deleted: the person can still have it back for 30 days.
 */
function takenFromServer(conflict: ConflictData): Partial<Note> {
  const now = new Date().toISOString();
  return {
    syncedAt: now,
    serverHash: conflict.serverContentHash,
    hashChain: repairChain({ contentHash: conflict.serverContentHash, hashChain: conflict.serverHashChain }),
    onlyBinned: false,
    deletionHeld: undefined,
    ...(conflict.serverDeletedAt !== undefined && { deleted: true, deletedAt: now, binnedAt: undefined, deletionHeld: true }),
  };
}

/** The fields of a note that the server's copy replaces. Conflict data holds tags in the sync format. */
async function serverSide(conflict: ConflictData, key: CryptoKey, joined: boolean) {
  return {
    content: conflict.serverContent,
    tags: await syncToStorage(conflict.serverTags, key),
    pinned: conflict.serverPinned,
    syntaxLanguage: conflict.serverSyntaxLanguage,
    wordWrap: conflict.serverWordWrap,
    attachments: conflict.serverAttachments as Attachment[],
    contentHash: conflict.serverContentHash,
    parentHash: conflict.serverParentHash,
    ...sealedServerSide(conflict, joined),
  } satisfies Partial<Note>;
}

/**
 * The server's copy for the note's history, as the server keeps no version of a note that a
 * push replaces. Nothing if it can't be read: nobody could open it there either.
 */
async function serverCopyForHistory(note: Note, conflict: ConflictData | undefined, key: CryptoKey, joined: boolean): Promise<Note[]> {
  if (!conflict || (await decryptServerContent(conflict, key)) === null) return [];
  return [{ ...note, ...await serverSide(conflict, key, joined) }];
}

/**
 * Resolve conflict by keeping the local version
 * Clears conflict status and marks note for sync with updated timestamp
 */
export async function resolveKeepMine(noteId: string): Promise<void> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  await saveResolution(noteId, async (note, conflict, joined) => {
    const attachments = withServerAttachments(note, conflict);
    return {
      changes: { attachments, ...await buildingOnServer({ ...note, attachments }, conflict, joined) },
      syncState: TO_BE_PUSHED,
      replaced: await serverCopyForHistory(note, conflict, masterKey.key, joined),
    };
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

  await saveResolution(noteId, async (note, conflict, joined) => {
    if (!conflict) {
      throw new NotFoundError('ConflictData', noteId);
    }
    if ((await decryptServerContent(conflict, masterKey.key)) === null) {
      throw new CryptoError('decrypt', 'the server copy of this note is unreadable');
    }

    // An unreadable note can only be repaired by this, and nobody could open it in history
    const replaced = (await decryptLocalContent(note, masterKey.key)) === null ? [] : [note];

    const side = await serverSide(conflict, masterKey.key, joined);
    // The token of anything else would say that the server has this, fields that the
    // conflict doesn't tell of included
    if (joined && !isServersWhole(conflict)) {
      return { changes: { ...side, ...await buildingOnServer(note, conflict, joined) }, syncState: TO_BE_PUSHED, replaced };
    }

    // The server may have deleted the note since. The person chose to keep it, so it has to
    // go up again, dated to come back. Not from the bin, though: another device's bin
    // needn't have it back. In a sealed account the deletion is the server's side, and is
    // what was chosen: see `takenFromServer`.
    const goneFromServer = !joined && conflict.serverDeletedAt !== undefined && !note.deleted;

    // A copy that another tab had stored is still to be sent, or the next change made
    // elsewhere would replace it
    const isStillToSend = !joined && conflict.serverAcceptedHash !== undefined;

    // Otherwise the note now matches the server, so it keeps the server's time and isn't
    // marked for sync
    return {
      isServerSide: true,
      changes: {
        ...side,
        modifiedAt: goneFromServer ? dateToOutlast(conflict.serverDeletedAt) : conflict.serverModifiedAt,
        needsSync: goneFromServer || isStillToSend,
        hashChain: conflict.serverHashChain || [],
        ...(isStillToSend && { serverHash: conflict.serverAcceptedHash ?? undefined }),
        ...(joined && takenFromServer(conflict)),
      },
      syncState: isStillToSend ? TO_BE_PUSHED : {
        syncedAt: new Date().toISOString(),
        syncHash: conflict.serverContentHash || '',
        serverVersion: conflict.serverVersion,
        lastSyncStatus: goneFromServer ? 'pending' : 'synced',
        errorMessage: undefined,
        conflictData: undefined,
      },
      replaced,
    };
  });
}

/** The server's copy as what a note of its own is made from, with files of its own */
async function contentsOfCopy(conflict: ConflictData, key: CryptoKey) {
  const serverContent = await decryptServerContent(conflict, key);
  if (serverContent === null) {
    throw new CryptoError('decrypt', 'the server copy of this note is unreadable');
  }

  // Decrypt server tags (sync format: each tag individually encrypted)
  const tags = await decryptSyncFormatTags(conflict.serverTags, key);

  // Add a tag to indicate this is a conflict copy
  tags.push('conflict-copy');

  const { attachments, idMap } = await copyServerAttachments(conflict);
  return {
    content: rewriteAttachmentReferences(serverContent, idMap),
    tags,
    attachments,
    options: {
      pinned: conflict.serverPinned,
      syntaxLanguage: conflict.serverSyntaxLanguage,
      wordWrap: conflict.serverWordWrap,
    },
  };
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

  if (await syncRepository.isJoined()) return keepBothInOne(noteId, masterKey.key);

  const conflict = (await syncRepository.getNoteSyncMetadata(noteId))?.conflictData;
  if (!conflict) {
    throw new NotFoundError('ConflictData', noteId);
  }

  // Create new note from server version
  const { content, tags, attachments, options } = await contentsOfCopy(conflict, masterKey.key);
  const newNote = await noteService.createNote(content, tags, options);
  if (attachments.length > 0) {
    await noteRepository.change(newNote.id, copy => { copy.attachments = attachments; });
  }

  // The original stays as it is, and its next push builds on the server's copy
  if (await noteRepository.getById(noteId)) {
    await saveResolution(noteId, async (note, current, joined) => ({
      changes: await buildingOnServer(note, current ?? conflict, joined),
      syncState: TO_BE_PUSHED,
      replaced: [],
    }));
  }

  return newNote.id;
}

/**
 * `resolveKeepBoth` in a sealed account: the copy is stored with the settled conflict, so it
 * is always of the side that the conflict was settled with. It has all of that side, except
 * that it is never in the bin, where nobody would look for it.
 */
async function keepBothInOne(noteId: string, key: CryptoKey): Promise<string> {
  let made: { from: ConflictData; copy: Note } | undefined;
  const discard = () => deleteUnreferencedAttachments(made?.copy.attachments.map(({ id }) => id) ?? []);

  try {
    await saveResolution(noteId, async (note, conflict, joined) => {
      if (!conflict) {
        throw new NotFoundError('ConflictData', noteId);
      }
      if (!made || !isSameValue(made.from, conflict)) {
        await discard();
        made = undefined;
        const { content, tags, attachments, options } = await contentsOfCopy(conflict, key);
        const { archived, archivedAt, locked, lockedAt, color, extra } = sealedServerSide(conflict, true);
        const rest = { archived, archivedAt, locked, lockedAt, color, extra };
        made = { from: conflict, copy: await noteService.buildNote(content, tags, { ...options, ...rest, attachments }) };
      }
      return {
        changes: await buildingOnServer(note, conflict, joined),
        syncState: TO_BE_PUSHED,
        replaced: [],
        copy: made.copy,
      };
    });
  } catch (error) {
    await discard();
    throw error;
  }

  // Notify backup scheduler of note creation (fire and forget)
  backupSchedulerService.onNoteUpdated().catch(() => {});

  return made!.copy.id;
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

  const contents = {
    content: JSON.stringify(await cryptoService.encryptText(mergedContent, masterKey.key)),
    tags: [JSON.stringify(await encryptStringArray(mergedTags, masterKey.key))],
  };

  await saveResolution(noteId, async (note, conflict, joined) => {
    const merged = { ...contents, attachments: withServerAttachments(note, conflict) };
    return {
      changes: { ...merged, ...await buildingOnServer({ ...note, ...merged }, conflict, joined) },
      syncState: TO_BE_PUSHED,
      replaced: [...await serverCopyForHistory(note, conflict, masterKey.key, joined), note],
    };
  });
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

  await saveResolution(noteId, async (note, conflict, joined) => {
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

    const both = {
      content: JSON.stringify(await cryptoService.encryptText(merged, masterKey.key)),
      attachments: keptIds.map(id => attachments.get(id.toLowerCase())!),
    };
    return {
      changes: { ...both, ...await buildingOnServer({ ...note, ...both }, conflict, joined) },
      syncState: TO_BE_PUSHED,
      replaced: await serverCopyForHistory(note, conflict, masterKey.key, joined),
    };
  });
}

/**
 * Record a conflict with the copy of a note now in storage. For a pull that lands, or
 * another tab that saves, while the editor holds unsaved text: the text is about to be
 * saved over that copy, so this keeps it as the version the user can choose instead.
 */
export async function raiseConflictWithStoredNote(noteId: string): Promise<void> {
  const masterKey = keyManager.getMasterKey();
  if (!masterKey) {
    throw new ApplicationLockedError();
  }

  for (;;) {
    const { note, syncState, joining, hasPulledAll } = await writeTogether([STORES.NOTES, STORES.SYNC_METADATA, STORES.SEALED_SYNC], async tx => ({
      note: await tx.objectStore(STORES.NOTES).get(noteId),
      syncState: await tx.objectStore(STORES.SYNC_METADATA).get(`note:${noteId}`) as NoteSyncMetadata | undefined,
      joining: await joiningIn(tx),
      hasPulledAll: await hasPulledAllIn(tx),
    }));
    if (!note) {
      return;
    }
    const joined = joining !== undefined;
    const contentHash = joined ? await ownTokenOf('note', note) : note.contentHash;
    // A pulled copy, or else one that another tab or window saved. In a sealed account it can
    // also be from before joining, with changes that the server was never told of
    const isServers = !isUnsent(note, syncState) && (!joined || hasPulledAll);

    const conflict = conflictState(noteId, {
      serverContent: note.content,
      serverTags: await storageToSync(note.tags, masterKey.key),
      serverModifiedAt: note.modifiedAt,
      serverVersion: note.version,
      serverAttachments: note.attachments,
      serverPinned: note.pinned,
      serverSyntaxLanguage: note.syntaxLanguage,
      serverWordWrap: note.wordWrap,
      serverContentHash: contentHash,
      serverParentHash: note.parentHash,
      serverHashChain: note.hashChain,
      ...(!isServers && { serverAcceptedHash: acceptedTokenOf({ ...note, contentHash }, syncState) }),
      ...(joined && {
        serverCreatedAt: note.createdAt,
        serverArchived: !!note.archived,
        serverArchivedAt: note.archivedAt,
        serverLocked: !!note.locked,
        serverLockedAt: note.lockedAt,
        serverDeleted: note.deleted,
        serverBinnedAt: note.deletedAt,
        serverColor: note.color,
        serverExtra: note.extra,
      }),
    });

    // Joining or leaving marks the conflicts that are stored by then. One that isn't yet would
    // go without its mark, and pass for a conflict with the next account's server
    const isStored = await writeTogether([STORES.SYNC_METADATA, STORES.SEALED_SYNC], async tx => {
      if (await joiningIn(tx) !== joining) return false;
      await updateNoteStateIn(tx, noteId, conflict);
      return true;
    });
    if (isStored) return;
  }
}

/** The sync state of a note that is in a conflict from now on */
function conflictState(noteId: string, serverSide: Omit<ConflictData, 'noteId' | 'detectedAt'>): Partial<NoteSyncMetadata> {
  return {
    noteId,
    lastSyncStatus: 'conflict',
    errorMessage: 'Conflict: diverged from common ancestor - manual resolution required',
    conflictData: { ...serverSide, noteId, detectedAt: new Date().toISOString() },
  };
}

/**
 * Store conflict data when a push is rejected
 */
export async function storeConflict(
  noteId: string,
  serverSide: Omit<ConflictData, 'noteId' | 'detectedAt'>
): Promise<void> {
  await syncRepository.updateNoteSyncMetadata(noteId, conflictState(noteId, serverSide));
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
