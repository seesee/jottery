/** Whether a password is the one of this vault, and whether it still is when something is stored for it. */

import type { IDBPTransaction } from 'idb';
import { CRYPTO_PBKDF2_ITERATIONS } from '../constants';
import type { EncryptionMetadata } from '../types';
import { base64ToUint8Array } from '../utils/base64';
import { cryptoService } from './crypto';
import type { JotteryDB } from './db';
import { encryptionRepository } from './encryptionRepository';
import { keyManager } from './keyManager';

/**
 * Check whether a password unlocks the vault held in memory.
 *
 * The password is checked against the local encryption metadata rather than
 * against whatever the caller happens to know, so a mistyped or wrong password
 * (for example the server password) is caught before it is used to wrap
 * anything.
 */
export async function passwordUnlocksVault(
  password: string,
  metadata: EncryptionMetadata,
  masterKeyBytes: Uint8Array
): Promise<boolean> {
  try {
    let candidate: Uint8Array;

    if (metadata.envelopeVersion) {
      const deviceKey = await cryptoService.deriveKey({
        password,
        salt: base64ToUint8Array(metadata.deviceSalt!),
        iterations: CRYPTO_PBKDF2_ITERATIONS,
        extractable: false,
      });
      candidate = await cryptoService.unwrapMasterKey(deviceKey, JSON.parse(metadata.localWrappedMaster!));
    } else if (metadata.salt) {
      const legacyKey = await cryptoService.deriveKey({
        password,
        salt: base64ToUint8Array(metadata.salt),
        iterations: metadata.iterations!,
        algorithm: 'PBKDF2',
        extractable: true,
      });
      candidate = new Uint8Array(await crypto.subtle.exportKey('raw', legacyKey));
    } else {
      return false;
    }

    return candidate.length === masterKeyBytes.length && candidate.every((byte, i) => byte === masterKeyBytes[i]);
  } catch {
    return false;
  }
}

/** What the vault's password opens, which is another one after every change of it */
export type Envelope = Pick<EncryptionMetadata, 'deviceSalt' | 'localWrappedMaster' | 'salt'>;

/** What a password opens of this vault, for `isEnvelopeIn`. Null if it isn't the vault's. It takes as long as an unlock */
export async function envelopeOpenedBy(password: string): Promise<Envelope | null> {
  const metadata = await encryptionRepository.getMetadata();
  const masterKey = keyManager.getMasterKey();
  return metadata && masterKey && await passwordUnlocksVault(password, metadata, masterKey.keyBytes) ? metadata : null;
}

/** Whether the vault's password is still the one that opened an envelope, in a transaction that stores something for it */
export async function isEnvelopeIn(tx: Pick<IDBPTransaction<JotteryDB, ['encryption'], 'readwrite'>, 'objectStore'>, envelope: Envelope): Promise<boolean> {
  const now = await encryptionRepository.getMetadataIn(tx);
  return !!now && now.deviceSalt === envelope.deviceSalt && now.localWrappedMaster === envelope.localWrappedMaster && now.salt === envelope.salt;
}
