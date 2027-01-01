/**
 * Vault health: tracks notes that failed to decrypt and attachments that are
 * referenced by notes but missing from local storage. Only plaintext metadata
 * is ever stored here — never note content.
 */
import { derived, get, writable } from 'svelte/store';
import type { HeldBackItem, Note, UnverifiedItem } from '../types';
import { noteRepository } from './noteRepository';
import { attachmentRepository } from './attachmentRepository';
import { syncRepository } from './syncRepository';
import { keyManager } from './keyManager';
import { cryptoService } from './crypto';
import { fetchAttachment, SyncApiError } from './syncClient';
import { base64ToArrayBuffer } from '../utils/base64';
import { getNoteTitle } from '../utils/noteTitle';
import { besideOthers } from './syncLock';
import { isUuid } from './syncValidation';

export interface UndecryptableNote {
  id: string;
  createdAt: string;
  modifiedAt: string;
  ciphertextLength: number;
  error: string;
}

export interface MissingAttachment {
  attachmentId: string;
  noteId: string;
  noteTitle: string | null;
}

export const undecryptableNotes = writable<UndecryptableNote[]>([]);

/**
 * Attachments the sync server reported it has no data for, and which this
 * device cannot supply either. Grouped per note, deduplicated by attachment
 * id. Populated from push-response attachmentWarnings.
 */
export interface ServerMissingAttachments {
  noteId: string;
  attachmentIds: string[];
}

export const serverMissingAttachments = writable<ServerMissingAttachments[]>([]);

export function reportServerMissingAttachments(warnings: ServerMissingAttachments[]): void {
  serverMissingAttachments.update(existing => {
    const known = new Set(existing.flatMap(w => w.attachmentIds));
    const merged = [...existing];
    for (const warning of warnings) {
      const fresh = warning.attachmentIds.filter(id => !known.has(id));
      if (fresh.length === 0) continue;
      fresh.forEach(id => known.add(id));
      const entry = merged.find(w => w.noteId === warning.noteId);
      if (entry) {
        entry.attachmentIds = [...entry.attachmentIds, ...fresh];
      } else {
        merged.push({ noteId: warning.noteId, attachmentIds: fresh });
      }
    }
    return merged;
  });
}

/** What isn't in step in a sealed account, and why. What the sync found last, or `loadSealedProblems` since the app started */
export interface SealedProblems {
  /** Items from the server that aren't what they say. Nothing of them is stored */
  unverified: UnverifiedItem[];
  /** Items and files of this device that the server doesn't take */
  heldBack: HeldBackItem[];
  /** How many more there are that can't be listed. 0 until a sync has said so */
  more?: number;
}

export const sealedProblems = writable<SealedProblems>({ unverified: [], heldBack: [] });

/** Notes that the server had and then lost, as far as a sync has found since the vault was unlocked. A sync tells each once */
export const lostNotes = writable<string[]>([]);

export function reportLostNotes(noteIds: string[]): void {
  if (noteIds.length > 0) lostNotes.update(known => [...new Set([...known, ...noteIds])]);
}

/** Nothing for a device that hasn't joined, as it has no such records */
export async function loadSealedProblems(): Promise<void> {
  const unverified = await syncRepository.getUnverified();
  const heldBack = await syncRepository.getHeldBack();
  sealedProblems.update(({ more }) => ({ unverified, heldBack, ...(more !== undefined && { more }) }));
}

/**
 * Records the sync server sent that failed validation and were dropped. The id
 * is kept only if it is a real UUID, and the reason never quotes the value, so
 * nothing the server chose reaches the panel.
 */
export type RejectedRecordKind = 'note' | 'version' | 'conflict' | 'savedSearch' | 'attachment' | 'inboxItem' | 'deletion';

export interface RejectedRemoteRecord {
  kind: RejectedRecordKind;
  id: string | null;
  reason: string;
}

// A server could send any number of these
const MAX_REJECTED_RECORDS = 100;

export const rejectedRemoteRecords = writable<RejectedRemoteRecord[]>([]);

export function recordRejectedRemoteRecord(kind: RejectedRecordKind, id: unknown, reason: string): void {
  const safeId = isUuid(id) ? id : null;
  console.warn(`[VaultHealth] Dropped a ${kind} from the sync server (${reason})`, safeId ?? '(invalid id)');
  rejectedRemoteRecords.update(entries => {
    if (entries.length >= MAX_REJECTED_RECORDS) return entries;
    if (safeId && entries.some(e => e.kind === kind && e.id === safeId)) return entries;
    return [...entries, { kind, id: safeId, reason }];
  });
}

/** The server has a good one again, or this device's, or the record is gone */
export function forgetRejectedRemoteRecord(kind: RejectedRecordKind, id: string): void {
  if (isRejectedRemoteRecord(kind, id)) rejectedRemoteRecords.update(entries => entries.filter(e => e.kind !== kind || e.id !== id));
}

export const isRejectedRemoteRecord = (kind: RejectedRecordKind, id: string): boolean =>
  get(rejectedRemoteRecords).some(e => e.kind === kind && e.id === id);

