/**
 * Encryption metadata repository implementation for IndexedDB
 */

import type { IDBPTransaction } from 'idb';
import type { EncryptionRepository, EncryptionMetadata } from '../types';
import { getDB, STORES, type JotteryDB } from './db';

const METADATA_KEY = 'metadata';

class IndexedDBEncryptionRepository implements EncryptionRepository {
  /**
   * Get encryption metadata
   */
  async getMetadata(): Promise<EncryptionMetadata | null> {
    const db = getDB();
    const metadata = await db.get(STORES.ENCRYPTION, METADATA_KEY);
    return metadata || null;
  }

  /** `getMetadata`, within a transaction */
  async getMetadataIn(tx: Pick<IDBPTransaction<JotteryDB, ['encryption'], 'readonly' | 'readwrite'>, 'objectStore'>): Promise<EncryptionMetadata | undefined> {
    return tx.objectStore(STORES.ENCRYPTION).get(METADATA_KEY);
  }

  /**
   * Store encryption metadata
   */
  async setMetadata(metadata: EncryptionMetadata): Promise<void> {
    const db = getDB();
    await db.put(STORES.ENCRYPTION, metadata, METADATA_KEY);
  }

  /** `setMetadata`, within a transaction */
  async setMetadataIn(tx: Pick<IDBPTransaction<JotteryDB, ['encryption'], 'readwrite'>, 'objectStore'>, metadata: EncryptionMetadata): Promise<void> {
    await tx.objectStore(STORES.ENCRYPTION).put(metadata, METADATA_KEY);
  }

  /**
   * Check if encryption is initialized
   */
  async isInitialized(): Promise<boolean> {
    const metadata = await this.getMetadata();
    return metadata !== null;
  }

  /**
   * Delete encryption metadata (caution: will make data unrecoverable)
   */
  async deleteMetadata(): Promise<void> {
    const db = getDB();
    await db.delete(STORES.ENCRYPTION, METADATA_KEY);
  }
}

/**
 * Singleton instance
 */
export const encryptionRepository = new IndexedDBEncryptionRepository();
