/**
 * What the drawing canvas does to a note, with everything real but the picture: happy-dom
 * has no canvas.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { get } from 'svelte/store';
import type { Drawing, Stroke } from '../../../ink/src';
import { DrawingTooLargeError, newDrawing } from '../../../ink/src';
import { nodeCodec, testPng } from '../../../ink/src/testPng';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { newDrawingFile, loadDrawing, saveDrawing } from '../services/inkService';
import { cryptoService } from '../services/crypto';
import { getDB, STORES } from '../services/db';
import { keyManager } from '../services/keyManager';
import { noteRepository } from '../services/noteRepository';
import { noteService } from '../services/noteService';
import { versionRepository } from '../services/versionRepository';
import { ApplicationLockedError, NoteChangedError } from '../errors';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import { notes } from '../stores/appStore';
import type { Attachment, DecryptedNote } from '../types';
import { asOpened, createDrawingSaver, drawingErrorKey, insertAtPlace, OpenDrawing, PLACE } from './drawingFlow';
import type { EditorHooks } from './drawingFlow';
import { EditorSession, stateOf, type EditorState } from './editorSession';

vi.mock('./inkRaster', () => ({ rasteriseInBrowser: async () => testPng(nodeCodec) }));

const NOW = () => new Date(2026, 11, 27, 12);
const REFERENCE = /attachment:[0-9a-f-]{36}/g;
const [FIRST, SECOND] = ['3f0c8b52-6f5e-4c55-9d5e-0a1b2c3d4e5f', '4f0c8b52-6f5e-4c55-9d5e-0a1b2c3d4e5f'];

const drawn = (id = FIRST): Drawing => {
  const stroke: Stroke = { id, tool: 'pen', colour: '#1f2937', width: 24, opacity: 100, pts: [1000, 1000, 128, 0] };
  return { ...newDrawing('plain', null), strokes: [stroke] };
};

describe('saving a drawing', () => {
  let noteId: string;
  /** What the editor holds */
  let content: string;
  let hooks: EditorHooks;

  const stored = async (id = noteId) => await noteService.getNote(id) as DecryptedNote;
  const ids = (list: Attachment[]) => list.map(a => a.id);
  const strokesOf = async (attachment: Attachment) => {
    const loaded = await loadDrawing(attachment);
    return loaded.kind === 'drawing' ? loaded.drawing.strokes.map(({ id }) => id) : loaded.kind;
  };
  const reference = (id: string) => `![Drawing 2026-12-27.ink.png](attachment:${id})`;
  const otherNotes = async () => (await noteService.getAllNotes()).filter(({ id }) => id !== noteId);

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });

    content = 'before after';
    noteId = (await noteService.createNote(content, ['garden'])).id;
    hooks = {
      flush: vi.fn(async () => { await noteService.updateNote(noteId, { content }); }),
      apply: vi.fn((note: DecryptedNote) => { ({ content } = note); }),
      created: vi.fn(),
    };
  });

  afterEach(async () => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  describe('for the first time', () => {
    const open = () => new OpenDrawing(hooks, noteId, { place: { text: content, marked: `before ${PLACE}after` } }, NOW);

    it('puts it where the cursor was', async () => {
      expect(await open().save(drawn())).toBe('same');

      const note = await stored();
      const [attachment] = note.attachments;
      expect(note.content).toBe(`before ${reference(attachment.id)}after`);
      expect(await strokesOf(attachment)).toEqual([FIRST]);
      expect(hooks.apply).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ content: note.content }));
    });

    it('replaces it from then on', async () => {
      const drawing = open();
      await drawing.save(drawn());
      const [first] = (await stored()).attachments;
      await drawing.save(drawn(SECOND));

      const note = await stored();
      expect(note.attachments).toHaveLength(1);
      expect(note.attachments[0].id).not.toBe(first.id);
      expect(drawing.attachment).toEqual(note.attachments[0]);
      expect(note.content.match(REFERENCE)).toEqual([`attachment:${note.attachments[0].id}`]);
    });

    it('leaves neither a file nor a reference behind if the note cannot be saved', async () => {
      const before = await stored();
      vi.spyOn(noteService, 'updateNote')
        .mockImplementationOnce(async () => before) // The flush
        .mockRejectedValueOnce(new Error('no room'));

      await expect(open().save(drawn())).rejects.toThrow('no room');

      expect(await stored()).toMatchObject({ content: before.content, attachments: [] });
      expect(await attachmentRepository.listAllIds()).toEqual([]);
      expect(content).toBe(before.content);
    });

    it('tries again if the note changes under it, leaving one file', async () => {
      vi.mocked(hooks.flush).mockResolvedValue();
      const updateNote = noteService.updateNote.bind(noteService);
      vi.spyOn(noteService, 'updateNote')
        .mockImplementationOnce(async (id, updates, basis) => {
          await updateNote(id, { content: 'pulled, before after' });
          return updateNote(id, updates, basis);
        });

      expect(await open().save(drawn())).toBe('same');

      const note = await stored();
      expect(note.content).toBe(`pulled, before ${reference(note.attachments[0].id)}after`);
      expect(await attachmentRepository.listAllIds()).toEqual(ids(note.attachments));
    });
  });

  describe('that was opened from the note', () => {
    let old: Attachment;

    beforeEach(async () => {
      old = await attachmentService.addAttachment(await newDrawingFile(newDrawing('plain', null), NOW()));
      content = `before\n${reference(old.id)}\nafter`;
      await noteService.updateNote(noteId, { content, attachments: [old] });
    });
    const open = async () => new OpenDrawing(hooks, noteId, { attachment: old, listed: (await stored()).attachments }, NOW);

    it('takes its place, and keeps it in history', async () => {
      expect(await (await open()).save(drawn())).toBe('same');

      const note = await stored();
      expect(note.content).toBe(`before\n${reference(note.attachments[0].id)}\nafter`);
      expect(hooks.apply).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({ content: note.content, attachments: note.attachments })
      );
      expect((await versionRepository.getVersionsForNote(noteId)).flatMap(v => ids(v.attachments))).toContain(old.id);
    });

    it('saves what was being typed first, so it survives', async () => {
      content += ' typed';
      await (await open()).save(drawn());
      expect((await stored()).content).toMatch(/ typed$/);
      expect(content).toMatch(/ typed$/);
    });

    it('stops if that fails, with the note as it was', async () => {
      const before = await stored();
      vi.mocked(hooks.flush).mockRejectedValueOnce(new Error('no room'));
      await expect((await open()).save(drawn())).rejects.toThrow('no room');
      expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });
      expect(hooks.apply).not.toHaveBeenCalled();
    });

    it('changes only the drawing it was given, wherever the text shows it', async () => {
      const second = await attachmentService.addAttachment(await newDrawingFile(newDrawing('plain', null), NOW()));
      content += `\n![b](attachment:${second.id}) ![again](attachment:${old.id})`;
      await noteService.updateNote(noteId, { content, attachments: [old, second] });

      const drawing = await open();
      await drawing.save(drawn());

      const saved = drawing.attachment!;
      const note = await stored();
      expect(ids(note.attachments)).toEqual([saved.id, second.id]);
      expect(note.content.match(REFERENCE)).toEqual([saved.id, second.id, saved.id].map(id => `attachment:${id}`));
      expect(await strokesOf(second)).toEqual([]);
    });

    it('is kept beside the one that took its place elsewhere', async () => {
      const drawing = await open();
      const { attachment: theirs } = await saveDrawing(noteId, old, drawn(SECOND));
      content = (await stored()).content;

      expect(await drawing.save(drawn())).toBe('separate');

      const note = await stored();
      const mine = note.attachments[1];
      expect(ids(note.attachments)).toEqual([theirs.id, mine.id]);
      expect(note.content).toBe(`before\n${reference(theirs.id)}\n${reference(mine.id)}\nafter`);
      expect([await strokesOf(theirs), await strokesOf(mine)]).toEqual([[SECOND], [FIRST]]);

      // From then on it is an ordinary drawing of the note's
      expect(await drawing.save(drawn(SECOND))).toBe('same');
      expect((await stored()).attachments).toHaveLength(2);
    });

    it('goes at the end if it was removed elsewhere', async () => {
      const drawing = await open();
      content = 'before\nafter';
      await noteService.updateNote(noteId, { content, attachments: [] });

      expect(await drawing.save(drawn())).toBe('separate');

      const note = await stored();
      expect(note.content).toBe(`before\nafter\n${reference(note.attachments[0].id)}`);
    });

    it.each([
      ['locked', () => noteService.lockNote(noteId), ['garden']],
      ['archived', () => noteService.archiveNote(noteId), ['garden']],
      ['in the bin', () => noteService.deleteNote(noteId), ['garden']],
      ['gone', () => noteRepository.permanentDelete(noteId), []],
    ])('goes into a note of its own if this one is %s', async (_name, change, tags) => {
      const drawing = await open();
      await change();
      const before = await stored();

      expect(await drawing.save(drawn())).toBe('newNote');

      const [made, ...more] = await otherNotes();
      expect(more).toEqual([]);
      expect(made).toMatchObject({ tags, syntaxLanguage: 'markdown', content: reference(made.attachments[0].id) });
      expect(await strokesOf(made.attachments[0])).toEqual([FIRST]);
      expect(hooks.created).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: made.id }));
      expect(hooks.apply).not.toHaveBeenCalled();
      expect(await stored()).toEqual(before && { ...before, decryptedAt: expect.any(Number) });

      // And stays there
      expect(await drawing.save(drawn(SECOND))).toBe('same');
      const [again, ...others] = await otherNotes();
      expect(others).toEqual([]);
      expect(await strokesOf(again.attachments[0])).toEqual([SECOND]);
    });

    it('goes into a note of its own if unsaved text was refused because the note is locked', async () => {
      const drawing = await open();
      content += ' typed';
      await noteService.lockNote(noteId);
      expect(await drawing.save(drawn())).toBe('newNote');
    });

    describe.each([
      ['under the hash it had', undefined],
      ['under another hash', 'another'],
    ])('when the stored copy of the note can\'t be read any more, %s', (_hash, otherHash) => {
      const readable = async () => (await noteService.getNotesForList()).filter(({ id }) => id !== noteId);

      /** The canvas over an editor as it is in the app, and then a damaged row */
      async function openAndSpoil() {
        const drawing = await open();
        const note = await stored();
        let editor = stateOf(note);
        const session = new EditorSession(note, { read: () => editor, write: state => { editor = state; } });
        hooks.flush = vi.fn(async () => { await session.refresh(); });

        const otherKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
        const row = (await noteRepository.getById(noteId))!;
        await getDB().put(STORES.NOTES, {
          ...row,
          content: JSON.stringify(await cryptoService.encryptText('theirs', otherKey)),
          contentHash: otherHash ?? row.contentHash,
        });
        return { drawing, change: (updates: Partial<typeof editor>) => { editor = { ...editor, ...updates }; } };
      }

      it.each<[string, Partial<EditorState>, string[]]>([
        ['nothing typed', {}, []],
        ['text typed', { content: 'typed' }, ['typed']],
        ['only word wrap changed', { wordWrap: false }, []],
        ['its text deleted', { content: '', attachments: [] }, []],
      ])('goes into a note of its own, with %s', async (_what, updates, texts) => {
        const { drawing, change } = await openAndSpoil();
        const spoilt = await noteRepository.getById(noteId);
        change(updates);

        expect(await drawing.save(drawn())).toBe('newNote');

        const drawings = async () => (await readable()).filter(({ content }) => !texts.includes(content));
        const [made, ...more] = await drawings();
        expect(more).toEqual([]);
        expect(made.content).toBe(reference(made.attachments[0].id));
        expect(await strokesOf(made.attachments[0])).toEqual([FIRST]);
        expect(hooks.created).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: made.id }));
        expect(await readable()).toHaveLength(1 + texts.length);
        expect(await noteRepository.getById(noteId)).toEqual(spoilt);

        // And stays there
        expect(await drawing.save(drawn(SECOND))).toBe('same');
        expect(await readable()).toHaveLength(1 + texts.length);
        const [again] = await drawings();
        expect(again.id).toBe(made.id);
        expect(await strokesOf(again.attachments[0])).toEqual([SECOND]);
        expect(await noteRepository.getById(noteId)).toEqual(spoilt);
      });

      it('has nothing to take back', async () => {
        const { drawing } = await openAndSpoil();
        const before = await noteRepository.getAll();
        expect(await drawing.save(asOpened(drawn()))).toBe('same');
        expect(await noteRepository.getAll()).toEqual(before);
      });
    });

    it('stays on the canvas while the app is locked, which says nothing about the note', async () => {
      const drawing = await open();
      const masterKey = keyManager.getMasterKey()!;
      vi.mocked(hooks.flush).mockResolvedValue();
      keyManager.clearMasterKey();
      await expect(drawing.save(drawn())).rejects.toBeInstanceOf(ApplicationLockedError);
      keyManager.setMasterKey(masterKey);
      expect(await drawing.save(drawn())).toBe('same');
      expect(await otherNotes()).toEqual([]);
    });

    it('leaves no file behind if that note cannot be made', async () => {
      const drawing = await open();
      await noteService.lockNote(noteId);
      const files = await attachmentRepository.listAllIds();
      vi.spyOn(noteService, 'createNote').mockRejectedValueOnce(new Error('no room'));
      await expect(drawing.save(drawn())).rejects.toThrow('no room');
      expect(await attachmentRepository.listAllIds()).toEqual(files);
    });

    it('gives up when the note never stops changing', async () => {
      const drawing = await open();
      vi.spyOn(noteService, 'replaceAttachment').mockRejectedValue(new NoteChangedError(noteId));
      await expect(drawing.save(drawn())).rejects.toBeInstanceOf(NoteChangedError);
    });
  });

  describe('taking back what was saved while the page was hidden', () => {
    const opened = newDrawing('plain', null);
    const openNew = (marked = `before ${PLACE}after`) =>
      new OpenDrawing(hooks, noteId, { place: { text: content, marked } }, NOW);
    async function openExisting() {
      const attachment = await attachmentService.addAttachment(await newDrawingFile(drawn(), NOW()));
      content = `a ${reference(attachment.id)} b`;
      await noteService.updateNote(noteId, { content, attachments: [attachment] });
      return { attachment, drawing: new OpenDrawing(hooks, noteId, { attachment, listed: [attachment] }, NOW) };
    }

    it.each([
      ['in a line', 'before after', `before ${PLACE}after`],
      ['on a line of its own', 'before\n\n', `before\n\n${PLACE}`],
      ['at the end, as it had no place', 'before', 'before'],
      ['in an empty note', '', PLACE],
    ])('removes a new drawing, with the text as it was: %s', async (_name, text, marked) => {
      content = text;
      const drawing = openNew(marked);
      await drawing.save(drawn());
      await drawing.save(drawn(SECOND));

      await drawing.save(asOpened(opened));

      expect(await stored()).toMatchObject({ content: text, attachments: [] });
      expect(content).toBe(text);
      expect(drawing.attachment).toBeNull();
      // What was drawn can still be had from there
      const versions = await versionRepository.getVersionsForNote(noteId);
      expect(versions.some(version => version.attachments.length > 0)).toBe(true);
    });

    it('leaves alone what was typed elsewhere since', async () => {
      const drawing = openNew(`before after\n${PLACE}`);
      await drawing.save(drawn());
      content = `new ${content}\nmore`;
      await drawing.save(asOpened(opened));
      expect(await stored()).toMatchObject({ content: 'new before after\nmore', attachments: [] });
    });

    it('restores an edited one as another swap', async () => {
      const { attachment, drawing } = await openExisting();
      await drawing.save(drawn(SECOND));
      const between = drawing.attachment!;

      await drawing.save(asOpened(drawn()));

      const note = await stored();
      expect(note.attachments).toHaveLength(1);
      expect([attachment.id, between.id]).not.toContain(note.attachments[0].id);
      expect(await strokesOf(note.attachments[0])).toEqual([FIRST]);
      expect(note.content).toBe(`a ${reference(note.attachments[0].id)} b`);
      expect(await strokesOf(between)).toEqual([SECOND]);
    });

    it('removes a copy that was kept beside another, and leaves that one', async () => {
      const { attachment, drawing } = await openExisting();
      const theirs = await saveDrawing(noteId, attachment, drawn(SECOND));
      ({ content } = await stored());
      expect(await drawing.save(drawn())).toBe('separate');

      await drawing.save(asOpened(drawn()));

      expect(await stored()).toMatchObject({ content: `a ${reference(theirs.attachment.id)} b` });
      expect(ids((await stored()).attachments)).toEqual([theirs.attachment.id]);
    });

    it('bins the note that was made for it', async () => {
      const { drawing } = await openExisting();
      await noteService.lockNote(noteId);
      expect(await drawing.save(drawn(SECOND))).toBe('newNote');
      const [made] = await otherNotes();
      notes.set([made]);

      await drawing.save(asOpened(drawn()));

      expect((await stored(made.id)).deleted).toBe(true);
      expect(get(notes)).toEqual([]);
      expect((await stored()).attachments).toHaveLength(1);
    });

    it('changes nothing in a note that can no longer be changed, and says so', async () => {
      const drawing = openNew();
      await drawing.save(drawn());
      await noteService.lockNote(noteId);
      await expect(drawing.save(asOpened(opened))).rejects.toThrow();
      expect((await stored()).attachments).toHaveLength(1);
      expect(await otherNotes()).toEqual([]);
    });

    it('has nothing to do once it was replaced or its note has gone', async () => {
      const { drawing } = await openExisting();
      await drawing.save(drawn(SECOND));
      const theirs = await saveDrawing(noteId, drawing.attachment!, drawn());
      ({ content } = await stored());
      await drawing.save(asOpened(drawn()));
      expect(ids((await stored()).attachments)).toEqual([theirs.attachment.id]);

      await noteRepository.softDelete(noteId);
      await drawing.save(asOpened(drawn()));
      expect(await otherNotes()).toEqual([]);
    });
  });
});

