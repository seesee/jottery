/**
 * The pages of an open Drawing note, and every change made to them. Kept out of the
 * component, as this is where a page could be lost: it only shows what is here.
 *
 * The note's text is what counts. `follow` reads it whenever it changes, from here or
 * from elsewhere, and finds the pages known so far in it again.
 */
import { get } from 'svelte/store';
import { locale } from 'svelte-i18n';
import { newDrawing } from '../../../ink/src';
import type { Drawing } from '../../../ink/src';
import { NoteChangedError, NoteReadOnlyError, NotFoundError } from '../errors';
import { loadDrawing } from '../services/inkService';
import type { LoadedDrawing } from '../services/inkService';
import { noteService } from '../services/noteService';
import type { Attachment, DecryptedNote } from '../types';
import { findSwaps } from './attachmentSwaps';
import { ATTEMPTS, OpenDrawing, basisOf } from './drawingFlow';
import type { EditorHooks } from './drawingFlow';
import {
  DRAWING_LANGUAGE,
  pageLine,
  readDrawingNote,
  withPageAppended,
  withPageMoved,
  withPageRemoved,
  withPageRenamed,
} from './drawingNote';
import { createSaveQueue } from './editorSession';
import type { SaveQueue } from './editorSession';
import { tellOnceUnlocked } from './pendingSave';
import { translate } from './translate';

export type PageState = {
  /** The same for as long as the note is open, whatever is drawn */
  key: string;
  attachmentId: string | null;
  label: string;
  /**
   * `new` is a page only on the screen, until it has a stroke. The rest is only known for
   * sure of a page that was opened: until then one is a `drawing` if the note lists its file.
   */
  status: 'drawing' | 'newer' | 'tooDetailed' | 'plain' | 'missing' | 'new';
};

/** The page on the canvas, as it was opened and since saved */
interface Shown {
  /** Of its page, which may be gone from the note */
  key: string;
  /** What it was opened from. A page that is drawn on goes by `target` from then on. */
  attachmentId: string | null;
  /** Where it is saved. Null if it can't be drawn on. */
  target: OpenDrawing | null;
  label: string;
  /** The keys of the pages before it, the nearest first */
  previous: string[];
  /** The drawing that the note has */
  saved: Drawing | null;
}

const lower = (id: string | null | undefined) => id?.toLowerCase() ?? null;

export class DrawingPages {
  pages: PageState[] = [];
  /** Whether the note has text that isn't a page */
  hasOtherText = false;
  /** The file of the open page, if it is there, to show when it can't be drawn on */
  picture: Blob | null = null;
  /** For a locked or archived note. A page that was opened before can still be saved. */
  readOnly = false;

  private hooks: EditorHooks;
  private inOrder: SaveQueue;
  private content = '';
  private attachments: readonly Attachment[] = [];
  private currentKey = '';
  private shown: Shown | null = null;
  private prepared: { id: string; loaded: LoadedDrawing } | null = null;
  /** The blank page shown in place of none */
  private placeholder = '';
  /** By the id of an attachment made for a page, the key of that page */
  private made = new Map<string, string>();
  private paper: Drawing['page']['paper'] = 'plain';
  private keys = 0;

  constructor(hooks: EditorHooks, private noteId: string, private now: () => Date = () => new Date()) {
    this.inOrder = hooks.inOrder ?? createSaveQueue();
    this.hooks = {
      ...hooks,
      apply: note => {
        this.follow(note.content, note.attachments);
        hooks.apply(note);
      },
    };
  }

  async load(content: string, attachments: Attachment[]): Promise<void> {
    this.follow(content, attachments);
  }

  get current(): number {
    return Math.max(0, this.pages.findIndex(({ key }) => key === this.currentKey));
  }

  /**
   * Whether the note has something else now where the open page was. What is unsaved can
   * still be saved, as an extra page. After that, or if nothing is, open `pageToShow()`.
   */
  get isReplaced(): boolean {
    const { shown } = this;
    if (!shown) return false;
    const page = this.byKey(shown.key);
    const attachmentId = shown.target ? shown.target.attachment?.id : shown.attachmentId;
    return !page || lower(page.attachmentId) !== lower(attachmentId) || this.isNeedless(page);
  }

  /** Where the open page is saved, or null if it can't be drawn on */
  get target(): OpenDrawing | null {
    return this.shown?.target ?? null;
  }

  /** The page to go on with once the open one is replaced. A blank one that stood for none goes. */
  pageToShow(): number {
    const page = this.pages[this.current];
    if (page && this.isNeedless(page)) {
      this.pages = this.pages.filter(other => other !== page);
      this.currentKey = this.pages[0].key;
    }
    return this.current;
  }

