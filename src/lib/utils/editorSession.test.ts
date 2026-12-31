/**
 * What the editor saves, and what it does when the stored note is no longer the one it
 * was loaded from. The notes, history and encryption are real.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { conflictService } from '../services/conflictService';
import { keyManager } from '../services/keyManager';
import { noteRepository } from '../services/noteRepository';
import { noteService } from '../services/noteService';
import { syncRepository } from '../services/syncRepository';
import { versionRepository } from '../services/versionRepository';
import { isLocked, settings } from '../stores/appStore';
import { cryptoService } from '../services/crypto';
import { getDB, STORES } from '../services/db';
import { ApplicationLockedError } from '../errors';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import type { DecryptedNote } from '../types';
import { createSaveQueue, EditorSession } from './editorSession';
import type { EditorState } from './editorSession';
import { toast } from './toast.svelte';

const file = (text: string) => new File([text], `${text}.bin`, { type: 'application/octet-stream' });

describe('EditorSession', () => {
  let key: CryptoKey;
  /** What the editor component would hold */
  let editor: EditorState;
  let noteId: string;
  let session: EditorSession;

  const view = {
    read: () => ({ ...editor }),
    write: (state: EditorState) => { editor = { ...state }; },
  };
  const stored = async () => await noteService.getNote(noteId) as DecryptedNote;
  const ids = (holder: { attachments: { id: string }[] }) => holder.attachments.map(a => a.id);

  async function open(content = 'text', tags: string[] = ['tag'], attachments = [] as DecryptedNote['attachments']) {
    noteId = (await noteService.createNote(content, tags, { attachments })).id;
    const note = await stored();
    editor = {
      content, tags, attachments,
      syntaxLanguage: 'markdown', wordWrap: true, showPreview: false,
    };
    session = new EditorSession(note, view);
  }

  beforeEach(async () => {
    key = (await initTestDB()).masterKey;
    keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    settings.update(s => ({ ...s, syncEnabled: true }));
    await open();
  });

  afterEach(async () => {
    vi.restoreAllMocks();
    settings.update(s => ({ ...s, syncEnabled: false }));
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  it('writes nothing when nothing was changed', async () => {
    const updateNote = vi.spyOn(noteService, 'updateNote');
    expect(session.hasUnsaved).toBe(false);
    expect(await session.save()).toBeNull();
    expect(updateNote).not.toHaveBeenCalled();
  });

  it('saves again and again from what it saved last', async () => {
    editor.content = 'one';
    expect((await session.save())?.note).toMatchObject({ id: noteId, content: 'one', tags: ['tag'] });
    editor.content = 'two';
    expect(await session.save()).toMatchObject({ conflict: false });

    expect((await stored()).content).toBe('two');
    expect(session.hasUnsaved).toBe(false);
  });

  it('text typed while a save is under way is still unsaved after it', async () => {
    editor.content = 'one';
    const saving = session.save();
    editor.content = 'one two';
    await saving;
    expect(session.hasUnsaved).toBe(true);
    await session.save();
    expect((await stored()).content).toBe('one two');
  });

  it.each([
    ['pinned', () => noteService.togglePin(noteId)],
    ['coloured', () => noteService.updateNote(noteId, { color: 'red' })],
    ['locked and unlocked', async () => { await noteService.lockNote(noteId); await noteService.unlockNote(noteId); }],
    ['kept in history', () => noteService.keepClosingVersion(noteId)],
  ])('a note %s meanwhile is no conflict', async (_name, change) => {
    await change();
    editor.content = 'typed';
    expect(await session.save()).toMatchObject({ conflict: false });
    expect((await stored()).content).toBe('typed');
    expect(await syncRepository.getConflictCount()).toBe(0);
  });

  it('tags changed from the note list come into the editor instead of being undone', async () => {
    await noteService.updateNote(noteId, { tags: ['tag', 'bulk'] });
    editor.content = 'typed';
    await session.save();
    expect(editor.tags).toEqual(['tag', 'bulk']);
    expect(await stored()).toMatchObject({ content: 'typed', tags: ['tag', 'bulk'] });
  });

  describe('text changed elsewhere', () => {
    beforeEach(() => noteService.updateNote(noteId, { content: 'theirs' }));

    it('is taken if no text was typed here', async () => {
      editor.tags = ['tag', 'mine'];
      expect(await session.save()).toMatchObject({ conflict: false });
      expect(editor.content).toBe('theirs');
      expect(await stored()).toMatchObject({ content: 'theirs', tags: ['tag', 'mine'] });
    });

    it('never replaces what was typed, and is offered as a conflict and kept in history', async () => {
      editor.content = 'mine';
      expect(await session.save()).toMatchObject({ conflict: true });

      expect(editor.content).toBe('mine');
      expect((await stored()).content).toBe('mine');
      expect((await conflictService.getConflictInfo(noteId))?.serverContent).toBe('theirs');
      const versions = await versionRepository.getVersionsForNote(noteId);
      const texts = await Promise.all(versions.map(v => cryptoService.decryptText(JSON.parse(v.content), key)));
      expect(texts).toContain('theirs');

      // And from then on it saves as usual
      editor.content = 'mine too';
      expect(await session.save()).toMatchObject({ conflict: false });
    });

    it('raises no conflict where there is no sync to resolve it, but keeps history', async () => {
      settings.update(s => ({ ...s, syncEnabled: false }));
      editor.content = 'mine';
      await session.save();
      expect(await syncRepository.getConflictCount()).toBe(0);
      expect((await versionRepository.getVersionsForNote(noteId)).length).toBeGreaterThan(1);
    });
  });

  describe('an attachment swapped elsewhere', () => {
    it('is not undone by a save from before it', async () => {
      const old = await attachmentService.addAttachment(file('old'));
      await open(`![d](attachment:${old.id})`, [], [old]);
      const { attachment } = await noteService.replaceAttachment(noteId, old.id, file('new'));

      editor.wordWrap = false;
      await session.save();

      expect(ids(await stored())).toEqual([attachment.id]);
      expect(editor.content).toBe(`![d](attachment:${attachment.id})`);
      expect(ids(editor)).toEqual([attachment.id]);
      expect(await attachmentRepository.getBlob(attachment.data)).toBeTruthy();
    });

    it('keeps a file that was removed there while text was typed about it', async () => {
      const old = await attachmentService.addAttachment(file('old'));
      await open(`![d](attachment:${old.id})`, [], [old]);
      await noteService.updateNote(noteId, { content: 'theirs', attachments: [] });

      editor.content += ' typed';
      expect(await session.save()).toMatchObject({ conflict: true });

      expect((await stored()).content).toBe(`![d](attachment:${old.id}) typed`);
      expect(ids(await stored())).toEqual([old.id]);
    });
  });

  describe('a drawing swapped elsewhere while text was typed here', () => {
    async function openWithDrawing() {
      const old = await attachmentService.addAttachment(file('drawing'));
      await open(`a ![d](attachment:${old.id}) b`, ['tag'], [old]);
      return old;
    }

    it('is no clash: the reference in the kept text follows it', async () => {
      const old = await openWithDrawing();
      const { attachment } = await noteService.replaceAttachment(noteId, old.id, file('edited'));
      editor.content += ' typed';

      expect(await session.save()).toMatchObject({ conflict: false });

      expect(editor.content).toBe(`a ![d](attachment:${attachment.id}) b typed`);
      expect(ids(editor)).toEqual([attachment.id]);
      expect(await stored()).toMatchObject({ content: editor.content, attachments: [{ id: attachment.id }] });
    });

    it('follows it also where the text clashes as well', async () => {
      const old = await openWithDrawing();
      const { attachment } = await noteService.replaceAttachment(noteId, old.id, file('edited'));
      await noteService.updateNote(noteId, { content: `theirs ![d](attachment:${attachment.id})` });
      editor.content += ' typed';

      expect(await session.save()).toMatchObject({ conflict: true });

      expect(editor.content).toBe(`a ![d](attachment:${attachment.id}) b typed`);
      expect(ids(editor)).toEqual([attachment.id]);
    });

    it('a file removed there while another was added is not taken for a swap', async () => {
      const old = await openWithDrawing();
      const other = await attachmentService.addAttachment(file('other'));
      await noteService.updateNote(noteId, { content: 'a b', attachments: [other] });
      editor.content += ' typed';
      await session.save();
      expect(editor.content).toContain(`attachment:${old.id}`);
      expect(editor.content).not.toContain(other.id);
    });
  });

  describe('a clash', () => {
    beforeEach(() => {
      vi.spyOn(toast, 'info').mockImplementation(() => {});
      // Shows what the tests before this one left to be told
      isLocked.set(false);
      vi.mocked(toast.info).mockClear();
    });

    it('is told when there is no sync to show it as a conflict', async () => {
      settings.update(s => ({ ...s, syncEnabled: false }));
      await noteService.updateNote(noteId, { content: 'theirs' });
      editor.content = 'mine';
      await session.save();
      expect(toast.info).toHaveBeenCalledExactlyOnceWith(expect.stringMatching(/version history/));
    });

    it('is left to the conflict where there is', async () => {
      await noteService.updateNote(noteId, { content: 'theirs' });
      editor.content = 'mine';
      await session.save();
      expect(toast.info).not.toHaveBeenCalled();
    });
  });

  describe('a note deleted for good meanwhile', () => {
    beforeEach(() => {
      vi.spyOn(toast, 'info').mockImplementation(() => {});
      isLocked.set(false);
      vi.mocked(toast.info).mockClear();
    });

    const all = () => noteService.getNotesForList('recent');

    it('is made again from what was typed, with its tags, and that is told', async () => {
      await noteRepository.permanentDelete(noteId);
      editor.content = 'typed';

      const saved = await session.save();

      expect(saved).toMatchObject({ isNew: true, note: { content: 'typed', tags: ['tag'] } });
      expect(saved?.note.id).not.toBe(noteId);
      expect(await all()).toMatchObject([{ id: saved?.note.id, content: 'typed', tags: ['tag'], syntaxLanguage: 'markdown' }]);
      expect(toast.info).toHaveBeenCalledExactlyOnceWith(expect.stringMatching(/deleted on another device/));
    });

    it('is made again once, and typing goes on in the new one', async () => {
      await noteRepository.permanentDelete(noteId);
      editor.content = 'typed';
      const first = await session.save();
      expect(session.noteId).toBe(first?.note.id);
      expect(session.hasUnsaved).toBe(false);

      editor.content = 'typed more';
      expect(await session.save()).toMatchObject({ isNew: false, note: { id: session.noteId } });

      expect((await all()).map(note => note.content)).toEqual(['typed more']);
      expect(toast.info).toHaveBeenCalledTimes(1);
    });

    it('is made again if it goes while the save looks at what changed there', async () => {
      await noteService.updateNote(noteId, { content: 'theirs' });
      vi.spyOn(conflictService, 'raiseConflictWithStoredNote').mockImplementationOnce(async id => {
        await noteRepository.permanentDelete(id);
      });
      editor.content = 'typed';

      expect(await session.save()).toMatchObject({ isNew: true, note: { content: 'typed' } });
    });

    it('keeps the files that are still here, and not those deleted with it', async () => {
      const [gone, added] = [await attachmentService.addAttachment(file('gone')), await attachmentService.addAttachment(file('added'))];
      await open('text', [], [gone]);
      await noteRepository.permanentDelete(noteId);
      await attachmentRepository.deleteAll(gone.id);
      editor.attachments = [gone, added];

      const saved = await session.save();

      expect(ids(saved!.note)).toEqual([added.id]);
      expect(ids(editor)).toEqual([added.id]);
      expect(session.hasUnsaved).toBe(false);
    });

    it.each([
      ['nothing but how it is shown was changed', () => { editor.wordWrap = false; }],
      ['nothing is left of its text', () => { editor.content = ' '; }],
    ])('stays deleted if %s', async (_name, change) => {
      await noteRepository.permanentDelete(noteId);
      change();

      await expect(session.save()).rejects.toThrow('not found');

      expect((await all()).map(note => note.id)).not.toContain(noteId);
      expect(toast.info).not.toHaveBeenCalled();
    });

    it('leaves the text unsaved if no new note can be made', async () => {
      await noteRepository.permanentDelete(noteId);
      vi.spyOn(noteService, 'createNote').mockRejectedValueOnce(new Error('full'));
      editor.content = 'typed';

      await expect(session.save()).rejects.toThrow('full');

      expect(editor.content).toBe('typed');
      expect(session.hasUnsaved).toBe(true);
      expect(toast.info).not.toHaveBeenCalled();
    });
  });

  it('a file removed here stays removed when the note changed elsewhere', async () => {
    const [a, b] = [await attachmentService.addAttachment(file('a')), await attachmentService.addAttachment(file('b'))];
    await open('x', [], [a, b]);
    await noteService.updateNote(noteId, { tags: ['new'] });
    editor.attachments = [b];
    await session.save();
    expect(ids(await stored())).toEqual([b.id]);
  });

  describe.each([
    ['locked', (id: string) => noteService.lockNote(id)],
    ['archived', (id: string) => noteService.archiveNote(id)],
  ])('a note %s meanwhile', (_state, close) => {
    beforeEach(() => {
      vi.spyOn(toast, 'info').mockImplementation(() => {});
      isLocked.set(false);
      vi.mocked(toast.info).mockClear();
    });

    const all = () => noteService.getNotesForList('recent');
    const others = async () => (await all()).filter(({ id }) => id !== noteId);

    it('stays as it is, and what was typed goes into a new one, with its tags, and that is told', async () => {
      await noteService.togglePin(noteId);
      await close(noteId);
      const before = await noteRepository.getById(noteId);
      editor.content = 'typed';

      const saved = await session.save();

      expect(saved).toMatchObject({ isNew: true, conflict: false, note: { content: 'typed', tags: ['tag'] } });
      expect(await others()).toMatchObject([
        { id: saved!.note.id, content: 'typed', tags: ['tag'], syntaxLanguage: 'markdown', locked: false, archived: false, pinned: false },
      ]);
      expect(await noteRepository.getById(noteId)).toEqual(before);
      expect(toast.info).toHaveBeenCalledExactlyOnceWith(expect.stringMatching(/locked or archived elsewhere/));
    });

    it('is left once, and typing goes on in the new one', async () => {
      await close(noteId);
      editor.content = 'typed';
      const first = await session.save();
      expect(session.noteId).toBe(first?.note.id);
      expect(session.hasUnsaved).toBe(false);

      editor.content = 'typed more';
      expect(await session.save()).toMatchObject({ isNew: false, note: { id: session.noteId } });

      expect((await others()).map(note => note.content)).toEqual(['typed more']);
      expect(toast.info).toHaveBeenCalledTimes(1);
    });

    it('is in no conflict, and gets no version, if its text was changed there too', async () => {
      await noteService.updateNote(noteId, { content: 'theirs', tags: ['tag', 'theirs'] });
      await close(noteId);
      const before = [await noteRepository.getById(noteId), await versionRepository.getVersionsForNote(noteId)];
      const raise = vi.spyOn(conflictService, 'raiseConflictWithStoredNote');
      editor.content = 'typed';

      expect(await session.save()).toMatchObject({ isNew: true, conflict: false, note: { content: 'typed' } });

      expect(raise).not.toHaveBeenCalled();
      expect([await noteRepository.getById(noteId), await versionRepository.getVersionsForNote(noteId)]).toEqual(before);
    });

    it('is left for a new one also if only a tag was changed, even with no text', async () => {
      await open('', []);
      await close(noteId);
      editor.tags = ['t:A title'];
      expect(await session.save()).toMatchObject({ isNew: true, note: { content: '', tags: ['t:A title'] } });
    });

    it('takes a change to how it is shown itself, and nothing is told', async () => {
      await close(noteId);
      editor.wordWrap = false;
      expect(await session.save()).toMatchObject({ isNew: false });
      expect((await stored()).wordWrap).toBe(false);
      expect(await others()).toEqual([]);
      expect(toast.info).not.toHaveBeenCalled();
    });

    it('needs no new one if the same was typed there', async () => {
      await noteService.updateNote(noteId, { content: 'typed' });
      await close(noteId);
      editor.content = 'typed';
      expect((await session.save())?.isNew ?? false).toBe(false);
      expect(session.hasUnsaved).toBe(false);
      expect(await others()).toEqual([]);
    });

    it('is shown as it is stored if all of its text was cleared here, and nothing is told', async () => {
      await close(noteId);
      editor.content = '';
      expect(await session.save()).toBeNull();
      expect(editor.content).toBe('text');
      expect(session.hasUnsaved).toBe(false);
      expect(await others()).toEqual([]);
      expect(toast.info).not.toHaveBeenCalled();
    });

    it('keeps what is typed while it is read again after its text was cleared', async () => {
      await close(noteId);
      editor.content = '';
      const { getNote } = noteService;
      vi.spyOn(noteService, 'getNote').mockImplementationOnce(getNote.bind(noteService)).mockImplementationOnce(async id => {
        const note = await getNote.call(noteService, id);
        editor.content = 'typed meanwhile';
        return note;
      });
      expect(await session.save()).toMatchObject({ isNew: true, note: { content: 'typed meanwhile' } });
      expect((await others()).map(note => note.content)).toEqual(['typed meanwhile']);
    });

    it('shares its files with the new one, also one that is still to come, and either may go', async () => {
      const [here, toCome, added] = await Promise.all(['here', 'to come', 'added'].map(name => attachmentService.addAttachment(file(name))));
      await open('text', [], [here, toCome]);
      await close(noteId);
      await attachmentRepository.deleteAll(toCome.id);
      editor.content = 'typed';
      editor.attachments = [here, toCome, added];

      const saved = await session.save();

      expect(ids(saved!.note)).toEqual([here.id, toCome.id, added.id]);
      expect(ids(await stored())).toEqual([here.id, toCome.id]);
      await noteService.permanentlyDeleteNote(noteId);
      expect(await attachmentRepository.getBlob(here.id)).toBeTruthy();
    });

    it('leaves the text unsaved if no new note can be made', async () => {
      await close(noteId);
      vi.spyOn(noteService, 'createNote').mockRejectedValueOnce(new Error('full'));
      editor.content = 'typed';

      await expect(session.save()).rejects.toThrow('full');

      expect(editor.content).toBe('typed');
      expect(session.hasUnsaved).toBe(true);
      expect(toast.info).not.toHaveBeenCalled();
    });
  });

  describe.each([
    ['under another hash', 'another'],
    ['under the hash it had', undefined],
  ])('a note replaced meanwhile by a copy that this vault can\'t read, %s', (_name, otherHash) => {
    beforeEach(() => {
      vi.spyOn(toast, 'info').mockImplementation(() => {});
      isLocked.set(false);
      vi.mocked(toast.info).mockClear();
    });

    const row = () => noteRepository.getById(noteId);
    const readable = () => noteService.getNotesForList('recent');

    /** As a sync stores what a device with another master key had sent */
    async function spoil(attachments = editor.attachments) {
      const otherKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
      const note = (await row())!;
      await getDB().put(STORES.NOTES, {
        ...note,
        attachments,
        content: JSON.stringify(await cryptoService.encryptText('theirs', otherKey)),
        contentHash: otherHash ?? note.contentHash,
      });
      return row();
    }

    it('stays as it is, and what was typed goes into a new one, with its tags, and that is told', async () => {
      const spoilt = await spoil();
      editor.content = 'typed';

      const saved = await session.save();

      expect(saved).toMatchObject({ isNew: true, conflict: false, note: { content: 'typed', tags: ['tag'] } });
      expect(await readable()).toMatchObject([{ id: saved!.note.id, content: 'typed', tags: ['tag'], syntaxLanguage: 'markdown' }]);
      expect(await row()).toEqual(spoilt);
      expect(await versionRepository.getVersionsForNote(noteId)).toEqual([]);
      expect(await syncRepository.getConflictCount()).toBe(0);
      expect(toast.info).toHaveBeenCalledExactlyOnceWith(expect.stringMatching(/can't be read/));
    });

    it('is left once, and typing goes on in the new one', async () => {
      await spoil();
      editor.content = 'typed';
      const first = await session.save();
      expect(session.noteId).toBe(first?.note.id);
      expect(session.hasUnsaved).toBe(false);

      editor.content = 'typed more';
      expect(await session.save()).toMatchObject({ isNew: false, note: { id: session.noteId } });

      expect((await readable()).map(note => note.content)).toEqual(['typed more']);
      expect(toast.info).toHaveBeenCalledTimes(1);
    });

    it('is left for a new one also by the save of an editor that was closed', async () => {
      editor.content = 'typed';
      session.detach();
      editor = { ...editor, content: 'another note' };
      await spoil();
      expect(await session.save()).toMatchObject({ isNew: true, note: { content: 'typed' } });
      expect(editor.content).toBe('another note');
    });

    it('is left for a new one also by a refresh, which then shows that', async () => {
      await spoil();
      editor.content = 'typed';
      expect(await session.refresh()).toMatchObject({ isNew: true, note: { content: 'typed' } });
      expect(editor.content).toBe('typed');
    });

    it('leaves the editor alone if nothing was typed', async () => {
      await spoil();
      expect(await session.refresh()).toBeNull();
      expect(editor.content).toBe('text');
      expect(toast.info).not.toHaveBeenCalled();
    });

    it('keeps the text in the editor while the app is locked, for a save after that', async () => {
      const spoilt = await spoil();
      const masterKey = keyManager.getMasterKey()!;
      editor.content = 'typed';
      keyManager.clearMasterKey();

      await expect(session.save()).rejects.toBeInstanceOf(ApplicationLockedError);

      expect(editor.content).toBe('typed');
      expect(session.hasUnsaved).toBe(true);
      expect(await noteRepository.getAll()).toEqual([spoilt]);
      expect(toast.info).not.toHaveBeenCalled();
      keyManager.setMasterKey(masterKey);
      expect(await session.save()).toMatchObject({ isNew: true, note: { content: 'typed' } });
    });

    it('shares its files with the new one, also one that is still to come, but not those gone from both', async () => {
      const [here, toCome, gone, added] = await Promise.all(['here', 'to come', 'gone', 'added'].map(name => attachmentService.addAttachment(file(name))));
      await open('text', [], [here, toCome, gone]);
      await spoil([here, toCome]);
      await attachmentRepository.deleteAll(toCome.id);
      await attachmentRepository.deleteAll(gone.id);
      editor.content = 'typed';
      editor.attachments = [here, toCome, gone, added];

      const saved = await session.save();

      expect(ids(saved!.note)).toEqual([here.id, toCome.id, added.id]);
      expect(ids(editor)).toEqual([here.id, toCome.id, added.id]);
      expect(ids((await row())!)).toEqual([here.id, toCome.id]);
    });

    it.each([
      ['word wrap', () => { editor.wordWrap = false; }],
      ['type', () => { editor.syntaxLanguage = 'python'; }],
      ['preview', () => { editor.showPreview = true; }],
    ])('has nothing to save if only its %s was changed, and that goes into the new one', async (_what, change) => {
      const spoilt = await spoil();
      change();
      expect(await session.save()).toBeNull();
      expect(session.hasUnsaved).toBe(false);
      expect(await session.refresh()).toBeNull();
      expect(await noteRepository.getAll()).toEqual([spoilt]);
      expect(toast.info).not.toHaveBeenCalled();

      const { wordWrap, syntaxLanguage, showPreview } = editor;
      editor.content = 'typed';
      expect(await session.save()).toMatchObject({ isNew: true, note: { content: 'typed', wordWrap, syntaxLanguage, showPreview } });
    });

    it('gets no new one if nothing is left of its text', async () => {
      const spoilt = await spoil();
      editor.content = ' ';
      await expect(session.save()).rejects.toThrow('decrypt failed');
      expect(await noteRepository.getAll()).toEqual([spoilt]);
      expect(toast.info).not.toHaveBeenCalled();
    });

    it('leaves the text unsaved if no new note can be made', async () => {
      const spoilt = await spoil();
      vi.spyOn(noteService, 'createNote').mockRejectedValueOnce(new Error('full'));
      editor.content = 'typed';

      await expect(session.save()).rejects.toThrow('full');

      expect(session.hasUnsaved).toBe(true);
      expect(await row()).toEqual(spoilt);
      expect(toast.info).not.toHaveBeenCalled();
    });
  });

  it('once detached it holds what the editor held, whatever the editor shows next', async () => {
    editor.content = 'typed';
    session.detach();
    editor = { ...editor, content: 'another note' };
    await session.save();
    expect((await stored()).content).toBe('typed');
    expect(editor.content).toBe('another note');
  });

  it('follow brings in a stored note, keeping what was typed', async () => {
    editor.tags = ['typed'];
    await noteService.updateNote(noteId, { content: 'theirs' });
    session.follow(await stored());
    expect(editor).toMatchObject({ content: 'theirs', tags: ['typed'] });
  });

  it('replaceWith drops what was typed, for a version the user chose', async () => {
    editor.content = 'typed';
    await noteService.updateNote(noteId, { content: 'chosen' });
    session.replaceWith(await stored());
    expect(editor.content).toBe('chosen');
    expect(session.hasUnsaved).toBe(false);
  });

  describe('refresh', () => {
    it('brings in a note stored while a save was ending', async () => {
      editor.content = 'mine';
      const saving = session.save();
      // The save has been written, but the session has yet to hear of it
      const refreshing = saving.then(async () => {
        await noteService.updateNote(noteId, { content: 'pulled' });
        return session.refresh();
      });
      expect(await refreshing).toBeNull();
      expect(editor.content).toBe('pulled');
      expect(session.hasUnsaved).toBe(false);
    });

    it('saves what is typed while it reads, rather than let it hide the stored text', async () => {
      await noteService.updateNote(noteId, { content: 'pulled' });
      const getNote = noteService.getNote.bind(noteService);
      vi.spyOn(noteService, 'getNote').mockImplementationOnce(async id => {
        const note = await getNote(id);
        editor.content = 'typed';
        return note;
      });

      expect(await session.refresh()).toMatchObject({ conflict: true, note: { content: 'typed' } });
      expect((await stored()).content).toBe('typed');
      expect((await conflictService.getConflictInfo(noteId))?.serverContent).toBe('pulled');
    });

    it('leaves the editor alone if the note is gone', async () => {
      vi.spyOn(noteService, 'getNote').mockResolvedValue(null as never);
      expect(await session.refresh()).toBeNull();
      expect(editor.content).toBe('text');
    });
  });

  it('whether the preview is showing is this editor’s own business', async () => {
    await noteService.updateNote(noteId, { showPreview: true });
    session.follow(await stored());
    expect(editor.showPreview).toBe(false);
    expect(session.hasUnsaved).toBe(false);

    editor.showPreview = true;
    expect(await session.save()).not.toBeNull();
  });
});

describe('createSaveQueue', () => {
  it('starts a task only when the one before has ended, also if that failed', async () => {
    const inOrder = createSaveQueue();
    const log: string[] = [];
    let release = () => {};
    const first = inOrder(async () => {
      log.push('first');
      await new Promise<void>(resolve => { release = resolve; });
      log.push('first ends');
      throw new Error('no');
    });
    const second = inOrder(async () => { log.push('second'); return 2; });
    await Promise.resolve();
    expect(log).toEqual(['first']);

    release();
    await expect(first).rejects.toThrow('no');
    expect(await second).toBe(2);
    expect(log).toEqual(['first', 'first ends', 'second']);
  });
});
