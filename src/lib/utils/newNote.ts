import { noteService } from '../services/noteService';
import type { DecryptedNote } from '../types';
import { DRAWING_LANGUAGE } from './drawingNote';

type Kind = 'note' | 'drawing';

function isReusable(note: DecryptedNote, kind: Kind): boolean {
  if (note.deleted || note.tags.length > 0 || note.content.trim() !== '') return false;
  const isDrawing = note.syntaxLanguage === DRAWING_LANGUAGE;
  // A locked or archived drawing opens for viewing only
  return kind === 'drawing' ? isDrawing && !note.locked && !note.archived : !isDrawing;
}

/**
 * A blank note (no content and no tags) to open in place of making another. Only a
 * drawing will do for a new drawing, and only something else for a new note.
 */
export function reusableBlank(notes: readonly DecryptedNote[], kind: Kind): DecryptedNote | undefined {
  return notes.find(note => isReusable(note, kind));
}

/**
 * The same, but as stored: the list may not know yet what another tab, a sync or the
 * editor has put in a note. Undefined if none of them is still blank.
 */
export async function blankToReuse(notes: readonly DecryptedNote[], kind: Kind): Promise<DecryptedNote | undefined> {
  for (const listed of notes) {
    if (!isReusable(listed, kind)) continue;
    const stored = await noteService.getNote(listed.id);
    if (stored && isReusable(stored, kind)) return stored;
  }
  return undefined;
}
