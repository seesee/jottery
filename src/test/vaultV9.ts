/**
 * A vault as version 1.6.2 left it: IndexedDB schema 9, which is what every web client had
 * before version 10. The stores and indexes are written out here, so that a later change to
 * db.ts can't change what the upgrade is tested against. Version 7 is there for the steps
 * between: it had no archive and no record of deletions. Version 10, with room for a sealed
 * account, was never released, but is what those who build from the source have.
 */

import { openDB, type IDBPDatabase } from 'idb';

const opened = new Set<IDBPDatabase>();

/** Close what a test left open, which would otherwise keep the next one from its database */
export function closeVaultsV9(): void {
  opened.forEach(db => db.close());
  opened.clear();
}

export function openVaultV9(name = 'jottery', blocking?: (db: IDBPDatabase) => void): Promise<IDBPDatabase> {
  return openVault(9, name, blocking);
}

export function openVaultV7(): Promise<IDBPDatabase> {
  return openVault(7, 'jottery');
}

export function openVaultV10(): Promise<IDBPDatabase> {
  return openVault(10, 'jottery');
}

async function openVault(schema: 7 | 9 | 10, name: string, blocking?: (db: IDBPDatabase) => void): Promise<IDBPDatabase> {
  const db: IDBPDatabase = await openDB(name, schema, {
    upgrade(database) {
      const notes = database.createObjectStore('notes', { keyPath: 'id' });
      for (const index of ['modifiedAt', 'createdAt', 'deleted', 'pinned', 'needsSync']) {
        notes.createIndex(index, index);
      }
      notes.createIndex('deleted-modifiedAt', ['deleted', 'modifiedAt']);
      notes.createIndex('needsSync-deleted', ['needsSync', 'deleted']);

      for (const store of ['attachments', 'thumbnails', 'settings', 'encryption', 'sync_metadata']) {
        database.createObjectStore(store);
      }

      const versions = database.createObjectStore('note_versions', { keyPath: 'versionKey' });
      versions.createIndex('noteId', 'noteId');
      versions.createIndex('createdAt', 'createdAt');
      versions.createIndex('noteId-version', ['noteId', 'version'], { unique: schema < 10 });

      const searches = database.createObjectStore('saved_searches', { keyPath: 'id' });
      for (const index of ['order', 'deleted', 'modifiedAt', 'needsSync']) searches.createIndex(index, index);
      searches.createIndex('deleted-order', ['deleted', 'order']);

      if (schema === 7) return;
      notes.createIndex('archived', 'archived');
      notes.createIndex('archived-modifiedAt', ['archived', 'modifiedAt']);
      database.createObjectStore('deletions', { keyPath: 'id' }).createIndex('synced', 'synced');
      if (schema === 10) database.createObjectStore('sealed_sync');
    },
    blocking: () => blocking?.(db),
  });
  opened.add(db);
  return db;
}
