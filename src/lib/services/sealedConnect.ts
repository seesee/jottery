/**
 * How a device that is being connected gets into the account. One from before sealed sync shares
 * its master key with every device; a sealed one has a key of its own, and each device keeps its
 * master key to itself (docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "Joining").
 */

import { AccountKeyUnreadableError } from '../errors';
import { getVault, type Vault } from './sealedClient';
import { SealedDataError, unwrapSyncKey } from './sealedFormat';
import { syncRepository } from './syncRepository';
import { initialize } from './initService';
import { keyManager } from './keyManager';

/**
 * `masterKey`: with the account's master key, as ever. `syncKey`: with the key of a sealed account.
 * `firstKey`: the account is empty, and this device gives it its first one
 */
export type WayIn = 'masterKey' | 'syncKey' | 'firstKey';

/**
 * Ask which, before anything is stored. Whatever keeps the server from saying so, the old way is
 * taken: a sealed account refuses that, and nothing is stored then either.
 * @throws AccountKeyUnreadableError if the account is sealed and the password doesn't open its key
 */
export async function wayIn(endpoint: string, apiKey: string, userId: string, notesPassword: string): Promise<WayIn> {
  let vault: Vault;
  try {
    vault = await getVault({ endpoint, apiKey, isConnecting: true });
  } catch (error) {
    console.warn('[Connect] The server doesn\'t say how the account is kept:', error);
    return 'masterKey';
  }
  if (vault.state === 'empty' && vault.sealedSync) return 'firstKey';
  if (vault.state !== 'ready') return 'masterKey';
  try {
    await unwrapSyncKey(vault.wrappedKey, notesPassword, userId, vault.generation);
    return 'syncKey';
  } catch (error) {
    throw error instanceof SealedDataError ? new AccountKeyUnreadableError() : error;
  }
}

/** Have a vault with a master key of its own, and nothing of an account from before */
export async function prepareOwnVault(notesPassword: string): Promise<void> {
  // One that an earlier try left behind is opened again
  if (keyManager.isLocked()) await initialize(notesPassword);
  await syncRepository.leave();
}
