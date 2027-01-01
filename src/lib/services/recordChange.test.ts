/**
 * Every way a note or a saved search changes, and what is recorded about it: exactly what
 * it always was, until this device joins a sealed account, and a new token after that
 * (docs/superpowers/plans/2026-12-30-sealed-sync-3-clients.md).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('uuid', () => ({ v4: () => crypto.randomUUID() }));
vi.mock('./syncClient', async original => ({ ...await original<object>(), deleteInboxItem: vi.fn() }));
vi.mock('../utils/toast.svelte', () => ({ toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() } }));
// The message key is what matters here, not its translation
vi.mock('svelte-i18n', async original => ({
  ...await original<object>(),
  _: { subscribe: (run: (format: (key: string) => string) => void) => { run(key => key); return () => undefined; } },
}));

import { cleanupTestDB } from '../../test/db-utils';
import {
  BEFORE, BINNED, differences, fillVault, fixRandomness, FRESH, HELD, ID, MAIN, NOTE_CHANGES, NOW, openVault, readRows, SEARCH,
  SEARCH_CHANGES, sealedFields, type Change, type Sealed, type Start,
} from '../../test/changedVault';
import { openInTab } from '../../test/editorTab';
import { saveProgress } from '../../test/sealedRecords';
import bodyFixture from '../../../docs/sealed-body-fixture.json';
import { ApplicationLockedError, NoteChangedError } from '../errors';
import { settings } from '../stores/appStore';
import { DEFAULT_SETTINGS } from '../types';
import type { ConflictData, DeletionRecord, Note, NoteVersion, SavedSearch } from '../types';
import { combineNotes } from './bulkOperationsService';
import {
  getConflicts, raiseConflictWithStoredNote, resolveKeepBoth, resolveKeepMine, resolveKeepServer, storeConflict,
} from './conflictService';
import { cryptoService, decryptExtra, encryptExtra } from './crypto';
import { backupSchedulerService } from './backupSchedulerService';
import { closeDB, getDB, STORES } from './db';
import { importNotes } from './exportService';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { ownTokenOf } from './recordChange';
import { savedSearchRepository } from './savedSearchRepository';
import { isOnlyHere } from './sealedVersions';
import { deriveSyncKeys, legacyToken } from './sealedFormat';
import { acceptedTokenOf, isUnsent, syncRepository } from './syncRepository';
import { versionRepository } from './versionRepository';
import { joinAtOnce } from '../../test/joinAtOnce';

const SYNC_KEY = Uint8Array.from({ length: 32 }, (_, index) => index * 7 + 1);
const TOKEN = /^[A-Za-z0-9_-]{22}$/;
const UUID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const join = () => joinAtOnce(SYNC_KEY, 1, 'key-id');
const legacy = async (kind: string, id: string) => legacyToken(await deriveSyncKeys(SYNC_KEY), kind, id, BEFORE);
const stored = async (id: string) => (await noteRepository.getById(id))!;
const syncState = async (id: string) => (await syncRepository.getNoteSyncMetadata(id)) ?? undefined;
const deletion = (id: string) => getDB().get(STORES.DELETIONS, id) as Promise<DeletionRecord | undefined>;
const textOf = async (id: string) => (await noteService.getNote(id))?.content;
const encrypt = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, keyManager.getMasterKey()!.key));

beforeEach(async () => {
  fixRandomness();
  // It counts saves in the background, and would take what is meant for the next decryption (jottery-7ej3)
  vi.spyOn(backupSchedulerService, 'onNoteUpdated').mockResolvedValue();
  await openVault();
});

afterEach(async () => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  keyManager.clearMasterKey();
  closeDB();
  await cleanupTestDB();
});

// The snapshots were made by the code from before tokens (8b17db30). They change only if
// what today's sync relies on is meant to change
describe('not joined, what is stored is what it always was:', () => {
  const STARTS: Start[] = ['clean', 'unsent', 'without a hash'];
  const cases = [
    ...NOTE_CHANGES.flatMap(change => (change.start ? [change.start] : STARTS).map(start => ({ ...change, start }))),
    ...NOTE_CHANGES.filter(({ name }) => ['edit the text', 'put in the bin', 'delete for good'].includes(name))
      .map(change => ({ ...change, start: 'never sent' as Start })),
  ];

  it.each(cases)('$name, a note that is $start', async ({ run, start, drawing }) => {
    await fillVault(start, { drawing });
    const before = await readRows();
    vi.setSystemTime(new Date(NOW));

    await run();

    expect(JSON.stringify(await differences(before, await readRows()), null, 1)).toMatchSnapshot();
  });

  it.each(SEARCH_CHANGES.flatMap(change => (['clean', 'unsent'] as const).map(start => ({ ...change, start }))))(
    '$name, $start', async ({ run, start }) => {
      await fillVault(start);
      const before = await readRows();
      vi.setSystemTime(new Date(NOW));

      await run();

      expect(JSON.stringify(await differences(before, await readRows()), null, 1)).toMatchSnapshot();
    });
});

/** A vault that has joined, its rows as they were, and the time a change is made */
async function joinedVault(start: Start = 'clean', drawing = false) {
  const sealed: Sealed = await sealedFields();
  await fillVault(start, { drawing, sealed });
  await join();
  const before = await readRows();
  vi.setSystemTime(new Date(NOW));
  const wasNote = (id: string) => before.get(`${STORES.NOTES} ${id}`) as unknown as Note;
  return { before, sealed, wasNote };
}

