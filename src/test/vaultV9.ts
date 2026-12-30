/**
 * A vault as version 1.6.2 left it: IndexedDB schema 9, which is what every web client had
 * before version 10. The stores and indexes are written out here, so that a later change to
 * db.ts can't change what the upgrade is tested against.
 */

import { openDB, type IDBPDatabase } from 'idb';

const opened = new Set<IDBPDatabase>();

/** Close what a test left open, which would otherwise keep the next one from its database */
export function closeVaultsV9(): void {
  opened.forEach(db => db.close());
  opened.clear();
}

export async function openVaultV9(name = 'jottery', blocking?: (db: IDBPDatabase) => void): Promise<IDBPDatabase> {
  const db: IDBPDatabase = await openDB(name, 9, {
    upgrade(database) {
      const notes = database.createObjectStore('notes', { keyPath: 'id' });
      for (const index of ['modifiedAt', 'createdAt', 'deleted', 'pinned', 'needsSync', 'archived']) {
        notes.createIndex(index, index);
      }
      notes.createIndex('deleted-modifiedAt', ['deleted', 'modifiedAt']);
      notes.createIndex('needsSync-deleted', ['needsSync', 'deleted']);
      notes.createIndex('archived-modifiedAt', ['archived', 'modifiedAt']);

      for (const store of ['attachments', 'thumbnails', 'settings', 'encryption', 'sync_metadata']) {
        database.createObjectStore(store);
      }

      const versions = database.createObjectStore('note_versions', { keyPath: 'versionKey' });
      versions.createIndex('noteId', 'noteId');
      versions.createIndex('createdAt', 'createdAt');
      versions.createIndex('noteId-version', ['noteId', 'version'], { unique: true });

      const searches = database.createObjectStore('saved_searches', { keyPath: 'id' });
      for (const index of ['order', 'deleted', 'modifiedAt', 'needsSync']) searches.createIndex(index, index);
      searches.createIndex('deleted-order', ['deleted', 'order']);

      database.createObjectStore('deletions', { keyPath: 'id' }).createIndex('synced', 'synced');
    },
    blocking: () => blocking?.(db),
  });
  opened.add(db);
  return db;
}
