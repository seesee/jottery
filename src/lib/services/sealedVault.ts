/**
 * What a sealed account is to this device, and the account's key: its first one, and its
 * wrapping again after a change of the password. docs/sync-protocol.md, "The account's state and
 * generation" and "The wrapped key".
 *
 * No password is stored. What has to reach the server is wrapped at once and stored as that, and
 * whether it got there is told from the vault, not from a reply that can be lost.
 *
 * Only the sync of a joined device and a change of the password there call any of this until
 * sealed sync is switched on (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
 */

import type { IDBPTransaction } from 'idb';
import { CryptoError } from '../errors';
import type { MoveRecord, OwedKey, SealedDevice, SyncMetadata } from '../types';
import { arrayBufferToBase64 } from '../utils/base64';
import { cryptoService } from './crypto';
import { readTogether, STORES, writeTogether, type JotteryDB } from './db';
import { requireMasterKey } from './keyManager';
import { getVault, putVaultKey, SealedSyncError, type KeyCondition, type SealedServer, type Vault } from './sealedClient';
import { deriveSyncKeys, generateSyncKey, SealedDataError, unwrapSyncKey, wrapSyncKey } from './sealedFormat';
import { situation as situationOf, type Situation } from './sealedJoinRules';
import { SyncStopped, type StopReason } from './sealedRun';
import {
  connectedIn, deviceIn, moveIn, openStoredKey, putDeviceIn, putMoveIn, seeIn, startMoveIn, storedKeyOf, syncRepository, type Connection,
} from './syncRepository';
import { envelopeOpenedBy, isEnvelopeIn, type Envelope } from './vaultPassword';

// ---------------------------------------------------------------- The account that is asked about

/** A server and the connection that it was asked for. A run of the sync is one too */
export interface Asker extends Connection {
  server: SealedServer;
}

/** This device's own connection. @throws SyncStopped if it has none, or sync is off */
export async function ownConnection(): Promise<Asker & { userId?: string }> {
  // The joining first: if the rest is of another account by then, this one is over, and nothing is stored for it
  const joining = await syncRepository.getJoining();
  const metadata = await syncRepository.getMetadata();
  if (!metadata?.syncEnabled || !metadata.apiKey || !metadata.syncEndpoint) throw new SyncStopped('left');
  // From a backup, and still those of the device that made it. The next unlock asks for its own
  if (metadata.apiKey.startsWith('RESTORE:')) throw new SyncStopped('left');
  const apiKey = await cryptoService.decryptText(JSON.parse(metadata.apiKey), requireMasterKey());
  return { server: { endpoint: metadata.syncEndpoint, apiKey }, apiKey: metadata.apiKey, joining, userId: metadata.userId };
}

/** Before a request. @throws SyncStopped if sync has been switched off since, or this device has left the account */
export async function requireSyncOn(asker: Connection): Promise<void> {
  const account = await readTogether([STORES.SYNC_METADATA, STORES.SEALED_SYNC], tx => connectedIn(tx, asker));
  if (!account?.syncEnabled) throw new SyncStopped('left');
}

type AccountStore = 'sync_metadata' | 'sealed_sync' | 'seen_accounts' | 'sealed_move' | 'encryption';
type AccountTransaction = IDBPTransaction<JotteryDB, AccountStore[], 'readwrite'>;

/**
 * Store what a server said of the account, unless this device has left it since. It can also
 * have joined another way, for which an answer from before says nothing.
 */
export function storeFor<Result>(asker: Connection, write: (tx: AccountTransaction, account: SyncMetadata) => Promise<Result>): Promise<Result> {
  return writeTogether([STORES.SYNC_METADATA, STORES.SEALED_SYNC, STORES.SEEN_ACCOUNTS, STORES.SEALED_MOVE, STORES.ENCRYPTION] as AccountStore[], async tx => {
    const account = await connectedIn(tx, asker);
    if (!account) throw new SyncStopped('left');
    return write(tx, account);
  });
}

