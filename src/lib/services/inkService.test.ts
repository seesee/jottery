/**
 * Loading and saving drawings. The rasteriser is a fake, as happy-dom has no canvas; the
 * notes, history and encryption are real.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { DrawingTooLargeError, newDrawing, readInk, writeInk } from '../../../ink/src';
import type { Drawing, Rasterise, Stroke } from '../../../ink/src';
import { nodeCodec, pngChunk, testPng } from '../../../ink/src/testPng';
import { handwritten, spanning } from '../../../ink/src/testSession';
import { attachmentRepository } from './attachmentRepository';
import { attachmentService } from './attachmentService';
import { newDrawingFile, isDrawingAttachment, loadDrawing, saveDrawing } from './inkService';
import { keyManager } from './keyManager';
import { noteService } from './noteService';
import { versionRepository } from './versionRepository';
import { AttachmentNotOnNoteError, NoteReadOnlyError } from '../errors';
import { inkCodec } from '../utils/inkCodec';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import type { Attachment, DecryptedNote } from '../types';

const PNG = testPng(nodeCodec);
const rasterise: Rasterise = async () => PNG;
const NOW = new Date(2026, 11, 27, 23, 30);

const stroke = (id: string): Stroke => ({
  id, tool: 'pen', colour: '#1f2937', width: 24, opacity: 100, pts: [1000, 1000, 128, 0, 500, 500, 128, 0],
});
const STROKE = stroke('3f0c8b52-6f5e-4c55-9d5e-0a1b2c3d4e5f');

describe('inkService', () => {
  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    // A thumbnail needs a canvas, and happy-dom never loads the image for one
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });
  });

  afterEach(async () => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  const pngFile = (bytes: Uint8Array, name: string) => new File([bytes as Uint8Array<ArrayBuffer>], name, { type: 'image/png' });
  const addPng = (bytes: Uint8Array, name = 'x.ink.png') => attachmentService.addAttachment(pngFile(bytes, name));
  const noteWith = async (attachment: Attachment) =>
    (await noteService.createNote(`a ![d](attachment:${attachment.id}) b`, [], { attachments: [attachment] })).id;
  const read = async (id: string) => await noteService.getNote(id) as DecryptedNote;
  const withStrokes = (): Drawing => ({ ...newDrawing('grid', null), strokes: [STROKE] });
  const blank = async () => attachmentService.addAttachment(await newDrawingFile(newDrawing('ruled', null), NOW, rasterise));

  describe('newDrawingFile', () => {
    it('is a PNG named after the local day', async () => {
      const file = await newDrawingFile(newDrawing('plain', null), NOW, rasterise);
      expect(file.name).toBe('Drawing 2026-12-27.ink.png');
      expect(file.type).toBe('image/png');
    });

    it('reads back as an empty drawing on that paper', async () => {
      const file = await newDrawingFile(newDrawing('dots', null), NOW, rasterise);
      expect(readInk(new Uint8Array(await file.arrayBuffer()), inkCodec)).toEqual({
        kind: 'drawing', drawing: newDrawing('dots', null),
      });
    });
  });

  describe('isDrawingAttachment', () => {
    it('goes by the decrypted name', async () => {
      expect(await isDrawingAttachment(await addPng(PNG, 'Sketch.INK.png'))).toBe(true);
      expect(await isDrawingAttachment(await addPng(PNG, 'photo.png'))).toBe(false);
    });
  });

  describe('loadDrawing', () => {
    it('gives the drawing', async () => {
      const attachment = await addPng(writeInk(PNG, withStrokes(), inkCodec));
      expect(await loadDrawing(attachment)).toMatchObject({ kind: 'drawing', drawing: withStrokes() });
    });

    it('says when a newer version made it', async () => {
      const payload = inkCodec.deflate(new TextEncoder().encode('{"v":2}'));
      const later = testPng(nodeCodec, { before: [pngChunk('joIK', Uint8Array.of(2, ...payload))] });
      expect(await loadDrawing(await addPng(later))).toMatchObject({ kind: 'newer' });
    });

    it.each([
      ['a picture with no chunk', () => PNG],
      ['a malformed chunk', () => testPng(nodeCodec, { before: [pngChunk('joIK', Uint8Array.of(1, 9, 9))] })],
      ['not a PNG at all', () => new TextEncoder().encode('hello')],
    ])('%s is plain', async (_name, bytes) => {
      expect(await loadDrawing(await addPng(bytes()))).toMatchObject({ kind: 'plain' });
    });

    it.each([
      ['one stroke of a kilobyte or so', [spanning(20_000)]],
      ['shading that is filled as one', Array.from({ length: 20 }, (_, i) => spanning(20_000, 'shade', i + 1))],
    ])('does not offer to edit what would take seconds to show: %s', async (_name, strokes) => {
      const file = writeInk(PNG, { ...newDrawing('plain', null), strokes }, inkCodec);
      expect(file.length).toBeLessThan(50_000);
      const loaded = await loadDrawing(await addPng(file));
      expect(loaded.kind).toBe('tooDetailed');
      expect(loaded).not.toHaveProperty('drawing');
    });

    it('offers to edit one that was a lot of work', async () => {
      const file = writeInk(PNG, { ...newDrawing('plain', null), strokes: handwritten(3000, 60) }, inkCodec);
      expect((await loadDrawing(await addPng(file))).kind).toBe('drawing');
    });

    it('gives the file too, so that it need not be read again', async () => {
      const bytes = writeInk(PNG, withStrokes(), inkCodec);
      const loaded = await loadDrawing(await addPng(bytes));
      expect(loaded.kind !== 'missing' && new Uint8Array(await loaded.file.arrayBuffer())).toEqual(new Uint8Array(bytes));
    });

    it('says when the file is not on this device', async () => {
      const attachment = await blank();
      await attachmentRepository.deleteBlob(attachment.data);
      expect(await loadDrawing(attachment)).toEqual({ kind: 'missing' });
    });

    it('does not call a locked vault a missing file', async () => {
      const attachment = await blank();
      keyManager.clearMasterKey();
      await expect(loadDrawing(attachment)).rejects.toThrow('locked');
    });
  });

  describe('saveDrawing', () => {
    it('puts a new file in the place of the old one, which stays in history', async () => {
      const old = await blank();
      const noteId = await noteWith(old);

      const { note, attachment } = await saveDrawing(noteId, old, withStrokes(), rasterise);

      expect(attachment.id).not.toBe(old.id);
      expect(note.attachments).toEqual([attachment]);
      expect((await read(noteId)).attachments.map(a => a.id)).toEqual([attachment.id]);
      expect((await read(noteId)).content).toBe(`a ![d](attachment:${attachment.id}) b`);
      expect(await attachmentService.getDecryptedFilename(attachment)).toBe('Drawing 2026-12-27.ink.png');
      expect(await loadDrawing(attachment)).toMatchObject({ kind: 'drawing', drawing: { ...withStrokes(), parent: old.id } });

      const versions = await versionRepository.getVersionsForNote(noteId);
      expect(versions.flatMap(version => version.attachments.map(a => a.id))).toContain(old.id);
      expect((await loadDrawing(old)).kind).toBe('drawing');
    });

    it('writes the parent in lower case and leaves the drawing it was given alone', async () => {
      const attachment = await blank();
      const upper = { ...attachment, id: attachment.id.toUpperCase() };
      const { id } = await noteService.createNote('x', [], { attachments: [upper] });
      const drawing = withStrokes();

      const saved = await saveDrawing(id, upper, drawing, rasterise);

      expect(await loadDrawing(saved.attachment)).toMatchObject({ drawing: { parent: attachment.id } });
      expect(drawing.parent).toBeNull();
    });

    it('a drawing too large leaves the note as it was', async () => {
      const old = await blank();
      const noteId = await noteWith(old);
      const before = await read(noteId);
      const huge: Rasterise = async () => testPng(nodeCodec, { after: [pngChunk('teSt', new Uint8Array(2_600_000))] });

      await expect(saveDrawing(noteId, old, withStrokes(), huge)).rejects.toBeInstanceOf(DrawingTooLargeError);

      expect(await read(noteId)).toEqual({ ...before, decryptedAt: expect.any(Number) });
      expect(await versionRepository.getVersionsForNote(noteId)).toEqual([]);
    });

    it('passes on why the note refused it', async () => {
      const old = await blank();
      const noteId = await noteWith(old);
      await expect(saveDrawing(noteId, await blank(), withStrokes(), rasterise)).rejects.toBeInstanceOf(AttachmentNotOnNoteError);
      await noteService.lockNote(noteId);
      await expect(saveDrawing(noteId, old, withStrokes(), rasterise)).rejects.toBeInstanceOf(NoteReadOnlyError);
    });
  });
});