describe('insertAtPlace', () => {
  const place = { text: 'one two', marked: `one ${PLACE}two` };
  it.each([
    ['the text as it was', 'one two', 'one Xtwo'],
    ['more after it', 'one two three', 'one Xtwo three'],
    ['more before it', 'zero one two', 'zero one Xtwo'],
    ['another text', 'something else', 'something else\n\nX'],
    ['none', '', 'X'],
  ])('%s', (_name, text, expected) => {
    expect(insertAtPlace(place, text, 'X')).toBe(expected);
  });

  it('takes what the editor makes of the text around it', () => {
    expect(insertAtPlace({ text: '* a', marked: `- a\n\n${PLACE}` }, '* a', 'X')).toBe('- a\n\nX');
  });

  it('puts it at the end where the editor has no cursor, or did not take it', () => {
    expect(insertAtPlace({ text: 'one', marked: 'one' }, 'one', 'X')).toBe('one\n\nX');
  });
});

describe('createDrawingSaver', () => {
  const [opened, first, second] = [newDrawing('plain', null), drawn(), drawn('4f0c8b52-6f5e-4c55-9d5e-0a1b2c3d4e5f')];
  let drawing: Drawing;
  let finish: () => void;
  let save: ReturnType<typeof vi.fn<(drawing: Drawing) => Promise<void>>>;

  beforeEach(() => {
    drawing = opened;
    finish = vi.fn();
    save = vi.fn(async () => {});
  });
  const saver = (isNew = false) => createDrawingSaver({ finish: () => finish(), session: { drawing: () => drawing } }, save, isNew);

  it('writes nothing if nothing was drawn', async () => {
    const { save: saveNow, isDirty } = saver();
    expect(isDirty()).toBe(false);
    await saveNow();
    expect(save).not.toHaveBeenCalled();
  });

  it('ends a stroke in progress before it looks, both times', async () => {
    finish = () => { drawing = first; };
    const { save: saveNow, isDirty } = saver();
    expect(isDirty()).toBe(true);
    await saveNow();
    expect(save).toHaveBeenCalledExactlyOnceWith(first);
  });

  it('has everything to save of a drawing that could not be saved before', async () => {
    const { save: saveNow, hasChanges, cancelQuestion } = createDrawingSaver({ finish, session: { drawing: () => first } }, save, false, true);
    expect(hasChanges()).toBe(true);
    expect(cancelQuestion()).toBe('discard');
    await saveNow();
    expect(save).toHaveBeenCalledExactlyOnceWith(first);
    expect(hasChanges()).toBe(false);
  });

  it('saves the same drawing once, however often it is asked', async () => {
    const { save: saveNow, isDirty } = saver();
    drawing = first;
    await Promise.all([saveNow(), saveNow()]);
    await saveNow();
    expect(save).toHaveBeenCalledTimes(1);
    expect(isDirty()).toBe(false);
  });

  it('saves again what was drawn during a save', async () => {
    const { save: saveNow, isDirty } = saver();
    drawing = first;
    save.mockImplementationOnce(async () => { drawing = second; });
    await saveNow();
    expect(isDirty()).toBe(true);
    await saveNow();
    expect(save).toHaveBeenLastCalledWith(second);
  });

  it('undoing back to the start after a save is a change', async () => {
    const { save: saveNow } = saver();
    drawing = first;
    await saveNow();
    drawing = opened;
    await saveNow();
    expect(save).toHaveBeenLastCalledWith(opened);
  });

  it.each([
    ['nothing was drawn', false, [], null],
    ['something was drawn', false, ['draw'], 'discard'],
    ['the drawing was saved while hidden', false, ['draw', 'save'], 'restore'],
    ['a new one was', true, ['draw', 'save'], 'remove'],
    ['a new one was, and more was drawn', true, ['draw', 'save', 'draw'], 'remove'],
  ] as const)('what Cancel asks if %s', async (_name, isNew, steps, question) => {
    const it = saver(isNew);
    for (const step of steps) {
      if (step === 'draw') drawing = drawing === first ? second : first;
      else await it.save();
    }
    expect(it.cancelQuestion()).toBe(question);
  });

  it('takes back what it saved, after a save under way, and has no changes from then on', async () => {
    const it = saver();
    drawing = first;
    const saving = it.save();
    const reverting = it.revert();
    const late = it.save();
    await Promise.all([saving, reverting, late]);
    expect(save.mock.calls.map(([saved]) => saved)).toEqual([first, opened]);
    drawing = second;
    expect([it.isDirty(), it.hasChanges()]).toEqual([false, false]);
  });

  it('still has its changes if they could not be taken back', async () => {
    const it = saver();
    drawing = first;
    await it.save();
    drawing = second;
    save.mockRejectedValueOnce(new Error('no room'));
    await expect(it.revert()).rejects.toThrow('no room');
    expect(it.isDirty()).toBe(true);
    expect(it.cancelQuestion()).toBe('restore');
  });

  it('tells that there are changes without ending the stroke', () => {
    const { hasChanges } = saver();
    expect(hasChanges()).toBe(false);
    drawing = first;
    expect(hasChanges()).toBe(true);
    expect(finish).not.toHaveBeenCalled();
  });

  it('a new drawing with nothing on it is none, until it was saved', async () => {
    const { save: saveNow, isDirty } = saver(true);
    drawing = { ...opened, page: { ...opened.page, paper: 'grid' } };
    expect(isDirty()).toBe(false);
    await saveNow();
    expect(save).not.toHaveBeenCalled();

    drawing = first;
    await saveNow();
    drawing = { ...opened };
    expect(isDirty()).toBe(true);
  });

  it('a failed save is reported, and can be tried again', async () => {
    const { save: saveNow, isDirty } = saver();
    drawing = first;
    save.mockRejectedValueOnce(new Error('no'));
    await expect(saveNow()).rejects.toThrow('no');
    expect(isDirty()).toBe(true);
    await saveNow();
    expect(isDirty()).toBe(false);
  });
});

describe('drawingErrorKey', () => {
  it.each([
    [new DrawingTooLargeError('x'), 'ink.tooLarge'],
    [new NoteChangedError('n'), 'ink.noteChanged'],
    [new Error('disk'), 'ink.saveFailed'],
  ])('%s', (error, key) => {
    expect(drawingErrorKey(error)).toBe(key);
  });
});
