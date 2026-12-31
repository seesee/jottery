/**
 * What the editor saves, and from which copy of the note. Kept out of the component, as
 * this is where typed text or a new drawing could be lost.
 *
 * Every save says which stored note it was made from. If that isn't the stored one any
 * more, the save is refused, and what changed there is brought in here first.
 */
import { get } from 'svelte/store';
import { NoteChangedError, NoteReadOnlyError, NoteUnreadableError, NotFoundError } from '../errors';
import { attachmentRepository } from '../services/attachmentRepository';
import { conflictService } from '../services/conflictService';
import { noteRepository } from '../services/noteRepository';
import { noteService } from '../services/noteService';
import type { NoteBasis } from '../services/noteService';
import { settings } from '../stores/appStore';
import type { Attachment, DecryptedNote, Note } from '../types';
import { rewriteAttachmentReferences } from './attachmentMarkdown';
import { findSwaps } from './attachmentSwaps';
import { tellOnceUnlocked } from './pendingSave';
import { translate } from './translate';

/** What an editor holds of a note */
export interface EditorState {
  content: string;
  tags: string[];
  attachments: Attachment[];
  syntaxLanguage: string;
  wordWrap: boolean;
  showPreview: boolean;
}

export interface EditorView {
  read(): EditorState;
  /** Everything at once: the text refers to the attachments */
  write(state: EditorState): void;
}

export interface SavedNote {
  note: DecryptedNote;
  /** Whether text or tags had been changed in both places */
  conflict: boolean;
  /** Whether it is another note, made because the one being edited was gone, or can't be edited or read any more */
  isNew: boolean;
}

/** Why what was typed went into a new note, and what the user is told */
const SAVED_AS_NEW = {
  deleted: 'editor.deletedSavedAsNew',
  readOnly: 'editor.readOnlySavedAsNew',
  unreadable: 'editor.unreadableSavedAsNew',
};

const ids = (attachments: Attachment[]) => attachments.map(attachment => attachment.id);
const isSameList = (a: string[], b: string[]) => a.length === b.length && a.every((value, i) => value === b[i]);
const hasSameAttachments = (a: EditorState, b: EditorState) => isSameList(ids(a.attachments), ids(b.attachments));

function basisOf(note: Pick<Note, 'contentHash' | 'attachments'>): NoteBasis {
  return { contentHash: note.contentHash, attachmentIds: ids(note.attachments ?? []) };
}

export function stateOf(note: DecryptedNote): EditorState {
  return {
    content: note.content,
    tags: [...note.tags],
    attachments: [...(note.attachments ?? [])],
    syntaxLanguage: note.syntaxLanguage || 'plain',
    wordWrap: note.wordWrap ?? true,
    showPreview: note.showPreview ?? false,
  };
}

function isSameState(a: EditorState, b: EditorState): boolean {
  return a.content === b.content
    && isSameList(a.tags, b.tags)
    && hasSameAttachments(a, b)
    && a.syntaxLanguage === b.syntaxLanguage
    && a.wordWrap === b.wordWrap
    && a.showPreview === b.showPreview;
}

function isTextClash(base: EditorState, theirs: EditorState, mine: EditorState): boolean {
  return mine.content !== base.content && theirs.content !== base.content && mine.content !== theirs.content;
}

function isTagClash(base: EditorState, theirs: EditorState, mine: EditorState): boolean {
  return !isSameList(mine.tags, base.tags) && !isSameList(theirs.tags, base.tags) && !isSameList(mine.tags, theirs.tags);
}

/**
 * What is here and what it was made from, as if they had named a drawing edited there by
 * its new id from the start. The new id alone is then no change to the text.
 */
function followSwaps(base: EditorState, theirs: EditorState, mine: EditorState): { base: EditorState; mine: EditorState } {
  const swaps = findSwaps(base.attachments, theirs);
  if (swaps.size === 0) return { base, mine };

  const newIds = new Map([...swaps].map(([old, { id }]) => [old, id]));
  const follow = (state: EditorState): EditorState => ({
    ...state,
    content: rewriteAttachmentReferences(state.content, newIds),
    attachments: state.attachments.map(attachment => swaps.get(attachment.id) ?? attachment),
  });
  return { base: follow(base), mine: follow(mine) };
}