describe('joined, a change to a note is recorded with a new token:', () => {
  const STARTS: Start[] = ['clean', 'unsent', 'never sent', 'without a hash'];
  const cases = NOTE_CHANGES.flatMap(change => (change.start ? [change.start] : STARTS).map(start => ({ ...change, start })));

  /** What the note was, and what a server had of it */
  async function expectedChain(was: Note, start: Start) {
    const own = was.contentHash ?? await legacy('note', was.id);
    const isMain = was.id === MAIN;
    const accepted = isMain && start === 'unsent' ? 'main parent' : isMain && start === 'never sent' ? undefined : own;
    return { own, accepted, chain: [own, ...(was.hashChain ?? []).slice(1)] };
  }

  it.each(cases)('$name, a note that is $start', async ({ run, start, drawing, joined, name }: Omit<Change, 'start'> & { start: Start }) => {
    const { before, wasNote } = await joinedVault(start, drawing);
    const id = joined.note ?? MAIN;
    const was = wasNote(id);

    await run();

    const after = await readRows();
    const note = await stored(id);
    const { own, accepted, chain } = await expectedChain(was, start);
    const isAccepted = accepted === own;

    switch (joined.record) {
      case 'extended':
        expect(note.contentHash).toMatch(TOKEN);
        expect(note.parentHash).toBe(own);
        expect(note.hashChain).toEqual([note.contentHash, ...chain]);
        expect(acceptedTokenOf(note, await syncState(id))).toBe(accepted ?? null);
        expect(isUnsent(note)).toBe(true);
        expect(!!note.onlyBinned).toBe(!!joined.binned?.includes(id) && isAccepted);
        expect(note.modifiedAt).toBe(name.startsWith('import') ? '2026-11-15T10:00:00.000Z' : NOW);
        break;
      case 'on the server\'s':
        expect(note.contentHash).toMatch(TOKEN);
        expect(note.parentHash).toBe('server');
        expect(note.hashChain).toEqual([note.contentHash, 'server', 'main old']);
        expect(acceptedTokenOf(note, await syncState(id))).toBe('server');
        expect([isUnsent(note, await syncState(id)), !!note.onlyBinned]).toEqual([true, false]);
        expect(await getConflicts()).toEqual([]);
        break;
      case 'the server\'s':
        expect(note).toMatchObject({
          contentHash: 'server', parentHash: 'main old', hashChain: ['server', 'main old'], modifiedAt: BEFORE, syncedAt: NOW,
        });
        expect(acceptedTokenOf(note, await syncState(id))).toBe('server');
        expect([isUnsent(note, await syncState(id)), !!note.onlyBinned, !!note.deletionHeld]).toEqual([false, false, false]);
        expect(await syncState(id)).toMatchObject({ lastSyncStatus: 'synced' });
        expect((await syncState(id))?.conflictData).toBeUndefined();
        break;
      case 'nothing':
        expect(note).toStrictEqual(was);
        break;
      case 'only here':
        expect(note).toStrictEqual({ ...was, showPreview: note.showPreview, version: note.version });
        expect([note.showPreview, note.version]).not.toEqual([was.showPreview, was.version]);
        break;
      case 'gone': {
        expect(note).toBeNull();
        const { token, chain: stack, ...rest } = (await deletion(id))!;
        // The purge at an unlock knows nothing newer than what it was then, and comes right after that
        expect(rest).toEqual({ id, deletedAt: name === 'purge' ? BEFORE.replace('.000Z', '.001Z') : NOW, synced: false, kind: 'note', acceptedToken: accepted });
        expect(token).toMatch(TOKEN);
        expect(stack).toEqual([token, ...chain]);
        expect(await versionRepository.getVersionsForNote(id)).toEqual([]);
        expect(await syncState(id)).toBeUndefined();
      }
    }

    const added = [...after.keys()].filter(row => !before.has(row));
    const made = added.filter(row => row.startsWith(`${STORES.NOTES} `)).map(row => after.get(row) as unknown as Note);
    expect(made).toHaveLength(joined.makes ?? 0);
    for (const one of made) {
      expect(one.contentHash).toMatch(TOKEN);
      expect([one.parentHash, one.hashChain]).toEqual([null, [one.contentHash]]);
      expect([isUnsent(one), acceptedTokenOf(one), !!one.onlyBinned]).toEqual([true, null, false]);
    }

    const kept = added.filter(row => row.startsWith(`${STORES.NOTE_VERSIONS} `)).map(row => after.get(row) as unknown as NoteVersion);
    expect(kept).toHaveLength(joined.versions ?? 0);
    for (const version of kept) {
      expect(version.versionKey).toMatch(UUID);
      expect(version.contentHash).toBeTruthy();
      const isServers = version.contentHash === 'server';
      // What an import brings goes into history as well, with the note's new token
      const isBrought = name.startsWith('import') && version.content === note.content;
      const [token, parent] = isServers ? ['server', 'main old'] : isBrought ? [note.contentHash, note.parentHash] : [own, was.parentHash];
      expect([version.contentHash, version.parentHash]).toEqual([token, parent]);
    }

    const { extra } = joined.record === 'gone' ? was : note;
    if (name !== 'keep the server\'s') expect(extra).toBe(was.extra);
    const binned = [...after.values()].filter(row => row.deleted && !(before.get(`${STORES.NOTES} ${String(row.id)}`))?.deleted);
    expect(binned.map(row => row.id).sort()).toEqual([...(joined.binned ?? [])].sort());
  });

  it('gives every change its own token, one that undoes the last included', async () => {
    await joinedVault();
    const first = await stored(MAIN);

    await noteService.togglePin(MAIN);
    const pinned = await stored(MAIN);
    await noteService.togglePin(MAIN);
    const undone = await stored(MAIN);

    expect(new Set([first, pinned, undone].map(note => note.contentHash)).size).toBe(3);
    expect(undone.hashChain?.slice(0, 3)).toEqual([undone.contentHash, pinned.contentHash, first.contentHash]);
    expect(undone.pinned).toBe(first.pinned);
  });

  it('keeps what a server accepted in the chain, however long it gets', async () => {
    await joinedVault();
    const { contentHash: accepted } = await stored(MAIN);

    for (let i = 0; i < 60; i++) await noteService.togglePin(MAIN);

    const { hashChain, contentHash } = await stored(MAIN);
    expect(hashChain).toHaveLength(50);
    expect([hashChain![0], hashChain![49]]).toEqual([contentHash, accepted]);
  });

  it('does not count text and tags that were only encrypted again', async () => {
    const { wasNote } = await joinedVault();
    const was = wasNote(MAIN);
    const again = async (value: string) => encrypt(await cryptoService.decryptText(JSON.parse(value), keyManager.getMasterKey()!.key));
    const contents = { content: await again(was.content), tags: [await again(was.tags[0])], attachments: [] as Note['attachments'] };
    for (const file of was.attachments) contents.attachments.push({ ...file, filename: await again(file.filename), extra: await again(file.extra!) });

    await noteService.restoreVersion(MAIN, { ...contents, syntaxLanguage: was.syntaxLanguage, wordWrap: was.wordWrap });

    expect(contents.content).not.toBe(was.content);
    expect(await stored(MAIN)).toStrictEqual(was);
  });

  it('counts a change to a note that cannot be read', async () => {
    await joinedVault();
    await getDB().put(STORES.NOTES, { ...await stored(MAIN), content: 'garbage' });

    const { contentHash } = await stored(MAIN);
    vi.spyOn(console, 'error').mockImplementation(() => {});
    await noteService.updateNote(MAIN, { content: 'written again' });

    expect((await stored(MAIN)).parentHash).toBe(contentHash);
  });

  describe('goes by the fields of a sealed body', () => {
    const NOT_A_CHANGE = ['id', 'modifiedAt', 'version', 'contentHash', 'parentHash', 'hashChain'];
    const OTHER_VALUE: Partial<Note> = {
      createdAt: NOW, pinned: true, archived: true, archivedAt: NOW, locked: true, lockedAt: NOW, deleted: true, deletedAt: NOW,
      wordWrap: false, syntaxLanguage: 'css', color: 'red', attachments: [],
    };
    const change = async (values: Partial<Note>) => {
      const { contentHash } = await stored(MAIN);
      await noteRepository.change(MAIN, note => { Object.assign(note, values); });
      return (await stored(MAIN)).contentHash !== contentHash;
    };

    it.each(Object.keys(bodyFixture.fields.note))('%s', async field => {
      await joinedVault();
      const value = field === 'content' ? await encrypt('x') : field === 'tags' ? [await encrypt('["x"]')]
        : NOT_A_CHANGE.includes(field) ? (await stored(MAIN))[field as keyof Note] : OTHER_VALUE[field as keyof Note];
      expect(value).toBeDefined();
      expect(await change({ [field]: value })).toBe(!NOT_A_CHANGE.includes(field));
    });

    it.each([...Object.keys(bodyFixture.fields.attachment), 'extra'])('%s of a file', async field => {
      await joinedVault();
      const [file] = (await stored(MAIN)).attachments;
      const value = { id: ID(77), filename: await encrypt('x'), mimeType: 'image/gif', size: 9, extra: await encryptExtra({ x: 1 }, keyManager.getMasterKey()!.key) }[field];
      expect(value).toBeDefined();
      expect(await change({ attachments: [{ ...file, [field]: value }] })).toBe(true);
    });

    it('extra, and not what only this device has', async () => {
      await joinedVault();
      expect(await change({ extra: undefined })).toBe(true);
      const { attachments: [file] } = await stored(MAIN);
      expect(await change({ showPreview: true, binnedAt: NOW, attachments: [{ ...file, thumbnailData: ID(78) }] })).toBe(false);
    });

    it('absent and off are the same for a flag, but not for word wrap', async () => {
      await joinedVault();
      expect(await change({ pinned: undefined, color: 'blue', archivedAt: undefined })).toBe(false);
      expect(await change({ wordWrap: undefined })).toBe(true);
    });
  });

  it.each([
    ['archive', () => noteService.archiveNote(MAIN)],
    ['lock', () => noteService.lockNote(MAIN)],
    ['bin', () => noteService.deleteNote(MAIN)],
  ])('does nothing the second time to a note that is asked to %s twice', async (_name, run) => {
    await joinedVault();
    await run();
    const was = await stored(MAIN);
    vi.setSystemTime(new Date('2026-12-25T10:00:00.000Z'));
    await run();
    expect(await stored(MAIN)).toStrictEqual(was);
  });

  describe('onlyBinned', () => {
    const isOnlyBinned = async () => !!(await stored(MAIN)).onlyBinned;

    it('ends with any other change', async () => {
      await joinedVault();
      await noteService.deleteNote(MAIN);
      expect(await isOnlyBinned()).toBe(true);
      await noteService.restoreNote(MAIN);
      expect(await isOnlyBinned()).toBe(false);
      await noteService.deleteNote(MAIN);
      expect(await isOnlyBinned()).toBe(false); // the restore is unsent
    });

    it('is not so for a note in a conflict', async () => {
      await joinedVault('in conflict');
      await noteService.deleteNote(MAIN);
      expect(await isOnlyBinned()).toBe(false);
    });

    it('and being held end with a change made after leaving, once the note is out of the bin', async () => {
      await joinedVault();
      await noteService.restoreNote(HELD);
      await syncRepository.leave();
      await noteService.togglePin(HELD);
      expect((await stored(HELD)).deletionHeld).toBeFalsy();
      await noteService.deleteNote(HELD);
      expect((await stored(HELD)).deletionHeld).toBeFalsy();
    });

    it('ends with a change made after leaving', async () => {
      await joinedVault();
      await noteService.deleteNote(MAIN);
      await syncRepository.leave();
      await noteService.restoreNote(MAIN);
      expect(await isOnlyBinned()).toBe(false);
    });
  });

  it('keeps a held note marked until a server takes the change', async () => {
    await joinedVault();
    await noteService.restoreNote(HELD);
    expect(await stored(HELD)).toMatchObject({ deleted: false, deletionHeld: true });
  });

  it('starts from a hash made from a note\'s date only if it has none, for which it has to be unlocked', async () => {
    await joinedVault('without a hash');
    keyManager.clearMasterKey();
    await expect(noteService.togglePin(MAIN)).rejects.toBeInstanceOf(ApplicationLockedError);
    await noteService.togglePin(BINNED);
    expect((await stored(BINNED)).pinned).toBe(true);
  });
});

