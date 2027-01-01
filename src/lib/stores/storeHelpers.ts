/**
 * Store helper utilities for common note store operations
 * Reduces code duplication across components
 */

import type { DecryptedNote, SortOrder } from '../types';
import { get, writable } from 'svelte/store';
import { filteredNotes, inboxItems, notes, remoteNoteUpdate, settings } from './appStore';
import { searchService } from '../services/searchService';
import { isApplicationLockedError } from '../errors';
import { noteService } from '../services/noteService';
import { removePrintFrames } from '../utils/printFrames';
import { toast } from '../utils/toast.svelte';

/**
 * Drop everything decrypted that the app holds, for when it locks. Not part of lock():
 * a key can be cleared without that, by keyManager's own timer or a failed save.
 */
export function clearDecryptedState(): void {
  notes.set([]);
  filteredNotes.set([]);
  inboxItems.set([]);
  searchService.indexNotes([]);
  removePrintFrames();
  toast.clear();
}

/**
 * Update a single note in the notes store
 * Finds the note by ID and replaces it with the updated version
 * Uses get/set pattern to ensure proper Svelte reactivity for derived stores
 */
export function updateNoteInStore(updatedNote: DecryptedNote): void {
  const allNotes = get(notes);
  const index = allNotes.findIndex(n => n.id === updatedNote.id);
  if (index !== -1) {
    // Create completely new array with new note object to trigger reactivity
    const newNotes = allNotes.map((n, i) => i === index ? updatedNote : n);
    notes.set(newNotes);
  }
}

/**
 * Load every note into the store and search again. If the app locks meanwhile this does
 * nothing, as unlocking loads them.
 * @returns Whether they were loaded
 */
export async function reloadNotes(sortOrder: SortOrder): Promise<boolean> {
  try {
    const allNotes = await noteService.getNotesForList(sortOrder);
    notes.set(allNotes);
    searchService.indexNotes(allNotes);
    return true;
  } catch (error) {
    if (isApplicationLockedError(error)) return false;
    throw error;
  }
}

/** Goes up whenever everything was read again. For what keeps a list of its own, like the saved searches */
export const vaultReloads = writable(0);

/**
 * Read everything again that the app holds of the vault: after this device has joined an account,
 * or tried to, as what came before it stopped is stored. The open editor follows as after a pull,
 * so what was typed there stays.
 */
export async function reloadVault(): Promise<void> {
  const before = get(notes).map(({ id }) => id);
  if (!await reloadNotes(get(settings).sortOrder)) return;
  remoteNoteUpdate.set({ ids: [...new Set([...before, ...get(notes).map(({ id }) => id)])] });
  vaultReloads.update(times => times + 1);
}

/**
 * Bring the store, search and open editor up to date after a conflict is resolved.
 * Resolving writes straight to storage, and Keep Both adds a note.
 */
export async function reloadNotesAfterConflict(noteId: string, sortOrder: SortOrder): Promise<void> {
  if (await reloadNotes(sortOrder)) {
    remoteNoteUpdate.set({ ids: [noteId], resolved: true });
  }
}

/**
 * Update a single note in both the notes store and search index
 * This is the most common pattern used after saving a note
 */
export function updateNoteInStoreAndSearch(updatedNote: DecryptedNote): void {
  updateNoteInStore(updatedNote);
  searchService.updateNote(updatedNote);
}

/**
 * Remove a note from the notes store by ID
 */
export function removeNoteFromStore(noteId: string): void {
  notes.update(allNotes => allNotes.filter(n => n.id !== noteId));
}

/**
 * Remove a note from both the notes store and search index
 */
export function removeNoteFromStoreAndSearch(noteId: string): void {
  removeNoteFromStore(noteId);
  searchService.removeNote(noteId);
}

/**
 * Add a note to the notes store at a specific position
 * @param note The note to add
 * @param afterPinned If true, inserts after pinned notes (default for new unpinned notes)
 */
export function addNoteToStore(note: DecryptedNote, afterPinned = true): void {
  notes.update(allNotes => {
    if (afterPinned && !note.pinned) {
      // Insert after pinned notes
      const pinnedCount = allNotes.filter(n => n.pinned).length;
      const newNotes = [...allNotes];
      newNotes.splice(pinnedCount, 0, note);
      return newNotes;
    }
    // Add to beginning if pinned or afterPinned is false
    return [note, ...allNotes];
  });
}

/**
 * Add a note to both the notes store and search index
 */
export function addNoteToStoreAndSearch(note: DecryptedNote, afterPinned = true): void {
  addNoteToStore(note, afterPinned);
  searchService.updateNote(note);
}