/** What was changed there, and where nothing was, what is here. Changed in both, here wins. */
function merge(base: EditorState, theirs: EditorState, mine: EditorState): EditorState {
  const known = new Set([...ids(base.attachments), ...ids(mine.attachments)]);
  const added = theirs.attachments.filter(attachment => !known.has(attachment.id));
  const inBase = new Set(ids(base.attachments));
  const inTheirs = new Set(ids(theirs.attachments));
  // Text typed here may still refer to a file that was removed there
  const isClash = isTextClash(base, theirs, mine);
  const kept = isClash
    ? mine.attachments
    : mine.attachments.filter(({ id }) => inTheirs.has(id) || !inBase.has(id));

  return {
    content: mine.content === base.content ? theirs.content : mine.content,
    tags: isSameList(mine.tags, base.tags) ? theirs.tags : mine.tags,
    attachments: hasSameAttachments(mine, base) && !isClash ? theirs.attachments : [...kept, ...added],
    syntaxLanguage: mine.syntaxLanguage === base.syntaxLanguage ? theirs.syntaxLanguage : mine.syntaxLanguage,
    wordWrap: mine.wordWrap === base.wordWrap ? theirs.wordWrap : mine.wordWrap,
    // Not something for another device to switch while the note is open
    showPreview: mine.showPreview,
  };
}

/** One note for as long as an editor shows it, and until its last save has ended */
export class EditorSession {
  private id: string;
  private base: EditorState;
  private basis: NoteBasis;

  constructor(note: DecryptedNote, private view: EditorView) {
    this.id = note.id;
    this.base = stateOf(note);
    this.basis = basisOf(note);
  }

  /** The note this saves to. Another one after a save that returned `isNew`. */
  get noteId(): string {
    return this.id;
  }

  read(): EditorState {
    return this.view.read();
  }

  get hasUnsaved(): boolean {
    return !isSameState(this.read(), this.base);
  }

  /** The editor is about to show something else. What it holds now stays with this. */
  detach(): void {
    let held = this.read();
    this.view = {
      read: () => held,
      write: state => { held = state; },
    };
  }

  /** Bring in the note as stored, keeping what was changed here since the last save */
  follow(note: DecryptedNote): void {
    const theirs = stateOf(note);
    const { base, mine } = followSwaps(this.base, theirs, this.read());
    this.put(merge(base, theirs, mine), note);
  }

  /** Show the note as stored, whatever was changed here: the user chose it */
  replaceWith(note: DecryptedNote): void {
    this.put({ ...stateOf(note), showPreview: this.read().showPreview }, note);
  }

  /**
   * Save what the editor holds, if any of it is unsaved. Not while another write to the
   * note is under way: see `createSaveQueue`.
   *
   * If the text was changed in both places, what was typed here is saved, and the other
   * text is kept in history. With sync it is also the other side of a conflict, and
   * without, the user is told.
   *
   * If the note is gone, or was locked or archived elsewhere, what was typed is saved as a
   * new one, and the user is told. One that is still there stays as it is, and is shown
   * again if nothing is left of its text here.
   *
   * One whose stored copy can't be read counts as gone, and that copy stays as it is. If only
   * how it is shown was changed, there is nothing to save until something is typed.
   */
  async save(): Promise<SavedNote | null> {
    if (!this.hasUnsaved) return null;
    try {
      return await this.saveToNote();
    } catch (error) {
      const isReadOnly = error instanceof NoteReadOnlyError;
      const isUnreadable = error instanceof NoteUnreadableError;
      if (!isReadOnly && !isUnreadable && (!(error instanceof NotFoundError) || await noteService.getNote(this.noteId))) throw error;
      const held = this.read();
      const saved = await this.saveAsNew(isReadOnly ? 'readOnly' : isUnreadable ? 'unreadable' : 'deleted');
      if (saved) return saved;
      if (isUnreadable && !this.isEdited(held)) {
        this.base = held;
        return null;
      }
      const stored = isReadOnly && await noteService.getNote(this.noteId);
      if (!stored) throw error;
      if (!isSameState(this.read(), held)) return this.save(); // Typed since
      this.replaceWith(stored);
      return null;
    }
  }

