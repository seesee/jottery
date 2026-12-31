/**
 * What the vault keeps for sealed sync: the upgrade that makes room for it, joining and
 * leaving, and what must never be in a backup or an export. Nothing in the app joins yet
 * (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';

// The message key is what matters here, not its translation
vi.mock('svelte-i18n', async importOriginal => ({
  ...await importOriginal<object>(),
  _: { subscribe: (run: (format: (key: string) => string) => void) => { run(key => key); return () => undefined; } },
}));

import { CompactEncrypt, compactDecrypt } from 'jose';
import pako from 'pako';
import {
  createBackup, createBatchedBackup, restoreFromBackup as restoreBackupData, type BackupData, type BackupDataV3,
  type BackupVersion,
} from './backupService';
import { resolveKeepMine, getConflicts, getConflictInfo, storeConflict } from './conflictService';
import { cryptoService, decryptExtra, encryptExtra } from './crypto';
import { clearAllStores, closeDB, deleteDB, getDB, initDB, STORES } from './db';
import { exportAllNotes } from './exportService';
import {
  changePassword, deleteAllLocalData, initialize, lock, onboardFromServer, restoreFromBackup, unlock,
} from './initService';
import { authService } from './authService';
import { keyManager } from './keyManager';
import { noteRepository } from './noteRepository';
import { noteService } from './noteService';
import { savedSearchRepository } from './savedSearchRepository';
import { acceptedTokenOf, heldKey, isUnsent, lostUploadsKey, sentKey, syncRepository, unverifiedKey } from './syncRepository';
import { syncService } from './syncService';
import { versionRepository } from './versionRepository';
import { closeVaultsV9, openVaultV10, openVaultV7, openVaultV9 } from '../../test/vaultV9';
import { createTestNote } from '../../test/db-utils';
import { getSent, putSealed, saveProgress } from '../../test/sealedRecords';
import { KEY_ID, OTHER_PASSWORD, OTHER_SERVER, OTHER_SYNC_KEY as OTHER_KEY, PASSWORD, SERVER, SYNC_KEY } from '../../test/secrets';
import { ApplicationLockedError, CryptoError } from '../errors';
import type { ConflictData, Note, NoteSyncMetadata, NoteVersion, SavedSearch, SealedDevice } from '../types';

const NOW = '2026-12-01T10:00:00.000Z';
const EARLIER = '2026-11-01T10:00:00.000Z';
const ID = (n: number) => `a0000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const ACCOUNT = { syncEnabled: true, syncEndpoint: SERVER, userId: ID(900), apiKey: 'encrypted', clientId: ID(901) };

const version = (noteId: string, number: number, more: Partial<NoteVersion> = {}): NoteVersion => ({
  versionKey: `${noteId}:${number}`, noteId, version: number, createdAt: NOW, syncedAt: NOW,
  content: `text ${number}`, tags: [], attachments: [], reason: 'manual-sync', ...more,
});

async function wipe(): Promise<void> {
  keyManager.clearMasterKey();
  closeVaultsV9();
  closeDB();
  await deleteDB();
}

afterEach(async () => {
  vi.restoreAllMocks();
  await wipe();
});

describe('opening a vault of version 9', () => {
  const conflictData: ConflictData = {
    noteId: ID(3), serverContent: 'theirs', serverTags: ['tag'], serverModifiedAt: NOW, serverVersion: 4,
    serverAttachments: [], serverPinned: true, detectedAt: NOW, serverContentHash: 'server', serverHashChain: ['server', 'old'],
  };
  const hashed = { contentHash: 'h2', parentHash: 'h1', hashChain: ['h2', 'h1'], syncedAt: EARLIER };
  const notes: Note[] = [
    createTestNote({ id: ID(1), createdAt: EARLIER, modifiedAt: EARLIER, ...hashed, needsSync: false }),
    createTestNote({ id: ID(2), createdAt: EARLIER, modifiedAt: NOW, ...hashed, needsSync: true, serverHash: 'h1' }),
    createTestNote({ id: ID(3), createdAt: EARLIER, modifiedAt: NOW, ...hashed, needsSync: false }),
    createTestNote({ id: ID(4), createdAt: EARLIER, modifiedAt: NOW, ...hashed, deleted: true, deletedAt: NOW, needsSync: true, serverHash: 'h2', binnedAt: NOW }),
    createTestNote({ id: ID(5), createdAt: EARLIER, modifiedAt: NOW, ...hashed, deleted: true, deletedAt: NOW, needsSync: false, deletionHeld: true }),
    createTestNote({ id: ID(6), createdAt: EARLIER, modifiedAt: EARLIER }), // from before there were hashes, or a server
  ];
  const versions = [version(ID(1), 1), version(ID(1), 2), version(ID(2), 1), version(ID(5), 1, { contentHash: 'h1', parentHash: null })];
  const searches: SavedSearch[] = [
    { id: ID(20), name: 'name', query: '#work', order: 1, createdAt: EARLIER, modifiedAt: EARLIER, syncedAt: NOW, deleted: false, version: 3, needsSync: false },
    { id: ID(21), name: 'gone', query: 'dog', order: 2, createdAt: EARLIER, modifiedAt: NOW, deleted: true, deletedAt: NOW, version: 2, needsSync: true },
  ];
  const deletions = [
    { id: ID(30), deletedAt: EARLIER, synced: true },
    { id: ID(31), deletedAt: NOW, synced: false },
  ];
  const syncState: Record<string, unknown> = {
    metadata: { ...ACCOUNT, lastSyncAt: NOW, pullCursor: 'v1-cursor', cursorFullPullDone: true },
    [`note:${ID(1)}`]: { noteId: ID(1), syncedAt: NOW, syncHash: '', serverVersion: 1, lastSyncStatus: 'synced', uploadedAttachmentIds: [ID(40)] },
    [`note:${ID(3)}`]: { noteId: ID(3), syncedAt: NOW, syncHash: '', serverVersion: 1, lastSyncStatus: 'conflict', conflictData },
  };

  /** Of a device that has joined, as version 10 stored it */
  const sealed: Record<string, unknown> = {
    device: { wrappedSyncKey: '{"iv":"i","ciphertext":"c"}', generation: 3, keyId: KEY_ID, cursor: 'v2-cursor', lastFullPull: EARLIER, unverifiedMore: 2 },
    [unverifiedKey('note', ID(1))]: { kind: 'note', id: ID(1), rev: 'rev', reason: 'unreadable' },
    [heldKey('file', ID(40))]: { kind: 'file', id: ID(40), reason: 'too_large', at: NOW },
    [lostUploadsKey(ID(41))]: { lost: 2 },
    [sentKey('version', `${ID(1)}:1`)]: { sent: true },
  };
  const single: Record<'thumbnails' | 'settings' | 'encryption', [key: string, row: unknown]> = {
    thumbnails: [ID(40), new Uint8Array([4]).buffer],
    settings: ['user-settings', { language: 'en-GB', autoLockTimeout: 5 }],
    encryption: ['metadata', { createdAt: EARLIER, algorithm: 'AES-256-GCM', envelopeVersion: 1, deviceSalt: 'c2FsdA==', localWrappedMaster: '{}' }],
  };

  async function fill({ synced = true, joined = false } = {}): Promise<void> {
    const db = await (joined ? openVaultV10() : openVaultV9());
    if (joined) for (const [key, row] of Object.entries(sealed)) await db.put('sealed_sync', row, key);
    if (synced) for (const [store, [key, row]] of Object.entries(single)) await db.put(store, row, key);
    for (const note of notes) await db.put('notes', note);
    for (const row of versions) await db.put('note_versions', row);
    for (const row of searches) await db.put('saved_searches', row);
    for (const row of deletions) await db.put('deletions', row);
    await db.put('attachments', new Uint8Array([1, 2, 3]).buffer, ID(40));
    if (synced) for (const [key, row] of Object.entries(syncState)) await db.put('sync_metadata', row, key);
    db.close();
  }

  it.each([[9, false], [10, true]])('or %i keeps every row of every store as it was, while locked', async (_version, joined) => {
    await fill({ joined });

    const db = await initDB();

    expect(db.version).toBe(11);
    for (const [store, [key, row]] of Object.entries(single)) {
      expect(await db.getAllKeys(store as 'settings')).toEqual([key]);
      expect(await db.get(store as 'settings', key)).toStrictEqual(row);
    }
    expect(await db.getAllKeys(STORES.SEALED_SYNC)).toEqual(joined ? Object.keys(sealed).sort() : []);
    if (joined) for (const [key, row] of Object.entries(sealed)) expect(await db.get(STORES.SEALED_SYNC, key)).toStrictEqual(row);
    // What is new has nothing in it
    expect([await db.count(STORES.SEEN_ACCOUNTS), await db.count(STORES.SEALED_MOVE)]).toEqual([0, 0]);
    expect(await db.getAll(STORES.NOTES)).toStrictEqual(notes);
    expect(await db.getAll(STORES.NOTE_VERSIONS)).toStrictEqual(versions);
    expect(await db.getAll(STORES.SAVED_SEARCHES)).toStrictEqual(searches);
    expect(await db.getAll(STORES.DELETIONS)).toStrictEqual(deletions);
    expect(new Uint8Array((await db.get(STORES.ATTACHMENTS, ID(40)))!)).toEqual(new Uint8Array([1, 2, 3]));
    for (const [key, row] of Object.entries(syncState)) {
      expect(await db.get(STORES.SYNC_METADATA, key)).toStrictEqual(row);
    }
    expect(await getConflicts()).toEqual([ID(3)]);
  });

  it('has not joined, and holds nothing for a joined device', async () => {
    await fill();
    await initDB();

    expect(await syncRepository.isJoined()).toBe(false);
    expect(await syncRepository.getSealedDevice()).toBeNull();
    expect(await syncRepository.getSyncKey()).toBeNull();
    expect(await syncRepository.getUnverified()).toEqual([]);
    expect(await syncRepository.getHeldBack()).toEqual([]);
    expect(await getSent('version')).toEqual(new Set());
    expect(await getSent('file')).toEqual(new Set());
    for (const note of await noteRepository.getAll()) {
      expect([!!note.onlyBinned, !!note.deletionHeld, note.extra]).toEqual([false, note.id === ID(5), undefined]);
    }
  });

  it('opens a vault that has never had a server', async () => {
    await fill({ synced: false });
    await initDB();

    expect(await syncRepository.getMetadata()).toBeNull();
    expect(await syncRepository.isJoined()).toBe(false);
    expect(await noteRepository.getAll()).toStrictEqual(notes);
  });

  it('has joined still, in version 10, and isn\'t about to', async () => {
    await fill({ joined: true });
    await initDB();

    const { wrappedSyncKey: _key, ...device } = sealed.device as SealedDevice;
    expect(await syncRepository.getSealedDevice()).toStrictEqual(device);
    expect(device.joinStage).toBeUndefined();
    expect(await syncRepository.getUnverified()).toEqual([sealed[unverifiedKey('note', ID(1))]]);
    expect(await getSent('version')).toEqual(new Set([`${ID(1)}:1`]));
  });

  it.each([[9, false], [10, true]])('or %i reads and writes no note, version or search', async (_version, joined) => {
    await fill({ joined });
    const touched = [
      ...(['get', 'getAll', 'put', 'add', 'openCursor', 'clear'] as const).map(method => vi.spyOn(IDBObjectStore.prototype, method)),
      vi.spyOn(IDBCursor.prototype, 'update'),
    ];

    await initDB();

    for (const method of touched) expect(method).not.toHaveBeenCalled();
  });

  it.each([[9, 'sealed_sync'], [9, 'seen_accounts'], [9, 'sealed_move'], [10, 'seen_accounts'], [10, 'sealed_move']])(
    'or %i changes nothing if it is interrupted at %s', async (from, at) => {
      await fill({ joined: from === 10 });
      const create = IDBDatabase.prototype.createObjectStore;
      const failing = vi.spyOn(IDBDatabase.prototype, 'createObjectStore').mockImplementation(function (this: IDBDatabase, name, options) {
        if (name === at) throw new Error('stopped');
        return create.call(this, name, options);
      });

      await expect(initDB()).rejects.toThrow();
      failing.mockRestore();

      const old = await (from === 10 ? openVaultV10() : openVaultV9());
      expect(old.version).toBe(from);
      expect([...old.objectStoreNames].filter(name => name.startsWith('se')).sort()).toEqual(from === 10 ? ['sealed_sync', 'settings'] : ['settings']);
      expect(old.transaction('note_versions').store.index('noteId-version').unique).toBe(from === 9);
      expect(await old.getAll('notes')).toStrictEqual(notes);
      old.close();
      expect((await initDB()).version).toBe(11);
    });

  describe('or of version 7', () => {
    const old = notes.map(({ archived: _archived, ...note }) => note);

    async function fillV7(): Promise<void> {
      const db = await openVaultV7();
      for (const note of old) await db.put('notes', note);
      for (const row of versions) await db.put('note_versions', row);
      for (const [key, row] of Object.entries(syncState)) await db.put('sync_metadata', row, key);
      db.close();
    }

    it('goes through every step, and can leave an account afterwards', async () => {
      await fillV7();

      const db = await initDB();

      expect([...db.objectStoreNames].sort()).toEqual(Object.values(STORES).sort());
      expect(await noteRepository.getAll()).toEqual(old.map(note => ({ ...note, archived: false })));
      expect(await versionRepository.getAll()).toStrictEqual(versions);
      await syncRepository.updateMetadata({ userId: ID(902) });
      expect((await syncRepository.getMetadata())?.pullCursor).toBeUndefined();
    });

    it.each<[string, () => { mockRestore(): void }]>([
      ['a store can\'t be made', () => {
        const create = IDBDatabase.prototype.createObjectStore;
        return vi.spyOn(IDBDatabase.prototype, 'createObjectStore').mockImplementation(function (this: IDBDatabase, name, options) {
          if (name === 'deletions') throw new Error('stopped');
          return create.call(this, name, options);
        });
      }],
      ['a note can\'t be written', () => vi.spyOn(IDBCursor.prototype, 'update').mockImplementation(() => { throw new Error('stopped'); })],
    ])('stays at version 7 if %s in an older step, and opens the next time', async (_what, fail) => {
      await fillV7();
      const failing = fail();
      await expect(initDB()).rejects.toThrow();
      failing.mockRestore();

      const untouched = await openVaultV7();
      expect(untouched.version).toBe(7);
      expect(await untouched.getAll('notes')).toStrictEqual(old);
      untouched.close();
      expect((await initDB()).version).toBe(11);
      expect(await noteRepository.getAll()).toHaveLength(notes.length);
    });
  });

  it('puts back the store for deletions, if a failed upgrade to version 9 once left it out', async () => {
    const db = await openVaultV7();
    db.close();
    const broken = await new Promise<IDBDatabase>(resolve => {
      const request = indexedDB.open('jottery', 9);
      request.onsuccess = () => resolve(request.result);
    });
    broken.close();

    await initDB();

    await syncRepository.updateMetadata({ userId: ID(902) });
    expect(await getDB().getAllFromIndex(STORES.DELETIONS, 'synced')).toEqual([]);
  });

  it('settles a conflict that version 9 stored', async () => {
    await initDB();
    await initialize(PASSWORD);
    const mine = await noteService.createNote('mine');
    const note = (await noteRepository.getById(mine.id))!;
    const encryption = await getDB().get(STORES.ENCRYPTION, 'metadata');
    const conflict = { ...conflictData, noteId: note.id, serverContent: await encrypted('theirs'), serverTags: [] };
    closeDB();
    await deleteDB();
    const db = await openVaultV9();
    await db.put('encryption', encryption, 'metadata');
    await db.put('notes', { ...note, needsSync: false, syncedAt: EARLIER });
    await db.put('sync_metadata', { noteId: note.id, syncedAt: NOW, syncHash: '', serverVersion: 1, lastSyncStatus: 'conflict', conflictData: conflict }, `note:${note.id}`);
    db.close();

    await initDB();
    expect((await getConflictInfo(note.id))?.serverContent).toBe('theirs');
    await resolveKeepMine(note.id);

    expect(await getConflicts()).toEqual([]);
    expect((await noteRepository.getById(note.id))?.hashChain?.slice(1)).toEqual(['server', 'server', 'old']);
    expect((await versionRepository.getVersionsForNote(note.id))[0].content).toBe(conflict.serverContent);
  });

  describe('with another tab open on version 9', () => {
    it('goes ahead when that tab makes way, as it does when asked', async () => {
      await fill();
      const asked = vi.fn();
      await openVaultV9('jottery', db => { asked(); db.close(); });

      expect((await initDB()).version).toBe(11);
      expect(asked).toHaveBeenCalledOnce();
    });

    it('waits for a tab that does not, and then goes ahead', async () => {
      await fill();
      let told!: () => void;
      const wasTold = new Promise<void>(resolve => { told = resolve; });
      const old = await openVaultV9('jottery', () => told());
      let opened = false;

      const opening = initDB().then(db => { opened = true; return db; });
      await wasTold;
      expect(opened).toBe(false);
      expect(await old.getAll('notes')).toStrictEqual(notes);
      old.close();

      expect((await opening).version).toBe(11);
      expect(await noteRepository.getAll()).toStrictEqual(notes);
    });
  });
});