async function changeDevice(asker: Connection, change: (device: SealedDevice) => SealedDevice): Promise<SealedDevice> {
  return storeFor(asker, async tx => {
    const before = await deviceIn(tx);
    if (!before) throw new SyncStopped('left');
    const device = change(before);
    if (device !== before) await putDeviceIn(tx, device);
    return device;
  });
}

// ---------------------------------------------------------------- The situation

export interface AccountSituation {
  situation: Situation;
  /** Null from a server without version 2 */
  vault: Vault | null;
  /** The highest that this device has ever seen for this account. 0 if it was never sealed, as far as is known here */
  highestGeneration: number;
}

/** The highest generation that this device knows of for this account, 0 for none */
export async function seenGeneration(userId: string): Promise<number> {
  return (await syncRepository.getSeenAccount(userId)).generation;
}

/**
 * Ask the server for the vault, and tell what that means for this device. The only place where it
 * is decided, for the sync as well as for whatever asks the person.
 *
 * That an account is sealed is remembered, so that a server which says otherwise later is known
 * to be behind. The generation that it names isn't: one reply with a huge one would call every
 * honest server behind for good. It counts once this device has joined it or written it.
 * @throws SealedSyncError if the server doesn't say, SyncStopped if this device has left the account
 */
export async function readSituation(from?: Asker): Promise<AccountSituation> {
  const asker = from ?? await ownConnection();
  const before = (await syncRepository.getSealedDevice())?.keyUpdatedAt;
  const vault = await getVault(asker.server).catch((error: unknown) => {
    if (error instanceof SealedSyncError && error.reason === 'old_server') return null;
    throw error;
  });

  return storeFor(asker, async (tx, { userId, lastSyncAt }) => {
    const device = await deviceIn(tx);
    const seen = await seeIn(tx, userId, { generation: vault?.state === 'ready' ? Math.min(vault.generation, 1) : 0 });
    const situation = situationOf(vault, {
      hasSynced: !!lastSyncAt || !!seen.hasJoined || !!device,
      generation: device?.generation ?? null,
      keyId: device?.keyId ?? null,
      highestGeneration: seen.generation,
      pendingKeyId: (await moveIn(tx))?.keyId ?? null,
    });
    // Another time by now is from a later answer than this one
    if (situation === 'current' && device && device.keyUpdatedAt === before && vault?.keyUpdatedAt && vault.keyUpdatedAt !== before) {
      await putDeviceIn(tx, { ...device, keyUpdatedAt: vault.keyUpdatedAt });
    }
    return { situation, vault, highestGeneration: Math.max(seen.generation, device?.generation ?? 0) };
  });
}

export const STOPS: Record<Exclude<Situation, 'current'>, StopReason> = {
  oldServer: 'oldServer',
  lowerGeneration: 'lowerGeneration',
  committed: 'committed',
  needsKey: 'needsKey',
  needsUpgrade: 'needsUpgrade',
  serverEmpty: 'serverEmpty',
  newAccount: 'serverEmpty', // of a device that has joined it there is none
};

/** Go on with a sync only if the vault is the one that this device has joined */
export async function checkVault(run: Asker): Promise<void> {
  const { situation } = await readSituation(run);
  if (situation !== 'current') throw new SyncStopped(STOPS[situation]);
}

/** Whether a password opens a wrapped key, and what is in it is the key of that name. It takes as long as an unlock */
export async function opensWith(
  { wrappedKey, generation, keyId }: { wrappedKey: string; generation: number; keyId: string }, password: string, userId: string
): Promise<boolean> {
  try {
    const syncKey = await unwrapSyncKey(wrappedKey, password, userId, generation);
    return (await deriveSyncKeys(syncKey)).keyId === keyId;
  } catch (error) {
    if (error instanceof SealedDataError) return false;
    throw error;
  }
}

/** A hash will do to know a key again, and can't be opened with a password that somebody has given up */
export const hashOf = async (wrappedKey: string): Promise<string> =>
  arrayBufferToBase64(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(wrappedKey)));

/** So many changes of the password can be made before the server answers the first */
const MAX_OWN_KEYS = 20;

/**
 * @param found - The one that the server has now, if it is this device's own. It is kept
 * whatever is added after it: without it, this device would take the server's key for another's
 */