describe('joined, the token of an item from before there were hashes', () => {
  it.each(['2025-01-02T09:15:00Z', '2025-01-02T09:15:00.000000+00:00', '2025-01-02T10:15:00.0009+01:00'])(
    'is the same however another client wrote its date: %s', async modifiedAt => {
      await join();
      const id = '3f2b8c1a-9d4e-4f6a-8b2c-1a5e7d9f0b34';
      for (const kind of ['note', 'search'] as const) {
        expect(await ownTokenOf(kind, { id, modifiedAt })).toBe(
          await legacyToken(await deriveSyncKeys(SYNC_KEY), kind, id, '2025-01-02T09:15:00.000Z')
        );
      }
    });
});

describe('a device that joins or leaves while a change is being made', () => {
  /** Run something between the reading of a note and the writing of its change */
  const meanwhile = (run: () => Promise<unknown>) => {
    const compute = cryptoService.computeContentHash.bind(cryptoService);
    vi.spyOn(cryptoService, 'computeContentHash').mockImplementationOnce(async note => {
      const hash = await compute(note);
      await run();
      return hash;
    });
  };

  it.each<[string, () => Promise<unknown>]>([
    ['an edit', () => noteService.updateNote(MAIN, { content: 'typed' })],
    ['a flag', () => noteService.togglePin(MAIN)],
    ['a swapped file', () => noteService.replaceAttachment(MAIN, ID(40), new File(['x'], 'x.txt', { type: 'text/plain' }))],
    ['a restored version', () => noteService.restoreNoteVersion(MAIN, `${MAIN}:0`)],
    ['an import', () => importNotes({ version: '1.0', exportDate: NOW, notes: [{ id: MAIN, createdAt: NOW, modifiedAt: NOW, content: 'in', tags: [], attachments: [], pinned: false, archived: false, locked: false }] }, 'replace')],
    ['a new note', () => noteService.createNote('new')],
    ['a settled conflict', () => resolveKeepMine(MAIN)],
  ])('joining: %s has a token', async (name, run) => {
    await fillVault(name === 'a settled conflict' ? 'in conflict' : 'clean');
    const known = new Set((await noteRepository.getAll()).map(note => note.id));
    meanwhile(join);

    await run();

    const changed = name === 'a new note' ? (await noteRepository.getAll()).find(note => !known.has(note.id))! : await stored(MAIN);
    expect(changed.contentHash).toMatch(TOKEN);
    const versions = (await versionRepository.getAll()).filter(version => version.versionKey !== `${MAIN}:0`);
    for (const version of versions) expect(version.versionKey).toMatch(UUID);
  });

  it('leaving: a flag has a hash again', async () => {
    await joinedVault();
    const read = noteRepository.getById.bind(noteRepository);
    vi.spyOn(noteRepository, 'getById').mockImplementationOnce(async id => {
      await syncRepository.leave();
      return read(id);
    });

    await noteService.togglePin(MAIN);

    const note = await stored(MAIN);
    expect(note.contentHash).toBe(await cryptoService.computeContentHash(note));
  });
});

describe('joined, a change made at the same time as another', () => {
  /** Run something in the middle of the next look at what a change alters, which decrypts */
  const duringNextDecrypt = (run: () => Promise<unknown>) => {
    const decrypt = cryptoService.decryptText.bind(cryptoService);
    vi.spyOn(cryptoService, 'decryptText').mockImplementationOnce(async (...args) => {
      await run();
      return decrypt(...args);
    });
  };

  it('keeps both', async () => {
    await joinedVault();
    duringNextDecrypt(() => noteService.togglePin(MAIN));

    await noteService.updateNote(MAIN, { content: 'typed' });

    const note = await stored(MAIN);
    expect([await textOf(MAIN), note.pinned]).toEqual(['typed', true]);
    expect(note.hashChain).toHaveLength(5);
  });

  it('looks again if the note changed in a way its hash does not show, as version 1 can leave it', async () => {
    await joinedVault();
    await noteService.archiveNote(MAIN);
    const read = noteRepository.getById.bind(noteRepository);
    vi.spyOn(noteRepository, 'getById').mockImplementationOnce(async id => {
      const note = await read(id);
      await getDB().put(STORES.NOTES, { ...note!, archived: false });
      return note;
    });

    await noteService.archiveNote(MAIN);

    expect((await stored(MAIN)).archived).toBe(true);
  });

  it('keeps both of two to a saved search', async () => {
    await joinedVault();
    duringNextDecrypt(() => savedSearchRepository.update(SEARCH, { order: 7 }));
    await savedSearchRepository.update(SEARCH, { name: 'mine' });
    expect(await savedSearchRepository.getById(SEARCH)).toMatchObject({ name: 'mine', order: 7 });
  });

  it('refuses to swap a file in a note that changed', async () => {
    await joinedVault();
    duringNextDecrypt(() => noteService.togglePin(MAIN));
    await expect(noteService.replaceAttachment(MAIN, ID(40), new File(['x'], 'x.txt', { type: 'text/plain' })))
      .rejects.toBeInstanceOf(NoteChangedError);
  });

  it('settles a conflict with what was typed', async () => {
    await joinedVault('in conflict');
    duringNextDecrypt(() => noteService.updateNote(MAIN, { content: 'typed' }));

    await resolveKeepMine(MAIN);

    expect(await textOf(MAIN)).toBe('typed');
    expect((await stored(MAIN)).parentHash).toBe('server');
  });
});

