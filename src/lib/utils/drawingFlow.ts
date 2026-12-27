/**
 * What the drawing canvas does to a note. Kept out of the components, as this is where a
 * drawing, or text typed beside it, could be lost.
 */
import { DrawingTooLargeError } from '../../../ink/src';
import type { Drawing } from '../../../ink/src';
import { AttachmentNotOnNoteError, NoteChangedError, NoteReadOnlyError, NotFoundError } from '../errors';
import { attachmentService } from '../services/attachmentService';
import { newDrawingFile, saveDrawing } from '../services/inkService';
import { noteService } from '../services/noteService';
import type { Attachment, DecryptedNote } from '../types';
import { attachmentMarkdown } from './attachmentMarkdown';
import { findSwaps } from './attachmentSwaps';

/** The editor, as a drawing sees it. Used with no other write to the note under way. */
export interface EditorHooks {
  /** Save whatever is unsaved. Throws if that fails. */
  flush(): Promise<void>;
  /** Show the note as now stored: text and attachments at once */
  apply(note: DecryptedNote): void;
  /** Show a note that was made for a drawing, or changed after that. The editor isn't in it. */
  created(note: DecryptedNote): void;
}

/** An image that stands for a drawing not made yet */
export const PLACE = '![drawing](attachment:00000000-0000-4000-8000-000000000000)';

/** Where the cursor was when the canvas opened */
export interface Place {
  /** The text at the time */
  text: string;
  /** The same as the editor would have it with `PLACE` put at the cursor */
  marked: string;
}

/** Put Markdown at a place in a text that may have been changed since */
export function insertAtPlace(place: Place, text: string, markdown: string): string {
  const at = place.marked.indexOf(PLACE);
  if (at !== -1) {
    const before = place.marked.slice(0, at);
    const after = place.marked.slice(at + PLACE.length);
    if (text === place.text) return before + markdown + after;
    if (before && text.startsWith(before)) return before + markdown + text.slice(before.length);
    if (after && text.endsWith(after)) return text.slice(0, -after.length) + markdown + after;
  }
  return text.trim() ? `${text}\n\n${markdown}` : markdown;
}

/** Put Markdown on a line of its own, below the first one that shows an attachment, or at the end */
function insertBelow(text: string, attachmentId: string, markdown: string): string {
  const shown = text.indexOf(`attachment:${attachmentId}`);
  const lineEnd = shown === -1 ? -1 : text.indexOf('\n', shown);
  const at = lineEnd === -1 ? text.length : lineEnd;
  return `${text.slice(0, at)}${text ? '\n' : ''}${markdown}${text.slice(at)}`;
}

/**
 * Where a drawing went: into its own place, beside the one that has taken that, or into a
 * note made for it, as its own can't be changed any more
 */
export type SavedAs = 'same' | 'separate' | 'newNote';

type Opened =
  /** A new drawing, which goes to this place */
  | { place: Place }
  /** One of the note's, with the attachments that the note listed */
  | { attachment: Attachment; listed: readonly Attachment[] };

const ATTEMPTS = 5;

/** The note isn't what it was a moment ago, so it is worth looking again */
const isOutdated = (error: unknown) =>
  error instanceof NoteChangedError
  || error instanceof AttachmentNotOnNoteError
  || error instanceof NoteReadOnlyError
  || error instanceof NotFoundError;

/**
 * A drawing on the canvas, and where it is saved. Whatever became of its note or of the
 * drawing it was opened from, what was drawn is kept somewhere.
 */
export class OpenDrawing {
  /** What it was saved as last, or opened from. Null for a new one. */
  attachment: Attachment | null;
  private listed: readonly Attachment[] = [];
  private place: Place | null = null;
  /** Whether its note is one made for it, and not the one in the editor */
  private isElsewhere = false;

  constructor(
    private hooks: EditorHooks,
    private noteId: string,
    opened: Opened,
    private now: () => Date = () => new Date()
  ) {
    this.attachment = null;
    if ('place' in opened) {
      this.place = opened.place;
    } else {
      this.attachment = opened.attachment;
      this.listed = opened.listed;
    }
  }

  /** If this rejects, nothing was changed but that unsaved text may have been saved. */
  async save(drawing: Drawing): Promise<SavedAs> {
    for (let attempt = 1; ; attempt++) {
      try {
        return await this.trySave(drawing);
      } catch (error) {
        if (!isOutdated(error) || attempt === ATTEMPTS) throw error;
      }
    }
  }

