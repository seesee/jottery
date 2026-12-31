/**
 * Imported files are untrusted: they can come from another app or another person,
 * and one bad value used to blank the whole note list on every load.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { importNotes } from './exportService';
import { noteService } from './noteService';
import { noteRepository } from './noteRepository';
import { searchService } from './searchService';
import { keyManager } from './keyManager';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { attachmentService } from './attachmentService';
import { getConflicts, resolveKeepMine, storeConflict } from './conflictService';
import { storageToSync } from './tagConversionService';
import { syncRepository } from './syncRepository';
import { isKeyedByNumber, versionRepository } from './versionRepository';
import { initTestDB, cleanupTestDB, createTestNote } from '../../test/db-utils';
import type { ExportData, Note, NoteVersion } from '../types';

const GOOD_ID = 'a0000000-0000-4000-8000-000000000030';
const HOSTILE = '"><img src=x onerror=alert(1)>';
const DATE = '2025-01-02T03:04:05.000Z';

function file(notes: unknown[]): ExportData {
  return { version: '1.0', exportDate: DATE, notes } as unknown as ExportData;
}

function exported(overrides: Record<string, unknown> = {}) {
  return { id: GOOD_ID, createdAt: DATE, modifiedAt: DATE, content: 'text', tags: ['ok'], attachments: [], pinned: false, ...overrides };
}

describe('importing notes', () => {
  beforeEach(async () => {
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
  });

  afterEach(async () => {
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  const imported = async () => (await noteRepository.getAll())[0];

  it('keeps a well-formed note as it is', async () => {
    const result = await importNotes(file([exported({ pinned: true, syntaxLanguage: 'python', color: 'red' })]), 'skip');

    expect(result.imported).toBe(1);
    expect(result.errors).toEqual([]);
    const note = await imported();
    expect(note.id).toBe(GOOD_ID);
    expect(note.createdAt).toBe(DATE);
    expect(note.modifiedAt).toBe(DATE);
    expect(note.pinned).toBe(true);
    expect(note.syntaxLanguage).toBe('python');
    expect(note.color).toBe('red');
  });

  describe('replacing a note that is already here', () => {
    it('keeps the old note when the new one cannot be written', async () => {
      await importNotes(file([exported({ content: 'the original' })]), 'skip');
      const original = await imported();
      // As when storage fills up, or the vault auto-locks part-way through a long import
      const put = vi.spyOn(IDBObjectStore.prototype, 'add').mockImplementationOnce(() => { throw new Error('storage is full'); });

      const result = await importNotes(file([exported({ content: 'the replacement' })]), 'replace');
      put.mockRestore();

      expect(result.imported).toBe(0);
      expect(result.errors).toHaveLength(1);
      expect(await noteRepository.getById(GOOD_ID)).toEqual(original);
    });

    it('leaves a locked note alone', async () => {
      await importNotes(file([exported({ content: 'the original', locked: true })]), 'skip');
      const original = await imported();

      const result = await importNotes(file([exported({ content: 'the replacement' })]), 'replace');

      expect(result.imported).toBe(0);
      expect(result.skipped).toBe(1);
      expect(await noteRepository.getById(GOOD_ID)).toEqual(original);
    });

    it('replaces an unlocked one', async () => {
      await importNotes(file([exported({ content: 'the original' })]), 'skip');

      const result = await importNotes(file([exported({ content: 'the replacement' })]), 'replace');

      expect(result.imported).toBe(1);
      expect((await noteService.getNote(GOOD_ID))?.content).toBe('the replacement');
      expect(await noteRepository.getAll()).toHaveLength(1);
    });

    describe.each([
      ['not joined', false],
      ['joined', true],
    ])('whose text can\'t be read, %s', (_name, isJoined) => {
      const OTHER_ID = 'a0000000-0000-4000-8000-000000000031';
      const FILE = { filename: 'a.txt', mimeType: 'text/plain', data: btoa('a') };

      async function damage(changes: Partial<Note> = {}) {
        await importNotes(file([exported({ content: 'the original' }), exported({ id: OTHER_ID, content: 'another' })]), 'skip');
        if (isJoined) await syncRepository.join(new Uint8Array(32).fill(3), 1, 'key-id');
        const other = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
        const content = JSON.stringify(await cryptoService.encryptText('lost?', other));
        await getDB().put(STORES.NOTES, { ...(await noteRepository.getById(GOOD_ID))!, content, ...changes });
        return noteRepository.getById(GOOD_ID);
      }
      const importBoth = () => importNotes(file([
        exported({ content: 'the replacement', attachments: [FILE] }), exported({ id: OTHER_ID, content: 'its replacement' }),
      ]), 'replace');

      it.each([
        ['under another key', {}],
        ['damaged', { content: 'damaged' }],
        ['in the bin', { deleted: true, deletedAt: DATE }],
      ])('leaves it as it is and says so, and replaces the others: %s', async (_what, changes) => {
        const damaged = await damage(changes);

        const result = await importBoth();

        expect(result).toMatchObject({ imported: 1, skipped: 0, attachments: 0 });
        expect(result.errors).toEqual([expect.stringMatching(/^Note 1 was not replaced.*can't be read/)]);
        expect(await noteRepository.getById(GOOD_ID)).toEqual(damaged);
        expect(await versionRepository.getVersionsForNote(GOOD_ID)).toEqual([]);
        expect((await noteService.getNote(OTHER_ID))?.content).toBe('its replacement');
        // Nor does the file that was for it stay behind
        expect(await getDB().getAllKeys(STORES.ATTACHMENTS)).toEqual([]);
      });

      it('doesn\'t take a locked vault for that', async () => {
        const damaged = await damage();
        const getVersions = versionRepository.getVersionsForNote.bind(versionRepository);
        const getById = noteRepository.getById.bind(noteRepository);
        let reads = 0;
        vi.spyOn(noteRepository, 'getById').mockImplementation(async id => {
          // The import has looked at it, and the replacement is about to
          if (id === GOOD_ID && ++reads === 2) keyManager.clearMasterKey();
          return getById(id);
        });
        const result = await importNotes(file([exported({ content: 'the replacement' })]), 'replace');
        expect(result.errors).toEqual([expect.stringMatching(/^Failed to import note 1: .*locked/i)]);
        expect(await getById(GOOD_ID)).toEqual(damaged);
        expect(await getVersions(GOOD_ID)).toEqual([]);
      });
    });

    describe('and its history', () => {
      const replaceWith = (overrides: Record<string, unknown> = {}) =>
        importNotes(file([exported({ content: 'the replacement', ...overrides })]), 'replace');
      const versions = () => versionRepository.getVersionsForNote(GOOD_ID);
      const plain = async ({ content }: Pick<NoteVersion, 'content'>) =>
        cryptoService.decryptText(JSON.parse(content), keyManager.getMasterKey()!.key);
      const texts = async () => (await Promise.all((await versions()).map(plain))).sort();
      const FILE_ID = 'b0000000-0000-4000-8000-000000000001';
      const withFile = (data: string, overrides: Record<string, unknown> = {}) => ({
        content: `see ![a](attachment:${FILE_ID})`,
        attachments: [{ id: FILE_ID, filename: 'a.txt', mimeType: 'text/plain', data: btoa(data) }],
        ...overrides,
      });

      beforeEach(async () => {
        await importNotes(file([exported({ content: 'the original' })]), 'skip');
      });

      it('has the text that was replaced, though it was never sent', async () => {
        await noteService.updateNote(GOOD_ID, { content: 'typed since', tags: ['mine'], color: 'red', syntaxLanguage: 'python' });
        const replaced = (await noteRepository.getById(GOOD_ID))!;
        const before = await versions();

        await replaceWith();

        const [brought, kept, ...others] = (await versions()).filter(version => !before.some(({ versionKey }) => versionKey === version.versionKey));
        expect(others).toEqual([]);
        expect([await plain(brought), await plain(kept)]).toEqual(['the replacement', 'typed since']);
        expect(kept).toMatchObject({
          tags: replaced.tags, color: 'red', syntaxLanguage: 'python', contentHash: replaced.contentHash, reason: 'manual-sync',
        });
        expect((await noteService.getNote(GOOD_ID))?.content).toBe('the replacement');
      });

      it('can give it back', async () => {
        await replaceWith();
        const [, kept] = await versions();
        await noteService.restoreNoteVersion(GOOD_ID, kept.versionKey);
        expect((await noteService.getNote(GOOD_ID))?.content).toBe('the original');
        expect(await texts()).toEqual(['the original', 'the replacement']);
      });

      it('has the new text as well, as what the note is now, also when that comes from another device\'s next edit', async () => {
        await replaceWith({ tags: ['new'], color: 'blue' });

        const [brought, kept, ...others] = await versions();
        expect(others).toEqual([]);
        const note = (await noteRepository.getById(GOOD_ID))!;
        for (const field of ['version', 'content', 'tags', 'color', 'contentHash', 'parentHash'] as const) expect(brought[field]).toEqual(note[field]);
        expect(brought.contentHash).toBeTruthy();
        expect(kept.version).toBeLessThan(brought.version);
        // It is sent, as a first edit would have had it sent. What it replaced isn't
        expect([brought, kept].map(isKeyedByNumber)).toEqual([true, false]);
      });

      it('leaves every number to the versions of other devices once the note was edited', async () => {
        await noteService.updateNote(GOOD_ID, { content: 'edited' });
        await replaceWith();

        const own = await versions();
        expect(await texts()).toEqual(['edited', 'the original', 'the replacement']);
        expect(own.map(isKeyedByNumber)).toEqual([false, false, true]);
        for (const version of [1, 2, 3]) {
          await versionRepository.storeRemoteVersion({ ...own[0], version, contentHash: `another ${version}` });
        }
        expect((await versions()).map(({ contentHash }) => contentHash).sort())
          .toEqual(['another 1', 'another 2', 'another 3', ...own.map(({ contentHash }) => contentHash)].sort());
      });

      it('has nothing of an import that adds a note, leaves one alone or makes another of it', async () => {
        await importNotes(file([exported({ id: 'a0000000-0000-4000-8000-000000000031' })]), 'replace');
        for (const strategy of ['skip', 'merge'] as const) await importNotes(file([exported({ content: strategy })]), strategy);
        expect(await versionRepository.getAll()).toEqual([]);
      });

      it('has the text of every file once, however often they are imported in turn', async () => {
        for (let i = 0; i < 3; i++) {
          await replaceWith(withFile('a'));
          await replaceWith(withFile('b'));
          await replaceWith(withFile('b'));
        }
        const files = await Promise.all((await versions()).flatMap(({ attachments }) => attachments).map(async each => (await attachmentService.getAttachmentData(each)).text()));
        expect(files.sort()).toEqual(['a', 'b']);
        expect(await versions()).toHaveLength(3);
      });

      it('has nothing twice when the same file is imported again', async () => {
        for (let i = 0; i < 3; i++) await replaceWith(withFile('a'));
        expect(await texts()).toEqual([expect.stringContaining('see ![a]'), 'the original']);
      });

      it('has nothing new when the file holds what the note does', async () => {
        await replaceWith({ content: 'the original', pinned: true });
        expect(await versions()).toEqual([]);
        expect(await noteRepository.getById(GOOD_ID)).toMatchObject({ pinned: true });
      });

      it('has nothing new of a note without a word wrap when the file says the default', async () => {
        const { wordWrap: _none, ...without } = (await noteRepository.getById(GOOD_ID))!;
        await getDB().put(STORES.NOTES, without as Note);
        await replaceWith({ content: 'the original' });
        expect(await versions()).toEqual([]);

        await getDB().put(STORES.NOTES, without as Note);
        await replaceWith({ content: 'the original', wordWrap: false });
        expect((await versions()).map(({ wordWrap }) => wordWrap)).toEqual([false, undefined]);
      });

      it('has nothing twice of a note that goes back and forth', async () => {
        for (let i = 0; i < 2; i++) {
          await replaceWith(withFile('a'));
          await replaceWith({ content: 'the original' });
        }
        expect(await texts()).toHaveLength(2);
      });

      it('has nothing twice of what closing the editor kept', async () => {
        await noteService.keepClosingVersion(GOOD_ID);
        const before = await versions();
        await replaceWith();
        const [brought, ...others] = await versions();
        expect(others).toEqual(before);
        // Which has the number that the note had, and isn't what the note is now
        expect((await noteRepository.getById(GOOD_ID))!.version).toBe(brought.version);
      });

      it.each([
        ['colour', { color: 'red' }],
        ['tags', { tags: ['other'] }],
        ['language', { syntaxLanguage: 'python' }],
        ['word wrap', { wordWrap: false }],
      ])('has it as well when only the %s is another than in a version', async (_what, updates) => {
        await noteService.keepClosingVersion(GOOD_ID);
        await noteService.updateNote(GOOD_ID, updates);
        await replaceWith();
        expect(await texts()).toEqual(['the original', 'the original', 'the replacement']);
      });

      it.each([
        ['bytes', withFile('b')],
        ['name', { ...withFile('a'), attachments: [{ ...withFile('a').attachments[0], filename: 'b.txt' }] }],
      ])('has it as well when only the %s of a file are others', async (_what, other) => {
        await replaceWith(withFile('a'));
        await replaceWith(other);
        expect(await versions()).toHaveLength(3);
      });

      describe.each([
        ['not joined', false],
        ['joined', true],
      ])('once the note is typed in, %s', (_name, isJoined) => {
        beforeEach(async () => {
          if (isJoined) await syncRepository.join(new Uint8Array(32).fill(3), 1, 'key-id');
        });

        /** As the editor does it: autosaves, then closing */
        async function typeAndClose() {
          for (const content of ['typing', 'typed']) await noteService.updateNote(GOOD_ID, { content });
          await noteService.keepClosingVersion(GOOD_ID);
        }
        const numbers = async () => (await versions()).map(({ version }) => version);

        it('has the old text, the imported and the typed one', async () => {
          await replaceWith();
          await typeAndClose();
          expect(await texts()).toEqual(['the original', 'the replacement', 'typed']);
          expect(new Set(await numbers()).size).toBe(3);
        });

        it('has them of a note that was edited before', async () => {
          await noteService.updateNote(GOOD_ID, { content: 'edited' });
          await noteService.keepClosingVersion(GOOD_ID);
          await replaceWith();
          await typeAndClose();
          expect(await texts()).toEqual(['edited', 'the original', 'the replacement', 'typed']);
          expect(new Set(await numbers()).size).toBe(4);
        });

        it.each([
          ['the note was closed as it was', () => noteService.keepClosingVersion(GOOD_ID)],
          ['the same file was imported again', () => replaceWith()],
        ])('has them once if %s', async (_what, meanwhile) => {
          await replaceWith();
          await meanwhile();
          await typeAndClose();
          expect(await texts()).toEqual(['the original', 'the replacement', 'typed']);
        });

        it('has nothing twice if it had what was imported last', async () => {
          await replaceWith();
          await replaceWith({ content: 'the original' });
          await typeAndClose();
          expect(await texts()).toEqual(['the original', 'the replacement', 'typed']);
        });

        it('has them after the note was pinned meanwhile', async () => {
          await replaceWith();
          await noteService.togglePin(GOOD_ID);
          await typeAndClose();
          expect(await texts()).toEqual(['the original', 'the replacement', 'typed']);
        });
      });

      it('loses no version to another device\'s of the same number, nor the other way round', async () => {
        await replaceWith();
        for (const content of ['typing', 'typed']) await noteService.updateNote(GOOD_ID, { content });
        await noteService.keepClosingVersion(GOOD_ID);
        const own = await versions();
        const numbered = own.filter(isKeyedByNumber);
        expect(await Promise.all(numbered.map(plain))).toEqual(['typed', 'the replacement']);

        // A server keeps the first version it gets under a key, and so does this device
        for (let version = 0; version < 6; version++) {
          await versionRepository.storeRemoteVersion({ ...own[0], version, contentHash: `another ${version}` });
        }
        const after = await versions();
        expect(own.every(version => after.some(held => JSON.stringify(held) === JSON.stringify(version)))).toBe(true);
        expect(after).toHaveLength(own.length + 6 - numbered.length);
      });

      it('has the files of what was replaced, which stay', async () => {
        await replaceWith(withFile('a'));
        const { attachments: [replaced] } = (await noteRepository.getById(GOOD_ID))!;

        await replaceWith();

        const kept = (await versions()).find(version => version.attachments.length > 0)!;
        expect(kept.attachments).toEqual([replaced]);
        expect(await (await attachmentService.getAttachmentData(replaced)).text()).toBe('a');
      });

      it('stays as it was when the new note cannot be written', async () => {
        const original = (await noteRepository.getById(GOOD_ID))!;
        const add = IDBObjectStore.prototype.add;
        const put = vi.spyOn(IDBObjectStore.prototype, 'add').mockImplementation(function (this: IDBObjectStore, ...args) {
          if (this.name === STORES.NOTES) throw new Error('storage is full');
          return add.apply(this, args);
        });

        const result = await replaceWith();
        put.mockRestore();

        expect(result.errors).toHaveLength(1);
        expect(await noteRepository.getById(GOOD_ID)).toEqual(original);
        expect(await versions()).toEqual([]);
      });

      it('has what was saved while the note was being replaced', async () => {
        const getVersions = versionRepository.getVersionsForNote.bind(versionRepository);
        vi.spyOn(versionRepository, 'getVersionsForNote').mockImplementationOnce(async id => {
          const found = await getVersions(id);
          await noteService.updateNote(GOOD_ID, { content: 'saved meanwhile' });
          return found;
        });
        await replaceWith();
        expect(await texts()).toContain('saved meanwhile');
        expect((await noteService.getNote(GOOD_ID))?.content).toBe('the replacement');
      });

      it('has nothing twice of what was kept while the note was being replaced', async () => {
        const getVersions = versionRepository.getVersionsForNote.bind(versionRepository);
        vi.spyOn(versionRepository, 'getVersionsForNote').mockImplementationOnce(async id => {
          const found = await getVersions(id);
          await versionRepository.createVersion((await noteRepository.getById(GOOD_ID))!, { syncedAt: DATE, reason: 'sync' });
          return found;
        });
        await replaceWith();
        expect(await texts()).toEqual(['the original', 'the replacement']);
      });

      it('loses nothing to a lock while the note is being replaced', async () => {
        const original = (await noteRepository.getById(GOOD_ID))!;
        const getVersions = versionRepository.getVersionsForNote.bind(versionRepository);
        vi.spyOn(versionRepository, 'getVersionsForNote').mockImplementationOnce(async id => {
          keyManager.clearMasterKey();
          return getVersions(id);
        });
        expect((await replaceWith()).errors).toHaveLength(1);
        expect(await noteRepository.getById(GOOD_ID)).toEqual(original);
      });

      it('gets the other side of a waiting conflict once that is settled', async () => {
        const key = keyManager.getMasterKey()!.key;
        const content = JSON.stringify(await cryptoService.encryptText('on the server', key));
        await storeConflict(GOOD_ID, {
          serverContent: content, serverTags: await storageToSync([JSON.stringify(await cryptoService.encryptText('["ok"]', key))], key),
          serverModifiedAt: DATE, serverVersion: 1, serverAttachments: [], serverPinned: false, serverContentHash: 'server', serverHashChain: ['server'],
        });

        await replaceWith();
        expect(await getConflicts()).toHaveLength(1);
        await resolveKeepMine(GOOD_ID);

        expect(await texts()).toEqual(['on the server', 'the original', 'the replacement']);
        expect((await noteService.getNote(GOOD_ID))?.content).toBe('the replacement');
      });
    });
  });

  describe('a note from the recycle bin', () => {
    // A TUI export holds binned notes, marked `deleted: true`. Every client skips them.
    const BINNED_ID = 'a0000000-0000-4000-8000-000000000031';

    it('is skipped, not brought back as a live note', async () => {
      const result = await importNotes(file([
        exported(),
        exported({ id: BINNED_ID, content: 'binned', deleted: true, deletedAt: DATE }),
      ]), 'skip');

      expect(result.imported).toBe(1);
      expect(result.skipped).toBe(1);
      expect(result.errors).toEqual([]);
      const notes = await noteRepository.getAll();
      expect(notes.map(note => note.id)).toEqual([GOOD_ID]);
      expect(await noteRepository.getById(BINNED_ID)).toBeFalsy();
    });

    it('is skipped whatever the strategy', async () => {
      for (const strategy of ['merge', 'replace', 'skip'] as const) {
        const result = await importNotes(file([exported({ id: BINNED_ID, deleted: true })]), strategy);
        expect(result.imported).toBe(0);
      }
      expect(await noteRepository.getAll()).toEqual([]);
    });

    it('is imported when deleted is false or not a boolean true', async () => {
      const result = await importNotes(file([
        exported({ deleted: false }),
        exported({ id: BINNED_ID, deleted: 'true' }),
      ]), 'skip');

      expect(result.imported).toBe(2);
    });
  });

  describe('dates', () => {
    it('stores an epoch timestamp as an ISO string', async () => {
      await importNotes(file([exported({ modifiedAt: 1735787045000, createdAt: 1735787045000 })]), 'skip');
      const note = await imported();
      expect(note.modifiedAt).toBe('2025-01-02T03:04:05.000Z');
      expect(note.createdAt).toBe('2025-01-02T03:04:05.000Z');
    });

    it('reads another valid date format', async () => {
      await importNotes(file([exported({ modifiedAt: '2025-01-02T03:04:05+00:00' })]), 'skip');
      expect((await imported()).modifiedAt).toBe(DATE);
    });

    it.each([['text', 'yesterday'], ['an object', {}], ['null', null], ['a huge number', 1e20], ['NaN', NaN]])(
      'falls back to now for %s',
      async (_name, value) => {
        const before = Date.now();
        await importNotes(file([exported({ modifiedAt: value })]), 'skip');
        const stored = Date.parse((await imported()).modifiedAt);
        expect(stored).toBeGreaterThanOrEqual(before);
      }
    );

    it('still lists every note, which one numeric date used to stop', async () => {
      const notes = Array.from({ length: 8 }, (_, i) => exported({ id: `a0000000-0000-4000-8000-00000000004${i}` }));
      await importNotes(file([...notes, exported({ modifiedAt: 1 })]), 'skip');
      expect(await noteService.getNotesForList('recent')).toHaveLength(9);
    });
  });

  describe('tags', () => {
    it('keeps only non-empty strings', async () => {
      await importNotes(file([exported({ tags: [1, '', '  ', null, {}, 'kept'] })]), 'skip');
      const [note] = await noteService.getAllNotes();
      expect(note.tags).toEqual(['kept']);
    });

    it('accepts a single string', async () => {
      await importNotes(file([exported({ tags: 'solo' })]), 'skip');
      const [note] = await noteService.getAllNotes();
      expect(note.tags).toEqual(['solo']);
    });
  });

  describe('fields an imported file does not get to decide', () => {
    it('never opens a note straight into a preview', async () => {
      await importNotes(file([exported({ showPreview: true, syntaxLanguage: 'html' })]), 'skip');
      expect((await imported()).showPreview).toBe(false);
    });

    it('drops a hostile language and colour', async () => {
      await importNotes(file([exported({ syntaxLanguage: HOSTILE, color: HOSTILE })]), 'skip');
      const note = await imported();
      expect(note.syntaxLanguage).not.toBe(HOSTILE);
      expect(note.color).toBeUndefined();
    });

    it('gives a bad id a new one', async () => {
      await importNotes(file([exported({ id: HOSTILE })]), 'skip');
      expect((await imported()).id).toMatch(/^[0-9a-f-]{36}$/);
    });

    it('gives a missing id a new one', async () => {
      await importNotes(file([exported({ id: undefined })]), 'skip');
      expect((await imported()).id).toMatch(/^[0-9a-f-]{36}$/);
    });

    it('reads flags strictly', async () => {
      await importNotes(file([exported({ pinned: 'yes', locked: 1 })]), 'skip');
      const note = await imported();
      expect(note.pinned).toBe(false);
      expect(note.locked).toBe(false);
    });
  });

  describe('attachments', () => {
    const attachment = (overrides = {}) => ({ filename: 'a.png', mimeType: 'image/png', data: 'AAAA', ...overrides });

    it('imports a good attachment', async () => {
      const result = await importNotes(file([exported({ attachments: [attachment()] })]), 'skip');
      expect(result.attachments).toBe(1);
      expect((await imported()).attachments[0].mimeType).toBe('image/png');
    });

    it('neutralises a hostile mime type', async () => {
      await importNotes(file([exported({ attachments: [attachment({ mimeType: HOSTILE })] })]), 'skip');
      expect((await imported()).attachments[0].mimeType).toBe('application/octet-stream');
    });

    it('reports data that is not base64, rather than dropping it silently', async () => {
      const result = await importNotes(file([exported({ attachments: [attachment({ data: '%%%' })] })]), 'skip');
      expect(result.imported).toBe(1);
      expect(result.errors).toHaveLength(1);
      expect((await imported()).attachments).toEqual([]);
    });

    it('reports a filename that is not a string', async () => {
      const result = await importNotes(file([exported({ attachments: [attachment({ filename: 1 })] })]), 'skip');
      expect(result.errors).toHaveLength(1);
    });

    it('copes with attachments that are not a list', async () => {
      const result = await importNotes(file([exported({ attachments: 'x' })]), 'skip');
      expect(result.imported).toBe(1);
    });

    it.each([undefined, 42, 'not-a-uuid'])('leaves the text alone when the attachment id is %s', async (id) => {
      const content = '![a](attachment:not-a-uuid) ![b](attachment:42)';
      const result = await importNotes(file([exported({ content, attachments: [attachment({ id })] })]), 'skip');
      expect(result.errors).toEqual([]);
      expect(result.attachments).toBe(1);
      expect((await noteService.getNote(GOOD_ID))?.content).toBe(content);
    });

    it('maps a repeated attachment id to the first one stored', async () => {
      const id = 'a0000000-0000-4000-8000-000000000060';
      const attachments = [attachment({ id }), attachment({ id, data: 'BBBB' })];

      await importNotes(file([exported({ content: `![a](attachment:${id})`, attachments })]), 'skip');

      const note = await noteService.getNote(GOOD_ID);
      expect(note?.attachments).toHaveLength(2);
      expect(note?.content).toBe(`![a](attachment:${note?.attachments[0].id})`);
    });

    it("leaves a reference to another note's attachment as written", async () => {
      const id = 'a0000000-0000-4000-8000-000000000060';
      const otherNoteId = 'a0000000-0000-4000-8000-000000000031';
      const content = `![a](attachment:${id})`;

      const result = await importNotes(file([
        exported({ content, attachments: [attachment({ id })] }),
        exported({ id: otherNoteId, content }),
      ]), 'skip');

      expect(result.errors).toEqual([]);
      const owner = await noteService.getNote(GOOD_ID);
      expect(owner?.content).toBe(`![a](attachment:${owner?.attachments[0].id})`);
      expect((await noteService.getNote(otherNoteId))?.content).toBe(content);
    });
  });

  describe('notes that cannot be imported', () => {
    it.each([['null', null], ['a number', 1], ['text', 'x'], ['a list', []]])('reports %s and carries on', async (_name, value) => {
      const result = await importNotes(file([value, exported()]), 'skip');
      expect(result.imported).toBe(1);
      expect(result.errors).toHaveLength(1);
    });

    it('reports content that is not text', async () => {
      const result = await importNotes(file([exported({ content: 123 })]), 'skip');
      expect(result.imported).toBe(0);
      expect(result.errors).toHaveLength(1);
      expect(await noteRepository.getAll()).toEqual([]);
    });

    it('does not repeat hostile values in its report', async () => {
      const result = await importNotes(file([exported({ id: HOSTILE, content: 1 })]), 'skip');
      expect(result.errors.join(' ')).not.toContain('<img');
    });
  });
});

