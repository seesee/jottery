import { describe, test, it, expect, beforeEach } from 'vitest';
import * as savedSearchRepository from './savedSearchRepository';
import { initDB, getDB, STORES } from './db';
import { initTestDB } from '../../test/db-utils';
import { keyManager } from './keyManager';
import { cryptoService } from './crypto';
import type { SavedSearch } from '../types';

describe('savedSearchRepository', () => {
  let masterKey: CryptoKey;

  // Initialize and clear the database before each test
  beforeEach(async () => {
    const testDB = await initTestDB();
    masterKey = testDB.masterKey;

    // Set up authenticated key manager for encryption tests
    keyManager.setMasterKey({
      key: masterKey,
      keyBytes: new Uint8Array(32),
      derivedAt: Date.now(),
    });

    await initDB();
    const db = await getDB();
    const tx = db.transaction(STORES.SAVED_SEARCHES, 'readwrite');
    await tx.store.clear();
    await tx.done;
  });

  describe('create', () => {
    test('should create a saved search with all required fields', async () => {
      const search = await savedSearchRepository.create('My Search', 'color:red');

      expect(search).toBeDefined();
      expect(search.id).toBeTruthy();
      expect(search.name).toBe('My Search');
      expect(search.query).toBe('color:red');
      expect(search.order).toBe(1);
      expect(search.createdAt).toBeTruthy();
      expect(search.modifiedAt).toBeTruthy();
      expect(search.deleted).toBe(false);
      expect(search.version).toBe(1);
      expect(search.needsSync).toBe(true);
    });

    test('should assign incrementing order values', async () => {
      const search1 = await savedSearchRepository.create('Search 1', 'query1');
      const search2 = await savedSearchRepository.create('Search 2', 'query2');
      const search3 = await savedSearchRepository.create('Search 3', 'query3');

      expect(search1.order).toBe(1);
      expect(search2.order).toBe(2);
      expect(search3.order).toBe(3);
    });

    test('should create valid ISO 8601 timestamps', async () => {
      const search = await savedSearchRepository.create('Test', 'test query');

      const createdDate = new Date(search.createdAt);
      const modifiedDate = new Date(search.modifiedAt);

      expect(createdDate.toISOString()).toBe(search.createdAt);
      expect(modifiedDate.toISOString()).toBe(search.modifiedAt);
      expect(search.createdAt).toBe(search.modifiedAt);
    });

    test('should generate unique IDs for each search', async () => {
      const search1 = await savedSearchRepository.create('Search 1', 'query1');
      const search2 = await savedSearchRepository.create('Search 2', 'query2');

      expect(search1.id).not.toBe(search2.id);
    });

    test('should persist to database', async () => {
      const created = await savedSearchRepository.create('Persistent', 'query');
      const retrieved = await savedSearchRepository.getById(created.id);

      expect(retrieved).toBeDefined();
      expect(retrieved?.id).toBe(created.id);
      expect(retrieved?.name).toBe('Persistent');
    });
  });

  describe('getAll', () => {
    test('should return empty array when no searches exist', async () => {
      const searches = await savedSearchRepository.getAll();
      expect(searches).toEqual([]);
    });

    test('should return all non-deleted searches', async () => {
      await savedSearchRepository.create('Search 1', 'query1');
      await savedSearchRepository.create('Search 2', 'query2');
      await savedSearchRepository.create('Search 3', 'query3');

      const searches = await savedSearchRepository.getAll();
      expect(searches.length).toBe(3);
    });

    test('should not return deleted searches', async () => {
      const search1 = await savedSearchRepository.create('Search 1', 'query1');
      const search2 = await savedSearchRepository.create('Search 2', 'query2');
      await savedSearchRepository.softDelete(search1.id);

      const searches = await savedSearchRepository.getAll();
      expect(searches.length).toBe(1);
      expect(searches[0].id).toBe(search2.id);
    });

    test('should return searches ordered by order field', async () => {
      await savedSearchRepository.create('Search 1', 'query1');
      await savedSearchRepository.create('Search 2', 'query2');
      await savedSearchRepository.create('Search 3', 'query3');

      const searches = await savedSearchRepository.getAll();
      expect(searches[0].order).toBeLessThanOrEqual(searches[1].order);
      expect(searches[1].order).toBeLessThanOrEqual(searches[2].order);
    });
  });

  describe('getAllStored and putStored', () => {
    it('return every row as stored, deleted and still encrypted', async () => {
      const kept = await savedSearchRepository.create('Kept', 'dog');
      const gone = await savedSearchRepository.create('Gone', 'cat');
      await savedSearchRepository.softDelete(gone.id);

      const rows = await savedSearchRepository.getAllStored();

      expect(rows.map(row => row.id).sort()).toEqual([kept.id, gone.id].sort());
      expect(rows.every(row => row.name !== 'Kept' && row.name !== 'Gone')).toBe(true);
    });

    it('write a row back exactly as given', async () => {
      const created = await savedSearchRepository.create('Name', 'query');
      const [stored] = await savedSearchRepository.getAllStored();

      await savedSearchRepository.putStored({ ...stored, order: 9 });

      expect(await savedSearchRepository.getStoredById(created.id)).toEqual({ ...stored, order: 9 });
      expect((await savedSearchRepository.getById(created.id))?.name).toBe('Name');
    });
  });

  describe('getById', () => {
    test('should return undefined for non-existent ID', async () => {
      const search = await savedSearchRepository.getById('non-existent-id');
      expect(search).toBeUndefined();
    });

    test('should retrieve saved search by ID', async () => {
      const created = await savedSearchRepository.create('Test Search', 'test query');
      const retrieved = await savedSearchRepository.getById(created.id);

      expect(retrieved).toBeDefined();
      expect(retrieved?.id).toBe(created.id);
      expect(retrieved?.name).toBe('Test Search');
      expect(retrieved?.query).toBe('test query');
    });

    test('should retrieve deleted searches by ID', async () => {
      const created = await savedSearchRepository.create('Test', 'query');
      await savedSearchRepository.softDelete(created.id);

      const retrieved = await savedSearchRepository.getById(created.id);
      expect(retrieved).toBeDefined();
      expect(retrieved?.deleted).toBe(true);
    });
  });

  describe('update', () => {
    test('should update name field', async () => {
      const search = await savedSearchRepository.create('Original Name', 'query');
      const updated = await savedSearchRepository.update(search.id, { name: 'New Name' });

      expect(updated.name).toBe('New Name');
      expect(updated.query).toBe('query'); // Unchanged
    });

    test('should update query field', async () => {
      const search = await savedSearchRepository.create('Name', 'original query');
      const updated = await savedSearchRepository.update(search.id, { query: 'new query' });

      expect(updated.query).toBe('new query');
      expect(updated.name).toBe('Name'); // Unchanged
    });

    test('should update order field', async () => {
      const search = await savedSearchRepository.create('Name', 'query');
      const updated = await savedSearchRepository.update(search.id, { order: 99 });

      expect(updated.order).toBe(99);
    });

    test('should increment version on update', async () => {
      const search = await savedSearchRepository.create('Name', 'query');
      expect(search.version).toBe(1);

      const updated1 = await savedSearchRepository.update(search.id, { name: 'New Name' });
      expect(updated1.version).toBe(2);

      const updated2 = await savedSearchRepository.update(search.id, { query: 'New Query' });
      expect(updated2.version).toBe(3);
    });

    test('should update modifiedAt timestamp', async () => {
      const search = await savedSearchRepository.create('Name', 'query');
      const originalModified = search.modifiedAt;

      // Wait a tiny bit to ensure timestamp difference
      await new Promise(resolve => setTimeout(resolve, 10));

      const updated = await savedSearchRepository.update(search.id, { name: 'New Name' });
      expect(updated.modifiedAt).not.toBe(originalModified);
      expect(new Date(updated.modifiedAt).getTime()).toBeGreaterThan(
        new Date(originalModified).getTime()
      );
    });

    test('should set needsSync flag on update', async () => {
      const search = await savedSearchRepository.create('Name', 'query');

      // Manually clear needsSync to simulate synced state
      const db = await getDB();
      await db.put(STORES.SAVED_SEARCHES, { ...search, needsSync: false });

      const updated = await savedSearchRepository.update(search.id, { name: 'New Name' });
      expect(updated.needsSync).toBe(true);
    });

    test('should throw error for non-existent ID', async () => {
      await expect(
        savedSearchRepository.update('non-existent', { name: 'New Name' })
      ).rejects.toThrow('SavedSearch not found');
    });

    test('should persist updates to database', async () => {
      const search = await savedSearchRepository.create('Original', 'query');
      await savedSearchRepository.update(search.id, { name: 'Updated' });

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.name).toBe('Updated');
    });
  });

  describe('softDelete', () => {
    test('should mark search as deleted', async () => {
      const search = await savedSearchRepository.create('Test', 'query');
      await savedSearchRepository.softDelete(search.id);

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.deleted).toBe(true);
    });

    test('should set deletedAt timestamp', async () => {
      const search = await savedSearchRepository.create('Test', 'query');
      await savedSearchRepository.softDelete(search.id);

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.deletedAt).toBeTruthy();

      const deletedDate = new Date(retrieved!.deletedAt!);
      expect(deletedDate.toISOString()).toBe(retrieved!.deletedAt);
    });

    test('should increment version on delete', async () => {
      const search = await savedSearchRepository.create('Test', 'query');
      await savedSearchRepository.softDelete(search.id);

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.version).toBe(2);
    });

    test('should update modifiedAt on delete', async () => {
      const search = await savedSearchRepository.create('Test', 'query');
      const originalModified = search.modifiedAt;

      await new Promise(resolve => setTimeout(resolve, 10));
      await savedSearchRepository.softDelete(search.id);

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.modifiedAt).not.toBe(originalModified);
    });

    test('should set needsSync on delete', async () => {
      const search = await savedSearchRepository.create('Test', 'query');
      await savedSearchRepository.softDelete(search.id);

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.needsSync).toBe(true);
    });
  });

  describe('reorder', () => {
    test('should update order values based on array position', async () => {
      const search1 = await savedSearchRepository.create('Search 1', 'query1');
      const search2 = await savedSearchRepository.create('Search 2', 'query2');
      const search3 = await savedSearchRepository.create('Search 3', 'query3');

      // Reorder: 3, 1, 2
      await savedSearchRepository.reorder([search3.id, search1.id, search2.id]);

      const retrieved1 = await savedSearchRepository.getById(search1.id);
      const retrieved2 = await savedSearchRepository.getById(search2.id);
      const retrieved3 = await savedSearchRepository.getById(search3.id);

      expect(retrieved3?.order).toBe(1);
      expect(retrieved1?.order).toBe(2);
      expect(retrieved2?.order).toBe(3);
    });

    test('should handle empty array', async () => {
      await expect(savedSearchRepository.reorder([])).resolves.not.toThrow();
    });

    test('should handle single item', async () => {
      const search = await savedSearchRepository.create('Search', 'query');
      await savedSearchRepository.reorder([search.id]);

      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.order).toBe(1);
    });

    test('should skip non-existent IDs gracefully', async () => {
      const search1 = await savedSearchRepository.create('Search 1', 'query1');
      const search2 = await savedSearchRepository.create('Search 2', 'query2');

      await savedSearchRepository.reorder([
        search1.id,
        'non-existent-id',
        search2.id
      ]);

      const retrieved1 = await savedSearchRepository.getById(search1.id);
      const retrieved2 = await savedSearchRepository.getById(search2.id);

      expect(retrieved1?.order).toBe(1);
      expect(retrieved2?.order).toBe(3); // Position 3 in array
    });
  });

  describe('getAllNeedingSync', () => {
    test('should return empty array when no searches need sync', async () => {
      // Create and manually mark as synced
      const search = await savedSearchRepository.create('Test', 'query');
      const db = await getDB();
      await db.put(STORES.SAVED_SEARCHES, { ...search, needsSync: false });

      const needingSync = await savedSearchRepository.getAllNeedingSync();
      expect(needingSync).toEqual([]);
    });

    test('should return newly created searches', async () => {
      await savedSearchRepository.create('Search 1', 'query1');
      await savedSearchRepository.create('Search 2', 'query2');

      const needingSync = await savedSearchRepository.getAllNeedingSync();
      expect(needingSync.length).toBe(2);
    });

    test('should return updated searches', async () => {
      const search = await savedSearchRepository.create('Test', 'query');

      // Mark as synced
      const db = await getDB();
      await db.put(STORES.SAVED_SEARCHES, { ...search, needsSync: false });

      // Update it
      await savedSearchRepository.update(search.id, { name: 'Updated' });

      const needingSync = await savedSearchRepository.getAllNeedingSync();
      expect(needingSync.length).toBe(1);
      expect(needingSync[0].id).toBe(search.id);
    });

    test('should return deleted searches', async () => {
      const search = await savedSearchRepository.create('Test', 'query');

      // Mark as synced
      const db = await getDB();
      await db.put(STORES.SAVED_SEARCHES, { ...search, needsSync: false });

      // Delete it
      await savedSearchRepository.softDelete(search.id);

      const needingSync = await savedSearchRepository.getAllNeedingSync();
      expect(needingSync.length).toBe(1);
      expect(needingSync[0].deleted).toBe(true);
    });

    test('should not return synced searches', async () => {
      const search1 = await savedSearchRepository.create('Unsynced', 'query1');
      const search2 = await savedSearchRepository.create('To Sync', 'query2');

      // Mark search2 as synced
      const db = await getDB();
      await db.put(STORES.SAVED_SEARCHES, { ...search2, needsSync: false });

      const needingSync = await savedSearchRepository.getAllNeedingSync();
      expect(needingSync.length).toBe(1);
      expect(needingSync[0].id).toBe(search1.id);
    });
  });

  describe('encryption', () => {
    test('should encrypt name and query when stored', async () => {
      const search = await savedSearchRepository.create('My Secret Search', 'color:red #confidential');

      // Retrieve raw data from database to verify encryption
      const db = await getDB();
      const stored = await db.get(STORES.SAVED_SEARCHES, search.id);

      // Stored name should be encrypted JSON, not plain text
      expect(stored?.name).not.toBe('My Secret Search');
      expect(stored?.name.startsWith('{')).toBe(true); // JSON format
      expect(stored?.name).toContain('"ciphertext"');
      expect(stored?.name).toContain('"iv"');

      // Stored query should be encrypted JSON, not plain text
      expect(stored?.query).not.toBe('color:red #confidential');
      expect(stored?.query.startsWith('{')).toBe(true);
      expect(stored?.query).toContain('"ciphertext"');
      expect(stored?.query).toContain('"iv"');
    });

    test('should decrypt name and query when retrieved', async () => {
      const search = await savedSearchRepository.create('Decrypt Test', 'test query');

      // Retrieve via repository (should decrypt)
      const retrieved = await savedSearchRepository.getById(search.id);

      expect(retrieved?.name).toBe('Decrypt Test');
      expect(retrieved?.query).toBe('test query');
    });

    test('should read legacy unencrypted data once it has been migrated', async () => {
      // Manually insert unencrypted data (simulating old data)
      const db = await getDB();
      const legacySearch = {
        id: 'legacy-1',
        name: 'Legacy Search', // Not encrypted
        query: 'legacy query',  // Not encrypted
        order: 1,
        createdAt: new Date().toISOString(),
        modifiedAt: new Date().toISOString(),
        deleted: false,
        version: 1,
        needsSync: false,
      };
      await db.put(STORES.SAVED_SEARCHES, legacySearch);

      await savedSearchRepository.encryptLegacyRows();

      const retrieved = await savedSearchRepository.getById('legacy-1');
      expect(retrieved?.name).toBe('Legacy Search');
      expect(retrieved?.query).toBe('legacy query');
    });

    test('should encrypt updated name and query', async () => {
      const search = await savedSearchRepository.create('Original Name', 'original query');

      // Update name and query
      await savedSearchRepository.update(search.id, {
        name: 'Updated Name',
        query: 'updated query',
      });

      // Check raw storage
      const db = await getDB();
      const stored = await db.get(STORES.SAVED_SEARCHES, search.id);

      expect(stored?.name).not.toBe('Updated Name');
      expect(stored?.name.startsWith('{')).toBe(true);
      expect(stored?.query).not.toBe('updated query');
      expect(stored?.query.startsWith('{')).toBe(true);

      // Check decrypted retrieval
      const retrieved = await savedSearchRepository.getById(search.id);
      expect(retrieved?.name).toBe('Updated Name');
      expect(retrieved?.query).toBe('updated query');
    });

    test('getAllNeedingSync should return encrypted data for server', async () => {
      await savedSearchRepository.create('Sync Test', 'sync query');

      const needingSync = await savedSearchRepository.getAllNeedingSync();
      expect(needingSync.length).toBe(1);

      // Data returned for sync should be encrypted (not decrypted)
      expect(needingSync[0].name).not.toBe('Sync Test');
      expect(needingSync[0].name.startsWith('{')).toBe(true);
      expect(needingSync[0].query).not.toBe('sync query');
      expect(needingSync[0].query.startsWith('{')).toBe(true);
    });

    test('should handle encryption with special characters', async () => {
      const specialName = 'Test with émojis 🔒 and spëcial çhars';
      const specialQuery = 'color:red #tag-with-dashes tag:special@chars';

      const search = await savedSearchRepository.create(specialName, specialQuery);
      const retrieved = await savedSearchRepository.getById(search.id);

      expect(retrieved?.name).toBe(specialName);
      expect(retrieved?.query).toBe(specialQuery);
    });

    test('should fail gracefully when app is locked', async () => {
      // Clear master key to simulate locked state
      keyManager.clearMasterKey();

      await expect(
        savedSearchRepository.create('Locked Test', 'test')
      ).rejects.toThrow('Application is locked');

      // Restore key for cleanup
      keyManager.setMasterKey({
        key: masterKey,
        keyBytes: new Uint8Array(32),
        derivedAt: Date.now(),
      });
    });
  });
});

