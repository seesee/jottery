import { writeTogether } from '../lib/services/db';
import { joinIn, JOINING_STORES, storedKeyOf } from '../lib/services/syncRepository';

/**
 * Put a vault into a sealed account as if it had joined already, with nothing from before to look
 * at. For tests of what comes later: the app has only sealedJoin.ts, which looks at it all.
 */
export async function joinAtOnce(syncKey: Uint8Array, generation: number, keyId: string, keyUpdatedAt?: string): Promise<void> {
  const wrappedSyncKey = await storedKeyOf(syncKey);
  await writeTogether(JOINING_STORES, tx => joinIn(tx, { wrappedSyncKey, generation, keyId, ...(keyUpdatedAt !== undefined && { keyUpdatedAt }) }));
}