/** Encrypt under the local key, as content is */
async function encrypted(text: string): Promise<string> {
  return JSON.stringify(await cryptoService.encryptText(text, keyManager.getMasterKey()!.key));
}

describe('versions with one number', () => {
  beforeEach(async () => { await initDB(); });

  const first = version(ID(1), 3, { versionKey: ID(103), createdAt: EARLIER, content: 'first' });
  const second = version(ID(1), 3, { versionKey: ID(102), createdAt: NOW, content: 'second' });
  const twin = version(ID(1), 3, { versionKey: ID(101), createdAt: NOW, content: 'twin' });

  it('are both stored, and listed newest first whatever order they came in', async () => {
    for (const order of [[first, second, twin], [twin, second, first]]) {
      await getDB().clear(STORES.NOTE_VERSIONS);
      for (const row of [...order, version(ID(1), 2), version(ID(1), 4), version(ID(2), 3)]) {
        await getDB().add(STORES.NOTE_VERSIONS, row);
      }

      const listed = await versionRepository.getVersionsForNote(ID(1));
      expect(listed.map(row => row.content)).toEqual(['text 4', 'twin', 'second', 'first', 'text 2']);
      expect((await versionRepository.getLatestVersion(ID(1)))?.version).toBe(4);
      expect((await versionRepository.getVersion(ID(1), 3))?.content).toBe('twin');
    }
  });

  it('are found by number under a key that does not hold it', async () => {
    await getDB().add(STORES.NOTE_VERSIONS, first);
    expect((await versionRepository.getVersion(ID(1), 3))?.content).toBe('first');
    expect(await versionRepository.getVersion(ID(1), 4)).toBeNull();
  });
});