  private async trySave(drawing: Drawing): Promise<SavedAs> {
    if (!this.isElsewhere) {
      try {
        await this.hooks.flush();
      } catch (error) {
        // The note as stored says what to do about it
        if (!isOutdated(error)) throw error;
      }
    }

    const note = await noteService.getNote(this.noteId);
    if (!note || note.deleted || note.locked || note.archived) {
      return this.saveInNewNote(drawing, note?.tags ?? []);
    }

    const { attachment } = this;
    if (attachment && note.attachments.some(({ id }) => id === attachment.id)) {
      const saved = await saveDrawing(note.id, attachment, drawing);
      await this.settle(saved.attachment);
      return 'same';
    }

    await this.addTo(note, drawing, markdown => {
      if (!attachment) return this.place ? insertAtPlace(this.place, note.content, markdown) : markdown;
      const successor = findSwaps(this.listed, note).get(attachment.id) ?? attachment;
      return insertBelow(note.content, successor.id, markdown);
    });
    return attachment ? 'separate' : 'same';
  }

  /** Add it to a note as another drawing. If that fails, its file goes again. */
  private async addTo(note: DecryptedNote, drawing: Drawing, textWith: (markdown: string) => string): Promise<void> {
    const { attachment, markdown } = await this.makeAttachment(drawing);
    try {
      await noteService.updateNote(
        note.id,
        { content: textWith(markdown), attachments: [...note.attachments, attachment] },
        { contentHash: note.contentHash, attachmentIds: note.attachments.map(({ id }) => id) }
      );
    } catch (error) {
      await attachmentService.deleteAttachment(attachment);
      throw error;
    }
    await this.settle(attachment);
  }

  private async saveInNewNote(drawing: Drawing, tags: string[]): Promise<SavedAs> {
    const { attachment, markdown } = await this.makeAttachment(drawing);
    try {
      const made = await noteService.createNote(markdown, tags, { attachments: [attachment] });
      this.noteId = made.id;
      this.isElsewhere = true;
    } catch (error) {
      await attachmentService.deleteAttachment(attachment);
      throw error;
    }
    await this.settle(attachment);
    return 'newNote';
  }

  private async makeAttachment(drawing: Drawing): Promise<{ attachment: Attachment; markdown: string }> {
    const file = await newDrawingFile({ ...drawing, parent: this.attachment?.id.toLowerCase() ?? null }, this.now());
    const attachment = await attachmentService.addAttachment(file);
    return { attachment, markdown: attachmentMarkdown(attachment, file.name, '') };
  }

  /** It was saved: go on from there, and show it */
  private async settle(attachment: Attachment): Promise<void> {
    this.attachment = attachment;
    const note = await noteService.getNote(this.noteId);
    if (!note) return;
    this.listed = note.attachments;
    if (this.isElsewhere) this.hooks.created(note);
    else this.hooks.apply(note);
  }
}

/** What to tell the user when a drawing couldn't be saved */
export function drawingErrorKey(error: unknown): string {
  if (error instanceof DrawingTooLargeError) return 'ink.tooLarge';
  if (error instanceof NoteChangedError) return 'ink.noteChanged';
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
  /** The same, but leaves a stroke in progress alone, and out of account */
  hasChanges(): boolean;
  /** Whether anything was saved since the canvas opened */
  hasSaved(): boolean;
  /** Save what is there now, unless that was saved already. */
  save(): Promise<void>;
}

/**
 * Saves when asked: once for each state of the drawing, and never two at a time.
 * @param isNew - Whether the note doesn't have the drawing yet. It then isn't worth saving
 *   until something is drawn.
 */
export function createDrawingSaver(
  source: DrawingSource,
  save: (drawing: Drawing) => Promise<void>,
  isNew = false
): DrawingSaver {
  // The session replaces a drawing and never changes it, so another object is another drawing
  let saved = source.session.drawing();
  let hasSaved = false;
  let last: Promise<void> = Promise.resolve();

  const hasChanges = () => {
    const drawing = source.session.drawing();
    const isNothing = isNew && !hasSaved && drawing.strokes.length === 0;
    return drawing !== saved && !isNothing;
  };

  return {
    hasChanges,
    hasSaved: () => hasSaved,
    isDirty() {
      source.finish();
      return hasChanges();
    },
    save() {
      source.finish();
      const run = last.then(async () => {
        if (!hasChanges()) return;
        const drawing = source.session.drawing();
        await save(drawing);
        saved = drawing;
        hasSaved = true;
      });
      last = run.catch(() => {});
      return run;
    },
  };
}