function withOwnKey(ownKeys: string[] = [], hash: string, found?: string): string[] {
  const others = ownKeys.filter(own => own !== hash && own !== found);
  const kept = found !== undefined && found !== hash && ownKeys.includes(found) ? [found, hash] : [hash];
  return [...others, ...kept].slice(-MAX_OWN_KEYS);
}

/** So often something else may be written in between before the server is taken to make no sense */
const MAX_TRIES = 5;

// ---------------------------------------------------------------- The first key

/**
 * With the key, for this device to join with; or, if the account isn't empty, what it is.
 * `needsPassword`: it has the key that this device made, but another device has joined with it
 * and given it another password, which this one has to be told to join
 */
export type FirstKey =
  | { isStored: true; syncKey: Uint8Array; generation: number; keyId: string; keyUpdatedAt: string }
  | { isStored: false; situation: Situation; needsPassword?: true };

/**
 * Give an empty account its first key. If this is done again after it was stopped anywhere, it
 * goes on with the key that it had made. For the caller to have asked the person where
 * `readSituation` says that the account was emptied, or is behind this device.
 * @param password - The vault's own, as it is now. Once this says that the key is stored, it opens with that
 * @throws SealedSyncError if the server refused it, or didn't say
 */
export async function putFirstKey(password: string): Promise<FirstKey> {
  const { userId, ...asker } = await ownConnection();
  if (!userId) throw new SyncStopped('left');
  const found = await readSituation(asker);
  if (found.vault?.state !== 'empty') return own({ ...asker, userId }, password, found, new Map());
  if (!found.vault.sealedSync) throw new SealedSyncError('sealed_sync_off');

  const { generation: emptied } = found.vault;
  const generation = found.highestGeneration > emptied ? found.highestGeneration + 1 : Math.max(emptied, 1);
  const made = await pendingFirstKey(asker, generation);
  const wrapped: WrappedOnce = new Map();
  const { syncKey, record: { keyId } } = made;
  let keyUpdatedAt: string;
  try {
    keyUpdatedAt = await sendFirstKey({ ...asker, userId }, password, made, { replace: false }, wrapped);
  } catch (error) {
    if (!(error instanceof SealedSyncError)) throw error;
    // Whatever the answer was, or if there was none, the vault says whether it is there
    const now = await readSituation(asker);
    if (now.vault?.state === 'empty') throw error;
    return own({ ...asker, userId }, password, now, wrapped);
  }
  await storeFor(asker, tx => seeIn(tx, userId, { generation }));
  return { isStored: true, syncKey, generation, keyId, keyUpdatedAt };
}

/**
 * What one call has wrapped, by the key that is in it. However often that is sent, it is the same
 * text: each has to be known again, and only so many are
 */
export type WrappedOnce = Map<string, { wrappedKey: string; hash: string }>;

export async function wrapOnce(
  wrapped: WrappedOnce, { syncKey, wrappedPendingKey, generation }: { syncKey: Uint8Array; wrappedPendingKey: string; generation: number }, password: string, userId: string
): Promise<{ wrappedKey: string; hash: string }> {
  const before = wrapped.get(wrappedPendingKey);
  if (before) return before;
  const wrappedKey = await wrapSyncKey(syncKey, password, userId, generation);
  const made = { wrappedKey, hash: await hashOf(wrappedKey) };
  wrapped.set(wrappedPendingKey, made);
  return made;
}

/**
 * Wrap it and send it. What is sent is known as this device's before that, as the reply can be lost
 * @param found - The hash of what the server has in its place
 */
async function sendFirstKey(
  asker: Asker & { userId: string }, password: string, { syncKey, record }: PendingKey, condition: KeyCondition, wrapped: WrappedOnce, found?: string
): Promise<string> {
  const { generation, keyId, wrappedPendingKey } = record;
  const { wrappedKey, hash } = await wrapOnce(wrapped, { syncKey, wrappedPendingKey, generation }, password, asker.userId);
  await storeFor(asker, async tx => {
    const now = await moveIn(tx);
    if (now?.wrappedPendingKey !== wrappedPendingKey) throw new SealedSyncError('key_changed'); // by another tab
    await putMoveIn(tx, { ...now, ownKeys: withOwnKey(now.ownKeys, hash, found) });
  });
  return (await putVaultKey(asker.server, { generation, keyId, wrappedKey }, condition)).keyUpdatedAt;
}