describe('saved search encryption at rest', () => {
  let key: CryptoKey;

  beforeEach(async () => {
    key = (await initTestDB()).masterKey;
    keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    await getDB().clear(STORES.SAVED_SEARCHES);
  });

  async function storedRow(id: string): Promise<SavedSearch> {
    return await getDB().get(STORES.SAVED_SEARCHES, id) as SavedSearch;
  }

  async function putRow(overrides: Partial<SavedSearch>): Promise<SavedSearch> {
    const row: SavedSearch = {
      id: 'c0000000-0000-4000-8000-000000000001',
      name: 'plain name',
      query: 'plain query',
      order: 1,
      createdAt: '2026-01-01T00:00:00.000Z',
      modifiedAt: '2026-01-01T00:00:00.000Z',
      deleted: false,
      version: 1,
      needsSync: false,
      ...overrides,
    };
    await getDB().put(STORES.SAVED_SEARCHES, row);
    return row;
  }

  function isCiphertext(value: string): boolean {
    const parsed = JSON.parse(value);
    return typeof parsed.ciphertext === 'string' && typeof parsed.iv === 'string';
  }

  describe('markSynced', () => {
    it('leaves the stored name and query encrypted', async () => {
      const created = await savedSearchRepository.create('Secret name', 'secret query');
      const before = await storedRow(created.id);

      await savedSearchRepository.markSynced(created.id);

      const after = await storedRow(created.id);
      expect(after.name).toBe(before.name);
      expect(after.query).toBe(before.query);
      expect(after.needsSync).toBe(false);
      expect(after.syncedAt).toBeDefined();
    });

    it('never sends plaintext after a sync followed by a reorder', async () => {
      const created = await savedSearchRepository.create('Secret name', 'secret query');
      await savedSearchRepository.markSynced(created.id);

      await savedSearchRepository.reorder([created.id]);

      const [row] = await savedSearchRepository.getAllNeedingSync();
      expect(isCiphertext(row.name)).toBe(true);
      expect(isCiphertext(row.query)).toBe(true);
    });

    it('never sends plaintext after a sync followed by a soft delete', async () => {
      const created = await savedSearchRepository.create('Secret name', 'secret query');
      await savedSearchRepository.markSynced(created.id);

      await savedSearchRepository.softDelete(created.id);

      const [row] = await savedSearchRepository.getAllNeedingSync();
      expect(isCiphertext(row.name)).toBe(true);
    });

    it('keeps an edit made while the push was in flight', async () => {
      const created = await savedSearchRepository.create('Name', 'query');
      const pushed = await storedRow(created.id);
      await savedSearchRepository.update(created.id, { name: 'Edited' });

      await savedSearchRepository.markSynced(created.id, pushed.version);

      expect((await storedRow(created.id)).needsSync).toBe(true);
    });

    it('clears needsSync when the pushed version is still current', async () => {
      const created = await savedSearchRepository.create('Name', 'query');
      const pushed = await storedRow(created.id);

      await savedSearchRepository.markSynced(created.id, pushed.version);

      expect((await storedRow(created.id)).needsSync).toBe(false);
    });
  });

  describe('encryptLegacyRows', () => {
    it('encrypts plaintext rows and queues them, so the server copy is replaced', async () => {
      const row = await putRow({ name: 'Old name', query: 'old query' });

      expect(await savedSearchRepository.encryptLegacyRows()).toBe(1);

      const stored = await storedRow(row.id);
      expect(isCiphertext(stored.name)).toBe(true);
      expect(isCiphertext(stored.query)).toBe(true);
      expect(stored.needsSync).toBe(true);
      expect(stored.modifiedAt > row.modifiedAt).toBe(true);

      const [read] = await savedSearchRepository.getAll();
      expect(read.name).toBe('Old name');
      expect(read.query).toBe('old query');
    });

    it('handles a row where only one field is plaintext', async () => {
      const encryptedName = JSON.stringify(await cryptoService.encryptText('Name', key));
      const row = await putRow({ name: encryptedName, query: 'old query' });

      await savedSearchRepository.encryptLegacyRows();

      const stored = await storedRow(row.id);
      expect(stored.name).toBe(encryptedName);
      expect(isCiphertext(stored.query)).toBe(true);
    });

    it('treats a plaintext query that happens to be valid JSON as plaintext', async () => {
      const row = await putRow({ query: '123' });

      await savedSearchRepository.encryptLegacyRows();

      expect(isCiphertext((await storedRow(row.id)).query)).toBe(true);
    });

    it('leaves encrypted rows alone', async () => {
      const created = await savedSearchRepository.create('Name', 'query');
      await savedSearchRepository.markSynced(created.id);
      const before = await storedRow(created.id);

      expect(await savedSearchRepository.encryptLegacyRows()).toBe(0);

      expect(await storedRow(created.id)).toEqual(before);
    });
  });

  describe('reading a row that will not decrypt', () => {
    it('never shows a plaintext value', async () => {
      await putRow({ name: 'planted by a server', query: 'planted query' });

      const [read] = await savedSearchRepository.getAll();

      expect(read.name).not.toContain('planted');
      expect(read.query).not.toContain('planted');
    });

    it('never shows ciphertext from another key', async () => {
      const otherKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
      const name = JSON.stringify(await cryptoService.encryptText('other', otherKey));
      await putRow({ name, query: name });

      const [read] = await savedSearchRepository.getAll();

      expect(read.name).not.toBe(name);
    });
  });

  describe('isReadable', () => {
    it('accepts a row this vault encrypted', async () => {
      const created = await savedSearchRepository.create('Name', 'query');
      expect(await savedSearchRepository.isReadable(await storedRow(created.id))).toBe(true);
    });

    it('refuses plaintext', async () => {
      expect(await savedSearchRepository.isReadable(await putRow({}))).toBe(false);
    });

    it('refuses a row with only one good field', async () => {
      const name = JSON.stringify(await cryptoService.encryptText('Name', key));
      expect(await savedSearchRepository.isReadable(await putRow({ name }))).toBe(false);
    });
  });
});