/** How many things aren't in step, each once however many lists it is in */
export const outOfStep = derived([sealedProblems, serverMissingAttachments, lostNotes, rejectedRemoteRecords], ([{ unverified, heldBack, more = 0 }, missing, lost, rejected]) => {
  const names = new Set([...unverified, ...heldBack].map(({ kind, id }) => `${kind} ${id}`));
  for (const { attachmentIds } of missing) for (const id of attachmentIds) names.add(`file ${id}`);
  for (const id of lost) names.add(`note ${id}`);
  rejected.forEach(({ kind, id }, index) => names.add(`${kind === 'attachment' ? 'file' : kind} ${id ?? index}`));
  return names.size + more;
});

export function recordDecryptFailure(note: Note, error: unknown): void {
  const message = error instanceof Error ? error.message : String(error);
  undecryptableNotes.update(entries => {
    if (entries.some(e => e.id === note.id)) return entries;
    return [...entries, {
      id: note.id,
      createdAt: note.createdAt,
      modifiedAt: note.modifiedAt,
      ciphertextLength: note.content?.length ?? 0,
      error: message,
    }];
  });
}

export function resetVaultHealth(): void {
  undecryptableNotes.set([]);
  serverMissingAttachments.set([]);
  rejectedRemoteRecords.set([]);
  sealedProblems.set({ unverified: [], heldBack: [] });
  lostNotes.set([]);
}

/**
 * Find attachments referenced by notes but absent from local blob storage.
 * The owning note's title is included where the note decrypts; a note that
 * cannot be decrypted yields a null title rather than failing the scan.
 */
export async function scanMissingAttachments(): Promise<MissingAttachment[]> {
  // Imported lazily: noteService imports this module for failure reporting,
  // so a static import here would create a cycle
  const { noteService } = await import('./noteService');

  const [allNotes, blobIds] = await Promise.all([
    noteRepository.getAllNonDeleted(),
    attachmentRepository.listAllIds(),
  ]);
  const stored = new Set(blobIds);
  const missing: MissingAttachment[] = [];
  const titleCache = new Map<string, string | null>();

  for (const note of allNotes) {
    for (const ref of note.attachments ?? []) {
      if (stored.has(ref.id)) continue;
      if (!titleCache.has(note.id)) {
        try {
          const decrypted = await noteService.getNote(note.id);
          titleCache.set(
            note.id,
            decrypted ? getNoteTitle({ content: decrypted.content, tags: decrypted.tags }) : null
          );
        } catch {
          titleCache.set(note.id, null);
        }
      }
      missing.push({
        attachmentId: ref.id,
        noteId: note.id,
        noteTitle: titleCache.get(note.id) ?? null,
      });
    }
  }
  return missing;
}

export type RepairResult = 'repaired' | 'not-on-server' | 'failed';

/**
 * Re-fetch a missing attachment blob from the sync server and store it
 * locally. Never throws — callers surface the result inline:
 * - 'repaired': blob fetched and stored
 * - 'not-on-server': the server has no data for this attachment either
 *   (e.g. a client pushed the reference but the upload never completed);
 *   the remedy is to open the note and remove the dead reference
 * - 'failed': sync unconfigured, app locked, a transport error, or an answer
 *   that isn't this attachment or can't be decrypted. Nothing is stored
 */
export async function repairAttachment(attachmentId: string): Promise<RepairResult> {
  try {
    if (!(await syncRepository.isJoined())) {
      const result = await besideOthers(async () => (
        await syncRepository.isJoined() ? 'joined' : fetchToday(attachmentId)
      ));
      if (result !== 'joined') return result === 'taken' ? 'failed' : result;
    }
    // Imported lazily, as noteService imports this module
    const { fetchFileAgain } = await import('./sealedRepair');
    return await fetchFileAgain(attachmentId);
  } catch (error) {
    console.error(`[VaultHealth] Failed to repair attachment ${attachmentId}:`, error);
    if (error instanceof SyncApiError && error.status === 404) return 'not-on-server';
    return 'failed';
  }
}

/** By version 1 of the protocol */
async function fetchToday(attachmentId: string): Promise<RepairResult> {
  const metadata = await syncRepository.getMetadata();
  if (!metadata?.syncEnabled || !metadata.apiKey || !metadata.syncEndpoint) return 'failed';

  const masterKey = keyManager.getMasterKey();
  if (!masterKey) return 'failed';

  const apiKey = await cryptoService.decryptText(JSON.parse(metadata.apiKey), masterKey.key);
  const result = await fetchAttachment(metadata.syncEndpoint, apiKey, attachmentId);
  // The id decides which file here is written, so it's never the server's to choose
  if (result.id !== attachmentId) {
    throw new Error('The server answered with another attachment');
  }
  // Nor is it trusted to send a file of this vault. A bad one stored here would count as
  // present, and never be asked for again.
  const blob = base64ToArrayBuffer(result.data);
  await cryptoService.decryptBinary(JSON.parse(new TextDecoder().decode(blob)), masterKey.key);
  await attachmentRepository.storeBlob(attachmentId, blob);
  return 'repaired';
}

/**
 * Permanently delete an undecryptable note. Uses the standard permanent-delete
 * path, which also writes a tombstone to the deletions store so the removal
 * propagates to the sync server and all other devices on the next push.
 * The store entry is only pruned once deletion succeeds.
 */
export async function deleteUndecryptableNote(id: string): Promise<void> {
  // Imported lazily to avoid a static import cycle with noteService
  const { noteService } = await import('./noteService');
  await noteService.permanentlyDeleteNote(id);
  undecryptableNotes.update(entries => entries.filter(e => e.id !== id));
}
