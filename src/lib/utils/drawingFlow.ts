/**
 * What the drawing canvas does to a note. Kept out of the components, as this is where a
 * drawing, or text typed beside it, could be lost.
 */
import { DrawingTooLargeError } from '../../../ink/src';
import type { Drawing } from '../../../ink/src';
import { AttachmentNotOnNoteError, NoteChangedError, NoteReadOnlyError, NoteUnreadableError, NotFoundError } from '../errors';
import { attachmentService } from '../services/attachmentService';
import { newDrawingFile, saveDrawing } from '../services/inkService';
import { noteService } from '../services/noteService';
import type { Attachment, DecryptedNote } from '../types';
import type { SaveQueue } from './editorSession';
import { attachmentMarkdown } from './attachmentMarkdown';
import { findSwaps } from './attachmentSwaps';
import { removeNoteFromStoreAndSearch } from '../stores/storeHelpers';

/** The editor, as a drawing sees it. Used with no other write to the note under way. */
export interface EditorHooks {
  /** Save whatever is unsaved. Throws if that fails. */
  flush(): Promise<void>;
  /** Show the note as now stored: text and attachments at once */
  apply(note: DecryptedNote): void;
  /** Show a note that was made for a drawing, or changed after that. The editor isn't in it. */
  created(note: DecryptedNote): void;
  /**
   * Runs a task with no other write to the note under way. For what makes several changes
   * by itself, as the pages of a Drawing note do. A single `OpenDrawing` is for its caller to queue.
   */
  inOrder?: SaveQueue;
}

/** How a drawing goes in a note's text, if not as an image in Markdown */
export interface TextRules {
  /** The note's text with the drawing in it. `beside` has taken its place in the note. */
  insert(note: DecryptedNote, attachmentId: string, beside: string | null): string;
  /** A note for the drawing alone, as its own can't be changed any more */
  alone(attachmentId: string): { content: string; syntaxLanguage: string };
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

/** A text without an attachment's image, nor its line if there was nothing else on it */
function withoutImage(text: string, attachmentId: string): string {
  const image = `!\\[(?:\\\\.|[^\\\\\\]])*\\]\\(attachment:${attachmentId}\\)`;
  return text
    .replace(new RegExp(`^[ \\t]*${image}[ \\t]*\\n|\\n[ \\t]*${image}[ \\t]*$`, 'gm'), '')
    .replace(new RegExp(image, 'g'), '');
}

/** The drawings given to `asOpened` */
const openings = new WeakSet<Drawing>();

/**
 * Give the result to `OpenDrawing.save` to have the note as if the canvas had never been
 * opened: what it saved since is taken back, in whatever way it had been saved. It goes
 * the way of any save, so that nothing comes between.
 */
export function asOpened(drawing: Drawing): Drawing {
  const opening = { ...drawing };
  openings.add(opening);
  return opening;
}

/**
 * Where a drawing went: into its own place, beside the one that has taken that, or into a
 * note made for it, as its own can't be changed any more
 */
export type SavedAs = 'same' | 'separate' | 'newNote';

type Opened =
  /** A new drawing, which goes to this place */
  | { place: Place }
  /** One of the note's, with the attachments that the note listed. Null for a new one with rules of its own. */
  | { attachment: Attachment | null; listed: readonly Attachment[] };

/** How often to look at a note again that keeps changing */
export const ATTEMPTS = 5;

export const basisOf = (note: DecryptedNote) => ({
  contentHash: note.contentHash,
  attachmentIds: note.attachments.map(({ id }) => id),
});

/** The note isn't what it was a moment ago, so it is worth looking again */
const isOutdated = (error: unknown) =>
  error instanceof NoteChangedError
  || error instanceof AttachmentNotOnNoteError
  || error instanceof NoteReadOnlyError
  || error instanceof NoteUnreadableError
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
  /** If the note got it from here, and not only another in its place: the text before and after */
  private added: { before: string; after: string; id: string } | null = null;

