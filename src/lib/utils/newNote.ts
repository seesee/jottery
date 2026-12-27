import type { DecryptedNote } from '../types';
import { DRAWING_LANGUAGE } from './drawingNote';

/**
 * A blank note (no content and no tags) to open in place of making another. Only a
 * drawing will do for a new drawing, and only something else for a new note.
 */
export function reusableBlank(
  notes: readonly DecryptedNote[],
  kind: 'note' | 'drawing'
): DecryptedNote | undefined {
  return notes.find(note => {
    if (note.deleted || note.tags.length > 0 || note.content.trim() !== '') return false;
    const isDrawing = note.syntaxLanguage === DRAWING_LANGUAGE;
    // A locked or archived drawing opens for viewing only
    return kind === 'drawing' ? isDrawing && !note.locked && !note.archived : !isDrawing;
  });
}
