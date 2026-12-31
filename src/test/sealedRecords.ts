/** What a sealed sync has stored, put there without one */
import { getDB, STORES, writeTogether } from '../lib/services/db';
import { keysUnder, saveProgressIn, sentKey } from '../lib/services/syncRepository';
import type { SealedDevice, SealedSyncRecord, SentKind } from '../lib/types';

/** Records of the sync by the keys they are stored under. One that is undefined is removed */
export const putSealed = (records: Record<string, SealedSyncRecord | undefined>): Promise<void> =>
  writeTogether([STORES.SEALED_SYNC], async tx => {
    for (const [key, record] of Object.entries(records)) {
      if (record) await tx.objectStore(STORES.SEALED_SYNC).put(record, key);
      else await tx.objectStore(STORES.SEALED_SYNC).delete(key);
    }
  });

/** A joined device whose pull has got to somewhere */
export const saveProgress = (progress: Pick<SealedDevice, 'cursor' | 'lastFullPull'>): Promise<void> =>
  writeTogether([STORES.SEALED_SYNC], tx => saveProgressIn(tx, progress));

/** The versions, by key, or the files, by id, that the server is known to have */
export async function getSent(kind: SentKind): Promise<Set<string>> {
  const prefix = sentKey(kind, '');
  const keys = await getDB().getAllKeys(STORES.SEALED_SYNC, keysUnder(prefix));
  return new Set(keys.map(key => String(key).slice(prefix.length)));
}
