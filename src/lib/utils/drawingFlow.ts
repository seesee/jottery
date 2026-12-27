/**
 * What the drawing canvas does to a note. Kept out of the components, as this is where a
 * drawing, or text typed beside it, could be lost.
 */
import { DrawingTooLargeError } from '../../../ink/src';
import type { Drawing } from '../../../ink/src';
import { AttachmentNotOnNoteError, NoteChangedError, NoteReadOnlyError, NotFoundError } from '../errors';
import { attachmentService } from '../services/attachmentService';
import { blankDrawingFile, saveDrawing } from '../services/inkService';
import { noteService } from '../services/noteService';
import type { Attachment, DecryptedNote } from '../types';
import { attachmentMarkdown } from './attachmentMarkdown';

/** The editor, as a drawing sees it. Used with no other write to the note under way. */
export interface EditorHooks {
  /** Save whatever is unsaved. Throws if that fails. */
  flush(): Promise<void>;
  current(): { noteId: string; content: string; attachments: Attachment[] };
  /** Add to the attachments, not saved yet */
  attach(attachment: Attachment): void;
  /** At the cursor. Not saved yet. */
  insertReference(markdown: string): void;
  /** Show the note as now stored: text and attachments at once */
  apply(note: DecryptedNote): void;
}

/** Put a blank drawing in the note. The caller then opens it. */
export async function insertNewDrawing(hooks: EditorHooks, now: Date): Promise<Attachment> {
  const { noteId } = hooks.current();
  const file = await blankDrawingFile('plain', now);
  const attachment = await attachmentService.addAttachment(file);

  if (hooks.current().noteId !== noteId) {
    await attachmentService.deleteAttachment(attachment);
    throw new NoteChangedError(noteId);
  }

  // In one tick, so no save sees the one without the other
  hooks.attach(attachment);
  hooks.insertReference(attachmentMarkdown(attachment, file.name, ''));
  await hooks.flush();
  return attachment;
}

/** Save an edited drawing in the place of the one it was opened from. Returns the new one. */
export async function saveOpenDrawing(hooks: EditorHooks, attachment: Attachment, drawing: Drawing): Promise<Attachment> {
  await hooks.flush();
  const { noteId } = hooks.current();
  const saved = await saveDrawing(noteId, attachment, drawing);
  const note = await noteService.getNote(noteId);
  if (note) hooks.apply(note);
  return saved.attachment;
}

/** What to tell the user when a drawing couldn't be saved */
export function drawingErrorKey(error: unknown): string {
  if (error instanceof DrawingTooLargeError) return 'ink.tooLarge';
  if (error instanceof NoteChangedError) return 'ink.noteChanged';
  if (error instanceof NoteReadOnlyError) return 'ink.readOnly';
  if (error instanceof AttachmentNotOnNoteError || error instanceof NotFoundError) return 'ink.gone';
  return 'ink.saveFailed';
}

/** The part of the canvas that saving needs */
interface DrawingSource {
  finish(): void;
  readonly session: { drawing(): Drawing };
}

export interface DrawingSaver {
  /** Whether there is anything to save. Ends a stroke in progress, keeping it. */
  isDirty(): boolean;
  /** Save what is there now, unless that was saved already. */
  save(): Promise<void>;
}

/** Saves when asked: once for each state of the drawing, and never two at a time. */
export function createDrawingSaver(source: DrawingSource, save: (drawing: Drawing) => Promise<void>): DrawingSaver {
  // The session replaces a drawing and never changes it, so another object is another drawing
  let saved = source.session.drawing();
  let last: Promise<void> = Promise.resolve();

  return {
    isDirty() {
      source.finish();
      return source.session.drawing() !== saved;
    },
    save() {
      source.finish();
      const run = last.then(async () => {
        const drawing = source.session.drawing();
        if (drawing === saved) return;
        await save(drawing);
        saved = drawing;
      });
      last = run.catch(() => {});
      return run;
    },
  };
}