/**
 * The key that this device made, if the vault has it by now, whichever way it came to be: a first
 * one, or one that the account was moved to. It was sent under the password of then, so the server
 * is given it under this one if it doesn't open with that. But only in place of what this device sent: anything else is from a device that has joined with it, and
 * that one's password counts.
 */
async function own(asker: Asker & { userId: string }, password: string, found: AccountSituation, wrapped: WrappedOnce): Promise<FirstKey> {
  const { userId } = asker;
  for (let tries = 1, now = found; ; tries++) {
    const made = now.situation === 'committed' ? await syncRepository.openMove() : null;
    if (!made || now.vault?.state !== 'ready') return { isStored: false, situation: now.situation };
    const { syncKey, record: { generation, keyId, ownKeys } } = made;
    const { wrappedKey } = now.vault;
    let { keyUpdatedAt } = now.vault;

    if (!await opensWith({ wrappedKey, generation, keyId }, password, userId)) {
      const hash = await hashOf(wrappedKey);
      // Nor in place of what another tab has sent, which has changed the password since
      if (!ownKeys?.includes(hash) || !await envelopeOpenedBy(password)) return { isStored: false, situation: now.situation, needsPassword: true };
      try {
        keyUpdatedAt = await sendFirstKey(asker, password, made, { ifUpdatedAt: keyUpdatedAt }, wrapped, hash);
      } catch (error) {
        if (!(error instanceof SealedSyncError) || tries === MAX_TRIES) throw error;
        now = await readSituation(asker);
        continue;
      }
    }
    await storeFor(asker, tx => seeIn(tx, userId, { generation }));
    return { isStored: true, syncKey, generation, keyId, keyUpdatedAt };
  }
}

/**
 * See to it that the key which the account got from this device opens with this password, where
 * this device's own text is there. For a move that went through: a first key is for `putFirstKey`.
 * @param found - What `readSituation` has just said
 * @param wrapped - What the call has wrapped with this password so far
 */
export const settleOwnKey = (asker: Asker & { userId: string }, password: string, found: AccountSituation, wrapped: WrappedOnce): Promise<FirstKey> =>
  own(asker, password, found, wrapped);

/** Whether the server's key is under a password that this device gave it itself */
export async function isOwnText(wrappedKey: string): Promise<boolean> {
  return !!(await syncRepository.getSealedDevice())?.ownKeys?.includes(await hashOf(wrappedKey));
}

/** What a commit gives the account, and when it mustn't any more */
export interface CommitText {
  wrappedKey: string;
  /** It is what a change of the password owes the pending key */
  isOwed: boolean;
  /** What its password opened of this vault. Null if it wasn't the vault's: then it is the account's alone */
  envelope: Envelope | null;
}

/**
 * Know a text again that a commit is about to give the account, as its reply can be lost. But only
 * one under this vault's password: to have an own text that doesn't open is to have one from before
 * a change of that, which is then wrapped again. A password that was chosen for the account, or that
 * another device gave it, isn't to be replaced like that.
 * @returns False, and nothing is stored, if it was the vault's and that was changed since it was made
 */
export async function keepCommitText(
  asker: Asker, wrappedPendingKey: string, { wrappedKey, isOwed, envelope }: CommitText, keyUpdatedAt: string | null
): Promise<boolean> {
  const hash = await hashOf(wrappedKey);
  return storeFor(asker, async tx => {
    const now = await moveIn(tx);
    if (now?.wrappedPendingKey !== wrappedPendingKey) throw new SyncStopped('left');
    const isVaults = isOwed || !!envelope;
    if (isVaults && now.owedWrappedKey !== (isOwed ? wrappedKey : undefined)) return false;
    if (envelope && !await isEnvelopeIn(tx, envelope)) return false;
    await putMoveIn(tx, { ...now, ...(isVaults && { ownKeys: withOwnKey(now.ownKeys, hash) }), keyUpdatedAt: keyUpdatedAt ?? undefined, isCommitSent: true });
    return true;
  });
}