  constructor(
    private hooks: EditorHooks,
    private noteId: string,
    opened: Opened,
    private now: () => Date = () => new Date(),
    private rules?: TextRules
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
        return await (openings.has(drawing) ? this.takeBack(drawing) : this.trySave(drawing));
      } catch (error) {
        if (!isOutdated(error) || attempt === ATTEMPTS) throw error;
      }
    }
  }

  /** The note as stored, with what the editor held. Null if it is gone, or can't be read, which counts as that */
  private async currentNote(): Promise<DecryptedNote | null> {
    if (!this.isElsewhere) {
      try {
        await this.hooks.flush();
      } catch (error) {
        // The note as stored says what to do about it
        if (!isOutdated(error)) throw error;
      }
    }
    try {
      return await noteService.getNote(this.noteId);
    } catch (error) {
      if (error instanceof NoteUnreadableError) return null;
      throw error;
    }
  }

  private async takeBack(opening: Drawing): Promise<SavedAs> {
    const note = await this.currentNote();
    const { attachment, added } = this;
    // Someone else has removed or replaced it
    if (!attachment || !note || note.deleted || !note.attachments.some(({ id }) => id === attachment.id)) return 'same';
    if (note.locked || note.archived) throw new NoteReadOnlyError(note.id);

    if (!added) {
      const saved = await saveDrawing(note.id, attachment, opening);
      await this.settle(saved.attachment);
      return 'same';
    }

    const isAsLeft = note.content === added.after.replace(added.id, attachment.id);
    const content = isAsLeft ? added.before : withoutImage(note.content, attachment.id);
    const attachments = note.attachments.filter(({ id }) => id !== attachment.id);
    if (this.isElsewhere && !content.trim() && attachments.length === 0) {
      await noteService.deleteNote(note.id);
      await this.settle(null);
      removeNoteFromStoreAndSearch(note.id);
      return 'same';
    }
    await noteService.updateNote(note.id, { content, attachments }, basisOf(note));
    await this.settle(null);
    return 'same';
  }

  private async trySave(drawing: Drawing): Promise<SavedAs> {
    const note = await this.currentNote();
    if (!note || note.deleted || note.locked || note.archived) {
      return this.saveInNewNote(drawing, note?.tags ?? []);
    }

    const { attachment } = this;
    if (attachment && note.attachments.some(({ id }) => id === attachment.id)) {
      const saved = await saveDrawing(note.id, attachment, drawing);
      await this.settle(saved.attachment);
      return 'same';
    }

    await this.addTo(note, drawing, (markdown, id) => {
      const successor = attachment && (findSwaps(this.listed, note).get(attachment.id) ?? attachment);
      if (this.rules) return this.rules.insert(note, id, successor?.id ?? null);
      if (successor) return insertBelow(note.content, successor.id, markdown);
      return this.place ? insertAtPlace(this.place, note.content, markdown) : markdown;
    });
    return attachment ? 'separate' : 'same';
  }

  /** Add it to a note as another drawing. If that fails, its file goes again. */
  private async addTo(
    note: DecryptedNote,
    drawing: Drawing,
    textWith: (markdown: string, attachmentId: string) => string
  ): Promise<void> {
    const { attachment, markdown } = await this.makeAttachment(drawing);
    const content = textWith(markdown, attachment.id);
    try {
      await noteService.updateNote(note.id, { content, attachments: [...note.attachments, attachment] }, basisOf(note));
    } catch (error) {
      await attachmentService.deleteAttachment(attachment);
      throw error;
    }
    this.added = { before: note.content, after: content, id: attachment.id };
    await this.settle(attachment);
  }

  private async saveInNewNote(drawing: Drawing, tags: string[]): Promise<SavedAs> {
    const { attachment, markdown } = await this.makeAttachment(drawing);
    try {
      const { content, ...options } = this.rules?.alone(attachment.id) ?? { content: markdown };
      const made = await noteService.createNote(content, tags, { ...options, attachments: [attachment] });
      this.noteId = made.id;
      this.isElsewhere = true;
      this.added = { before: '', after: content, id: attachment.id };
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
  private async settle(attachment: Attachment | null): Promise<void> {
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

export type CancelQuestion = 'discard' | 'remove' | 'restore';

export interface DrawingSaver {
  /** Whether there is anything to save. Ends a stroke in progress, keeping it. */
  isDirty(): boolean;
  /** The same, but leaves a stroke in progress alone, and out of account */
  hasChanges(): boolean;
  /**
   * What to ask before Cancel leaves everything as it was: whether to discard what was
   * never saved, to remove a new drawing that the note got meanwhile, or to restore the
   * one it had. Null if there is nothing to lose. Ends a stroke in progress.
   */
  cancelQuestion(): CancelQuestion | null;
  /** Have the note as if the canvas had never been opened. There are no changes after that. */
  revert(): Promise<void>;
  /** Save what is there now, unless that was saved already. */
  save(): Promise<void>;
}

/**
 * Saves when asked: once for each state of the drawing, and never two at a time.
 * @param isNew - Whether the note doesn't have the drawing yet. It then isn't worth saving
 *   until something is drawn.
 * @param isUnsaved - Whether the drawing as given is one that couldn't be saved before
 */
export function createDrawingSaver(
  source: DrawingSource,
  save: (drawing: Drawing) => Promise<void>,
  isNew = false,
  isUnsaved = false
): DrawingSaver {
  // The session replaces a drawing and never changes it, so another object is another drawing
  const opened = source.session.drawing();
  let saved = isUnsaved ? null : opened;
  let isReverted = false;
  let hasSaved = false;
  let last: Promise<void> = Promise.resolve();

  const hasChanges = () => {
    const drawing = source.session.drawing();
    const isNothing = isNew && !hasSaved && drawing.strokes.length === 0;
    return !isReverted && drawing !== saved && !isNothing;
  };

  return {
    hasChanges,
    cancelQuestion() {
      source.finish();
      if (hasSaved) return isNew ? 'remove' : 'restore';
      return hasChanges() ? 'discard' : null;
    },
    revert() {
      const run = last.then(async () => {
        await save(asOpened(opened));
        isReverted = true;
      });
      last = run.catch(() => {});
      return run;
    },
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