describe('a device that joins', () => {
  beforeEach(async () => {
    await initDB();
    await initialize(PASSWORD);
    await syncRepository.updateMetadata({ ...ACCOUNT, lastSyncAt: NOW, pullCursor: 'v1-cursor' });
  });

  /** Joined, with something in every place that belongs to the account */
  async function joinAndSync(): Promise<void> {
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);
    await saveProgress({ cursor: 'v2-cursor', lastFullPull: NOW });
    await putSealed({
      [unverifiedKey('note', ID(1))]: { kind: 'note', id: ID(1), rev: 'rev', reason: 'unreadable' },
      [heldKey('file', ID(2))]: { kind: 'file', id: ID(2), reason: 'too_large', at: NOW },
      [lostUploadsKey(ID(9))]: { lost: 2 },
      [sentKey('version', ID(3))]: { sent: true },
      [sentKey('file', ID(4))]: { sent: true },
    });
    await getDB().put(STORES.DELETIONS, { id: ID(5), deletedAt: NOW, synced: true, kind: 'note', token: 'a', chain: ['a'] });
    await getDB().put(STORES.DELETIONS, { id: ID(6), deletedAt: NOW, synced: false, kind: 'note', token: 'b', chain: ['b', 'c'] });
  }

  async function expectLeft(): Promise<void> {
    expect(await syncRepository.isJoined()).toBe(false);
    expect(await syncRepository.getSyncKey()).toBeNull();
    expect(await getDB().getAll(STORES.SEALED_SYNC)).toEqual([]);
    // What was still to be sent waits for the next server, as it always has
    expect(await getDB().getAll(STORES.DELETIONS)).toEqual([
      { id: ID(6), deletedAt: NOW, synced: false, kind: 'note', token: 'b', chain: ['b', 'c'] },
    ]);
  }

  it('gets its sync key back, and has no cursor yet', async () => {
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);

    expect(await syncRepository.isJoined()).toBe(true);
    expect(await syncRepository.getSealedDevice()).toEqual({ generation: 3, keyId: KEY_ID });
    expect(await syncRepository.getSyncKey()).toEqual(SYNC_KEY);
  });

  it('keeps today\'s sync state', async () => {
    const before = await syncRepository.getMetadata();
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);
    expect(await syncRepository.getMetadata()).toEqual(before);
  });

  it('is still joined while locked, but the sync key can\'t be read', async () => {
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);
    lock();

    expect(await syncRepository.isJoined()).toBe(true);
    await expect(syncRepository.getSyncKey()).rejects.toBeInstanceOf(ApplicationLockedError);
    await unlock(PASSWORD);
    expect(await syncRepository.getSyncKey()).toEqual(SYNC_KEY);
  });

  it('can\'t join while locked', async () => {
    lock();
    await expect(syncRepository.join(SYNC_KEY, 3, KEY_ID)).rejects.toBeInstanceOf(ApplicationLockedError);
    expect(await syncRepository.isJoined()).toBe(false);
  });

  it('stores the sync key only encrypted, and no other key opens it', async () => {
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);

    const stored = JSON.stringify(await everythingStored());
    for (const form of formsOf(SYNC_KEY)) expect(stored).not.toContain(form);

    const wrong = await crypto.subtle.importKey('raw', OTHER_KEY, 'AES-GCM', true, ['encrypt', 'decrypt']);
    keyManager.setMasterKey({ key: wrong, keyBytes: new Uint8Array(OTHER_KEY), derivedAt: 0 });
    const failure = await syncRepository.getSyncKey().catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(CryptoError);
    for (const form of formsOf(SYNC_KEY)) expect(String((failure as Error).message)).not.toContain(form);
  });

  it('still opens the sync key after a change of password', async () => {
    await syncRepository.updateMetadata({ syncEnabled: false });
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);

    await changePassword(PASSWORD, OTHER_PASSWORD);
    lock();
    await unlock(OTHER_PASSWORD);

    expect(await syncRepository.getSyncKey()).toEqual(SYNC_KEY);
  });

  it('starts afresh when it joins a later generation', async () => {
    await joinAndSync();
    await syncRepository.join(OTHER_KEY, 4, 'another-key-id');

    expect(await syncRepository.getSealedDevice()).toEqual({ generation: 4, keyId: 'another-key-id' });
    expect(await syncRepository.getSyncKey()).toEqual(OTHER_KEY);
    expect(await getSent('file')).toEqual(new Set());
    expect(await syncRepository.getUnverified()).toEqual([]);
    expect(await syncRepository.getHeldBack()).toEqual([]);
    // What it deleted is still deleted
    expect(await getDB().count(STORES.DELETIONS)).toBe(2);
  });

  it('remembers how far it got, what it couldn\'t verify, what is held back and what was sent', async () => {
    await joinAndSync();

    expect(await syncRepository.getSealedDevice()).toEqual({ generation: 3, keyId: KEY_ID, cursor: 'v2-cursor', lastFullPull: NOW });
    await saveProgress({ cursor: 'next' });
    expect(await syncRepository.getSealedDevice()).toMatchObject({ cursor: 'next', lastFullPull: NOW });
    expect(await syncRepository.getSyncKey()).toEqual(SYNC_KEY);

    expect(await syncRepository.getUnverified()).toEqual([{ kind: 'note', id: ID(1), rev: 'rev', reason: 'unreadable' }]);
    expect(await syncRepository.getHeldBack()).toEqual([{ kind: 'file', id: ID(2), reason: 'too_large', at: NOW }]);
    expect(await syncRepository.getLostUploads()).toEqual([ID(9)]);
    expect(await getSent('file')).toEqual(new Set([ID(4)]));
    expect(await getSent('version')).toEqual(new Set([ID(3)]));
  });

  it('forgets that a version was sent when the version goes', async () => {
    await syncRepository.join(SYNC_KEY, 3, KEY_ID);
    const [kept, permanentlyDeleted, deletedElsewhere] = [10, 11, 12].map(n => createTestNote({ id: ID(n), syncedAt: NOW, needsSync: false }));
    for (const note of [kept, permanentlyDeleted, deletedElsewhere]) {
      await noteRepository.create(note);
      await getDB().put(STORES.NOTE_VERSIONS, version(note.id, 1));
      await putSealed({ [sentKey('version', `${note.id}:1`)]: { sent: true } });
    }

    await noteService.permanentlyDeleteNote(permanentlyDeleted.id);
    await noteRepository.deleteUnlessUnsent(deletedElsewhere.id, NOW);

    expect(await getSent('version')).toEqual(new Set([`${kept.id}:1`]));
  });

  describe('leaves', () => {
    const ways: Array<[string, () => Promise<unknown>]> = [
      ['when told to', () => syncRepository.leave()],
      ['on disconnecting', () => {
        vi.spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('offline'));
        return syncService.disconnect();
      }],
      ['on a change of server', () => syncRepository.updateMetadata({ syncEndpoint: OTHER_SERVER })],
      ['on a change of account', () => syncRepository.updateMetadata({ userId: ID(902) })],
    ];

    it.each(ways)('%s, and keeps the notes, their hashes and their history', async (_way, leave) => {
      const { id } = await noteService.createNote('kept');
      const extra = await encryptExtra({ mood: 'calm' }, keyManager.getMasterKey()!.key);
      await noteRepository.amend(id, note => Object.assign(note, { extra, onlyBinned: true, serverHash: 's', hashChain: ['x', 's'] }));
      await getDB().put(STORES.NOTE_VERSIONS, version(id, 1, { versionKey: ID(3) }));
      await savedSearchRepository.create('name', 'query');
      await joinAndSync();
      const kept = async () => [
        await noteRepository.getAll(), await versionRepository.getAll(), await savedSearchRepository.getAllStored(),
      ];
      const before = await kept();

      await leave();

      await expectLeft();
      expect(await kept()).toStrictEqual(before);
    });

    it('and the cursor of the other account goes in the same step', async () => {
      await joinAndSync();
      const put = vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(() => { throw new Error('stopped'); });
      await expect(syncRepository.updateMetadata({ userId: ID(902) })).rejects.toThrow('stopped');
      put.mockRestore();

      expect(await syncRepository.isJoined()).toBe(true);
      expect((await syncRepository.getMetadata())?.pullCursor).toBe('v1-cursor');
      expect(await getDB().count(STORES.DELETIONS)).toBe(2);
    });

    it('but not when the same account is confirmed, or sync is switched off', async () => {
      await joinAndSync();
      await syncRepository.updateMetadata({ syncEndpoint: ACCOUNT.syncEndpoint, userId: ACCOUNT.userId });
      await syncRepository.updateMetadata({ syncEnabled: false, lastSyncAt: NOW });
      expect(await syncRepository.isJoined()).toBe(true);
    });

    it('when it takes a key from today\'s kind of server, as the local key may change', async () => {
      await joinAndSync();
      const wrapping = await cryptoService.deriveWrappingKey(PASSWORD, ACCOUNT.userId);
      vi.spyOn(authService, 'getWrappedKey').mockResolvedValue({
        blob: JSON.stringify(await cryptoService.wrapMasterKey(wrapping, OTHER_KEY)), kdfVersion: 1, kdfIterations: 1_000_000, updatedAt: NOW,
      });

      await onboardFromServer(PASSWORD, ACCOUNT.syncEndpoint, ACCOUNT.userId, 'key');

      await expectLeft();
    });

    it('when the vault is wiped', async () => {
      await joinAndSync();
      await clearAllStores();
      expect(await syncRepository.isJoined()).toBe(false);

      await syncRepository.join(SYNC_KEY, 3, KEY_ID).catch(() => undefined);
      await deleteAllLocalData();
      await initDB();
      expect(await syncRepository.isJoined()).toBe(false);
    });
  });

  it('doesn\'t change what disconnecting does to deletions if it never joined', async () => {
    const rows = [{ id: ID(5), deletedAt: NOW, synced: true }, { id: ID(6), deletedAt: NOW, synced: false }];
    for (const row of rows) await getDB().put(STORES.DELETIONS, row);

    await syncRepository.clearAll();

    expect(await syncRepository.getMetadata()).toBeNull();
    expect(await getDB().getAll(STORES.DELETIONS)).toStrictEqual(rows);
  });

  it('never sends the deletion of a search as that of a note', async () => {
    await getDB().put(STORES.DELETIONS, { id: ID(5), deletedAt: NOW, synced: false, kind: 'search', token: 'a', chain: ['a'] });
    await getDB().put(STORES.DELETIONS, { id: ID(6), deletedAt: NOW, synced: false, kind: 'note', token: 'b', chain: ['b'] });

    expect(await noteRepository.getPendingDeletions()).toEqual([{ id: ID(6), deletedAt: NOW }]);
  });

  describe('and is backed up', () => {
    const formats: Array<[string, () => Promise<BackupData>]> = [['version 3', createBatchedBackup], ['version 2', createBackup]];

    it.each(formats)('leaves the sync key and all it says about the account out of %s, and restores as not joined', async (_name, create) => {
      const { id } = await noteService.createNote('kept');
      const extra = await encryptExtra({ mood: 'calm' }, keyManager.getMasterKey()!.key);
      await noteRepository.amend(id, note => Object.assign(note, { extra, onlyBinned: true, deletionHeld: true, serverHash: 's' }));
      await getDB().put(STORES.NOTE_VERSIONS, version(id, 1, { extra }));
      const search = await savedSearchRepository.create('name', 'query');
      await savedSearchRepository.putStored({ ...(await savedSearchRepository.getStoredById(search.id))!, extra, contentHash: 'c', hashChain: ['c'], serverHash: 'c' });
      await joinAndSync();
      const records = async () => [
        await noteRepository.getAll(), await versionRepository.getAll(), await savedSearchRepository.getAllStored(),
      ];
      const before = await records();
      const { wrappedSyncKey } = (await getDB().get(STORES.SEALED_SYNC, 'device')) as { wrappedSyncKey: string };
      const { keyBytes } = keyManager.getMasterKey()!;

      const backup = await create();

      const text = JSON.stringify(backup) + await contentsOf(backup, keyBytes);
      expect(text).toContain('v1-cursor'); // so the metadata really was looked at
      for (const secret of [...formsOf(SYNC_KEY), JSON.parse(wrappedSyncKey).ciphertext, KEY_ID, 'v2-cursor', 'mood']) {
        expect(text).not.toContain(secret);
      }

      // Over the joined vault itself, not only on an empty device
      await restoreFromBackup(backup, PASSWORD);
      expect(await syncRepository.isJoined()).toBe(false);
      expect(await getDB().getAll(STORES.SEALED_SYNC)).toEqual([]);
      expect(await records()).toEqual(before);
      const [note] = await noteRepository.getAll();
      expect(await decryptExtra(note.extra, keyManager.getMasterKey()!.key)).toEqual({ mood: 'calm' });
    });

    it.each(formats)('is not joined after a restore of %s over what is there', async (_name, create) => {
      const backup = await create();
      await joinAndSync();

      await restoreBackupData(backup, keyManager.getMasterKey()!.keyBytes);

      await expectLeft();
    });

    it('gives versions that share a number one each, as released clients can\'t restore them otherwise', async () => {
      const shared = [
        version(ID(1), 3, { versionKey: ID(101), content: 'pulled' }),
        version(ID(1), 3, { content: 'own' }),
        version(ID(1), 4, { content: 'next' }),
        version(ID(2), 3, { versionKey: ID(102), content: 'another note' }),
      ];
      for (const row of shared) await getDB().put(STORES.NOTE_VERSIONS, row);

      const backup = await createBatchedBackup();
      const { keyBytes } = keyManager.getMasterKey()!;
      const saved = (await batchesOf(backup, keyBytes)).get('versions') as BackupVersion[];

      const byKey = Object.fromEntries(saved.map(row => [row.versionKey, [row.version, row.content, row.versionId]]));
      expect(byKey).toEqual({
        [`${ID(1)}:5`]: [5, 'pulled', ID(101)], [`${ID(1)}:3`]: [3, 'own', undefined],
        [`${ID(1)}:4`]: [4, 'next', undefined], [`${ID(2)}:3`]: [3, 'another note', ID(102)],
      });
      expect(await versionRepository.getAll()).toHaveLength(4);
      expect((await getDB().get(STORES.NOTE_VERSIONS, ID(101)))?.version).toBe(3); // the vault itself is left alone

      await wipe();
      const old = await openVaultV9();
      for (const row of saved) await old.put('note_versions', row);
      expect(await old.count('note_versions')).toBe(4);
      // How released clients look a version up when it is to be restored
      for (const row of saved) expect((await old.get('note_versions', `${row.noteId}:${row.version}`))?.content).toBe(row.content);
      old.close();
    });

    describe('with its history', () => {
      const own = (n: number, number: number, createdAt = NOW) =>
        version(ID(1), number, { versionKey: ID(n), createdAt, content: `text ${n}`, contentHash: `hash ${n}` });

      async function backUp(note: Partial<Note> | null, rows: NoteVersion[], create: () => Promise<BackupData> = createBatchedBackup) {
        await getDB().clear(STORES.NOTE_VERSIONS);
        if (note) await getDB().put(STORES.NOTES, createTestNote({ id: ID(1), ...note }));
        for (const row of rows) await getDB().put(STORES.NOTE_VERSIONS, row);
        const backup = await create();
        const { keyBytes } = keyManager.getMasterKey()!;
        const saved = 'batches' in backup ? (await batchesOf(backup, keyBytes)).get('versions') as BackupVersion[] : [];
        return { backup, numbers: Object.fromEntries(saved.map(row => [row.versionId ?? row.versionKey, row.version])) };
      }
      const history = async () => (await versionRepository.getVersionsForNote(ID(1)))
        .map(({ versionKey, contentHash, content }) => [versionKey, contentHash, content]);

      it('never gives a version the note\'s own number, which would show it as the current one', async () => {
        const { numbers } = await backUp({ version: 4 }, [own(101, 3, EARLIER), own(102, 3)]);
        expect(numbers).toEqual({ [ID(101)]: 3, [ID(102)]: 5 });
      });

      it('moves only the surplus versions of a number, not the ones above it', async () => {
        const { numbers } = await backUp({ version: 3 }, [
          own(101, 1, EARLIER), own(102, 1), own(103, 2), version(ID(1), 3),
        ]);
        expect(numbers).toEqual({ [ID(101)]: 1, [ID(102)]: 4, [ID(103)]: 2, [`${ID(1)}:3`]: 3 });

        const three = await backUp({ version: 9 }, [own(101, 1, EARLIER), own(102, 1), own(103, 1), own(104, 2), own(105, 6)]);
        expect(three.numbers).toEqual({ [ID(101)]: 1, [ID(102)]: 4, [ID(103)]: 3, [ID(104)]: 2, [ID(105)]: 6 });
      });

      it('leaves the note\'s number with the version that has it', async () => {
        const { numbers } = await backUp({ version: 4 }, [own(101, 3, EARLIER), own(102, 3), own(103, 4)]);
        expect(numbers).toEqual({ [ID(101)]: 3, [ID(102)]: 5, [ID(103)]: 4 });

        const two = await backUp({ version: 4 }, [own(101, 4, EARLIER), own(102, 4)]);
        expect(two.numbers).toEqual({ [ID(101)]: 5, [ID(102)]: 4 }); // the one that history shows first
      });

      it.each(formats)('gives every version its id back from %s, in the same order', async (_name, create) => {
        const rows = [
          version(ID(1), 1), version(ID(1), 2), own(101, 3, EARLIER), own(102, 3), own(103, 5, EARLIER), own(104, 5),
          version(ID(1), 8, { versionKey: `${ID(1)}:local:${ID(105)}` }),
        ];
        const { backup } = await backUp({ version: 7 }, rows, create);
        const before = await history();

        await restoreFromBackup(backup, PASSWORD);

        expect(await history()).toEqual(before);
        expect((await versionRepository.getAll()).filter(row => 'versionId' in row)).toEqual([]);

        // And once more, from the restored vault
        await restoreFromBackup(await create(), PASSWORD);
        expect(await history()).toEqual(before);
      });

      it('keeps a version under its versionKey if its versionId can\'t be used', async () => {
        const row = (number: number, versionId?: unknown) =>
          ({ ...version(ID(1), number, { content: `text ${number}` }), versionId }) as NoteVersion;
        const planted = [
          row(1, 'nonsense'), row(2, 7), row(3, `${ID(2)}:1`), row(4, ID(104)), row(5, ID(104)),
          row(6, `${ID(1)}:12`), row(7, `${ID(1)}:8`), row(8), row(9, `${ID(1)}:1`), row(10, `${ID(1)}:9`), row(11, ID(111)),
          // What a sealed item can have for an id, and what is too long or unfit to be one
          row(13, `${ID(1)}:local:${ID(113)}`), row(14, `${ID(1)}:${'x'.repeat(163)}`), row(15, `${ID(1)}:${'x'.repeat(164)}`),
          row(16, `${ID(1)}:a\nb`), row(17, ''),
        ];
        // Sealed here, since this client wouldn't make such a backup
        const backup = await createBatchedBackup();
        backup.batches.push({
          type: 'versions', index: 0, count: planted.length,
          data: await new CompactEncrypt(pako.deflate(new TextEncoder().encode(JSON.stringify(planted))))
            .setProtectedHeader({ alg: 'dir', enc: 'A256GCM' }).encrypt(keyManager.getMasterKey()!.keyBytes),
        });
        backup.summary.versions = planted.length;

        await restoreFromBackup(backup, PASSWORD);

        const stored = Object.fromEntries((await versionRepository.getAll()).map(kept => [kept.versionKey, kept.version]));
        expect(stored).toEqual({
          ...Object.fromEntries([1, 2, 3, 4, 5, 7, 8, 9, 10, 15, 16, 17].map(number => [`${ID(1)}:${number}`, number])),
          [`${ID(1)}:12`]: 6, [ID(111)]: 11, [`${ID(1)}:local:${ID(113)}`]: 13, [`${ID(1)}:${'x'.repeat(163)}`]: 14,
        });
        expect((await versionRepository.getAll()).some(kept => 'versionId' in kept)).toBe(false);
      });
    });

    it('leaves the sync key and unknown fields out of an export', async () => {
      const { id } = await noteService.createNote('kept');
      const extra = await encryptExtra({ mood: 'calm' }, keyManager.getMasterKey()!.key);
      await noteRepository.amend(id, note => Object.assign(note, { extra, onlyBinned: true }));
      const plain = JSON.stringify((await exportAllNotes()).notes);
      await joinAndSync();

      const text = JSON.stringify(await exportAllNotes());

      expect(text).toContain(plain);
      for (const secret of [...formsOf(SYNC_KEY), KEY_ID, 'v2-cursor', 'mood', 'extra', 'onlyBinned']) expect(text).not.toContain(secret);
    });
  });
});

