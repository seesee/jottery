/**
 * Tests for noteService
 * Focuses on UI state persistence and sync-related behaviour
 */

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';

vi.mock('./vaultHealthService', async importOriginal => {
  const original = await importOriginal<typeof import('./vaultHealthService')>();
  return { ...original, repairAttachment: vi.fn(original.repairAttachment) };
});

import { get } from 'svelte/store';
import { noteService } from './noteService';
import { noteRepository } from './noteRepository';
import { versionRepository } from './versionRepository';
import { keyManager } from './keyManager';
import { attachmentRepository } from './attachmentRepository';
import { attachmentService } from './attachmentService';
import { cryptoService, MAX_HASH_CHAIN_LENGTH } from './crypto';
import { NoteChangedError, NotFoundError, NoteReadOnlyError, VersionAttachmentsMissingError } from '../errors';
import { repairAttachment, undecryptableNotes, resetVaultHealth } from './vaultHealthService';
import type { Note } from '../types';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';

describe('noteService', () => {
  let masterKey: CryptoKey;

  beforeEach(async () => {
    const testDB = await initTestDB();
    masterKey = testDB.masterKey;

    // Set up authenticated key manager
    keyManager.setMasterKey({
      key: masterKey,
      keyBytes: new Uint8Array(32),
      derivedAt: Date.now(),
    });
  });

  afterEach(async () => {
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  describe('updateNote', () => {
    describe('UI state changes should update modifiedAt for sync', () => {
      it('should update modifiedAt when showPreview changes', async () => {
        // Create a note
        const note = await noteService.createNote('Test content', ['test']);
        const originalModifiedAt = note.modifiedAt;

        // Wait a bit to ensure time difference
        await new Promise(resolve => setTimeout(resolve, 10));

        // Update showPreview
        const updated = await noteService.updateNote(note.id, {
          content: 'Test content', // Same content
          tags: ['test'], // Same tags
          showPreview: true, // Changed
        });

        // modifiedAt should be updated
        expect(updated.modifiedAt).not.toBe(originalModifiedAt);
        expect(new Date(updated.modifiedAt).getTime()).toBeGreaterThan(
          new Date(originalModifiedAt).getTime()
        );

        // showPreview should be saved
        expect(updated.showPreview).toBe(true);
      });

      it('should update modifiedAt when wordWrap changes', async () => {
        const note = await noteService.createNote('Test content', ['test']);
        const originalModifiedAt = note.modifiedAt;

        await new Promise(resolve => setTimeout(resolve, 10));

        const updated = await noteService.updateNote(note.id, {
          content: 'Test content',
          tags: ['test'],
          wordWrap: false, // Changed from default true
        });

        expect(updated.modifiedAt).not.toBe(originalModifiedAt);
        expect(updated.wordWrap).toBe(false);
      });

      it('should update modifiedAt when syntaxLanguage changes', async () => {
        const note = await noteService.createNote('Test content', ['test']);
        const originalModifiedAt = note.modifiedAt;

        await new Promise(resolve => setTimeout(resolve, 10));

        const updated = await noteService.updateNote(note.id, {
          content: 'Test content',
          tags: ['test'],
          syntaxLanguage: 'javascript', // Changed from default markdown
        });

        expect(updated.modifiedAt).not.toBe(originalModifiedAt);
        expect(updated.syntaxLanguage).toBe('javascript');
      });

      it('should NOT update modifiedAt when UI state is unchanged', async () => {
        const note = await noteService.createNote('Test content', ['test'], {
          showPreview: true,
          wordWrap: false,
          syntaxLanguage: 'javascript',
        });
        const originalModifiedAt = note.modifiedAt;

        await new Promise(resolve => setTimeout(resolve, 10));

        // Update with same values
        const updated = await noteService.updateNote(note.id, {
          content: 'Test content',
          tags: ['test'],
          showPreview: true, // Same
          wordWrap: false, // Same
          syntaxLanguage: 'javascript', // Same
        });

        // modifiedAt should NOT be updated since nothing changed
        expect(updated.modifiedAt).toBe(originalModifiedAt);
      });
    });

    it('a save that changes nothing leaves the stored note as it was', async () => {
      for (const color of [undefined, 'red']) {
        const { id } = await noteService.createNote('text', ['tag'], { color, modifiedAt: '2026-01-01T00:00:00.000Z' });
        const note = await noteRepository.getById(id) as Note;
        await noteRepository.update({ ...note, needsSync: false }, false, true);
        const before = await noteRepository.getById(id);

        const saved = await noteService.updateNote(id, { content: 'text', tags: ['tag'], attachments: [], color: color ?? '' });

        expect(saved).toEqual(before);
        expect(await noteRepository.getById(id)).toEqual(before);
        expect(await versionRepository.getVersionsForNote(id)).toEqual([]);
      }
    });

    describe('needsSync flag', () => {
      it('should set needsSync when showPreview changes', async () => {
        const note = await noteService.createNote('Test content', ['test']);

        // Clear needsSync by simulating a sync
        const rawNote = await noteRepository.getById(note.id);
        if (rawNote) {
          rawNote.needsSync = false;
          await noteRepository.update(rawNote, false, true);
        }

        // Update showPreview
        await noteService.updateNote(note.id, {
          content: 'Test content',
          tags: ['test'],
          showPreview: true,
        });

        // Check needsSync is set
        const updatedNote = await noteRepository.getById(note.id);
        expect(updatedNote?.needsSync).toBe(true);
      });

      it('should set needsSync when wordWrap changes', async () => {
        const note = await noteService.createNote('Test content', ['test']);

        const rawNote = await noteRepository.getById(note.id);
        if (rawNote) {
          rawNote.needsSync = false;
          await noteRepository.update(rawNote, false, true);
        }

        await noteService.updateNote(note.id, {
          content: 'Test content',
          tags: ['test'],
          wordWrap: false,
        });

        const updatedNote = await noteRepository.getById(note.id);
        expect(updatedNote?.needsSync).toBe(true);
      });

      it('should set needsSync when syntaxLanguage changes', async () => {
        const note = await noteService.createNote('Test content', ['test']);

        const rawNote = await noteRepository.getById(note.id);
        if (rawNote) {
          rawNote.needsSync = false;
          await noteRepository.update(rawNote, false, true);
        }

        await noteService.updateNote(note.id, {
          content: 'Test content',
          tags: ['test'],
          syntaxLanguage: 'python',
        });

        const updatedNote = await noteRepository.getById(note.id);
        expect(updatedNote?.needsSync).toBe(true);
      });
    });

    describe('content changes', () => {
      it('should update modifiedAt when content changes', async () => {
        const note = await noteService.createNote('Original content', ['test']);
        const originalModifiedAt = note.modifiedAt;

        await new Promise(resolve => setTimeout(resolve, 10));

        const updated = await noteService.updateNote(note.id, {
          content: 'Updated content',
          tags: ['test'],
        });

        expect(updated.modifiedAt).not.toBe(originalModifiedAt);
      });

      it('should NOT update modifiedAt when content is unchanged', async () => {
        const note = await noteService.createNote('Same content', ['test']);
        const originalModifiedAt = note.modifiedAt;

        await new Promise(resolve => setTimeout(resolve, 10));

        const updated = await noteService.updateNote(note.id, {
          content: 'Same content', // Same
          tags: ['test'], // Same
        });

        expect(updated.modifiedAt).toBe(originalModifiedAt);
      });
    });

    describe('when an attachment has been swapped', () => {
      const file = (text: string) => new File([text], `${text}.bin`, { type: 'application/octet-stream' });
      const stored = async (id: string) => await noteRepository.getById(id) as Note;
      const textOf = async (id: string) => cryptoService.decryptText(JSON.parse((await stored(id)).content), masterKey);
      const basisOf = (note: Pick<Note, 'contentHash' | 'attachments'>) =>
        ({ contentHash: note.contentHash, attachmentIds: note.attachments.map(a => a.id) });

      afterEach(() => vi.restoreAllMocks());

      async function noteShowingDrawing() {
        const old = await attachmentService.addAttachment(file('old'));
        const { id } = await noteService.createNote(`x ![d](attachment:${old.id})`, [], { attachments: [old] });
        return { id, old, loaded: (await noteService.getNote(id))! };
      }

      const swap = async (id: string, oldId: string) =>
        (await noteService.replaceAttachment(id, oldId, file('new'))).attachment;

      /** Run a change after a save has read the note, while it is encrypting */
      function whileEncrypting(change: () => Promise<unknown>) {
        const original = cryptoService.encryptText.bind(cryptoService);
        let ran = false;
        vi.spyOn(cryptoService, 'encryptText').mockImplementation(async (...args) => {
          if (!ran) {
            ran = true;
            await change();
          }
          return original(...args);
        });
      }

      it('a save based on the note before a swap does not put the old attachment back', async () => {
        const { id, old, loaded } = await noteShowingDrawing();
        const drawing = await swap(id, old.id);
        const before = await stored(id);

        const saving = noteService.updateNote(
          id, { content: `${loaded.content} typed`, attachments: loaded.attachments }, basisOf(loaded)
        );

        await expect(saving).rejects.toBeInstanceOf(NoteChangedError);
        expect(await stored(id)).toEqual(before);
        expect(before.attachments).toEqual([drawing]);
        expect(await (await attachmentService.getAttachmentData(drawing)).text()).toBe('new');
      });

      it('a save with no attachment change still goes through after a swap when based on the current note', async () => {
        const { id, old } = await noteShowingDrawing();
        const drawing = await swap(id, old.id);
        const current = (await noteService.getNote(id))!;

        const saved = await noteService.updateNote(
          id, { content: `${current.content} typed`, attachments: current.attachments }, basisOf(current)
        );

        expect(await stored(id)).toEqual(saved);
        expect(await textOf(id)).toBe(`x ![d](attachment:${drawing.id}) typed`);
        expect(saved.attachments).toEqual([drawing]);
      });

      it('a swap that lands while a save is being encrypted is not undone', async () => {
        const { id, old, loaded } = await noteShowingDrawing();
        let drawing = old;
        whileEncrypting(async () => { drawing = await swap(id, old.id); });

        const saving = noteService.updateNote(
          id, { content: `${loaded.content} typed`, attachments: loaded.attachments }, basisOf(loaded)
        );

        await expect(saving).rejects.toBeInstanceOf(NoteChangedError);
        expect(drawing.id).not.toBe(old.id);
        expect((await stored(id)).attachments).toEqual([drawing]);
        expect(await textOf(id)).toBe(`x ![d](attachment:${drawing.id})`);
        expect(await attachmentRepository.getBlob(drawing.id)).toBeTruthy();
      });

      it('a save that says nothing of attachments keeps a swap that lands while it is encrypted', async () => {
        const { id, old } = await noteShowingDrawing();
        let drawing = old;
        whileEncrypting(async () => { drawing = await swap(id, old.id); });

        await noteService.updateNote(id, { tags: ['added'], content: 'typed' });

        const note = await stored(id);
        expect(drawing.id).not.toBe(old.id);
        expect(note.attachments).toEqual([drawing]);
        expect(await textOf(id)).toBe('typed');
        expect(note.contentHash).toBe(await cryptoService.computeContentHash(note));
        expect(await attachmentRepository.getBlob(drawing.id)).toBeTruthy();
      });

      it('a save based on other attachments is refused even if the hash is the same', async () => {
        const { id, loaded } = await noteShowingDrawing();
        const before = await stored(id);

        const saving = noteService.updateNote(id, { content: 'typed' }, { ...basisOf(loaded), attachmentIds: ['another'] });

        await expect(saving).rejects.toBeInstanceOf(NoteChangedError);
        expect(await stored(id)).toEqual(before);
      });

      it('a refused save leaves history alone too', async () => {
        const { id, loaded } = await noteShowingDrawing();
        const before = await stored(id);
        expect(before.version).toBe(0);

        const saving = noteService.updateNote(id, { content: 'typed' }, { ...basisOf(loaded), contentHash: 'another' });

        await expect(saving).rejects.toBeInstanceOf(NoteChangedError);
        expect(await stored(id)).toEqual(before);
        expect(await versionRepository.getVersionsForNote(id)).toEqual([]);
      });
    });
  });

  describe('getNotesForList', () => {
    afterEach(() => vi.restoreAllMocks());

    it('stops reading again when notes never stop changing, and still lists every note', async () => {
      const { id } = await noteService.createNote('busy');
      await noteService.createNote('quiet');
      const read = noteRepository.getAllNonDeleted.bind(noteRepository);
      let reads = 0;
      vi.spyOn(noteRepository, 'getAllNonDeleted').mockImplementation(async () => {
        const asRead = await read();
        // Far more than the limit, but not for ever, so that having none fails and doesn't hang
        if (++reads < 20) await noteService.updateNote(id, { content: `busy ${reads}` });
        return asRead;
      });

      const listed = await noteService.getNotesForList();

      expect(reads).toBe(5);
      expect(listed.map(note => note.content).sort()).toEqual(['busy 4', 'quiet']);
    });

    it('decrypts again only what changed', async () => {
      const { id } = await noteService.createNote('busy');
      await noteService.createNote('quiet');
      const read = noteRepository.getAllNonDeleted.bind(noteRepository);
      vi.spyOn(noteRepository, 'getAllNonDeleted').mockImplementationOnce(async () => {
        const asRead = await read();
        await noteService.updateNote(id, { content: 'busy 1' });
        return asRead;
      });
      const decrypt = vi.spyOn(cryptoService, 'decryptText');

      const listed = await noteService.getNotesForList();

      expect(listed.map(note => note.content).sort()).toEqual(['busy 1', 'quiet']);
      const texts = await Promise.all(decrypt.mock.results.map(result => result.value));
      expect(texts.filter(text => text === 'quiet')).toHaveLength(1);
    });
  });

  describe('togglePin', () => {
    it('should update modifiedAt when pinning', async () => {
      const note = await noteService.createNote('Test content', ['test']);
      const originalModifiedAt = note.modifiedAt;

      await new Promise(resolve => setTimeout(resolve, 10));

      await noteService.togglePin(note.id);

      const updatedNote = await noteRepository.getById(note.id);
      expect(updatedNote?.pinned).toBe(true);
      expect(updatedNote?.modifiedAt).not.toBe(originalModifiedAt);
    });

    it('should set needsSync when pinning', async () => {
      const note = await noteService.createNote('Test content', ['test']);

      // Clear needsSync
      const rawNote = await noteRepository.getById(note.id);
      if (rawNote) {
        rawNote.needsSync = false;
        await noteRepository.update(rawNote, false, true);
      }

      await noteService.togglePin(note.id);

      const updatedNote = await noteRepository.getById(note.id);
      expect(updatedNote?.needsSync).toBe(true);
    });
  });

  describe('decrypt failure reporting', () => {
    it('records undecryptable notes in vaultHealthService during batched load', async () => {
      resetVaultHealth();
      const good = await noteService.createNote('readable note', []);

      // Insert a note whose ciphertext cannot be decrypted with the vault key
      const corrupt: Note = {
        ...good,
        id: 'corrupt-note-id',
        content: JSON.stringify({
          ciphertext: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA',
          iv: 'AAAAAAAAAAAAAAAA',
        }),
        tags: [],
      };
      await noteRepository.create(corrupt);

      const firstBatch = await noteService.getAllNotesBatched('recent', 200);

      expect(firstBatch.map(n => n.id)).toContain(good.id);
      expect(firstBatch.map(n => n.id)).not.toContain('corrupt-note-id');
      const failures = get(undecryptableNotes);
      expect(failures).toHaveLength(1);
      expect(failures[0].id).toBe('corrupt-note-id');
      expect(failures[0].error).toBeTruthy();
    });
  });

  describe('restoreVersion', () => {
    const syncTag = async (tag: string) => JSON.stringify(await cryptoService.encryptText(JSON.stringify(tag), masterKey));

    it.each([
      ['one ciphertext per tag', async () => [await syncTag('a'), await syncTag('b')], ['a', 'b']],
      ['a single tag in that format, which looks like a stored blob', async () => [await syncTag('a')], ['a']],
    ])('stores a version\'s tags held as %s the way a note keeps them', async (_name, tags, expected) => {
      const created = await noteService.createNote('now');
      const version = await noteRepository.getById(created.id) as Note;

      await noteService.restoreVersion(created.id, { ...version, tags: await tags() });

      const restored = await noteRepository.getById(created.id) as Note;
      expect(restored.tags).toHaveLength(1);
      expect((await noteService.getNote(created.id))?.tags).toEqual(expected);
    });

    it('saves the note with the number the snapshot gave, so its next snapshot can\'t collide', async () => {
      const created = await noteService.createNote('now');
      const current = await noteRepository.getById(created.id) as Note;
      const { version, noteVersion } = await versionRepository.snapshot(current, { syncedAt: current.modifiedAt, reason: 'manual-sync' });

      const restored = await noteService.restoreVersion(created.id, { ...current, content: JSON.stringify(await cryptoService.encryptText('old', masterKey)) }, noteVersion);

      expect(restored.version).toBe(noteVersion);
      expect((await noteRepository.getById(created.id))?.version).toBe(noteVersion);
      expect(await versionRepository.getVersion(created.id, noteVersion)).toBeNull();
      expect(await versionRepository.getVersionsForNote(created.id)).toEqual([version]);
    });

    describe('when this device lacks an attachment of the version', () => {
      const attachment = (id: string) => ({ id, filename: '{}', mimeType: 'image/png', size: 4, data: id });

      /** A note without attachments, and a version of it that had these */
      async function noteAndVersion(ids: string[]): Promise<{ before: Note; version: Note }> {
        const { id } = await noteService.createNote('now');
        const before = await noteRepository.getById(id) as Note;
        return { before, version: { ...before, attachments: ids.map(attachment) } };
      }

      beforeEach(() => vi.mocked(repairAttachment).mockClear());
      afterEach(() => vi.mocked(repairAttachment).mockReset());

      it('restoring a version fetches an attachment this device lacks', async () => {
        const { before, version } = await noteAndVersion(['here', 'elsewhere']);
        await attachmentRepository.storeBlob('here', new ArrayBuffer(4));
        vi.mocked(repairAttachment).mockImplementation(async id => {
          await attachmentRepository.storeBlob(id, new ArrayBuffer(4));
          return 'repaired';
        });

        await noteService.restoreVersion(before.id, version);

        expect(vi.mocked(repairAttachment).mock.calls).toEqual([['elsewhere']]);
        expect((await noteRepository.getById(before.id))?.attachments).toEqual(version.attachments);
        expect(await attachmentRepository.getBlob('elsewhere')).not.toBeNull();
      });

      it('a version whose attachment is nowhere is not restored, and the note is unchanged', async () => {
        const { before, version } = await noteAndVersion(['here', 'nowhere', 'lost']);
        await attachmentRepository.storeBlob('here', new ArrayBuffer(4));
        vi.mocked(repairAttachment).mockResolvedValue('not-on-server');

        const error = await noteService.restoreVersion(before.id, version).catch(e => e);

        expect(error).toBeInstanceOf(VersionAttachmentsMissingError);
        expect(error).toMatchObject({ count: 2, reason: 'not-on-server' });
        expect(await noteRepository.getById(before.id)).toEqual(before);
      });

      it('says so when they only could not be fetched, as they may be another time', async () => {
        const { before, version } = await noteAndVersion(['one', 'two']);
        vi.mocked(repairAttachment).mockResolvedValue('failed');

        const error = await noteService.restoreVersion(before.id, version).catch(e => e);

        expect(error).toBeInstanceOf(VersionAttachmentsMissingError);
        expect(error).toMatchObject({ count: 2, reason: 'unreachable' });
      });

      it('counts the ones that are nowhere, if any are', async () => {
        const { before, version } = await noteAndVersion(['nowhere', 'unreachable']);
        vi.mocked(repairAttachment).mockImplementation(async id => (id === 'nowhere' ? 'not-on-server' : 'failed'));

        await expect(noteService.restoreVersion(before.id, version))
          .rejects.toMatchObject({ count: 1, reason: 'not-on-server' });
      });
    });
  });

  describe('restoreNoteVersion', () => {
    const METADATA = { syncedAt: '2026-01-01T10:00:00.000Z', reason: 'sync' as const };
    const attachment = { id: 'drawing', filename: '{}', mimeType: 'image/png', size: 4, data: 'drawing' };
    const textOf = async (id: string) => (await noteService.getNote(id))?.content;
    const historyOf = async (id: string) => (await versionRepository.getVersionsForNote(id)).reverse();

    /** A note reading "now" at version 2, whose version 1 reads "then" and lists an attachment */
    async function noteWithHistory(): Promise<Note> {
      const { id } = await noteService.createNote('now');
      const note = { ...await noteRepository.getById(id) as Note, version: 2 };
      await noteRepository.update(note, false, true);
      const then = JSON.stringify(await cryptoService.encryptText('then', masterKey));
      await versionRepository.createVersion({ ...note, version: 1, content: then, attachments: [attachment] }, METADATA);
      return note;
    }

    beforeEach(() => vi.mocked(repairAttachment).mockClear());
    afterEach(() => vi.mocked(repairAttachment).mockReset());

    it('keeps the note as it was in history, then restores', async () => {
      await attachmentRepository.storeBlob('drawing', new ArrayBuffer(4));
      const before = await noteWithHistory();

      const restored = await noteService.restoreNoteVersion(before.id, `${before.id}:1`);

      expect(await noteRepository.getById(before.id)).toEqual(restored);
      expect(await textOf(before.id)).toBe('then');
      expect(restored).toMatchObject({ version: 3, attachments: [attachment] });
      expect((await historyOf(before.id)).map(v => v.version)).toEqual([1, 2]);
      expect((await historyOf(before.id))[1].content).toBe(before.content);
    });

    it('can be undone, for a note already in history under its own number', async () => {
      await attachmentRepository.storeBlob('drawing', new ArrayBuffer(4));
      const { id } = await noteWithHistory();
      await noteService.keepClosingVersion(id);
      const { version: savedAs } = await noteRepository.getById(id) as Note;
      expect((await historyOf(id)).map(v => v.version)).toEqual([1, savedAs]);

      const restored = await noteService.restoreNoteVersion(id, `${id}:1`);

      expect((await historyOf(id)).map(v => v.version)).toEqual([1, savedAs]);
      expect([1, savedAs]).not.toContain(restored.version);
      await noteService.restoreNoteVersion(id, `${id}:${savedAs}`);
      expect(await textOf(id)).toBe('now');
    });

    describe('when an attachment is nowhere to be had', () => {
      const lost = { ...attachment, id: 'lost', data: 'lost' };

      it('restores anyway if the note lists it too, as that makes the note no worse', async () => {
        vi.mocked(repairAttachment).mockResolvedValue('not-on-server');
        const { id } = await noteWithHistory();
        await noteRepository.update({ ...await noteRepository.getById(id) as Note, attachments: [attachment] }, false, true);

        await noteService.restoreNoteVersion(id, `${id}:1`);

        expect(await textOf(id)).toBe('then');
        expect((await noteRepository.getById(id))?.attachments).toEqual([attachment]);
        // A download can take half a minute to fail, so once is enough
        expect(vi.mocked(repairAttachment).mock.calls).toEqual([['drawing']]);
      });

      it.each(['not-on-server', 'unreachable'] as const)('refuses for the ones the note does not list, and counts only those (%s)', async reason => {
        const other = reason === 'unreachable' ? 'not-on-server' : 'failed';
        const own = reason === 'unreachable' ? 'failed' : 'not-on-server';
        vi.mocked(repairAttachment).mockImplementation(async id => (id === 'lost' ? own : other));
        const { id } = await noteWithHistory();
        const note = { ...await noteRepository.getById(id) as Note, attachments: [attachment] };
        await noteRepository.update(note, false, true);
        await versionRepository.createVersion({ ...note, version: 5, content: 'x', attachments: [attachment, lost] }, METADATA);
        const history = await historyOf(id);

        await expect(noteService.restoreNoteVersion(id, `${id}:5`)).rejects.toMatchObject({ count: 1, reason });

        expect(await noteRepository.getById(id)).toEqual(note);
        expect(await historyOf(id)).toEqual(history);
      });
    });

    it('keeps an edit saved while the attachments were being fetched', async () => {
      const { id } = await noteWithHistory();
      vi.mocked(repairAttachment).mockImplementation(async () => {
        await noteService.updateNote(id, { content: 'edited meanwhile' });
        await attachmentRepository.storeBlob('drawing', new ArrayBuffer(4));
        return 'repaired';
      });

      await noteService.restoreNoteVersion(id, `${id}:1`);

      const kept = (await historyOf(id))[1];
      expect(await cryptoService.decryptText(JSON.parse(kept.content), masterKey)).toBe('edited meanwhile');
      expect(await textOf(id)).toBe('then');
    });

    describe('changes nothing, history included, when', () => {
      async function expectRefused(id: string, version: number, error: new (...args: never[]) => Error) {
        const [note, history] = [await noteRepository.getById(id), await historyOf(id)];
        await expect(noteService.restoreNoteVersion(id, `${id}:${version}`)).rejects.toBeInstanceOf(error);
        expect(await noteRepository.getById(id)).toEqual(note);
        expect(await historyOf(id)).toEqual(history);
      }

      it('an attachment cannot be had', async () => {
        vi.mocked(repairAttachment).mockResolvedValue('failed');
        await expectRefused((await noteWithHistory()).id, 1, VersionAttachmentsMissingError);
      });

      it.each([
        ['locked', 'lock', NoteReadOnlyError],
        ['archived', 'archive', NoteReadOnlyError],
        ['in the bin', 'softDelete', NotFoundError],
      ] as const)('the note is %s, and downloads nothing for it', async (_name, change, error) => {
        const { id } = await noteWithHistory();
        await noteRepository[change](id);
        await expectRefused(id, 1, error);
        expect(repairAttachment).not.toHaveBeenCalled();
      });

      it('the note is locked during the download', async () => {
        const { id } = await noteWithHistory();
        vi.mocked(repairAttachment).mockImplementation(async () => {
          await noteRepository.lock(id);
          await attachmentRepository.storeBlob('drawing', new ArrayBuffer(4));
          return 'repaired';
        });
        const history = await historyOf(id);

        await expect(noteService.restoreNoteVersion(id, `${id}:1`)).rejects.toBeInstanceOf(NoteReadOnlyError);

        expect(await textOf(id)).toBe('now');
        expect(await historyOf(id)).toEqual(history);
      });

      it('there is no such version', async () => {
        await expectRefused((await noteWithHistory()).id, 9, NotFoundError);
      });
    });
  });

  describe('keepClosingVersion', () => {
    const historyOf = async (id: string) => (await versionRepository.getVersionsForNote(id)).reverse();

    async function editedNote(): Promise<Note> {
      const { id } = await noteService.createNote('first');
      await noteService.updateNote(id, { content: 'second' });
      return await noteRepository.getById(id) as Note;
    }

    it('stores the note and moves it to the same number', async () => {
      const before = await editedNote();
      await noteRepository.update({ ...before, needsSync: false }, false, true);

      await noteService.keepClosingVersion(before.id);

      const note = await noteRepository.getById(before.id) as Note;
      expect(note).toMatchObject({ version: 2, needsSync: true, content: before.content });
      expect((await historyOf(note.id)).map(v => [v.version, v.content === note.content])).toEqual([[0, false], [2, true]]);
    });

    it('moves the note past a number another version has', async () => {
      const before = await editedNote();
      const pulled = (await versionRepository.getVersion(before.id, 0))!;
      await versionRepository.storeRemoteVersion({ ...pulled, version: 2 });

      await noteService.keepClosingVersion(before.id);

      expect((await noteRepository.getById(before.id))?.version).toBe(3);
      expect((await versionRepository.getVersion(before.id, 3))?.content).toBe(before.content);
      expect((await versionRepository.getVersion(before.id, 2))?.content).toBe(pulled.content);
    });

    it('does nothing when the latest version has the same text, or the note is gone', async () => {
      const { id } = await editedNote();
      await noteService.keepClosingVersion(id);
      const [note, history] = [await noteRepository.getById(id), await historyOf(id)];

      await noteService.keepClosingVersion(id);
      await noteService.keepClosingVersion('missing');

      expect(await noteRepository.getById(id)).toEqual(note);
      expect(await historyOf(id)).toEqual(history);
    });
  });

  describe('locked and archived notes', () => {
    const lockedNote = async (state: 'lock' | 'archive') => {
      const note = await noteService.createNote('protected', ['tag']);
      await noteRepository[state](note.id);
      return note;
    };

    for (const state of ['lock', 'archive'] as const) {
      it(`refuses a change to the text once you ${state} it`, async () => {
        const note = await lockedNote(state);
        await expect(noteService.updateNote(note.id, { content: 'changed' })).rejects.toBeInstanceOf(NoteReadOnlyError);
      });

      it(`refuses a change to the tags once you ${state} it`, async () => {
        const note = await lockedNote(state);
        await expect(noteService.updateNote(note.id, { tags: ['other'] })).rejects.toBeInstanceOf(NoteReadOnlyError);
      });

      it(`refuses a change to the attachments once you ${state} it`, async () => {
        const note = await lockedNote(state);
        const attachment = { id: 'a', filename: 'f', mimeType: 'text/plain', size: 1, data: 'a' };
        await expect(noteService.updateNote(note.id, { attachments: [attachment] })).rejects.toBeInstanceOf(NoteReadOnlyError);
      });

      it(`refuses a version restore once you ${state} it`, async () => {
        const note = await lockedNote(state);
        const stored = await noteRepository.getById(note.id) as Note;
        await expect(noteService.restoreVersion(note.id, stored)).rejects.toBeInstanceOf(NoteReadOnlyError);
      });
    }

    it('allows a save that changes nothing, which is all an autosave does', async () => {
      const note = await lockedNote('lock');
      await expect(noteService.updateNote(note.id, { content: 'protected', tags: ['tag'] })).resolves.toBeTruthy();
    });

    it('still allows what doesn\'t touch the note\'s contents', async () => {
      const note = await lockedNote('lock');
      await expect(noteService.updateNote(note.id, { pinned: true })).resolves.toBeTruthy();
    });

    it('allows editing again once unlocked', async () => {
      const note = await lockedNote('lock');
      await noteRepository.unlock(note.id);
      await expect(noteService.updateNote(note.id, { content: 'changed' })).resolves.toBeTruthy();
    });
  });

  describe('a long run of saves between syncs', () => {
    it('keeps the hash the server holds, or the push comes back as a conflict', async () => {
      const created = await noteService.createNote('start');
      const synced = await noteRepository.getById(created.id) as Note;
      await noteRepository.update({ ...synced, needsSync: false }, false, true);

      for (let save = 0; save < 60; save++) {
        await noteService.updateNote(created.id, { content: `save ${save}` });
      }

      const note = await noteRepository.getById(created.id) as Note;
      expect(note.hashChain).toContain(synced.contentHash);
      expect(note.hashChain?.[0]).toBe(note.contentHash);
    });

    it('goes back to the usual length once it has synced', async () => {
      const created = await noteService.createNote('start');
      const synced = await noteRepository.getById(created.id) as Note;
      await noteRepository.update({ ...synced, needsSync: false }, false, true);
      for (let save = 0; save < 60; save++) {
        await noteService.updateNote(created.id, { content: `save ${save}` });
      }

      const pushed = await noteRepository.getById(created.id) as Note;
      await noteRepository.update({ ...pushed, needsSync: false }, false, true);
      await noteService.updateNote(created.id, { content: 'after' });

      expect((await noteRepository.getById(created.id) as Note).hashChain?.length).toBe(MAX_HASH_CHAIN_LENGTH);
    });
  });
});

describe('duplicateNote', () => {
  const FILE_ID = '5b1d3a7c-2f4e-4c6b-8a9d-0e1f2a3b4c5d';
  const OTHER_ID = '6c2e4b8d-3a5f-4d7c-9bae-1f2a3b4c5d6e';
  const attachment = (id: string, thumbnailData?: string) => ({
    id, filename: '{"ciphertext":"x","iv":"y"}', mimeType: 'image/png', size: 3, data: id, thumbnailData,
  });

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
  });

  afterEach(async () => {
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  async function noteWithFile(content: string, thumbnail = false) {
    await attachmentRepository.storeBlob(FILE_ID, new Uint8Array([1, 2, 3]).buffer);
    if (thumbnail) {
      await attachmentRepository.storeThumbnail(FILE_ID, new Uint8Array([9]).buffer);
    }
    return noteService.createNote(content, [], { attachments: [attachment(FILE_ID, thumbnail ? FILE_ID : undefined)] });
  }

  it('copies each attachment under a new id, so that the two notes share nothing', async () => {
    const original = await noteWithFile('text');

    const copy = await noteService.duplicateNote(original.id);

    expect(copy.attachments).toHaveLength(1);
    expect(copy.attachments[0].id).not.toBe(FILE_ID);
    expect(copy.attachments[0].data).toBe(copy.attachments[0].id);
    expect(new Uint8Array((await attachmentRepository.getBlob(copy.attachments[0].data))!)).toEqual(new Uint8Array([1, 2, 3]));
  });

  it('points the copied text at the copies', async () => {
    const original = await noteWithFile(`![a](attachment:${FILE_ID}) and [b](attachment:${FILE_ID})`);

    const copy = await noteService.duplicateNote(original.id);

    const newId = copy.attachments[0].id;
    expect((await noteService.getNote(copy.id))?.content).toBe(`![a](attachment:${newId}) and [b](attachment:${newId})`);
  });

  it('survives the original being emptied from the bin', async () => {
    const original = await noteWithFile('text');
    const copy = await noteService.duplicateNote(original.id);

    await noteService.permanentlyDeleteNote(original.id);

    expect(await attachmentRepository.getBlob(copy.attachments[0].data)).toBeTruthy();
  });

  it('copies a thumbnail too', async () => {
    const original = await noteWithFile('text', true);

    const copy = await noteService.duplicateNote(original.id);

    const { id, thumbnailData } = copy.attachments[0];
    expect(thumbnailData).toBe(id);
    expect(await attachmentRepository.getThumbnail(id)).toBeTruthy();
  });

  it('is never pinned, even when the original is (the rule on every client)', async () => {
    const original = await noteService.createNote('text', []);
    await noteService.togglePin(original.id);

    const copy = await noteService.duplicateNote(original.id);

    expect((await noteService.getNote(original.id))?.pinned).toBe(true);
    expect(copy.pinned).toBe(false);
  });

  it('keeps the colour', async () => {
    const original = await noteService.createNote('text', [], { color: 'red' });

    const copy = await noteService.duplicateNote(original.id);

    expect(copy.color).toBe(original.color);
  });

  it('changes nothing if a blob is missing, rather than leaving a broken copy', async () => {
    const original = await noteWithFile('text');
    await attachmentRepository.deleteBlob(FILE_ID);
    const before = await noteRepository.getAll();

    await expect(noteService.duplicateNote(original.id)).rejects.toThrow();

    expect(await noteRepository.getAll()).toHaveLength(before.length);
  });

  it('leaves nothing behind when a later attachment turns out to be missing', async () => {
    await attachmentRepository.storeBlob(FILE_ID, new Uint8Array([1]).buffer);
    const original = await noteService.createNote('text', [], { attachments: [attachment(FILE_ID), attachment(OTHER_ID)] });
    const before = (await attachmentRepository.listAllIds()).length;

    await expect(noteService.duplicateNote(original.id)).rejects.toThrow();

    expect(await attachmentRepository.listAllIds()).toHaveLength(before);
  });
});

describe('purgeOldDeletedNotes', () => {
  const DAY = 24 * 60 * 60 * 1000;
  const daysAgo = (days: number) => new Date(Date.now() - days * DAY).toISOString();

  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
  });

  afterEach(async () => {
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  async function inTheBin(fields: Partial<Note>) {
    const { id } = await noteService.createNote('text');
    const note = await noteRepository.getById(id);
    await noteRepository.update({ ...note!, deleted: true, ...fields }, false, true);
    return id;
  }

  it('removes a note that has been in the bin here for 30 days', async () => {
    const id = await inTheBin({ deletedAt: daysAgo(31), binnedAt: daysAgo(31) });

    expect(await noteService.purgeOldDeletedNotes()).toBe(1);

    expect(await noteRepository.getById(id)).toBeFalsy();
  });

  it('tells the server, so that it goes from other devices too', async () => {
    const id = await inTheBin({ deletedAt: daysAgo(31), binnedAt: daysAgo(31), syncedAt: daysAgo(40) });

    await noteService.purgeOldDeletedNotes();

    expect((await noteRepository.getPendingDeletions()).map(deletion => deletion.id)).toContain(id);
  });

  it('leaves one that has been there less time', async () => {
    const id = await inTheBin({ deletedAt: daysAgo(29), binnedAt: daysAgo(29) });

    expect(await noteService.purgeOldDeletedNotes()).toBe(0);

    expect(await noteRepository.getById(id)).toBeTruthy();
  });

  it('does not trust deletedAt, which a server can set, so nothing skips the bin', async () => {
    const id = await inTheBin({ deletedAt: daysAgo(90) });

    expect(await noteService.purgeOldDeletedNotes()).toBe(0);

    const note = await noteRepository.getById(id);
    expect(note).toBeTruthy();
    expect(Date.now() - Date.parse(note!.binnedAt as string)).toBeLessThan(60_000);
  });

  it('starts the clock again for a note restored and deleted later', async () => {
    const id = await inTheBin({ deletedAt: daysAgo(31), binnedAt: daysAgo(31) });

    await noteRepository.restore(id);

    expect((await noteRepository.getById(id))?.binnedAt).toBeUndefined();
  });
});