interface PendingKey {
  record: MoveRecord;
  syncKey: Uint8Array;
}

/** The key to send, once it is stored here: one from before, if it was for this generation, as that may still arrive */
async function pendingFirstKey(asker: Asker, generation: number): Promise<PendingKey> {
  const fits = (record: MoveRecord) => record.purpose === 'firstKey' && record.generation === generation;
  const before = await syncRepository.getMove();
  const held = await syncRepository.openMove().catch((error: unknown) => {
    if (error instanceof CryptoError) return null; // damaged, so no use to anybody
    throw error;
  });
  if (held && fits(held.record)) return held;

  const syncKey = generateSyncKey();
  const { keyId } = await deriveSyncKeys(syncKey);
  const record: MoveRecord = { wrappedPendingKey: await storedKeyOf(syncKey), generation, keyId, purpose: 'firstKey' };
  const isMine = await storeFor(asker, async tx => {
    // Another tab may have made one since. It is the same account, so both send that
    const now = await moveIn(tx);
    if (now && fits(now) && now.wrappedPendingKey !== before?.wrappedPendingKey) return false;
    await startMoveIn(tx, record);
    return true;
  });
  return isMine ? { record, syncKey } : pendingFirstKey(asker, generation);
}

// ---------------------------------------------------------------- The key under another password

/** `inStep`: the server's key opens with this vault's password, as far as is known here */
export type KeyStanding = 'inStep' | 'changedElsewhere';

/**
 * Wrap the key of a joined device with a password, for the server to have.
 * @param replaces - The server's time of the key that it is to replace. Without it, that which was last seen
 * @param found - The hash of that key, if it is this device's own
 * @returns What stores it as owed, in the transaction in which the password comes to count. That
 * says false, and has stored nothing, if this device has left or joined meanwhile: wrap it again
 */
export async function wrapForServer(password: string, replaces?: KeyCondition, found?: string): Promise<(tx: OweTransaction) => Promise<boolean>> {
  const joining = await syncRepository.getJoining(); // first, as in `ownConnection`
  if (joining === undefined) return async tx => await deviceIn(tx) === undefined;
  const userId = (await syncRepository.getMetadata())?.userId;

  let wrappedKey: string | undefined;
  try {
    const opened = await syncRepository.openDevice();
    if (opened && userId) wrappedKey = await wrapSyncKey(opened.syncKey, password, userId, opened.device.generation);
  } catch (error) {
    // The password can be changed all the same. This device could do nothing for the server's key with either
    if (!(error instanceof CryptoError)) throw error;
  }

  const hash = wrappedKey && await hashOf(wrappedKey);
  return async tx => {
    const device = await deviceIn(tx);
    if (device?.wrappedSyncKey !== joining) return false;
    await putDeviceIn(tx, wrappedKey && hash ? owing(device, wrappedKey, withOwnKey(device.ownKeys, hash, found), replaces) : { ...device, passwordChangedElsewhere: true });
    return true;
  };
}

type OweTransaction = Pick<IDBPTransaction<JotteryDB, ['sealed_sync'], 'readwrite'>, 'objectStore'>;
type OweAllTransaction = Pick<IDBPTransaction<JotteryDB, ['sealed_sync', 'sealed_move'], 'readwrite'>, 'objectStore'>;

/**
 * As `wrapForServer`, for a change of the password: every key that this device holds, so the one
 * that it made and hasn't joined with yet too. The account can have that by now, or get it later.
 */
export async function wrapAllForServer(password: string): Promise<(tx: OweAllTransaction) => Promise<boolean>> {
  const owe = await wrapForServer(password);
  const record = await syncRepository.getMove();
  const userId = (await syncRepository.getMetadata())?.userId;
  let owedWrappedKey: string | undefined;
  try {
    if (record && userId) owedWrappedKey = await wrapSyncKey(await openStoredKey(record.wrappedPendingKey), password, userId, record.generation);
  } catch (error) {
    if (!(error instanceof CryptoError)) throw error; // damaged, so no use to anybody
  }
  return async tx => {
    const now = await moveIn(tx);
    if (now?.wrappedPendingKey !== record?.wrappedPendingKey || !await owe(tx)) return false;
    if (now) await putMoveIn(tx, { ...withoutPendingOwed(now), ...(owedWrappedKey && { owedWrappedKey }) });
    return true;
  };
}