/** The ways a key could be written down */
function formsOf(key: Uint8Array): string[] {
  const base64 = btoa(String.fromCharCode(...key));
  return [
    base64.replace(/=+$/, ''),
    base64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''),
    [...key].map(byte => byte.toString(16).padStart(2, '0')).join(''),
    [...key].join(','),
  ];
}

async function everythingStored(): Promise<unknown[]> {
  const db = getDB();
  return Promise.all([...db.objectStoreNames].map(store => db.getAll(store)));
}

/** Every item in a backup of version 3, by type */
async function batchesOf(backup: BackupDataV3, keyBytes: Uint8Array): Promise<Map<string, unknown[]>> {
  const found = new Map<string, unknown[]>();
  for (const { type, data } of backup.batches) {
    const { plaintext } = await compactDecrypt(data, keyBytes);
    const items = JSON.parse(new TextDecoder().decode(pako.inflate(plaintext))) as unknown[];
    found.set(type, [...found.get(type) ?? [], ...items]);
  }
  return found;
}

/** All that someone with the backup's password can read */
async function contentsOf(backup: BackupData, keyBytes: Uint8Array): Promise<string> {
  if ('batches' in backup) return JSON.stringify([...await batchesOf(backup, keyBytes)]);
  const records = await Promise.all(backup.data.map(jwe => compactDecrypt(jwe, keyBytes)));
  return records.map(({ plaintext }) => new TextDecoder().decode(plaintext)).join('\n');
}