  /**
   * Read the file of a page, so that `open` can show it at once: until then, the open page
   * can still be drawn on and saved.
   */
  async prepare(index: number): Promise<void> {
    const id = this.pages[index]?.attachmentId;
    const attachment = id ? this.attachmentOf(id) : undefined;
    if (attachment) this.prepared = { id: attachment.id, loaded: await loadDrawing(attachment) };
  }

  /** @returns The drawing on the page, or null if there is none to edit or, meanwhile, another page was opened */
  async open(index: number): Promise<Drawing | null> {
    const page = this.pages[index];
    if (!page) return null;

    const shown: Shown = {
      key: page.key, attachmentId: page.attachmentId, target: null, label: page.label, previous: this.keysBefore(page.key), saved: null,
    };
    this.currentKey = page.key;
    this.shown = shown;
    this.picture = null;

    if (page.attachmentId === null) {
      shown.saved = newDrawing(this.paper, null);
      if (!this.readOnly) shown.target = this.targetFor(shown, null);
      return shown.saved;
    }

    const attachment = this.attachmentOf(page.attachmentId);
    const { prepared } = this;
    this.prepared = null;
    const loaded = !attachment ? { kind: 'missing' as const }
      : prepared?.id === attachment.id ? prepared.loaded
      : await loadDrawing(attachment);
    if (this.shown !== shown) return null;

    this.setPage(shown.key, { status: loaded.kind });
    if (loaded.kind === 'missing' || !attachment) return null;
    this.picture = loaded.file;
    if (loaded.kind !== 'drawing') return null;

    shown.saved = loaded.drawing;
    this.paper = loaded.drawing.page.paper;
    if (!this.readOnly) shown.target = this.targetFor(shown, attachment);
    return loaded.drawing;
  }

  /**
   * Save what is drawn on the open page, if that is something else than the note has. If
   * this rejects, the note is as it was.
   */
  async saveCurrent(drawing: Drawing): Promise<void> {
    const { shown } = this;
    const target = shown?.target;
    if (!target) throw new Error('This page was not opened for drawing');

    const savedAs = await this.inOrder(async () => {
      if (drawing === shown.saved || (!target.attachment && drawing.strokes.length === 0)) return 'same';
      if (target.attachment) await this.writeIdAsStored(target.attachment.id);
      const result = await target.save(drawing);
      shown.saved = drawing;
      this.paper = drawing.page.paper;
      return result;
    });
    if (savedAs === 'separate') tellOnceUnlocked(translate('ink.keptSeparate'), 'info');
    else if (savedAs === 'newNote') tellOnceUnlocked(translate('ink.keptInNewNote'), 'info');
  }

  /** A blank page at the end. One that is there already will do. Returns its index. */
  addPage(): number {
    if (this.readOnly) return this.current;
    if (this.pages[this.pages.length - 1]?.status !== 'new') this.pages = [...this.pages, this.blankPage()];
    return this.pages.length - 1;
  }

  async removePage(index: number): Promise<void> {
    const key = this.keyToChange(index);
    await this.inOrder(async () => {
      const page = key && this.byKey(key);
      if (!page) return;

      const { shown } = this;
      const { attachmentId } = page;
      // Or it would seem to have been removed from elsewhere
      if (shown?.key === key) this.shown = null;
      try {
        if (attachmentId === null) {
          this.arrange(this.pages.filter(other => other !== page));
          return;
        }
        await this.change(note => {
          const content = withPageRemoved(note.content, attachmentId);
          const isShownStill = content.toLowerCase().includes(`attachment:${lower(attachmentId)}`);
          return {
            content,
            attachments: note.attachments.filter(({ id }) => isShownStill || lower(id) !== lower(attachmentId)),
          };
        }, true);
      } catch (error) {
        this.shown = shown;
        throw error;
      }
    });
  }

  async movePage(from: number, to: number): Promise<void> {
    const key = this.keyToChange(from);
    await this.inOrder(async () => {
      const page = key && this.byKey(key);
      if (!page) return;

      const order = this.pages.filter(other => other !== page);
      order.splice(Math.max(0, to), 0, page);
      // First, as a new page has no other place than the one here
      this.pages = order;
      const { attachmentId } = page;
      if (attachmentId === null) return;

      const index = order.slice(0, order.indexOf(page)).filter(other => other.attachmentId !== null).length;
      try {
        await this.change(note => ({ content: withPageMoved(note.content, attachmentId, index), attachments: note.attachments }));
      } catch (error) {
        this.follow(this.content, this.attachments);
        throw error;
      }
    });
  }