const withoutPendingOwed = ({ owedWrappedKey: _owed, ...record }: MoveRecord): MoveRecord => record;

/**
 * Send what is owed for the key that this device made and hasn't joined with, if the account has
 * that key by now. It replaces only what this device sent: anything else is from one that has
 * joined with it, and that one's password counts.
 * @returns Nothing if none is owed, or the account doesn't have that key
 */
export async function sendPendingKey(asker: Asker, password?: string): Promise<KeyStanding | undefined> {
  let standing: KeyStanding | undefined;
  for (let tries = 1; ; tries++) {
    if (!(await syncRepository.getMove())?.owedWrappedKey) return standing;
    const { situation, vault } = await readSituation(asker);
    const record = await syncRepository.getMove();
    if (!record?.owedWrappedKey || situation !== 'committed' || vault?.state !== 'ready' || vault.keyId !== record.keyId) return standing;
    const { owedWrappedKey, generation, keyId, ownKeys } = record;
    const isStill = (now: MoveRecord | undefined): now is MoveRecord =>
      now?.wrappedPendingKey === record.wrappedPendingKey && now.owedWrappedKey === owedWrappedKey;
    const settle = (settled: KeyStanding) => storeFor(asker, async tx => {
      const now = await moveIn(tx);
      if (!isStill(now)) return; // the password was changed again meanwhile
      standing = settled;
      await putMoveIn(tx, withoutPendingOwed(now));
      // The account won't have the one before this again
      const device = await deviceIn(tx);
      if (device?.owedKey) await putDeviceIn(tx, withoutOwed(device));
    });

    const found = await hashOf(vault.wrappedKey);
    if (vault.wrappedKey === owedWrappedKey) { await settle('inStep'); continue; }
    if (!ownKeys?.includes(found)) {
      const { userId } = (await syncRepository.getMetadata()) ?? {};
      const isSame = password !== undefined && userId !== undefined && await opensWith(vault, password, userId)
        && await opensWith({ wrappedKey: owedWrappedKey, generation, keyId }, password, userId);
      await settle(isSame ? 'inStep' : 'changedElsewhere');
      continue;
    }
    if (tries > MAX_TRIES) throw new SealedSyncError('unexpected');

    // Known as this device's before it is sent, as the reply can be lost
    const hash = await hashOf(owedWrappedKey);
    const isKnown = await storeFor(asker, async tx => {
      const now = await moveIn(tx);
      if (!isStill(now)) return false;
      await putMoveIn(tx, { ...now, ownKeys: withOwnKey(now.ownKeys, hash, found) });
      return true;
    });
    if (!isKnown) continue;
    try {
      await putVaultKey(asker.server, { generation, keyId, wrappedKey: owedWrappedKey }, { ifUpdatedAt: vault.keyUpdatedAt });
      await settle('inStep');
    } catch (error) {
      // Something was written since, and the vault says what
      if (!(error instanceof SealedSyncError) || !['key_changed', 'vault_changed'].includes(error.reason)) throw error;
    }
  }
}

/**
 * What a device that joins with the key that it made owes the server for it still.
 * @param written - What the server has
 */
export async function owedOnJoining(
  record: MoveRecord | undefined, { wrappedKey, keyUpdatedAt }: { wrappedKey: string; keyUpdatedAt: string }
): Promise<Pick<SealedDevice, 'owedKey' | 'ownKeys'> | undefined> {
  if (!record?.owedWrappedKey) return undefined;
  const found = await hashOf(wrappedKey);
  if (!record.ownKeys?.includes(found)) return undefined; // of another key, or another device's, which counts
  return {
    owedKey: { wrappedKey: record.owedWrappedKey, keyUpdatedAt },
    ownKeys: withOwnKey(record.ownKeys, await hashOf(record.owedWrappedKey), found),
  };
}