describe('what counts as unsent', () => {
  const sent = { needsSync: false, syncedAt: NOW };
  const state = (lastSyncStatus: NoteSyncMetadata['lastSyncStatus']): NoteSyncMetadata =>
    ({ noteId: ID(1), syncedAt: NOW, syncHash: '', serverVersion: 1, lastSyncStatus });

  it.each([
    ['a note the server has', sent, undefined, false],
    ['a note the server has, and says so', sent, state('synced'), false],
    ['a note marked as changed', { ...sent, needsSync: true }, state('synced'), true],
    ['a note in an unsettled conflict', sent, state('conflict'), true],
    ['a note never accepted', { needsSync: false }, undefined, true],
  ])('%s', (_name, note, syncState, expected) => {
    expect(isUnsent(createTestNote(note), syncState)).toBe(expected);
  });

  it('is the same for a search', () => {
    const search = { id: ID(1), name: '', query: '', order: 1, createdAt: NOW, modifiedAt: NOW, deleted: false, version: 1 };
    expect(isUnsent({ ...search, ...sent })).toBe(false);
    expect(isUnsent({ ...search, ...sent, needsSync: true })).toBe(true);
    expect(isUnsent({ ...search, syncedAt: undefined })).toBe(true);
  });

  it('decides which token was last accepted', () => {
    const note = { contentHash: 'now', serverHash: 'then' };
    expect(acceptedTokenOf({ ...note, ...sent })).toBe('now'); // serverHash is only kept up while something is unsent
    expect(acceptedTokenOf({ ...note, ...sent, needsSync: true })).toBe('then');
    expect(acceptedTokenOf({ contentHash: 'now', needsSync: true })).toBeNull();
    expect(acceptedTokenOf({ ...sent })).toBeNull();
  });
});