  /**
   * An empty label changes nothing: the first page's is the name of the note. Naming the
   * open page saves it, even if it is still blank.
   */
  async renamePage(index: number, label: string): Promise<void> {
    const key = this.keyToChange(index);
    const text = label.trim();
    await this.inOrder(async () => {
      const page = key && this.byKey(key);
      if (!page || !text || text === page.label) return;
      const { attachmentId } = page;
      if (attachmentId === null) {
        this.setPage(page.key, { label: text });
        // A name is worth keeping even if nothing is ever drawn
        const { shown } = this;
        if (shown?.key === key && shown.saved && !shown.target?.attachment) await shown.target?.save(shown.saved);
        return;
      }
      await this.change(note => ({ content: withPageRenamed(note.content, attachmentId, text), attachments: note.attachments }));
    });
  }

  /** The note's text and files are these now */
  follow(content: string, attachments: readonly Attachment[]): void {
    const { shown } = this;
    const before = this.pages;
    const currentIndex = this.current;

    const swaps = findSwaps(this.attachments, { content, attachments });
    // This one is known for sure, unless it was put beside another
    const saved = shown?.target?.attachment;
    if (saved && shown.attachmentId && !this.made.has(saved.id)) {
      const old = this.attachmentOf(shown.attachmentId);
      if (old && old.id !== saved.id) swaps.set(old.id, saved);
    }
    const known = new Map<string, PageState[]>();
    for (const page of before) {
      if (page.attachmentId === null) continue;
      const id = lower(swaps.get(page.attachmentId)?.id ?? page.attachmentId) as string;
      known.set(id, [...known.get(id) ?? [], page]);
    }

    this.content = content;
    this.attachments = attachments;
    const listed = new Map(attachments.map(attachment => [lower(attachment.id), attachment]));
    const read = readDrawingNote(content);
    this.hasOtherText = read.other.length > 0;

    const stored = read.pages.map(({ label, attachmentId }): PageState => {
      const id = attachmentId.toLowerCase();
      const attachment = listed.get(id);
      const old = known.get(id)?.shift();
      const page = { attachmentId: attachment?.id ?? attachmentId, label, status: attachment ? 'drawing' as const : 'missing' as const };
      if (old) {
        const isSame = attachment && lower(old.attachmentId) === id;
        return { ...old, ...page, status: isSame ? old.status : page.status };
      }

      const madeFor = this.made.get(id);
      const blank = before.find(({ key }) => key === madeFor);
      if (blank?.attachmentId === null) return { ...blank, ...page };
      const key = this.newKey();
      // The open page was put beside the one that had taken its place: go on there
      if (madeFor && shown?.key === madeFor) {
        if (this.currentKey === madeFor || !blank) this.currentKey = key;
        shown.key = key;
      }
      this.made.delete(id);
      return { key, ...page };
    });

    // New pages stay behind the page they were behind
    const pages = [...stored];
    before.forEach((page, index) => {
      if (page.attachmentId !== null || pages.some(({ key }) => key === page.key)) return;
      const previous = before.slice(0, index).reverse().find(({ key }) => pages.some(other => other.key === key));
      const isFirst = !previous && page.key !== this.placeholder;
      pages.splice(previous ? pages.findIndex(({ key }) => key === previous.key) + 1 : isFirst ? 0 : pages.length, 0, page);
    });
    this.arrange(pages, currentIndex);

    if (shown && this.byKey(shown.key)) {
      if (shown.target?.attachment) shown.attachmentId = shown.target.attachment.id;
      shown.label = this.byKey(shown.key)?.label ?? shown.label;
      shown.previous = this.keysBefore(shown.key);
    }
  }

  // --- The pages on the screen

  private byKey(key: string): PageState | undefined {
    return this.pages.find(page => page.key === key);
  }

  private keysBefore(key: string): string[] {
    return this.pages.slice(0, this.pages.findIndex(page => page.key === key)).map(page => page.key).reverse();
  }

  private newKey(): string {
    return `page-${++this.keys}`;
  }

  private blankPage(): PageState {
    return { key: this.newKey(), attachmentId: null, label: '', status: 'new' };
  }

  /** Whether a page stands for none in a note that has some */
  private isNeedless(page: PageState): boolean {
    return page.key === this.placeholder && page.attachmentId === null && this.pages.length > 1;
  }