describe('joined, settling a conflict', () => {
  const extraOf = async (value: string | undefined) => decryptExtra(value, keyManager.getMasterKey()!.key);
  const versionsMade = async () => (await versionRepository.getVersionsForNote(MAIN)).filter(version => UUID.test(version.versionKey));

  it('by keeping mine keeps my fields, and the server\'s side in history with all of its own', async () => {
    const { wasNote } = await joinedVault('in conflict');
    await resolveKeepMine(MAIN);

    const { color, archived, extra, attachments } = await stored(MAIN);
    expect({ color, archived, extra }).toEqual({ color: 'blue', archived: false, extra: wasNote(MAIN).extra });
    expect(attachments).toHaveLength(2);
    expect(await extraOf(attachments[1].extra)).toEqual({ alt: 'a photo' });
    const [theirs] = await versionsMade();
    expect(theirs).toMatchObject({ contentHash: 'server', parentHash: 'main old', color: 'green' });
    expect(await extraOf(theirs.extra)).toEqual({ mood: 'theirs' });
  });

  it('by keeping the server\'s takes everything the server has of it', async () => {
    await joinedVault('in conflict');
    await noteService.updateNote(MAIN, { showPreview: true });
    await resolveKeepServer(MAIN);

    const note = await stored(MAIN);
    expect(note).toMatchObject({
      pinned: true, color: 'green', archived: true, archivedAt: BEFORE, locked: true, lockedAt: BEFORE, deleted: false,
      createdAt: '2026-10-01T10:00:00.000Z', syntaxLanguage: 'plain', wordWrap: false, showPreview: true,
    });
    expect(await extraOf(note.extra)).toEqual({ mood: 'theirs' });
    expect((await versionsMade()).map(version => version.color)).toEqual(['blue']);
  });

  describe('with a server\'s side that lacks every optional field', () => {
    const OPTIONAL = {
      syntaxLanguage: 'css', wordWrap: false, color: 'red', archivedAt: BEFORE, lockedAt: BEFORE, deletedAt: BEFORE, binnedAt: BEFORE,
    } satisfies Partial<Note>;

    /** The note here has each of them */
    async function lackingVault() {
      const { sealed } = await joinedVault('in conflict');
      await getDB().put(STORES.NOTES, { ...await stored(MAIN), ...OPTIONAL, archived: true, locked: true, deleted: true, extra: sealed.extra });
      const { serverContent, serverTags, serverModifiedAt, serverVersion, serverPinned, serverContentHash, serverHashChain, serverCreatedAt } =
        (await syncState(MAIN))!.conflictData!;
      await storeConflict(MAIN, {
        serverContent, serverTags, serverModifiedAt, serverVersion, serverPinned, serverContentHash, serverHashChain, serverCreatedAt,
        serverAttachments: [],
      });
    }
    const lacks = (item: Partial<Note>, fields: string[]) =>
      Object.fromEntries(fields.map(field => [field, item[field as keyof Note]])) as Record<string, unknown>;
    const FIELDS = [...Object.keys(OPTIONAL), 'extra'];
    const NONE = Object.fromEntries(FIELDS.map(field => [field, undefined]));

    it('keeping it takes none of them from here', async () => {
      await lackingVault();
      await resolveKeepServer(MAIN);
      const note = await stored(MAIN);
      expect(note.contentHash).toBe('server');
      expect(lacks(note, FIELDS)).toEqual(NONE);
      expect([note.archived, note.locked, note.deleted, note.attachments]).toEqual([false, false, false, []]);
    });

    it('keeping mine puts it in history without them', async () => {
      await lackingVault();
      await resolveKeepMine(MAIN);
      const [theirs] = await versionsMade();
      expect(theirs.contentHash).toBe('server');
      expect([theirs.syntaxLanguage, theirs.wordWrap, theirs.color, theirs.extra]).toEqual([undefined, undefined, undefined, undefined]);
    });

    it('keeping both makes a copy without them', async () => {
      await lackingVault();
      const copy = await stored(await resolveKeepBoth(MAIN));
      const { color, archivedAt, lockedAt, deletedAt, binnedAt, extra } = copy;
      expect([color, archivedAt, lockedAt, deletedAt, binnedAt, extra]).toEqual(Array(6).fill(undefined));
      expect([copy.syntaxLanguage, copy.wordWrap]).not.toContain('css');
      expect([!!copy.archived, !!copy.locked, copy.deleted]).toEqual([false, false, false]);
    });
  });

  it('by keeping the server\'s puts the note in the bin if it is there', async () => {
    await joinedVault('in conflict');
    const state = (await syncState(MAIN))!;
    await syncRepository.updateNoteSyncMetadata(MAIN, { conflictData: { ...state.conflictData!, serverDeleted: true, serverBinnedAt: BEFORE } });
    await resolveKeepServer(MAIN);
    expect(await stored(MAIN)).toMatchObject({ deleted: true, deletedAt: BEFORE, contentHash: 'server', needsSync: false });
    expect((await stored(MAIN)).onlyBinned).toBeFalsy();
  });

  it.each(['live', 'in the bin'])('by keeping the server\'s holds a note that was %s here in the bin, if it was deleted there', async where => {
    await joinedVault('in conflict');
    if (where === 'in the bin') await noteService.deleteNote(MAIN);
    const conflict = (await syncState(MAIN))!.conflictData!;
    await syncRepository.updateNoteSyncMetadata(MAIN, { conflictData: {
      ...conflict, serverDeletedAt: BEFORE, serverContentHash: 'deletion', serverParentHash: 'server', serverHashChain: ['deletion', 'server', 'main old'],
    } });

    await resolveKeepServer(MAIN);

    const note = await stored(MAIN);
    expect(note).toMatchObject({
      deleted: true, deletedAt: NOW, deletionHeld: true, contentHash: 'deletion', hashChain: ['deletion', 'server', 'main old'], color: 'blue',
    });
    expect([isUnsent(note, await syncState(MAIN)), !!note.onlyBinned]).toEqual([false, false]);
    expect(await deletion(MAIN)).toBeUndefined();
    expect(await versionsMade()).toEqual([]); // The text of this side is still there, and a deletion has none

    await noteService.purgeOldDeletedNotes();
    expect(await noteRepository.getById(MAIN)).not.toBeNull(); // 30 days start here
    await noteService.restoreNote(MAIN);
    expect((await stored(MAIN)).hashChain?.slice(1)).toEqual(['deletion', 'server', 'main old']);
  });

  it('by keeping the server\'s leaves nothing unsent of a note no server ever took', async () => {
    await joinedVault('in conflict');
    await getDB().put(STORES.NOTES, { ...await stored(MAIN), syncedAt: undefined, needsSync: true, onlyBinned: true, deletionHeld: true });
    await resolveKeepServer(MAIN);
    const note = await stored(MAIN);
    expect([isUnsent(note, await syncState(MAIN)), !!note.onlyBinned, !!note.deletionHeld]).toEqual([false, false, false]);
  });

  it('leaves alone what a conflict from before joining doesn\'t say', async () => {
    await fillVault('in conflict');
    await noteService.archiveNote(MAIN);
    await join();
    await resolveKeepServer(MAIN);
    const note = await stored(MAIN);
    expect(note).toMatchObject({ archived: true, color: 'blue', createdAt: '2026-10-01T10:00:00.000Z', pinned: true });
    // Under the server's token, nothing would say that it doesn't know of the archive
    expect(note.contentHash).toMatch(TOKEN);
    expect([note.parentHash, note.hashChain]).toEqual(['server', [note.contentHash, 'server', 'main old']]);
    expect([isUnsent(note, await syncState(MAIN)), acceptedTokenOf(note, await syncState(MAIN))]).toEqual([true, 'server']);
    expect(await syncState(MAIN)).toMatchObject({ lastSyncStatus: 'pending', conflictData: undefined });
  });

  it('by keeping both copies all of the server\'s side, but not into the bin', async () => {
    await joinedVault('in conflict');
    const state = (await syncState(MAIN))!;
    await syncRepository.updateNoteSyncMetadata(MAIN, { conflictData: { ...state.conflictData!, serverDeleted: true, serverBinnedAt: BEFORE } });

    const copy = await stored(await resolveKeepBoth(MAIN));

    expect(copy).toMatchObject({ pinned: true, color: 'green', archived: true, archivedAt: BEFORE, locked: true, lockedAt: BEFORE, deleted: false });
    expect(await extraOf(copy.extra)).toEqual({ mood: 'theirs' });
    expect(await extraOf(copy.attachments[0].extra)).toEqual({ alt: 'a photo' });
    expect((await noteService.getNote(copy.id))).toMatchObject({ tags: ['Theirs', 'conflict-copy'], content: `theirs ![p](attachment:${copy.attachments[0].id})` });
  });

  it('by keeping both copies the side it is settled with, if a newer one came meanwhile', async () => {
    await joinedVault('in conflict');
    const state = (await syncState(MAIN))!;
    const newer: ConflictData = { ...state.conflictData!, serverContent: await encrypt('newer'), serverContentHash: 'server 2', serverHashChain: ['server 2', 'server'] };
    const [files, notes] = [await getDB().count(STORES.ATTACHMENTS), await getDB().count(STORES.NOTES)];
    const store = getDB().put.bind(getDB());
    let ran = false;
    vi.spyOn(getDB(), 'put').mockImplementation((async (...args: Parameters<typeof store>) => {
      if (!ran && args[0] === STORES.ATTACHMENTS) {
        ran = true;
        await storeConflict(MAIN, newer);
      }
      return store(...args);
    }) as never);

    const copy = await resolveKeepBoth(MAIN);

    expect(ran).toBe(true);
    expect(await textOf(copy)).toBe('newer');
    expect((await stored(MAIN)).parentHash).toBe('server 2');
    expect(await noteRepository.getAll()).toHaveLength(notes + 1);
    // One more for the copy, none for the attempt that came to nothing, and the server's own is nobody's now
    expect(await getDB().count(STORES.ATTACHMENTS)).toBe(files);
  });

  it('has nothing to do if it is settled already', async () => {
    const { wasNote } = await joinedVault();
    await resolveKeepMine(MAIN);
    expect(await stored(MAIN)).toStrictEqual(wasNote(MAIN));
    expect((await syncState(MAIN))?.lastSyncStatus).toBe('synced');
  });

  it('with a pulled copy that was in the way has all of that copy', async () => {
    const { wasNote } = await joinedVault();
    await noteService.lockNote(MAIN);
    const { contentHash } = await stored(MAIN);
    await raiseConflictWithStoredNote(MAIN);

    expect((await syncState(MAIN))?.conflictData).toMatchObject({
      serverCreatedAt: '2026-10-01T10:00:00.000Z', serverArchived: false, serverLocked: true, serverLockedAt: NOW, serverDeleted: false,
      serverColor: 'blue', serverExtra: wasNote(MAIN).extra, serverContentHash: contentHash,
    });
  });
});