function owing(device: SealedDevice, wrappedKey: string, ownKeys: string[], replaces?: KeyCondition): SealedDevice {
  // One that is owed already goes by what was there before it. What was seen since may be another device's
  const seen = (device.owedKey ?? device).keyUpdatedAt;
  const time = replaces ? ('ifUpdatedAt' in replaces ? replaces.ifUpdatedAt : undefined) : seen;
  const owedKey: OwedKey = { wrappedKey, ...(time !== undefined && { keyUpdatedAt: time }) };
  return { ...device, owedKey, ownKeys };
}

const withoutOwed = ({ owedKey: _owed, ...device }: SealedDevice): SealedDevice => device;
const withoutMark = ({ passwordChangedElsewhere: _told, ...device }: SealedDevice): SealedDevice => device;

/**
 * The server's key is this device's since a time.
 * @param of - What was owed when that was asked. If it is what the server has, it is settled.
 * What was owed after it can now replace the server's, unless it knows of a later one
 */
function inStep(device: SealedDevice, keyUpdatedAt: string, of: OwedKey, isSettled: boolean): SealedDevice {
  const { owedKey } = device;
  if (isSettled && owedKey?.wrappedKey === of.wrappedKey) return withoutMark(withoutOwed(device));
  return owedKey && owedKey.keyUpdatedAt === of.keyUpdatedAt ? { ...device, owedKey: { ...owedKey, keyUpdatedAt } } : device;
}

/** Of a server that is behind, or of another version, this says nothing for good. In the others this device has to join */
const PASSING: Situation[] = ['lowerGeneration', 'oldServer'];

/**
 * Send the server what a change of the password owes it, if anything is owed, for the key that the
 * account has: this device's, or the one that it made and hasn't joined with. It gives way to a
 * key that another device has written since, and that is remembered until it is settled.
 * @param password - The vault's, if it is at hand: another device may have been given the same
 * @throws SealedSyncError if it can't be sent now, and it stays owed. Or if the account has
 * another key by now: then it isn't owed any more, as this device has to join
 */
export async function sendOwedKey(from?: Asker, password?: string): Promise<KeyStanding> {
  const asker = from ?? await ownConnection();
  const pending = await sendPendingKey(asker, password);
  if (pending) return pending;
  for (let tries = 1; ; tries++) {
    const { userId, device: { owedKey, generation, keyId, keyUpdatedAt: before, ownKeys, passwordChangedElsewhere } } = await heldBy(asker);
    if (!owedKey) return passwordChangedElsewhere ? 'changedElsewhere' : 'inStep';
    if (tries > MAX_TRIES) throw new SealedSyncError('unexpected');
    const { wrappedKey, keyUpdatedAt: replaces } = owedKey;
    let refusal: SealedSyncError;

    try {
      const { keyUpdatedAt } = await putVaultKey(
        asker.server, { generation, keyId, wrappedKey }, replaces === undefined ? { replace: true } : { ifUpdatedAt: replaces }
      );
      await changeDevice(asker, device => ({
        ...inStep(device, keyUpdatedAt, owedKey, true),
        // Another time by now is from a later answer than this one
        ...(device.keyUpdatedAt === before && { keyUpdatedAt }),
      }));
      continue; // the password may have been changed again meanwhile
    } catch (error) {
      if (!(error instanceof SealedSyncError) || !['key_changed', 'vault_changed'].includes(error.reason)) throw error;
      refusal = error;
    }

    // Something was written since: by this device, if a reply was lost, or by another
    const { situation, vault } = await readSituation(asker);
    if (situation !== 'current' || vault?.state !== 'ready') {
      if (!PASSING.includes(situation)) await changeDevice(asker, withoutOwed);
      throw refusal;
    }
    const written = vault.wrappedKey;
    const hash = await hashOf(written);
    const isSame = written === wrappedKey || (password !== undefined && userId !== undefined && !ownKeys?.includes(hash)
      // Both, as what is owed may be for a later password by now
      && await opensWith({ wrappedKey: written, generation, keyId }, password, userId)
      && await opensWith({ wrappedKey, generation, keyId }, password, userId));
    // But it hasn't. This is no reason for the notes to wait
    if (refusal.reason === 'vault_changed' && !isSame) throw new SealedSyncError('unexpected');
    await changeDevice(asker, device => {
      if (isSame || device.ownKeys?.includes(hash)) return inStep(device, vault.keyUpdatedAt, owedKey, isSame);
      return device.owedKey?.wrappedKey === wrappedKey ? { ...withoutOwed(device), passwordChangedElsewhere: true } : device;
    });
  }
}

