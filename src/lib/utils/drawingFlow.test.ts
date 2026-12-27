/**
 * What the drawing canvas does to a note, with everything real but the picture: happy-dom
 * has no canvas.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import type { Drawing, Stroke } from '../../../ink/src';
import { DrawingTooLargeError, newDrawing } from '../../../ink/src';
import { nodeCodec, testPng } from '../../../ink/src/testPng';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { loadDrawing } from '../services/inkService';
import { keyManager } from '../services/keyManager';
import { noteService } from '../services/noteService';
import { versionRepository } from '../services/versionRepository';
import { AttachmentNotOnNoteError, NoteChangedError, NoteReadOnlyError, NotFoundError } from '../errors';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import type { Attachment, DecryptedNote } from '../types';
import { createDrawingSaver, drawingErrorKey, insertNewDrawing, saveOpenDrawing } from './drawingFlow';
import type { EditorHooks } from './drawingFlow';

vi.mock('./inkRaster', () => ({ rasteriseInBrowser: async () => testPng(nodeCodec) }));

const NOW = new Date(2026, 11, 27, 12);
const REFERENCE = /attachment:[0-9a-f-]{36}/g;

const drawn = (id = '3f0c8b52-6f5e-4c55-9d5e-0a1b2c3d4e5f'): Drawing => {
  const stroke: Stroke = { id, tool: 'pen', colour: '#1f2937', width: 24, opacity: 100, pts: [1000, 1000, 128, 0] };
  return { ...newDrawing('plain', null), strokes: [stroke] };
};

describe('drawing in a note', () => {
  let noteId: string;
  let content: string;
  let attachments: Attachment[];
  let applied: { content: string; attachments: Attachment[] }[];
  let hooks: EditorHooks;

  const stored = async () => await noteService.getNote(noteId) as DecryptedNote;
  const ids = (list: Attachment[]) => list.map(a => a.id);

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });

    noteId = (await noteService.createNote('before')).id;
    content = 'before';
    attachments = [];
    applied = [];
    hooks = {
      flush: vi.fn(async () => { await noteService.updateNote(noteId, { content, attachments }); }),
      current: () => ({ noteId, content, attachments }),
      attach: attachment => { attachments = [...attachments, attachment]; },
      insertReference: vi.fn((markdown: string) => { content += markdown; }),
      apply: vi.fn((note: DecryptedNote) => {
        ({ content, attachments } = note);
        applied.push({ content, attachments });
      }),
    };
  });

  afterEach(async () => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  describe('insertNewDrawing', () => {
    it('attaches a blank drawing and refers to it once', async () => {
      const attachment = await insertNewDrawing(hooks, NOW);

      expect(hooks.insertReference).toHaveBeenCalledTimes(1);
      const note = await stored();
      expect(note.content).toBe(`before![Drawing 2026-12-27.ink.png](attachment:${attachment.id})`);
      expect(note.attachments).toEqual([attachment]);
      expect(await loadDrawing(attachment)).toEqual({ kind: 'drawing', drawing: newDrawing('plain', null) });
    });

    it('leaves alone a note opened while the file was being made', async () => {
      const add = attachmentService.addAttachment.bind(attachmentService);
      let made: Attachment | undefined;
      vi.spyOn(attachmentService, 'addAttachment').mockImplementation(async file => {
        made = await add(file);
        noteId = (await noteService.createNote('another')).id;
        return made;
      });

      await expect(insertNewDrawing(hooks, NOW)).rejects.toBeInstanceOf(NoteChangedError);

      expect(attachments).toEqual([]);
      expect(hooks.insertReference).not.toHaveBeenCalled();
      expect(await attachmentRepository.getBlob(made!.data)).toBeFalsy();
    });
  });

  describe('saveOpenDrawing', () => {
    it('gives the editor the new text and attachments together', async () => {
      const old = await insertNewDrawing(hooks, NOW);

      const saved = await saveOpenDrawing(hooks, old, drawn());

      expect(saved.id).not.toBe(old.id);
      expect(applied).toHaveLength(1);
      expect(applied[0].content).toContain(`attachment:${saved.id}`);
      expect(applied[0].content).not.toContain(old.id);
      expect(ids(applied[0].attachments)).toEqual([saved.id]);
      expect(await stored()).toMatchObject(applied[0]);
      const versions = await versionRepository.getVersionsForNote(noteId);
      expect(versions.flatMap(v => ids(v.attachments))).toContain(old.id);
    });

    it('saves what was being typed first, so it survives', async () => {
      const old = await insertNewDrawing(hooks, NOW);
      content += ' typed';

      await saveOpenDrawing(hooks, old, drawn());

      expect((await stored()).content).toMatch(/ typed$/);
      expect(content).toMatch(/ typed$/);
    });

    it('stops if that fails, with the note as it was', async () => {
      const old = await insertNewDrawing(hooks, NOW);
      const before = await stored();
      vi.mocked(hooks.flush).mockRejectedValueOnce(new Error('no room'));

      await expect(saveOpenDrawing(hooks, old, drawn())).rejects.toThrow('no room');

      expect(await stored()).toEqual({ ...before, decryptedAt: expect.any(Number) });
      expect(applied).toEqual([]);
    });

    it('changes only the drawing it was given', async () => {
      const first = await insertNewDrawing(hooks, NOW);
      const second = await insertNewDrawing(hooks, NOW);

      const saved = await saveOpenDrawing(hooks, first, drawn());

      const note = await stored();
      expect(ids(note.attachments)).toEqual([saved.id, second.id]);
      expect(note.content.match(REFERENCE)).toEqual([`attachment:${saved.id}`, `attachment:${second.id}`]);
      expect(await loadDrawing(second)).toEqual({ kind: 'drawing', drawing: newDrawing('plain', null) });
    });

    it('moves every reference to a drawing shown twice', async () => {
      const old = await insertNewDrawing(hooks, NOW);
      content += ` again ![x](attachment:${old.id})`;

      const saved = await saveOpenDrawing(hooks, old, drawn());

      expect(content.match(REFERENCE)).toEqual([`attachment:${saved.id}`, `attachment:${saved.id}`]);
    });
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
  const saver = () => createDrawingSaver({ finish: () => finish(), session: { drawing: () => drawing } }, save);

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
    [new NoteReadOnlyError('n'), 'ink.readOnly'],
    [new AttachmentNotOnNoteError('n', 'a'), 'ink.gone'],
    [new NotFoundError('Note', 'n'), 'ink.gone'],
    [new Error('disk'), 'ink.saveFailed'],
  ])('%s', (error, key) => {
    expect(drawingErrorKey(error)).toBe(key);
  });
});