describe('joined, settling a conflict with what this device had stored', () => {
  beforeEach(() => settings.set({ ...DEFAULT_SETTINGS, syncEnabled: true }));
  afterEach(() => settings.set(DEFAULT_SETTINGS));

  /** Two tabs with the note open: what is typed in the second is saved over the first's */
  async function twoTabs() {
    const loaded = (await noteService.getNote(MAIN))!;
    const [first, second] = [openInTab(loaded), openInTab(loaded)];
    await first.save('typed in the first');
    const { contentHash: firstToken } = await stored(MAIN);
    expect(await second.save('typed in the second')).toMatchObject({ conflict: true });
    return firstToken!;
  }

  /** A tab that holds unsaved text while a pull stores another copy */
  async function pulledUnderTab() {
    const tab = openInTab((await noteService.getNote(MAIN))!);
    await getDB().put(STORES.NOTES, {
      ...await stored(MAIN), content: await encrypt('pulled'), contentHash: 'pulled', parentHash: 'main parent',
      hashChain: ['pulled', 'main parent'], color: 'green', needsSync: false, syncedAt: NOW,
    });
    await tab.save('typed');
  }

  const standing = async () => {
    const [note, state] = [await stored(MAIN), await syncState(MAIN)];
    return { unsent: isUnsent(note, state), accepted: acceptedTokenOf(note, state), status: state?.lastSyncStatus, conflict: state?.conflictData };
  };

  it.each<[string, (id: string) => Promise<unknown>, string]>([
    ['the other tab\'s', resolveKeepServer, 'typed in the first'],
    ['mine', resolveKeepMine, 'typed in the second'],
    ['both', resolveKeepBoth, 'typed in the second'],
  ])('by keeping %s takes nothing for accepted that no server had', async (_which, resolve, text) => {
    await joinedVault();
    const { contentHash: accepted } = await stored(MAIN);
    const firstToken = await twoTabs();

    await resolve(MAIN);

    const { contentHash, parentHash, hashChain } = await stored(MAIN);
    expect(await textOf(MAIN)).toBe(text);
    expect(contentHash).toMatch(TOKEN);
    expect(contentHash).not.toBe(firstToken);
    expect([parentHash, hashChain?.slice(0, 3)]).toEqual([firstToken, [contentHash, firstToken, accepted]]);
    expect(await standing()).toEqual({ unsent: true, accepted, status: 'pending', conflict: undefined });

    for (let i = 0; i < 55; i++) await noteService.togglePin(MAIN);
    expect((await stored(MAIN)).hashChain?.at(-1)).toBe(accepted);
  });

  it('knows that no server had any of a note that was never sent', async () => {
    await joinedVault('never sent');
    await twoTabs();
    expect(await standing()).toMatchObject({ unsent: true, accepted: null });
    await resolveKeepServer(MAIN);
    expect(await standing()).toMatchObject({ unsent: true, accepted: null });
  });

  it('does not take a refused token for an accepted one, if the note was in a conflict before', async () => {
    await joinedVault('in conflict');
    const { contentHash: refused } = await stored(MAIN);
    await twoTabs();
    expect((await stored(MAIN)).hashChain).toContain(refused);
    expect(await standing()).toMatchObject({ accepted: 'main old' });
    await resolveKeepServer(MAIN);
    expect(await standing()).toMatchObject({ unsent: true, accepted: 'main old' });
  });

  it('by deleting it for good records the token that was accepted', async () => {
    await joinedVault();
    const { contentHash: accepted } = await stored(MAIN);
    await twoTabs();
    await noteService.permanentlyDeleteNote(MAIN);
    expect((await deletion(MAIN))?.acceptedToken).toBe(accepted);
  });

  it('makes no token of a copy that a pull stored', async () => {
    await joinedVault();
    await saveProgress({ lastFullPull: BEFORE });
    await pulledUnderTab();

    await resolveKeepServer(MAIN);

    expect(await textOf(MAIN)).toBe('pulled');
    expect(await stored(MAIN)).toMatchObject({ contentHash: 'pulled', parentHash: 'main parent', hashChain: ['pulled', 'main parent'], color: 'green' });
    expect(await standing()).toEqual({ unsent: false, accepted: 'pulled', status: 'synced', conflict: undefined });
  });

  it('makes one if that can be from before this device joined, as nothing has been pulled whole since', async () => {
    await joinedVault();
    await pulledUnderTab();

    await resolveKeepServer(MAIN);

    expect(await textOf(MAIN)).toBe('pulled');
    expect(await stored(MAIN)).toMatchObject({ contentHash: expect.stringMatching(TOKEN), parentHash: 'pulled' });
    expect(await standing()).toEqual({ unsent: true, accepted: 'pulled', status: 'pending', conflict: undefined });
  });
});

