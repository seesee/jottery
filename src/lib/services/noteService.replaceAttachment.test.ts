/**
 * Replacing an attachment, as saving a drawing does. The note, its history and the new
 * file are written together: a swap that stopped part-way could lose the old drawing or
 * leave the note pointing at a file that isn't there.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { attachmentRepository } from './attachmentRepository';
import { attachmentService } from './attachmentService';
import { cryptoService } from './crypto';
import { getDB, STORES } from './db';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { versionRepository } from './versionRepository';
import { ApplicationLockedError, AttachmentNotOnNoteError, NoteChangedError, NoteReadOnlyError, NotFoundError } from '../errors';
import { initTestDB, cleanupTestDB } from '../../test/db-utils';
import type { Attachment, Note } from '../types';

const SYNCED = '2026-01-01T10:00:00.000Z';

describe('replaceAttachment', () => {
  let masterKey: CryptoKey;

  beforeEach(async () => {
    masterKey = (await initTestDB()).masterKey;
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
  });

  afterEach(async () => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  // Not an image, as happy-dom never loads one for its thumbnail
  const file = (text: string, type = 'application/octet-stream') => new File([text], `${text}.png`, { type });
  const add = (text: string) => attachmentService.addAttachment(file(text));
  const ids = (holder: { attachments: Attachment[] }) => holder.attachments.map(a => a.id);
  const decrypt = (content: string) => cryptoService.decryptText(JSON.parse(content), masterKey);
  const stored = async (id: string) => await noteRepository.getById(id) as Note;
  const history = async (id: string) => (await versionRepository.getVersionsForNote(id)).reverse();
  const contentsOf = async (attachment: Attachment) => (await attachmentService.getAttachmentData(attachment)).text();

  /** A note the server has, showing one attachment */
  async function noteShowing(attachment: Attachment, others: Attachment[] = []): Promise<Note> {
    const { id } = await noteService.createNote(`x ![d](attachment:${attachment.id}) y`, ['tag'], { attachments: [attachment, ...others] });
    await noteRepository.update({ ...await stored(id), needsSync: false, syncedAt: SYNCED, modifiedAt: SYNCED }, false, true);
    return stored(id);
  }

  /** Everything a swap may write */
  async function everything() {
    const db = getDB();
    return {
      notes: await db.getAll(STORES.NOTES),
      versions: await db.getAll(STORES.NOTE_VERSIONS),
      blobs: await db.getAllKeys(STORES.ATTACHMENTS),
      thumbnails: await db.getAllKeys(STORES.THUMBNAILS),
    };
  }

  it('swaps the id in the list and the text, and moves the hash', async () => {
    const a = await add('A');
    const before = await noteShowing(a);

    const { note, attachment: b } = await noteService.replaceAttachment(before.id, a.id, file('B'));

    const after = await stored(before.id);
    expect(note).toEqual(after);
    expect(b.id).not.toBe(a.id);
    expect(after.attachments).toEqual([b]);
    expect(await decrypt(after.content)).toBe(`x ![d](attachment:${b.id}) y`);
    expect(after.contentHash).not.toBe(before.contentHash);
    expect(after.contentHash).toBe(await cryptoService.computeContentHash(after));
    expect(after.parentHash).toBe(before.contentHash);
    expect(await contentsOf(b)).toBe('B');
  });

  it('marks the note for sync as an edit does', async () => {
    const a = await add('A');
    const before = await noteShowing(a);

    await noteService.replaceAttachment(before.id, a.id, file('B'));

    const after = await stored(before.id);
    expect(after.needsSync).toBe(true);
    expect(after.modifiedAt).not.toBe(before.modifiedAt);
    expect(after.serverHash).toBe(before.contentHash);
    expect(after.hashChain).toEqual([after.contentHash, before.contentHash]);
  });

  it('keeps the position of the replaced attachment', async () => {
    const [a, b, c] = [await add('A'), await add('B'), await add('C')];
    const { id } = await noteService.createNote('text', [], { attachments: [a, b, c] });

    const { attachment } = await noteService.replaceAttachment(id, b.id, file('new'));

    expect(ids(await stored(id))).toEqual([a.id, attachment.id, c.id]);
  });

  it('the note as it was is in history, with the old attachment', async () => {
    const a = await add('A');
    const before = await noteShowing(a);

    const { note } = await noteService.replaceAttachment(before.id, a.id, file('B'));

    const versions = await history(before.id);
    expect(versions).toHaveLength(1);
    expect(versions[0].attachments).toEqual([a]);
    expect(await decrypt(versions[0].content)).toContain(`attachment:${a.id}`);
    expect(note.version).toBe(versions[0].version + 1);
    expect(await contentsOf(a)).toBe('A');
  });

  it('two swaps offline keep both earlier drawings', async () => {
    const a = await add('A');
    const { id } = await noteShowing(a);

    const { attachment: b } = await noteService.replaceAttachment(id, a.id, file('B'));
    const { attachment: c } = await noteService.replaceAttachment(id, b.id, file('C'));

    expect((await history(id)).map(ids)).toEqual([[a.id], [b.id]]);
    expect(await Promise.all([a, b, c].map(contentsOf))).toEqual(['A', 'B', 'C']);
  });

  it('a swap with unchanged history content writes no duplicate version', async () => {
    const a = await add('A');
    const before = await noteShowing(a);
    const { version, noteVersion } = await versionRepository.snapshot(before, { syncedAt: SYNCED, reason: 'sync' });
    await noteRepository.update({ ...before, version: noteVersion }, false, true);

    const { note } = await noteService.replaceAttachment(before.id, a.id, file('B'));

    expect(await history(before.id)).toEqual([version]);
    expect(note.version).toBe(noteVersion);
  });

  it('leaves the number of a note saved on closing to the drawing it was', async () => {
    const a = await add('A');
    const { id } = await noteShowing(a);
    await noteService.keepClosingVersion(id);
    const closed = await stored(id);
    expect((await history(id)).map(v => v.version)).toEqual([closed.version]);

    const { note } = await noteService.replaceAttachment(id, a.id, file('B'));

    const versions = await history(id);
    expect(versions.map(ids)).toEqual([[a.id]]);
    expect(versions.map(v => v.version)).not.toContain(note.version);
  });

  it('keeps what a sync recorded while the new file was being encrypted', async () => {
    const a = await add('A');
    const before = await noteShowing(a);
    await noteRepository.update({ ...before, needsSync: true, serverHash: 'older' }, false, true);
    const prepare = attachmentService.prepareAttachment.bind(attachmentService);
    vi.spyOn(attachmentService, 'prepareAttachment').mockImplementation(async f => {
      await noteRepository.update({ ...before, needsSync: false, syncedAt: '2026-01-02T10:00:00.000Z' }, false, true);
      return prepare(f);
    });

    await noteService.replaceAttachment(before.id, a.id, file('B'));

    const after = await stored(before.id);
    expect(after.syncedAt).toBe('2026-01-02T10:00:00.000Z');
    expect(after.serverHash).toBe(before.contentHash);
  });

  it('stores the thumbnail of an image with it', async () => {
    vi.stubGlobal('Image', class {
      width = 10;
      height = 10;
      onload?: () => void;
      set src(_: string) { queueMicrotask(() => this.onload?.()); }
    });
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage: () => undefined } as never);
    vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation(done => done(new Blob(['small'])));
    const a = await add('A');
    const { id } = await noteShowing(a);

    const { attachment } = await noteService.replaceAttachment(id, a.id, file('B', 'image/png'));

    expect(attachment.thumbnailData).toBe(attachment.id);
    expect(await attachmentRepository.getThumbnail(attachment.id)).not.toBeNull();
  });

  describe('changes nothing when it', () => {
    async function expectRefused(noteId: string, attachmentId: string, error: new (...args: never[]) => Error) {
      const before = await everything();
      await expect(noteService.replaceAttachment(noteId, attachmentId, file('B'))).rejects.toBeInstanceOf(error);
      expect(await everything()).toEqual(before);
    }

    it('refuses a locked note', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      await noteRepository.lock(id);
      await expectRefused(id, a.id, NoteReadOnlyError);
    });

    it('refuses an archived note', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      await noteRepository.archive(id);
      await expectRefused(id, a.id, NoteReadOnlyError);
    });

    it('refuses an id the note doesn\'t list', async () => {
      const { id } = await noteShowing(await add('A'));
      await expectRefused(id, (await add('elsewhere')).id, AttachmentNotOnNoteError);
    });

    it('refuses a note that is not there, or is in the bin', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      await expectRefused('missing', a.id, NotFoundError);
      await noteRepository.softDelete(id);
      await expectRefused(id, a.id, NotFoundError);
    });

    it('refuses while locked', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      keyManager.clearMasterKey();
      await expectRefused(id, a.id, ApplicationLockedError);
    });

    it('an aborted write leaves everything as it was', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      const before = await everything();
      const put = IDBObjectStore.prototype.put;
      const written: string[] = [];
      const spy = vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (this: IDBObjectStore, ...args) {
        written.push(this.name);
        if (this.name === STORES.NOTES) throw new DOMException('full', 'QuotaExceededError');
        return put.apply(this, args);
      });

      await expect(noteService.replaceAttachment(id, a.id, file('B'))).rejects.toThrow('full');
      spy.mockRestore();

      // The rest had been written by then, so it was the transaction that undid it
      expect(written).toEqual(expect.arrayContaining([STORES.ATTACHMENTS, STORES.NOTES]));
      expect(await everything()).toEqual(before);
    });

    it('cannot encrypt the new text', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      const before = await everything();
      const encryptText = cryptoService.encryptText.bind(cryptoService);
      vi.spyOn(cryptoService, 'encryptText').mockImplementation(async (text, key) => {
        // The filename is encrypted the same way, and has to get past this
        if (text.includes('attachment:')) throw new Error('no text');
        return encryptText(text, key);
      });

      await expect(noteService.replaceAttachment(id, a.id, file('B'))).rejects.toThrow('no text');

      expect(await everything()).toEqual(before);
    });

    it('finds the note changed since it was read', async () => {
      const a = await add('A');
      const { id } = await noteShowing(a);
      const prepare = attachmentService.prepareAttachment.bind(attachmentService);
      let edited: Awaited<ReturnType<typeof everything>> | undefined;
      vi.spyOn(attachmentService, 'prepareAttachment').mockImplementation(async f => {
        await noteService.updateNote(id, { content: 'edited meanwhile' });
        edited = await everything();
        return prepare(f);
      });

      await expect(noteService.replaceAttachment(id, a.id, file('B'))).rejects.toBeInstanceOf(NoteChangedError);

      expect(await everything()).toEqual(edited);
    });
  });
});