describe('the accepted token of a note in a conflict', () => {
  const server = { serverContent: 'theirs', serverTags: [], serverModifiedAt: NOW, serverVersion: 2, serverAttachments: [], serverPinned: false };

  beforeEach(async () => {
    await initDB();
    await initialize(PASSWORD);
  });

  /** A note the server had, edited here, and refused, as `syncService` leaves it */
  async function refusedNote(conflict: (accepted: string) => Partial<ConflictData>) {
    const { id } = await noteService.createNote('base');
    await noteRepository.amend(id, note => Object.assign(note, { syncedAt: NOW, needsSync: false }));
    const accepted = (await noteRepository.getById(id))!.contentHash!;
    await noteService.updateNote(id, { content: 'mine' });
    const refused = (await noteRepository.getById(id))!.contentHash!;
    await storeConflict(id, { ...server, ...conflict(accepted) });
    await noteRepository.amend(id, note => { note.needsSync = false; });

    const token = async () => acceptedTokenOf(
      (await noteRepository.getById(id))!, (await syncRepository.getNoteSyncMetadata(id)) ?? undefined
    );
    return { id, accepted, refused, token };
  }

  const chained = (accepted: string) => ({ serverContentHash: 'S', serverHashChain: ['S', accepted], ancestorHash: accepted });

  it('is the one the server had, before and after another edit', async () => {
    const { id, accepted, refused, token } = await refusedNote(chained);
    expect(await token()).toBe(accepted);

    await noteService.updateNote(id, { content: 'mine again' });

    expect((await noteRepository.getById(id))!.serverHash).toBe(refused); // today's hashes are as they were
    expect(await token()).toBe(accepted);
  });

  it('is the same after the note is put in the bin', async () => {
    const { id, accepted, token } = await refusedNote(chained);
    await noteRepository.softDelete(id);
    expect(await token()).toBe(accepted);
  });

  it('is none, if the edited note has no known ancestor', async () => {
    const { id, token } = await refusedNote(() => ({ serverContentHash: 'S', serverHashChain: ['S'] }));
    expect(await token()).toBeNull();
    await noteService.updateNote(id, { content: 'mine again' });
    expect(await token()).toBeNull();
  });

  it('is the server\'s present one only if this note was built on it', async () => {
    const built = await refusedNote(accepted => ({ serverContentHash: accepted, serverHashChain: [] }));
    expect(await built.token()).toBe(built.accepted);

    const other = await refusedNote(() => ({ serverContentHash: 'S', serverHashChain: ['S'], ancestorHash: 'S' }));
    expect(await other.token()).toBeNull();
  });
});

