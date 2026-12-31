/**
 * A save that lands while something else is changing the same note must not be undone,
 * and what a conflict's resolution replaces must stay in the note's history.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanupTestDB, initTestDB } from '../../test/db-utils';
import type { Attachment, Note } from '../types';
import { attachmentRepository } from './attachmentRepository';
import { backupSchedulerService } from './backupSchedulerService';
import { resolveKeepMine, resolveKeepServer, resolveMerge, storeConflict } from './conflictService';
import { cryptoService } from './crypto';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { getStorageStats } from './storageCleanupService';
import { syncRepository } from './syncRepository';
import { versionRepository } from './versionRepository';

let key: CryptoKey;

beforeEach(async () => {
  ({ masterKey: key } = await initTestDB());
  vi.spyOn(keyManager, 'getMasterKey').mockReturnValue({ key, keyBytes: new Uint8Array(32), derivedAt: 0 });
  // It counts saves in the background, and would take what is meant for the next decryption (jottery-7ej3)
  vi.spyOn(backupSchedulerService, 'onNoteUpdated').mockResolvedValue();
});

afterEach(async () => {
  vi.restoreAllMocks();
  await cleanupTestDB();
});

const encrypt = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, key));
const decrypt = (stored: string) => cryptoService.decryptText(JSON.parse(stored), key);
const textOf = async (id: string) => decrypt((await noteRepository.getById(id))!.content);
const historyOf = async (id: string) =>
  Promise.all((await versionRepository.getVersionsForNote(id)).map(version => decrypt(version.content)));

/** Run something in the middle of the next operation that hashes a note */
function duringNextHash(interrupt: () => Promise<unknown>): void {
  const compute = cryptoService.computeContentHash.bind(cryptoService);
  vi.spyOn(cryptoService, 'computeContentHash').mockImplementationOnce(async note => {
    const hash = await compute(note);
    await interrupt();
    return hash;
  });
}

describe('a save that lands while a note is being', () => {
  const cases: [string, (id: string) => Promise<unknown>, (note: Note) => unknown][] = [
    ['pinned', id => noteService.togglePin(id), note => note.pinned],
    ['archived', id => noteService.archiveNote(id), note => note.archived],
    ['locked', id => noteService.lockNote(id), note => note.locked],
  ];

  it.each(cases)('%s is kept', async (_name, change, isChanged) => {
    const { id } = await noteService.createNote('before');
    duringNextHash(() => noteService.updateNote(id, { content: 'typed meanwhile' }));

    await change(id);

    const stored = (await noteRepository.getById(id))!;
    expect(await decrypt(stored.content)).toBe('typed meanwhile');
    expect(isChanged(stored)).toBe(true);
    expect(stored.contentHash).toBe(await cryptoService.computeContentHash(stored));
    expect(stored.needsSync).toBe(true);
  });

  it('put in the bin is kept', async () => {
    const { id } = await noteService.createNote('before');
    const typed = await encrypt('typed meanwhile');

    await Promise.all([
      noteService.deleteNote(id),
      noteRepository.amend(id, note => { note.content = typed; }),
    ]);

    expect(await textOf(id)).toBe('typed meanwhile');
    expect((await noteRepository.getById(id))!.deleted).toBe(true);
  });

  it('put back to an old version stays in its history', async () => {
    const { id } = await noteService.createNote('first');
    await noteService.updateNote(id, { content: 'second' });
    duringNextHash(() => noteService.updateNote(id, { content: 'typed meanwhile' }));

    await noteService.restoreNoteVersion(id, `${id}:0`);

    expect(await textOf(id)).toBe('first');
    expect(await historyOf(id)).toContain('typed meanwhile');
  });
});

describe('resolving a conflict', () => {
  const serverAttachment: Attachment = { id: 'a0', filename: 'x', mimeType: 'image/png', size: 1, data: 'a0' };

  async function conflicted(serverAttachments: Attachment[] = []): Promise<string> {
    const { id } = await noteService.createNote('mine');
    await storeConflict(id, {
      serverContent: await encrypt('theirs'),
      serverTags: [],
      serverModifiedAt: '2026-01-01T00:00:00.000Z',
      serverVersion: 4,
      serverAttachments,
      serverPinned: false,
      serverContentHash: 'server-hash',
      serverParentHash: null,
      serverHashChain: ['server-hash'],
    });
    return id;
  }

  it('by keeping mine keeps text typed meanwhile', async () => {
    const id = await conflicted();
    duringNextHash(() => noteService.updateNote(id, { content: 'typed meanwhile' }));

    await resolveKeepMine(id);

    const stored = (await noteRepository.getById(id))!;
    expect(await decrypt(stored.content)).toBe('typed meanwhile');
    expect(stored.contentHash).toBe(await cryptoService.computeContentHash(stored));
    expect(stored.parentHash).toBe('server-hash');
  });

  it('by keeping mine leaves the server\'s text in history', async () => {
    const id = await conflicted();

    await resolveKeepMine(id);

    expect(await textOf(id)).toBe('mine');
    expect(await historyOf(id)).toContain('theirs');
  });

  it('by keeping mine is possible when the server\'s copy is unreadable, which history leaves out', async () => {
    const id = await conflicted();
    const state = (await syncRepository.getNoteSyncMetadata(id))!;
    state.conflictData!.serverContent = 'forged';
    await syncRepository.updateNoteSyncMetadata(id, state);

    await resolveKeepMine(id);

    expect((await versionRepository.getVersionsForNote(id)).map(version => version.content)).not.toContain('forged');
  });

  it('by keeping the server\'s leaves my text in history, with what was typed meanwhile', async () => {
    const id = await conflicted();
    const decryptText = cryptoService.decryptText.bind(cryptoService);
    const { serverContent } = (await syncRepository.getNoteSyncMetadata(id))!.conflictData!;
    let typed = false;
    // As the server's copy is read, and not at the settings that a new note reads in passing
    vi.spyOn(cryptoService, 'decryptText').mockImplementation(async (...args) => {
      if (!typed && JSON.stringify(args[0]) === serverContent) {
        typed = true;
        await noteService.updateNote(id, { content: 'typed meanwhile' });
      }
      return decryptText(...args);
    });

    await resolveKeepServer(id);

    expect(await textOf(id)).toBe('theirs');
    expect(await historyOf(id)).toContain('typed meanwhile');
    // The note must not share its number with a version that holds something else
    const { version } = (await noteRepository.getById(id))!;
    expect((await versionRepository.getVersionsForNote(id)).map(v => v.version)).not.toContain(version);
  });

  it('by merging keeps text typed meanwhile in history', async () => {
    const id = await conflicted();
    duringNextHash(() => noteService.updateNote(id, { content: 'typed meanwhile' }));

    await resolveMerge(id, 'merged', []);

    expect(await textOf(id)).toBe('merged');
    expect(await historyOf(id)).toContain('typed meanwhile');
  });

  it('can still use the server\'s files after a storage cleanup', async () => {
    await conflicted([serverAttachment]);
    await attachmentRepository.storeBlob('a0', new ArrayBuffer(1));

    expect((await getStorageStats()).orphanedIds).toEqual([]);
  });
});