describe('a conflict from an account that this device has left', () => {
  const standing = async () => {
    const [note, state] = [await stored(MAIN), await syncState(MAIN)];
    return { unsent: isUnsent(note, state), accepted: acceptedTokenOf(note, state) };
  };

  it('leaves the server\'s side to be sent if that is kept, as the next account may not have it', async () => {
    await joinedVault('in conflict');
    await syncRepository.leave();
    expect(await standing()).toEqual({ unsent: true, accepted: 'main old' });
    await resolveKeepServer(MAIN);
    expect(await textOf(MAIN)).toContain('theirs');
    expect(await stored(MAIN)).toMatchObject({ needsSync: true, contentHash: 'server' });
    expect(await standing()).toEqual({ unsent: true, accepted: 'main old' });
  });

  it('makes a new token in the next account, whichever way it came to that', async () => {
    await joinedVault('in conflict');
    await syncRepository.updateMetadata({ userId: ID(902) });
    expect(await syncRepository.isJoined()).toBe(false);
    await join();
    await resolveKeepServer(MAIN);
    expect(await stored(MAIN)).toMatchObject({ contentHash: expect.stringMatching(TOKEN), parentHash: 'server', color: 'green' });
    expect(await standing()).toEqual({ unsent: true, accepted: 'main old' });
  });

  it.each<[string, () => Promise<void>]>([
    ['another key', () => joinAtOnce(SYNC_KEY.map(byte => byte ^ 1), 2, 'key-id-2')],
    ['the same key for a later generation', () => joinAtOnce(SYNC_KEY, 2, 'key-id')],
  ])('makes a new token after joining with %s without leaving first', async (_which, joinAgain) => {
    await joinedVault('in conflict');
    const transactions = vi.spyOn(getDB(), 'transaction');
    await joinAgain();
    expect(transactions).toHaveBeenCalledTimes(1);
    expect((await syncState(MAIN))?.conflictData).toMatchObject({ serverContentHash: 'server', serverAcceptedHash: 'main old' });

    await resolveKeepServer(MAIN);

    expect(await stored(MAIN)).toMatchObject({ contentHash: expect.stringMatching(TOKEN), parentHash: 'server', color: 'green' });
    expect(await standing()).toEqual({ unsent: true, accepted: 'main old' });
  });

  it('is left as it is by joining for the first time', async () => {
    await fillVault('in conflict');
    const before = await syncState(MAIN);
    await join();
    expect(await syncState(MAIN)).toStrictEqual(before);
  });

  describe('that a stored copy raises', () => {
    const fullPull = () => saveProgress({ cursor: 'end', lastFullPull: NOW });

    /** Something that happens once the copy has been read, and before the conflict is stored */
    function meanwhile(happens: () => Promise<unknown>) {
      const encryptText = cryptoService.encryptText.bind(cryptoService);
      const spy = vi.spyOn(cryptoService, 'encryptText').mockImplementationOnce(async (...args) => {
        await happens();
        return encryptText(...args);
      });
      return () => expect(spy).toHaveBeenCalled();
    }

    it('says whose it is, if nothing happens meanwhile', async () => {
      await joinedVault();
      await fullPull();
      await raiseConflictWithStoredNote(MAIN);
      expect((await syncState(MAIN))?.conflictData).toMatchObject({ serverCreatedAt: expect.any(String) });
      expect((await syncState(MAIN))?.conflictData).not.toHaveProperty('serverAcceptedHash');
    });

    it.each<[string, () => Promise<unknown>]>([
      ['leaves', () => syncRepository.leave()],
      ['leaves and joins another', async () => { await syncRepository.leave(); await joinAtOnce(SYNC_KEY, 2, 'key-id'); }],
      ['joins a later generation', () => joinAtOnce(SYNC_KEY, 2, 'key-id')],
    ])('is not with the next account\'s server, if the device %s meanwhile', async (_what, happens) => {
      await joinedVault();
      await fullPull();
      const happened = meanwhile(happens);

      await raiseConflictWithStoredNote(MAIN);

      happened();
      if (!await syncRepository.isJoined()) await joinAtOnce(SYNC_KEY, 2, 'key-id');
      expect((await syncState(MAIN))?.lastSyncStatus).toBe('conflict');
      await resolveKeepServer(MAIN);
      expect(await stored(MAIN)).toMatchObject({ contentHash: expect.stringMatching(TOKEN), needsSync: true });
    });

    it('has all of the copy, if the device joins meanwhile', async () => {
      await fillVault('clean');
      const happened = meanwhile(join);

      await raiseConflictWithStoredNote(MAIN);

      happened();
      expect((await syncState(MAIN))?.conflictData).toMatchObject({
        serverCreatedAt: expect.any(String), serverAcceptedHash: (await stored(MAIN)).contentHash,
      });
    });
  });

  it('is marked on the note, in one transaction with leaving, when all about its sync is forgotten', async () => {
    await joinedVault('in conflict');
    const transactions = vi.spyOn(getDB(), 'transaction');

    await syncRepository.clearAll();

    expect(transactions).toHaveBeenCalledTimes(1);
    expect(await syncRepository.isJoined()).toBe(false);
    expect(await syncState(MAIN)).toBeUndefined();
    expect(await standing()).toEqual({ unsent: true, accepted: 'main old' });
  });

  it('is not made of one that was never in a sealed account', async () => {
    await fillVault('in conflict');
    const before = await syncState(MAIN);
    await syncRepository.updateMetadata({ userId: ID(902) });
    expect(await syncState(MAIN)).toStrictEqual(before);
  });
});

describe('joined, the fields of a later version', () => {
  it('go with a duplicate, its files included', async () => {
    const { wasNote } = await joinedVault();
    const copy = await noteService.duplicateNote(MAIN);
    expect([copy.extra, copy.attachments[0].extra]).toEqual([wasNote(MAIN).extra, wasNote(MAIN).attachments[0].extra]);
  });

  it('do not go with a combined note, but its files keep theirs', async () => {
    const { wasNote } = await joinedVault();
    const { id } = await combineNotes(['1', '2'].map(n => ID(Number(n))));
    const { extra, attachments } = await stored(id);
    expect([extra, attachments[0].extra]).toEqual([undefined, wasNote(MAIN).attachments[0].extra]);
  });

  it('of a note stay when an old version is restored', async () => {
    const { wasNote } = await joinedVault();
    await noteService.restoreNoteVersion(MAIN, `${MAIN}:0`);
    expect((await stored(MAIN)).extra).toBe(wasNote(MAIN).extra);
  });
});

describe('joined, importing', () => {
  const importOver = (note: object, strategy: 'replace' | 'skip' = 'replace') => importNotes({
    version: '1.0', exportDate: NOW,
    notes: [{ id: MAIN, createdAt: BEFORE, modifiedAt: BEFORE, content: 'imported', tags: [], attachments: [], pinned: false, ...note }],
  } as never, strategy);

  it('over a note replaces what it holds, and keeps its chain', async () => {
    await joinedVault();
    await importOver({ color: 'red', archived: true });
    expect(await stored(MAIN)).toMatchObject({ color: 'red', archived: true, archivedAt: BEFORE, createdAt: BEFORE, attachments: [], syncedAt: BEFORE });
    expect(await textOf(MAIN)).toBe('imported');
  });

  it('what is there already records nothing', async () => {
    await joinedVault();
    await noteService.updateNote(MAIN, { attachments: [] });
    const was = await stored(MAIN);
    const { content, tags, color } = (await noteService.getNote(MAIN))!;
    const history = await versionRepository.getVersionsForNote(MAIN);
    await importOver({ content, tags, color, createdAt: was.createdAt });
    expect(await stored(MAIN)).toStrictEqual(was);
    expect(await versionRepository.getVersionsForNote(MAIN)).toEqual(history);
  });

  it('has what it replaced and what it brought in the history once, to be sent with the rest, and their files stay', async () => {
    const { wasNote } = await joinedVault('unsent');
    const before = await versionRepository.getVersionsForNote(MAIN);
    const files = await getDB().getAllKeys(STORES.ATTACHMENTS);
    const file = { id: ID(70), filename: 'in.txt', mimeType: 'text/plain', data: 'AAAA' };

    for (let i = 0; i < 3; i++) await importOver({ content: `![in](attachment:${file.id})`, attachments: [file] });

    const kept = (await versionRepository.getVersionsForNote(MAIN)).filter(({ versionKey }) => !before.some(held => held.versionKey === versionKey));
    expect(kept).toHaveLength(2);
    const [brought, replaced] = kept;
    expect(replaced).toMatchObject({ contentHash: wasNote(MAIN).contentHash, content: wasNote(MAIN).content, attachments: wasNote(MAIN).attachments });
    expect(kept.map(isOnlyHere)).toEqual([false, false]);
    // History names the first one's. The second one's are named by nothing any more
    const { attachments } = await stored(MAIN);
    expect(attachments[0].id).not.toBe(brought.attachments[0].id);
    expect((await getDB().getAllKeys(STORES.ATTACHMENTS)).sort()).toEqual([...files, brought.attachments[0].id, attachments[0].id].sort());
  });

  it('leaves alone a note that was locked meanwhile', async () => {
    await joinedVault();
    const encryptText = cryptoService.encryptText.bind(cryptoService);
    vi.spyOn(cryptoService, 'encryptText').mockImplementationOnce(async (...args) => {
      await noteService.lockNote(MAIN);
      return encryptText(...args);
    });
    expect(await importOver({})).toMatchObject({ imported: 0, skipped: 1, errors: [] });
    expect(await textOf(MAIN)).not.toBe('imported');
  });

  it('a note deleted here for good builds on the deletion, which is over', async () => {
    await joinedVault();
    await noteService.permanentlyDeleteNote(MAIN);
    const gone = (await deletion(MAIN))!;

    await importOver({}, 'skip');

    const note = await stored(MAIN);
    expect(note.hashChain).toEqual([note.contentHash, ...gone.chain!]);
    expect(note.parentHash).toBe(gone.token);
    expect(await deletion(MAIN)).toBeUndefined();
  });

  it.each(['unsent', 'sent'])('a note over its %s deletion keeps what the server accepted, however many changes follow', async state => {
    await joinedVault();
    const { contentHash: before } = await stored(MAIN);
    await noteService.permanentlyDeleteNote(MAIN);
    if (state === 'sent') await noteRepository.markDeletionsSynced([MAIN]);
    const accepted = state === 'sent' ? (await deletion(MAIN))!.token : before;
    await importOver({}, 'skip');
    expect(acceptedTokenOf(await stored(MAIN))).toBe(accepted);

    for (let i = 0; i < 55; i++) await noteService.togglePin(MAIN);

    const { hashChain } = await stored(MAIN);
    expect([hashChain!.length, hashChain!.at(-1)]).toEqual([50, accepted]);
  });
});