describe('fields this client does not know', () => {
  beforeEach(async () => {
    await initDB();
    await initialize(PASSWORD);
  });

  it('are encrypted under the local key, and nothing is stored for none', async () => {
    const { key } = keyManager.getMasterKey()!;
    const extra = { mood: 'calm', nested: { list: [1, null, 'é'] } };

    const stored = await encryptExtra(extra, key);

    expect(stored).not.toContain('calm');
    expect(await decryptExtra(stored, key)).toEqual(extra);
    expect(await encryptExtra({}, key)).toBeUndefined();
    expect(await decryptExtra(undefined, key)).toEqual({});
    const other = await crypto.subtle.importKey('raw', OTHER_KEY, 'AES-GCM', false, ['decrypt']);
    await expect(decryptExtra(stored, other)).rejects.toThrow();
  });

  it('go into the history with the note', async () => {
    const note = createTestNote({ version: 1, extra: 'encrypted' });
    const kept = await versionRepository.createVersion(note, { syncedAt: NOW, reason: 'manual-sync' });
    expect(kept?.extra).toBe('encrypted');
    expect((await versionRepository.getVersion(note.id, 1))?.extra).toBe('encrypted');
  });
});

describe('a conflict', () => {
  it('keeps the whole of the server\'s side through a restart', async () => {
    await initDB();
    const theirs = {
      serverContent: 'text', serverTags: ['tag'], serverModifiedAt: NOW, serverVersion: 7,
      serverAttachments: [{ id: ID(2), filename: 'f', mimeType: 'image/png', size: 1, data: ID(2), extra: 'encrypted' }],
      serverPinned: true, serverSyntaxLanguage: 'markdown', serverWordWrap: false, serverShowPreview: true,
      serverCreatedAt: EARLIER, serverArchived: true, serverArchivedAt: EARLIER, serverLocked: true, serverLockedAt: EARLIER,
      serverDeleted: true, serverBinnedAt: NOW, serverColor: 'red', serverExtra: 'encrypted',
      serverContentHash: 'token', serverParentHash: 'before', serverHashChain: ['token', 'before'],
      ancestorHash: 'before', ancestorContent: 'older', ancestorTags: [],
    };

    await storeConflict(ID(1), theirs);
    closeDB();
    await initDB();

    const stored = await syncRepository.getNoteSyncMetadata(ID(1));
    expect(stored?.lastSyncStatus).toBe('conflict');
    expect(stored?.conflictData).toStrictEqual({ ...theirs, noteId: ID(1), detectedAt: expect.any(String) });
  });
});