  /** Show these pages, or a blank one if there are none, and stay where we were */
  private arrange(pages: PageState[], currentIndex = this.current): void {
    if (pages.length === 0) {
      const blank = this.blankPage();
      this.placeholder = blank.key;
      pages = [blank];
    }
    this.pages = pages;
    if (!this.byKey(this.currentKey)) this.currentKey = pages[Math.min(currentIndex, pages.length - 1)].key;
  }

  private setPage(key: string, change: Partial<PageState>): void {
    this.pages = this.pages.map(page => (page.key === key ? { ...page, ...change } : page));
    if (this.shown?.key === key && change.label !== undefined) this.shown.label = change.label;
  }

  /** The key of a page to change. A page may have another index by the time that it is its turn. */
  private keyToChange(index: number): string | undefined {
    if (this.readOnly) throw new NoteReadOnlyError(this.noteId);
    return this.pages[index]?.key;
  }

  // --- The note

  private attachmentOf(attachmentId: string): Attachment | undefined {
    return this.attachments.find(({ id }) => lower(id) === lower(attachmentId));
  }

  private targetFor(shown: Shown, attachment: Attachment | null): OpenDrawing {
    return new OpenDrawing(this.hooks, this.noteId, { attachment, listed: this.attachments }, this.now, {
      insert: (note, attachmentId, beside) => this.insert(shown, note, attachmentId, beside),
      alone: attachmentId => ({
        content: pageLine(shown.label || this.defaultTitle(), attachmentId),
        syntaxLanguage: DRAWING_LANGUAGE,
      }),
    });
  }

  /** The note's text with the open page added to it, where it is on the screen */
  private insert(shown: Shown, note: DecryptedNote, attachmentId: string, beside: string | null): string {
    this.follow(note.content, note.attachments);
    this.made.set(attachmentId.toLowerCase(), shown.key);

    const ids = readDrawingNote(note.content).pages.map(page => page.attachmentId.toLowerCase());
    const before = [beside, ...shown.previous.map(key => this.byKey(key)?.attachmentId)];
    const previous = before.map(id => ids.lastIndexOf(lower(id) ?? '')).find(index => index !== -1);
    const index = previous !== undefined ? previous + 1 : shown.key === this.placeholder ? ids.length : 0;

    const label = shown.label || (ids.length === 0 ? this.defaultTitle() : translate('drawingNote.pageLabel', { number: index + 1 }));
    return withPageMoved(withPageAppended(note.content, label, attachmentId), attachmentId, index);
  }

  private defaultTitle(): string {
    const date = new Intl.DateTimeFormat(get(locale) ?? 'en-GB', { dateStyle: 'medium' }).format(this.now());
    return translate('drawingNote.defaultTitle', { date });
  }

  /**
   * A save finds the reference to the old file by its id as the note lists it. One written
   * otherwise, as in capitals, would be left behind.
   */
  private async writeIdAsStored(attachmentId: string): Promise<void> {
    const written = readDrawingNote(this.content).pages
      .map(page => page.attachmentId)
      .filter(id => id !== attachmentId && lower(id) === lower(attachmentId));
    if (written.length === 0) return;
    await this.change(note => ({
      content: written.reduce((text, id) => text.replaceAll(`attachment:${id}`, `attachment:${attachmentId}`), note.content),
      attachments: note.attachments,
    }));
  }

  /**
   * Change the note in one write, and again if it changed meanwhile. Only from within `inOrder`.
   * @param keepVersion - Whether what it was has to stay in history
   */
  private async change(
    edit: (note: DecryptedNote) => Pick<DecryptedNote, 'content' | 'attachments'>,
    keepVersion = false
  ): Promise<void> {
    for (let attempt = 1; ; attempt++) {
      await this.hooks.flush();
      const note = await noteService.getNote(this.noteId);
      if (!note || note.deleted) throw new NotFoundError('Note', this.noteId);
      const edited = edit(note);
      if (edited.content === note.content && edited.attachments.length === note.attachments.length) {
        this.follow(note.content, note.attachments);
        return;
      }
      if (keepVersion) await noteService.keepClosingVersion(this.noteId);
      try {
        await noteService.updateNote(this.noteId, edited, basisOf(note));
        break;
      } catch (error) {
        if (!(error instanceof NoteChangedError) || attempt === ATTEMPTS) throw error;
      }
    }
    if (keepVersion) {
      // The note has the number of the version just kept, and history would offer no way
      // back to what it takes for the current one. This gives it the next.
      await noteService.keepClosingVersion(this.noteId).catch(error => {
        console.error('[DrawingPages] Failed to number the note anew:', error);
      });
    }
    const note = await noteService.getNote(this.noteId);
    if (note) this.hooks.apply(note);
  }
}