describe('joined, deleting for good', () => {
  it('leaves the record of a deletion alone when the note has gone already', async () => {
    await joinedVault();
    await noteService.permanentlyDeleteNote(MAIN);
    const gone = await deletion(MAIN);
    await noteService.permanentlyDeleteNote(MAIN);
    expect(await deletion(MAIN)).toEqual(gone);
  });

  it('happens whole or not at all', async () => {
    const { before } = await joinedVault();
    const put = IDBObjectStore.prototype.delete;
    vi.spyOn(IDBObjectStore.prototype, 'delete').mockImplementation(function (this: IDBObjectStore, query) {
      if (this.name === STORES.SYNC_METADATA) throw new Error('no room');
      return put.call(this, query);
    });
    await expect(noteService.permanentlyDeleteNote(MAIN)).rejects.toThrow('no room');
    vi.restoreAllMocks();
    expect(await readRows()).toEqual(before);
  });
});

describe('joined, versions', () => {
  it('that share a number are each restored by their own key', async () => {
    await joinedVault();
    const version = (await versionRepository.getByKey(`${MAIN}:0`))!;
    await getDB().put(STORES.NOTE_VERSIONS, { ...version, versionKey: ID(70), content: await encrypt('the other') });

    await noteService.restoreNoteVersion(MAIN, ID(70));
    expect(await textOf(MAIN)).toBe('the other');
    await noteService.restoreNoteVersion(MAIN, `${MAIN}:0`);
    expect(await textOf(MAIN)).toBe('first text');
  });

  it('of another device with the number of the first do not stop the note as made from being kept', async () => {
    await joinedVault();
    const theirs: NoteVersion = {
      ...(await versionRepository.getByKey(`${MAIN}:0`))!, versionKey: ID(71), noteId: FRESH, content: await encrypt('theirs'), contentHash: 'their token',
    };
    await getDB().put(STORES.NOTE_VERSIONS, theirs);
    const { contentHash, content } = await stored(FRESH);

    await noteService.updateNote(FRESH, { content: 'typed' });

    const kept = (await versionRepository.getVersionsForNote(FRESH)).filter(({ versionKey }) => versionKey !== ID(71));
    expect(kept.map(version => [version.contentHash, version.content])).toEqual([[contentHash, content]]);
    await noteService.updateNote(FRESH, { content: 'more' });
    expect(await versionRepository.getVersionsForNote(FRESH)).toHaveLength(2);
  });

  it('left over from an account do not make the note as made look like the current one', async () => {
    await joinedVault();
    const theirs = { ...(await versionRepository.getByKey(`${MAIN}:0`))!, versionKey: ID(71), noteId: FRESH, content: await encrypt('theirs') };
    await getDB().put(STORES.NOTE_VERSIONS, theirs);
    await syncRepository.leave();
    const { content } = await stored(FRESH);

    await noteService.updateNote(FRESH, { content: 'typed' });

    expect((await versionRepository.getByKey(`${FRESH}:1`))?.content).toBe(content);
    expect((await stored(FRESH)).version).toBe(2);
  });

  it('of another device with the number of one that holds the same do not get it kept twice', async () => {
    await joinedVault();
    const note = await stored(MAIN);
    const same = (await versionRepository.createVersion(note, { syncedAt: NOW, reason: 'manual-sync' }))!;
    // The first in the order of keys, and one with a later number, so that neither is the latest with this text
    await getDB().put(STORES.NOTE_VERSIONS, { ...same, versionKey: ID(72), content: await encrypt('theirs') });
    await getDB().put(STORES.NOTE_VERSIONS, { ...same, versionKey: ID(73), version: 9, content: await encrypt('later') });
    expect(await versionRepository.createVersion(note, { syncedAt: NOW, reason: 'manual-sync' })).toBeNull();
  });

  it('of another note are not restored', async () => {
    await joinedVault();
    await expect(noteService.restoreNoteVersion(ID(2), `${MAIN}:0`)).rejects.toThrow();
  });

  it('kept by the repository itself have a UUID too', async () => {
    await joinedVault();
    const kept = await versionRepository.createVersion(await stored(MAIN), { syncedAt: NOW, reason: 'manual-sync' });
    expect(kept?.versionKey).toMatch(UUID);
  });
});

describe('joined, a change to a saved search is recorded with a new token:', () => {
  const searches = async () => new Map((await savedSearchRepository.getAllStored()).map(search => [search.id, search]));

  it.each(SEARCH_CHANGES.flatMap(change => (['clean', 'unsent'] as const).map(start => ({ ...change, start }))))(
    '$name, $start', async ({ run, start, changed, makes, name }) => {
      await joinedVault(start);
      const before = await searches();

      await run();

      const after = await searches();
      for (const [id, was] of before) {
        const search = after.get(id);
        if (name === 'delete a search for good' && id === SEARCH) {
          expect(search).toBeUndefined();
          const { token, chain, ...rest } = (await deletion(id))!;
          expect(rest).toEqual({
            id, deletedAt: NOW, synced: false, kind: 'search', acceptedToken: start === 'clean' ? await legacy('search', id) : undefined,
          });
          expect(chain).toEqual([token, await legacy('search', id)]);
        } else if (changed.includes(id)) {
          const own = await legacy('search', id);
          expect(search).toMatchObject({ parentHash: own, needsSync: true, modifiedAt: NOW, version: was.version + 1, extra: was.extra });
          expect(search!.contentHash).toMatch(TOKEN);
          expect(search!.hashChain).toEqual([search!.contentHash, own]);
          expect(acceptedTokenOf(search!)).toBe(start === 'clean' ? own : null);
        } else {
          expect(search).toStrictEqual(was);
        }
      }
      const made = [...after.values()].filter(search => !before.has(search.id));
      expect(made).toHaveLength(makes ?? 0);
      for (const search of made) {
        expect(search.contentHash).toMatch(TOKEN);
        expect([search.parentHash, search.hashChain]).toEqual([null, [search.contentHash]]);
      }
    });

  it('goes on from its last token', async () => {
    await joinedVault();
    await savedSearchRepository.update(SEARCH, { name: 'one' });
    const { contentHash: one } = (await searches()).get(SEARCH)!;
    await savedSearchRepository.update(SEARCH, { name: 'two' });
    const { contentHash: two, hashChain, parentHash } = (await searches()).get(SEARCH)!;
    expect([hashChain, parentHash]).toEqual([[two, one, await legacy('search', SEARCH)], one]);
  });

  it('goes by the fields of a sealed body', async () => {
    await joinedVault();
    const others: Partial<SavedSearch> = { name: 'x', query: 'x', order: 9, createdAt: NOW, deleted: true, deletedAt: NOW };
    const counted = Object.keys(bodyFixture.fields.search).filter(field => !['id', 'modifiedAt', 'version', 'contentHash', 'hashChain'].includes(field));
    expect(counted).toEqual(Object.keys(others));
    for (const [field, value] of Object.entries(others)) {
      const { contentHash } = (await searches()).get(SEARCH)!;
      await savedSearchRepository.update(SEARCH, { [field]: value });
      expect((await searches()).get(SEARCH)!.contentHash, field).not.toBe(contentHash);
    }
  });

  it('is not an old one being encrypted', async () => {
    await joinedVault();
    await getDB().put(STORES.SAVED_SEARCHES, { ...(await searches()).get(SEARCH)!, name: 'plain' });
    const was = (await searches()).get(SEARCH)!;

    expect(await savedSearchRepository.encryptLegacyRows()).toBe(1);

    const now = (await searches()).get(SEARCH)!;
    expect(now).toStrictEqual({ ...was, name: now.name });
    expect((await savedSearchRepository.getById(SEARCH))?.name).toBe('plain');
  });
});

