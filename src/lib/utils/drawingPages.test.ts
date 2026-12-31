/**
 * The pages of a Drawing note and what becomes of what is drawn on them, with everything
 * real but the picture: happy-dom has no canvas.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { newDrawing } from '../../../ink/src';
import type { Drawing } from '../../../ink/src';
import { concat, nodeCodec, pngChunk, testPng } from '../../../ink/src/testPng';
import { drawingOf, stroke, uuid } from '../../../ink/src/testSession';
import { cleanupTestDB, initTestDB } from '../../test/db-utils';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { cryptoService } from '../services/crypto';
import { getDB, STORES } from '../services/db';
import * as inkService from '../services/inkService';
import { keyManager } from '../services/keyManager';
import { noteRepository } from '../services/noteRepository';
import { noteService } from '../services/noteService';
import { versionRepository } from '../services/versionRepository';
import { NoteChangedError } from '../errors';
import type { Attachment, DecryptedNote } from '../types';
import type { EditorHooks } from './drawingFlow';
import { isLocked } from '../stores/appStore';
import { DrawingPages } from './drawingPages';
import { pageLine } from './drawingNote';
import { noteTitle } from './noteTitle';
import { toast } from './toast.svelte';

vi.mock('./inkRaster', () => ({ rasteriseInBrowser: async () => testPng(nodeCodec) }));

const NOW = () => new Date(2026, 11, 27, 12);
const DEFAULT_TITLE = 'Drawing 27 Dec 2026';
/** A drawing of one stroke, which its number tells from others */
const drawn = (n: number): Drawing => drawingOf([stroke(n, [1000, 1000, 128, 0])]);

const { loadDrawing, newDrawingFile, saveDrawing } = inkService;