describe('notes already in a vault with bad values', () => {
  let key: CryptoKey;

  beforeEach(async () => {
    key = (await initTestDB()).masterKey;
    keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
  });

  afterEach(async () => {
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  async function store(overrides: Record<string, unknown>) {
    const note = createTestNote({
      content: JSON.stringify(await cryptoService.encryptText('text', key)),
      tags: [],
      ...overrides,
    });
    await getDB().put(STORES.NOTES, note);
    return note;
  }

  async function storeWithTags(tags: unknown[]) {
    const encrypted = await cryptoService.encryptText(JSON.stringify(tags), key);
    return store({ tags: [JSON.stringify(encrypted)] });
  }

  for (const order of ['recent', 'oldest', 'created', 'alpha'] as const) {
    it(`lists them sorted by ${order}`, async () => {
      await store({ modifiedAt: 1, createdAt: 1 });
      await store({ modifiedAt: undefined, createdAt: null });
      await store({});

      expect(await noteService.getNotesForList(order)).toHaveLength(3);
      expect(await noteService.getAllNotes(order)).toHaveLength(3);
      const batched = await noteService.getAllNotesBatched(order, 50);
      expect(batched).toHaveLength(3);
    });

    it(`survives a search sorted by ${order}`, async () => {
      await store({ modifiedAt: 1, createdAt: 1 });
      await store({});
      const notes = await noteService.getAllNotes(order);
      expect(await searchService.searchNotes('', notes, order)).toHaveLength(2);
    });
  }

  it('gives every note a string date, so the UI can use it', async () => {
    await store({ modifiedAt: 1, createdAt: null });
    const [note] = await noteService.getAllNotes();
    expect(typeof note.modifiedAt).toBe('string');
    expect(typeof note.createdAt).toBe('string');
  });

  it('leaves a valid date exactly as stored', async () => {
    await store({ modifiedAt: '2026-11-05T01:02:03.123456+00:00' });
    const [note] = await noteService.getAllNotes();
    expect(note.modifiedAt).toBe('2026-11-05T01:02:03.123456+00:00');
  });

  it('strips tags that are not strings', async () => {
    await storeWithTags([1, null, 'kept', '']);
    const [note] = await noteService.getAllNotes();
    expect(note.tags).toEqual(['kept']);
  });
});