  private async saveToNote(): Promise<SavedNote> {
    for (let conflict = false; ; ) {
      const saving = this.read();
      try {
        const saved = await noteService.updateNote(this.noteId, saving, this.basis);
        this.base = saving;
        this.basis = basisOf(saved);
        if (conflict && !get(settings).syncEnabled) {
          tellOnceUnlocked(translate('editor.otherVersionKept'), 'info');
        }
        return {
          note: { ...saved, content: saving.content, tags: saving.tags, decryptedAt: Date.now() },
          conflict,
          isNew: false,
        };
      } catch (error) {
        if (!(error instanceof NoteChangedError)) throw error;
      }

      const stored = await noteService.getNote(this.noteId);
      if (!stored) throw new NotFoundError('Note', this.noteId);

      const theirs = stateOf(stored);
      const { base, mine } = followSwaps(this.base, theirs, this.read());
      // A note that can't be edited keeps its own side, and what was typed goes into another
      const isReadOnly = stored.locked || stored.archived;
      if (!isReadOnly && (isTextClash(base, theirs, mine) || isTagClash(base, theirs, mine))) {
        conflict = true;
        if (get(settings).syncEnabled) {
          await conflictService.raiseConflictWithStoredNote(this.noteId);
        }
        await noteService.keepClosingVersion(this.noteId);
      }
      this.follow(stored);
    }
  }

  /** Whether more was changed than how the note is shown */
  private isEdited(held: EditorState): boolean {
    return held.content !== this.base.content || !isSameList(held.tags, this.base.tags) || !hasSameAttachments(held, this.base);
  }

  /**
   * Go on in a new note, with what the editor holds. The files deleted with the old note
   * are left out. If that is still there, the two share its files, and one of them may be
   * still to come. Returns null if nothing was typed that would be lost.
   */
  private async saveAsNew(reason: keyof typeof SAVED_AS_NEW): Promise<SavedNote | null> {
    const held = this.read();
    if (!this.isEdited(held)) return null;
    const hasOtherTags = !isSameList(held.tags, this.base.tags);

    const blobs = await Promise.all(held.attachments.map(({ id }) => attachmentRepository.getBlob(id)));
    const old = reason === 'deleted' ? null : await noteRepository.getById(this.noteId);
    const shared = new Set(ids(old?.attachments ?? []));
    const gone = new Set(ids(held.attachments.filter(({ id }, i) => !blobs[i] && !shared.has(id))));
    const withoutGone = (state: EditorState): EditorState => (
      { ...state, attachments: state.attachments.filter(({ id }) => !gone.has(id)) }
    );
    const saving = withoutGone(held);
    const isEmpty = !saving.content.trim() && saving.attachments.length === 0;
    if (isEmpty && !(hasOtherTags && saving.tags.length > 0)) return null;

    const { content, tags, ...options } = saving;
    const made = await noteService.createNote(content, tags, options);
    this.id = made.id;
    this.base = saving;
    this.basis = basisOf(made);
    if (gone.size > 0) this.view.write(withoutGone(this.read()));
    tellOnceUnlocked(translate(SAVED_AS_NEW[reason]), 'info');
    return { note: { ...made, content, tags, decryptedAt: Date.now() }, conflict: false, isNew: true };
  }

  /**
   * Save what is unsaved, then show the note as it is stored now, which may have been
   * changed by something else. Returns the last save, as `save` does.
   */
  async refresh(): Promise<SavedNote | null> {
    for (let saved = await this.save(); ; ) {
      const stored = await this.readStored();
      if (!stored) return saved;
      if (!this.hasUnsaved) {
        this.follow(stored);
        return saved;
      }
      // Typed while the note was read. Only a save can tell whether that clashes with it.
      const next = await this.save();
      saved = next && { note: next.note, conflict: next.conflict || !!saved?.conflict, isNew: next.isNew || !!saved?.isNew };
    }
  }

  /** The note as stored, or null if it is gone or can't be read */
  private async readStored(): Promise<DecryptedNote | null> {
    try {
      return await noteService.getNote(this.noteId);
    } catch (error) {
      if (error instanceof NoteUnreadableError) return null;
      throw error;
    }
  }

  private put(state: EditorState, stored: DecryptedNote): void {
    this.view.write(state);
    this.base = { ...stateOf(stored), showPreview: state.showPreview };
    this.basis = basisOf(stored);
  }
}

export type SaveQueue = <T>(task: () => Promise<T>) => Promise<T>;

/**
 * Runs one task at a time, in order. Two saves made from the same copy of a note would
 * refuse each other.
 */
export function createSaveQueue(): SaveQueue {
  let last: Promise<unknown> = Promise.resolve();
  return task => {
    const run = last.then(task);
    last = run.catch(() => {});
    return run;
  };
}