it.each<[string, Partial<SavedSearch>, string]>([
  ['in its name', { name: 'mine' }, 'mine'],
  ['in nothing but its place', { order: 7 }, 'plain'],
])('an old search edited %s while it is being encrypted keeps the edit, and is encrypted', async (_what, updates, name) => {
  await joinedVault();
  await getDB().put(STORES.SAVED_SEARCHES, { ...(await savedSearchRepository.getStoredById(SEARCH))!, name: 'plain', query: 'cat' });
  const encryptText = cryptoService.encryptText.bind(cryptoService);
  vi.spyOn(cryptoService, 'encryptText').mockImplementationOnce(async (...args) => {
    await savedSearchRepository.update(SEARCH, updates);
    return encryptText(...args);
  });

  expect(await savedSearchRepository.encryptLegacyRows()).toBe(1);

  const row = (await savedSearchRepository.getStoredById(SEARCH))!;
  for (const field of [row.name, row.query]) expect(field).toMatch(/^\{"ciphertext"/);
  expect(await savedSearchRepository.getById(SEARCH)).toMatchObject({ query: 'cat', order: 1, ...updates, name });
});

it('an old search deleted while it is being encrypted stays gone', async () => {
  await joinedVault();
  await getDB().put(STORES.SAVED_SEARCHES, { ...(await savedSearchRepository.getStoredById(SEARCH))!, name: 'plain' });
  const encryptText = cryptoService.encryptText.bind(cryptoService);
  vi.spyOn(cryptoService, 'encryptText').mockImplementationOnce(async (...args) => {
    await savedSearchRepository.permanentDelete(SEARCH);
    return encryptText(...args);
  });
  expect(await savedSearchRepository.encryptLegacyRows()).toBe(0);
  expect(await savedSearchRepository.getStoredById(SEARCH)).toBeUndefined();
});

describe('the code', () => {
  const STORE = String.raw`(?:STORES\.(?:NOTES|SAVED_SEARCHES)|'(?:notes|saved_searches)')`;
  /** A store of notes or searches with anything but a read done to it at once, one kept in a variable included */
  const USES = [
    String.raw`objectStore\(${STORE}\)(?!\s*(?:\.index\([^)]*\)\s*)?\.(?:get|getAll|getKey|getAllKeys|count)\()(?:\s*\.\w+)?`,
    String.raw`\.(?:put|add|delete|clear)\(\s*${STORE}`,
    String.raw`\.transaction\([^)]*${STORE}[^)]*'readwrite'`,
    String.raw`\bnoteRepository\s*\.(?:create|update|delete|amend|amendWithSyncState|replaceIfUnchanged|createUnlessDeleted|deleteUnlessUnsent|holdUnlessUnsent)\b`,
    String.raw`\bsavedSearchRepository\s*\.(?:putStored|markSynced)\b`,
    // Of whatever store, as its name can be far from here
    String.raw`\b\w*[cC]ursor(?:\.value)?\s*[?!]?\.(?:update|delete)\(`,
  ].join('|');

  const repeat = (use: string, times: number) => Array<string>(times).fill(use);
  /** Every place that writes a note or a search, apart from recordChange.ts, and why it is no change to record */
  const NOT_CHANGES: Record<string, string[]> = {
    // Restoring a backup into a new vault
    'backupService.ts': [...repeat('.put(STORES.NOTES', 2), ...repeat('.put(STORES.SAVED_SEARCHES', 2)],
    // Upgrading the database
    'db.ts': ['notesCursor.update(', ...repeat('objectStore(STORES.NOTES)', 3)],
    // Deletions, on leaving an account, and a note's sync state. The notes are marked unsent
    // when that goes with their conflict
    'syncRepository.ts': ['cursor.delete(', 'cursor.update(', 'objectStore(STORES.NOTES)'],
    // create, delete and update, which nothing in the app calls. The rest is for the callers
    // below: createUnlessDeleted, deleteUnlessUnsent (twice), and in amend, amendWithSyncState,
    // replaceIfUnchanged and holdUnlessUnsent
    'noteRepository.ts': [
      '.add(STORES.NOTES', '.delete(STORES.NOTES', '.put(STORES.NOTES',
      'objectStore(STORES.NOTES).add', 'objectStore(STORES.NOTES).delete', ...repeat('objectStore(STORES.NOTES).put', 5),
    ],
    // When this device first found a note in the bin, which only it keeps
    'noteService.ts': ['noteRepository.amend'],
    // A copy of a note that can't be moved under its own id, as the server has it. It is new here, and unsent
    'sealedMove.ts': ['objectStore(STORES.NOTES).put'],
    // putStored and markSynced, called below, and encrypting an old row
    'savedSearchRepository.ts': [...repeat('.put(STORES.SAVED_SEARCHES', 2), 'objectStore(STORES.SAVED_SEARCHES).put'],
    // What the server of a sealed account has: putNote, putSearch, removeNote and removeSearch. The rest reads
    'sealedState.ts': [
      'objectStore(STORES.NOTES).delete', 'objectStore(STORES.NOTES).put',
      'objectStore(STORES.SAVED_SEARCHES).delete', 'objectStore(STORES.SAVED_SEARCHES).put',
    ],
    // What a server of version 1 sent, and that it took what was pushed
    'syncService.ts': [
      ...repeat('noteRepository.amendWithSyncState', 2), 'noteRepository.createUnlessDeleted', 'noteRepository.deleteUnlessUnsent',
      'noteRepository.holdUnlessUnsent', 'noteRepository.replaceIfUnchanged',
      'savedSearchRepository.markSynced', 'savedSearchRepository.putStored',
    ],
  };

  it('writes a note or a search in no place that this list lacks', () => {
    const sources = import.meta.glob<string>(
      ['../../**/*.ts', '../../**/*.svelte', '!../../**/*.test.ts', '!../../test/**'],
      { query: '?raw', import: 'default', eager: true }
    );
    expect(Object.keys(sources).length).toBeGreaterThan(100);

    const found: Record<string, string[]> = {};
    for (const [path, source] of Object.entries(sources)) {
      const uses = [...source.matchAll(new RegExp(USES, 'g'))].map(([use]) => use.replace(/\s+/g, ''));
      const file = path.split('/').at(-1)!;
      if (uses.length > 0) found[file] = [...(found[file] ?? []), ...uses].sort();
    }

    expect(found['recordChange.ts']).toBeDefined();
    delete found['recordChange.ts'];
    expect(found).toEqual(NOT_CHANGES);
  });
});