describe('the pages of a Drawing note', () => {
  let noteId: string;
  let hooks: EditorHooks;

  const stored = async () => await noteService.getNote(noteId) as DecryptedNote;
  const lines = async () => (await stored()).content.split('\n');
  const strokesOf = async (attachment: Attachment | undefined) => {
    if (!attachment) return 'none';
    const loaded = await loadDrawing(attachment);
    return loaded.kind === 'drawing' ? loaded.drawing.strokes.map(({ id }) => id) : loaded.kind;
  };
  /** The strokes of each page, in the order of the note's lines */
  const inked = async () => {
    const { content, attachments } = await stored();
    const ids = [...content.matchAll(/attachment:([0-9a-f-]{36})/gi)].map(match => match[1].toLowerCase());
    return Promise.all(ids.map(id => strokesOf(attachments.find(a => a.id === id))));
  };
  const file = async (n: number) => attachmentService.addAttachment(await newDrawingFile(drawn(n), NOW()));
  const png = (bytes: Uint8Array, name = 'x.ink.png') =>
    attachmentService.addAttachment(new File([bytes as Uint8Array<ArrayBuffer>], name, { type: 'image/png' }));

  /** Make the note have this text and these files, as if from elsewhere */
  const write = (content: string, attachments: Attachment[]) => noteService.updateNote(noteId, { content, attachments });
  /** Three pages with strokes 1, 2 and 3 */
  async function withThree() {
    const files = [await file(1), await file(2), await file(3)];
    await write(['One', 'Two', 'Three'].map((label, i) => pageLine(label, files[i].id)).join('\n'), files);
    return files;
  }
  async function load() {
    const pages = new DrawingPages(hooks, noteId, NOW);
    const { content, attachments } = await stored();
    await pages.load(content, attachments);
    return pages;
  }
  const follow = async (pages: DrawingPages) => {
    const { content, attachments } = await stored();
    pages.follow(content, attachments);
  };

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });
    noteId = (await noteService.createNote('', ['garden'], { syntaxLanguage: 'drawing' })).id;
    isLocked.set(false);
    hooks = { flush: vi.fn(async () => {}), apply: vi.fn(), created: vi.fn() };
  });

  afterEach(async () => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    toast.clear();
    isLocked.set(true);
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  it("a new note's first stroke makes page one and names the note", async () => {
    const pages = await load();
    expect(pages.pages).toMatchObject([{ status: 'new', attachmentId: null }]);
    const drawing = await pages.open(0);
    expect(drawing?.strokes).toEqual([]);
    const updateNote = vi.spyOn(noteService, 'updateNote');

    await pages.saveCurrent(drawn(1));

    expect(updateNote).toHaveBeenCalledTimes(1);
    const note = await stored();
    expect(note.content).toBe(pageLine(DEFAULT_TITLE, note.attachments[0].id));
    expect(noteTitle(note)).toBe(DEFAULT_TITLE);
    expect(await inked()).toEqual([[uuid(1)]]);
    expect(pages.pages).toMatchObject([{ status: 'drawing', attachmentId: note.attachments[0].id, label: DEFAULT_TITLE }]);
    expect(pages.isReplaced).toBe(false);

    // From then on it is replaced
    await pages.saveCurrent(drawn(2));
    expect(await inked()).toEqual([[uuid(2)]]);
    expect((await stored()).attachments).toHaveLength(1);
  });

  it('leaving a page with no change writes nothing', async () => {
    await withThree();
    const pages = await load();
    const before = await stored();
    const drawing = await pages.open(1);
    await pages.saveCurrent(drawing!);
    await pages.open(2);
    pages.addPage();
    await pages.saveCurrent((await pages.open(3))!);
    expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });
    expect(hooks.apply).not.toHaveBeenCalled();
  });

  it('saving page two leaves the other lines and their order alone', async () => {
    const files = await withThree();
    const pages = await load();
    await pages.open(1);
    await pages.saveCurrent(drawn(9));

    const [one, two, three] = await lines();
    expect([one, three]).toEqual([pageLine('One', files[0].id), pageLine('Three', files[2].id)]);
    expect(two).toMatch(/^!\[Two\]/);
    expect(await inked()).toEqual([[uuid(1)], [uuid(9)], [uuid(3)]]);
    expect(pages.current).toBe(1);
    expect(pages.pages.map(page => page.label)).toEqual(['One', 'Two', 'Three']);
  });

  it('a page whose picture has not arrived cannot be opened for drawing, and saving never rewrites its line', async () => {
    const files = await withThree();
    await attachmentRepository.deleteAll(files[1].id);
    const pages = await load();
    const before = await stored();

    expect(await pages.open(1)).toBeNull();
    expect(pages.pages[1].status).toBe('missing');
    await expect(pages.saveCurrent(drawn(9))).rejects.toThrow();
    expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });

    // The others can still be drawn on
    await pages.open(2);
    await pages.saveCurrent(drawn(8));
    await pages.open(0);
    await pages.saveCurrent(drawn(7));
    expect((await lines())[1]).toBe(pageLine('Two', files[1].id));
    expect(await inked()).toEqual([[uuid(7)], 'missing', [uuid(8)]]);
  });

  it('a page whose file the note does not list is missing, too', async () => {
    await write(pageLine('Gone', uuid(5)), []);
    const pages = await load();
    expect(pages.pages).toMatchObject([{ status: 'missing' }]);
    expect(await pages.open(0)).toBeNull();
  });

  it('a newer or too-detailed page is shown, not edited', async () => {
    const newer = concat(Uint8Array.of(2), nodeCodec.deflate(new TextEncoder().encode('{"v":2}')));
    const files = [
      await png(testPng(nodeCodec, { before: [pngChunk('joIK', newer)] })),
      await png(testPng(nodeCodec), 'photo.png'),
    ];
    await write(files.map((a, i) => pageLine(`Page ${i + 1}`, a.id)).join('\n'), files);
    const pages = await load();

    for (const [index, status] of [[0, 'newer'], [1, 'plain']] as const) {
      expect(await pages.open(index)).toBeNull();
      expect(pages.pages[index].status).toBe(status);
      expect(pages.picture).toBeInstanceOf(Blob);
      await expect(pages.saveCurrent(drawn(9))).rejects.toThrow();
    }

    vi.spyOn(inkService, 'loadDrawing').mockResolvedValueOnce({ kind: 'tooDetailed', file: new Blob(['x']) });
    expect(await pages.open(0)).toBeNull();
    expect(pages.pages[0].status).toBe('tooDetailed');
    expect(pages.picture).toBeInstanceOf(Blob);
  });

  it('adding a page writes nothing until it has a stroke', async () => {
    await withThree();
    const pages = await load();
    const before = await stored();
    expect(pages.addPage()).toBe(3);
    // Another blank one would be of no use
    expect(pages.addPage()).toBe(3);
    await pages.open(3);
    await pages.saveCurrent(newDrawing('ruled', null));
    expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });

    await pages.saveCurrent(drawn(4));
    expect((await lines()).slice(0, 3)).toEqual(before.content.split('\n'));
    expect((await lines())[3]).toMatch(/^!\[Page 4\]/);
    expect(pages.current).toBe(3);
    expect(pages.addPage()).toBe(4);
  });

  it('a new page keeps its place among the others when it is saved', async () => {
    await withThree();
    const pages = await load();
    pages.addPage();
    await pages.movePage(3, 1);
    expect(pages.pages.map(page => page.status)).toEqual(['drawing', 'new', 'drawing', 'drawing']);
    await pages.open(1);
    await pages.saveCurrent(drawn(4));
    expect(await inked()).toEqual([[uuid(1)], [uuid(4)], [uuid(2)], [uuid(3)]]);

    pages.addPage();
    await pages.movePage(4, 0);
    await pages.open(0);
    await pages.saveCurrent(drawn(5));
    expect(await inked()).toEqual([[uuid(5)], [uuid(1)], [uuid(4)], [uuid(2)], [uuid(3)]]);
  });

  it('removing a page removes its line and attachment in one write, and the old version still has it', async () => {
    const files = await withThree();
    const pages = await load();
    await pages.open(1);
    const updateNote = vi.spyOn(noteService, 'updateNote');

    await pages.removePage(1);

    expect(updateNote).toHaveBeenCalledTimes(1);
    const note = await stored();
    expect(note.content).toBe([pageLine('One', files[0].id), pageLine('Three', files[2].id)].join('\n'));
    expect(note.attachments.map(a => a.id)).toEqual([files[0].id, files[2].id]);
    const versions = await versionRepository.getVersionsForNote(noteId);
    const old = versions.filter(version => version.attachments.some(a => a.id === files[1].id));
    expect(old).toHaveLength(1);
    // Or history would take it for the current one, which can't be restored
    expect(old[0].version).not.toBe(note.version);
    expect(await strokesOf(files[1])).toEqual([uuid(2)]);
    expect(pages.pages).toHaveLength(2);
    expect(pages.current).toBe(1);
  });

  it('removing the only page leaves a blank one to draw on', async () => {
    const only = await file(1);
    await write(pageLine('Only', only.id), [only]);
    const pages = await load();
    await pages.open(0);
    await pages.removePage(0);
    expect(await stored()).toMatchObject({ content: '', attachments: [] });
    expect(pages.pages).toMatchObject([{ status: 'new' }]);
  });

  it('a page that is not saved yet is removed without a write', async () => {
    await withThree();
    const pages = await load();
    const updateNote = vi.spyOn(noteService, 'updateNote');
    await pages.open(pages.addPage());
    await pages.removePage(3);
    expect(pages.pages).toHaveLength(3);
    expect(pages.current).toBe(2);
    expect(updateNote).not.toHaveBeenCalled();
  });

  it('a page that could not be removed is still there, and can still be saved', async () => {
    await withThree();
    const pages = await load();
    await pages.open(1);
    vi.spyOn(noteService, 'updateNote').mockRejectedValueOnce(new Error('no room'));
    await expect(pages.removePage(1)).rejects.toThrow('no room');
    expect(pages.pages).toHaveLength(3);
    await pages.saveCurrent(drawn(9));
    expect(await inked()).toEqual([[uuid(1)], [uuid(9)], [uuid(3)]]);
  });

  it('moving and renaming a page keep every other line', async () => {
    const files = await withThree();
    const pages = await load();
    await pages.open(0);

    await pages.movePage(0, 2);
    expect(await lines()).toEqual([pageLine('Two', files[1].id), pageLine('Three', files[2].id), pageLine('One', files[0].id)]);
    expect(pages.current).toBe(2);

    await pages.renamePage(1, ' Shed [plan] ');
    expect(await lines()).toEqual([pageLine('Two', files[1].id), pageLine('Shed [plan]', files[2].id), pageLine('One', files[0].id)]);
    expect(pages.pages[1].label).toBe('Shed [plan]');

    // Nothing to do
    vi.mocked(hooks.apply).mockClear();
    await pages.renamePage(1, '  ');
    await pages.renamePage(1, 'Shed [plan]');
    await pages.movePage(1, 1);
    expect(hooks.apply).not.toHaveBeenCalled();
  });

  it('a name given before the first stroke is kept, with a blank page', async () => {
    const pages = await load();
    await pages.open(0);
    await pages.renamePage(0, 'Shed');
    expect(noteTitle(await stored())).toBe('Shed');
    expect(await inked()).toEqual([[]]);
    expect(pages.isReplaced).toBe(false);
    await pages.saveCurrent(drawn(1));
    expect(noteTitle(await stored())).toBe('Shed');
    expect(await inked()).toEqual([[uuid(1)]]);
  });

  it('a new page that is not the open one keeps its name until it is drawn on', async () => {
    const pages = await load();
    await pages.renamePage(0, 'Shed');
    expect((await stored()).content).toBe('');
    await pages.open(0);
    await pages.saveCurrent(drawn(1));
    expect(noteTitle(await stored())).toBe('Shed');
  });

  it('text that is not a page is never deleted', async () => {
    const files = [await file(1), await file(2)];
    const content = ['Title', '', pageLine('One', files[0].id), '![x](https://example.org/a.png)', '  ', pageLine('Two', files[1].id), 'end'].join('\n');
    await write(content, files);
    const pages = await load();
    expect(pages.hasOtherText).toBe(true);
    const texts = ['Title', '![x](https://example.org/a.png)', 'end'];
    const kept = async () => expect((await lines()).filter(line => texts.includes(line))).toEqual(texts);

    await pages.open(0);
    await pages.saveCurrent(drawn(8));
    await kept();
    await pages.movePage(0, 1);
    await kept();
    await pages.renamePage(0, 'New');
    await kept();
    await pages.open(pages.addPage());
    await pages.saveCurrent(drawn(9));
    await kept();
    await pages.removePage(0);
    await kept();
    expect(await inked()).toEqual([[uuid(8)], [uuid(9)]]);
  });

  describe('when the note changes elsewhere', () => {
    it('a page replaced elsewhere while I was drawing on it is kept as an extra page', async () => {
      const files = await withThree();
      const pages = await load();
      await pages.open(1);
      const { attachment: theirs } = await saveDrawing(noteId, files[1], drawn(20));
      await follow(pages);
      expect(pages.pages.map(page => page.attachmentId)).toEqual([files[0].id, theirs.id, files[2].id]);
      expect(pages.isReplaced).toBe(true);

      await pages.saveCurrent(drawn(9));

      expect(await inked()).toEqual([[uuid(1)], [uuid(20)], [uuid(9)], [uuid(3)]]);
      expect((await lines())[2]).toMatch(/^!\[Two\]/);
      expect(pages.current).toBe(2);
      expect(pages.isReplaced).toBe(false);
      expect(toast.items.map(({ message }) => message)).toEqual([expect.stringContaining('kept as a separate drawing')]);

      // It is a page of its own from then on
      await pages.saveCurrent(drawn(10));
      expect(await inked()).toEqual([[uuid(1)], [uuid(20)], [uuid(10)], [uuid(3)]]);
    });

    it('the same without having heard of it before the save', async () => {
      const files = await withThree();
      const pages = await load();
      await pages.open(1);
      await saveDrawing(noteId, files[1], drawn(20));
      await pages.saveCurrent(drawn(9));
      expect(await inked()).toEqual([[uuid(1)], [uuid(20)], [uuid(9)], [uuid(3)]]);
      expect(pages.current).toBe(2);
    });

    it('a page removed elsewhere while I was drawing on it comes back in its place', async () => {
      const files = await withThree();
      const pages = await load();
      await pages.open(1);
      await write([pageLine('One', files[0].id), pageLine('Three', files[2].id)].join('\n'), [files[0], files[2]]);
      await follow(pages);
      expect(pages.isReplaced).toBe(true);
      await pages.saveCurrent(drawn(9));
      expect(await inked()).toEqual([[uuid(1)], [uuid(9)], [uuid(3)]]);
      expect(pages.current).toBe(1);
    });

    it('a pull that reorders pages keeps me on the page I was on', async () => {
      const files = await withThree();
      const pages = await load();
      await pages.open(1);
      const { key } = pages.pages[1];
      const four = await file(4);
      await write([files[2], four, files[0], files[1]].map((a, i) => pageLine(`${i}`, a.id)).join('\n'), [...files, four]);
      await follow(pages);

      expect(pages.current).toBe(3);
      expect(pages.pages[3].key).toBe(key);
      expect(pages.isReplaced).toBe(false);
      await pages.saveCurrent(drawn(9));
      expect(await inked()).toEqual([[uuid(3)], [uuid(4)], [uuid(1)], [uuid(9)]]);
    });

    it('a blank page that stood for none makes way for pages from elsewhere', async () => {
      const pages = await load();
      await pages.open(0);
      const files = await withThree();
      await follow(pages);
      expect(pages.isReplaced).toBe(true);
      await pages.open(pages.pageToShow());
      expect(pages.pages).toHaveLength(3);
      expect(pages.pages[pages.current].attachmentId).toBe(files[0].id);
      expect(pages.isReplaced).toBe(false);
    });

    it('but not if there is a stroke on it', async () => {
      const pages = await load();
      await pages.open(0);
      await withThree();
      await follow(pages);
      await pages.saveCurrent(drawn(9));
      expect(await inked()).toEqual([[uuid(1)], [uuid(2)], [uuid(3)], [uuid(9)]]);
      expect(pages.current).toBe(3);
    });

    it('what was drawn goes into a drawing of its own if the note was locked', async () => {
      await withThree();
      const pages = await load();
      await pages.open(1);
      await noteService.lockNote(noteId);
      const before = await stored();
      await pages.saveCurrent(drawn(9));
      expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });
      const [made] = (await noteService.getAllNotes()).filter(({ id }) => id !== noteId);
      expect(made).toMatchObject({ syntaxLanguage: 'drawing', tags: ['garden'], content: pageLine('Two', made.attachments[0].id) });
      expect(await strokesOf(made.attachments[0])).toEqual([uuid(9)]);
      expect(toast.items.map(({ message }) => message)).toEqual([expect.stringContaining('saved in a new note')]);
    });

    it('what was drawn goes into a drawing of its own if the stored copy of the note can\'t be read any more', async () => {
      await withThree();
      const pages = await load();
      await pages.open(1);
      const otherKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
      const spoilt = { ...(await noteRepository.getById(noteId))!, content: JSON.stringify(await cryptoService.encryptText('theirs', otherKey)) };
      await getDB().put(STORES.NOTES, spoilt);

      await pages.saveCurrent(drawn(9));
      await pages.saveCurrent(drawn(8));

      expect(await noteRepository.getById(noteId)).toEqual(spoilt);
      const [made, ...more] = await noteService.getNotesForList();
      expect(more).toEqual([]);
      expect(made).toMatchObject({ syntaxLanguage: 'drawing', content: pageLine('Two', made.attachments[0].id) });
      expect(await strokesOf(made.attachments[0])).toEqual([uuid(8)]);
      expect(toast.items.map(({ message }) => message)).toEqual([expect.stringContaining('saved in a new note')]);
    });

    it('a rename is made again on the note as it is now', async () => {
      const files = await withThree();
      const pages = await load();
      const updateNote = noteService.updateNote.bind(noteService);
      vi.spyOn(noteService, 'updateNote').mockImplementationOnce(async (id, updates, basis) => {
        await updateNote(id, { content: `${(await stored()).content}\nText` });
        return updateNote(id, updates, basis);
      });
      await pages.renamePage(0, 'New');
      expect(await lines()).toEqual([
        pageLine('New', files[0].id), pageLine('Two', files[1].id), pageLine('Three', files[2].id), 'Text',
      ]);
    });

    it('gives up a change when the note never stops changing', async () => {
      await withThree();
      const pages = await load();
      vi.spyOn(noteService, 'updateNote').mockRejectedValue(new NoteChangedError(noteId));
      await expect(pages.renamePage(0, 'New')).rejects.toBeInstanceOf(NoteChangedError);
      expect(pages.pages[0].label).toBe('One');
    });
  });

  it('two saves at once leave no line lost or doubled', async () => {
    const files = await withThree();
    const pages = await load();
    await pages.open(1);
    const elsewhere = new DrawingPages(hooks, noteId, NOW);
    await elsewhere.load((await stored()).content, files);
    await elsewhere.open(2);

    await Promise.all([
      pages.saveCurrent(drawn(8)),
      pages.saveCurrent(drawn(9)),
      elsewhere.saveCurrent(drawn(7)),
      pages.renamePage(0, 'First'),
      elsewhere.movePage(0, 2),
    ]);

    expect(await inked()).toEqual([[uuid(9)], [uuid(7)], [uuid(1)]]);
    const { content, attachments } = await stored();
    expect(content).toContain('![First]');
    expect(content.split('\n')).toHaveLength(3);
    expect(attachments).toHaveLength(3);
  });

  it('a first save and another change at once make one page', async () => {
    const pages = await load();
    await pages.open(0);
    await Promise.all([pages.saveCurrent(drawn(1)), pages.renamePage(0, 'Shed'), pages.saveCurrent(drawn(2))]);
    expect(await inked()).toEqual([[uuid(2)]]);
    expect(noteTitle(await stored())).toBe('Shed');
  });

  it('a locked or archived note opens every page read only', async () => {
    await withThree();
    for (const [close, open] of [['lockNote', 'unlockNote'], ['archiveNote', 'unarchiveNote']] as const) {
      await noteService[close](noteId);
      const pages = await load();
      pages.readOnly = true;
      const before = await stored();
      for (const index of [0, 1, 2]) {
        // There to be looked at
        expect((await pages.open(index))?.strokes).toHaveLength(1);
        await expect(pages.saveCurrent(drawn(9))).rejects.toThrow();
      }
      await expect(pages.removePage(0)).rejects.toThrow();
      await expect(pages.movePage(0, 1)).rejects.toThrow();
      await expect(pages.renamePage(0, 'x')).rejects.toThrow();
      expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });
      await noteService[open](noteId);
    }
  });

  it('a 500-page note loads without opening every drawing', async () => {
    const files = await withThree();
    const others = Array.from({ length: 497 }, (_, i) => ({ ...files[0], id: uuid(1000 + i), data: uuid(1000 + i) }));
    const all = [...files, ...others];
    await write(all.map((a, i) => pageLine(`Page ${i + 1}`, a.id)).join('\n'), all);
    const read = vi.spyOn(attachmentService, 'getAttachmentData');
    const pages = await load();
    expect(pages.pages).toHaveLength(500);
    await pages.open(1);
    expect(read.mock.calls.map(([attachment]) => attachment.id)).toEqual([files[1].id]);
  });

  it('a page listed twice is shown twice, and both show what is drawn on either', async () => {
    const only = await file(1);
    await write([pageLine('a', only.id), pageLine('b', only.id)].join('\n'), [only]);
    const pages = await load();
    expect(new Set(pages.pages.map(page => page.key)).size).toBe(2);
    await pages.open(1);
    await pages.saveCurrent(drawn(9));
    expect(await inked()).toEqual([[uuid(9)], [uuid(9)]]);
    expect(pages.current).toBe(1);
  });

  it('an id written in capitals still names its page once that is saved', async () => {
    const only = await file(1);
    await write(pageLine('a', only.id.toUpperCase()), [only]);
    const pages = await load();
    expect((await pages.open(0))?.strokes).toHaveLength(1);
    await pages.saveCurrent(drawn(9));
    expect(await inked()).toEqual([[uuid(9)]]);
    expect(pages.pages).toMatchObject([{ status: 'drawing' }]);
  });

  it('shows the page asked for last, however long another takes', async () => {
    const files = await withThree();
    const pages = await load();
    const first = pages.open(0);
    const second = pages.open(1);
    expect(await first).toBeNull();
    expect((await second)?.strokes[0].id).toBe(uuid(2));
    expect(pages.current).toBe(1);
    await pages.saveCurrent(drawn(9));
    expect((await lines())[0]).toBe(pageLine('One', files[0].id));
  });
});