/** What is stored of the joining that something was started with */
function heldBy(asker: Connection): Promise<{ userId?: string; device: SealedDevice }> {
  return readTogether([STORES.SYNC_METADATA, STORES.SEALED_SYNC], async tx => {
    const account = await connectedIn(tx, asker);
    const device = account && await deviceIn(tx);
    if (!device) throw new SyncStopped('left');
    return { userId: account.userId, device };
  });
}

/**
 * Wrap the server's key with this password: a repair, for which the person was asked, as another
 * device may have changed the password. It is owed from then on, like after a change of the password.
 * @throws As `sendOwedKey`
 */
export async function rewrapSyncKey(password: string, condition: { ifUpdatedAt: string } | { replace: true }): Promise<KeyStanding> {
  const asker = await ownConnection();
  if (asker.joining === undefined) throw new SyncStopped('left');
  const owe = await wrapForServer(password, condition);
  await storeFor(asker, async tx => { if (!await owe(tx)) throw new SyncStopped('left'); });
  return sendOwedKey(asker, password);
}

/**
 * Find out whether the server's key opens with this vault's password, which only whoever has it
 * at hand can, such as an unlock. What is owed is sent first. The answer is remembered.
 *
 * A server that has an older key of this device's own is given it under this password again. If
 * it isn't the vault's any more, as another tab has changed it, this says what is known, and
 * neither stores nor sends anything for it: that tab has done so for the one of now.
 * @throws As `sendOwedKey`, and SyncStopped if the account isn't the one that this device has joined
 */
export async function checkServerPassword(password: string): Promise<KeyStanding> {
  const { userId, ...asker } = await ownConnection();
  if (asker.joining === undefined || !userId) throw new SyncStopped('left');
  const envelope = await envelopeOpenedBy(password);
  if (!envelope) return sendOwedKey(asker);
  await sendOwedKey(asker, password);
  const { situation, vault } = await readSituation(asker);
  if (situation !== 'current') throw new SyncStopped(STOPS[situation]);
  if (vault?.state !== 'ready') throw new SyncStopped('unreadableReply');
  const hash = await hashOf(vault.wrappedKey);
  const opens = await opensWith(vault, password, userId);
  const isOwn = ({ ownKeys }: SealedDevice) => !!ownKeys?.includes(hash);
  const isStill = (device: SealedDevice) => device.owedKey === undefined && device.keyUpdatedAt === vault.keyUpdatedAt;

  if (!opens && isOwn((await heldBy(asker)).device)) {
    const owe = await wrapForServer(password, { ifUpdatedAt: vault.keyUpdatedAt }, hash);
    await storeWhile(asker, envelope, async tx => {
      const device = await deviceIn(tx);
      if (device && isStill(device)) await owe(tx);
    });
    return sendOwedKey(asker, password);
  }

  await storeWhile(asker, envelope, async tx => {
    const device = await deviceIn(tx);
    if (!device || !isStill(device) || opens !== !!device.passwordChangedElsewhere) return;
    await putDeviceIn(tx, opens ? withoutMark(device) : { ...device, passwordChangedElsewhere: true });
  });
  return (await heldBy(asker)).device.passwordChangedElsewhere ? 'changedElsewhere' : 'inStep';
}

/** Store something for a password, unless another tab has changed that since. Its own change counts then */
function storeWhile(asker: Connection, envelope: Envelope, write: (tx: AccountTransaction) => Promise<void>): Promise<void> {
  return storeFor(asker, async tx => { if (await isEnvelopeIn(tx, envelope)) await write(tx); });
}
