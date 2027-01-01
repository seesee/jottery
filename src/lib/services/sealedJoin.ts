/**
 * Joining a sealed account (docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "Joining"):
 * this device gets the account's key, and is in the account from the one transaction that stores
 * it. What it holds from before is then held against what the server has (sealedOldItems.ts), by
 * the sync that follows at once, or by the next one if that is stopped. No password is needed
 * for that any more.
 *
 * All of it is done in the turn of a sync, so nothing of version 1 is under way (syncLock.ts).
 *
 * Nothing in the interface calls this until sealed sync is switched on
 * (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
 */

import { CryptoError } from '../errors';
import { STORES, writeTogether } from './db';
import { deriveSyncKeys, SealedDataError, unwrapSyncKey } from './sealedFormat';
import { stopFor, SyncStopped, type SealedOutcome, type StopReason } from './sealedRun';
import { syncInTurn, type OnPage } from './sealedSync';
import { opensWith, ownConnection, owedOnJoining, putFirstKey, readSituation, STOPS, type AccountSituation, type Asker } from './sealedVault';
import { alone } from './syncLock';
import { connectedIn, joinIn, JOINING_STORES, moveIn, storedKeyOf, syncRepository } from './syncRepository';
import { envelopeOpenedBy, isEnvelopeIn, type Envelope } from './vaultPassword';

export type JoinStop = StopReason
  | 'newAccount' // it has no key yet, see `putFirstKey`
  | 'unknownUser' // the connection doesn't say whose it is, and no key opens without that. Connecting again does
  | 'unreadableKey'; // what the server has is no key that any password opens

/**
 * `isIn`: whether this device is in the account all the same, by this try or an earlier one, and if
 * only by a key that the account had before. Nothing of version 1 syncs then, and the next sync, or
 * `join` if it needs the key, goes on with what is left.
 * `isInNow`: in by the key that the account has now, as far as the server last said. Nothing is needed of a person then
 * `hasOwnKey`: this device made the account's key itself, and can join with it, see `joinWithOwnKey`
 */
export type JoinResult =
  /** In the account, and everything from before is held against it. `sync` says what the sync did that did so */
  | { state: 'joined'; sync: SealedOutcome; passwordDiffers?: true }
  /** Of the account. It can have been given another key while this device joined */
  | { state: 'needsPassword'; isIn: boolean; hasOwnKey?: true }
  | { state: 'wrongPassword'; isIn: boolean; hasOwnKey?: true }
  | { state: 'syncIsRunning'; isIn: boolean }
  /** `sync` says what the last one did, if one ran last */
  | { state: 'stopped'; reason: JoinStop; isIn: boolean; isInNow?: true; hasOwnKey?: true; retryAfterSeconds?: number; error?: unknown; sync?: SealedOutcome };

type Unfinished<Of> = Of extends { isIn: boolean } ? Omit<Of, 'isIn'> : Of;
/** The same before it is known whether this device is in */
type Answer = Unfinished<JoinResult>;

/** An account's key, as `putFirstKey` or a move gives it */
export interface AccountKey {
  syncKey: Uint8Array;
  generation: number;
  keyId: string;
}

type Joiner = Asker & { userId: string };

/** So often the account can be given another key meanwhile, all of which the password opens */
const MAX_TRIES = 3;

/**
 * Join the account that this device is connected to, or go on with that.
 * @param password - The notes password that the account's key is wrapped with. It needn't be this
 * vault's: that stays as it is, and this device then remembers that the two differ
 */
export const join = (password?: string, turn: Turn = alone, watch?: JoinWatch): Promise<JoinResult> =>
  untilJoined(turn, (asker, found) => enterWithPassword(asker, found, password), watch);

/**
 * Join with a key that this device has at hand, right after it gave it to the account.
 * @param password - This vault's, which the key was wrapped with. If it isn't any more, this
 * changes nothing and says `needsPassword`: the key has to be wrapped again first, which
 * `putFirstKey` does. Without it, the vault's password is taken to differ from the account's
 */
export const joinWith = (key: AccountKey, password?: string, turn: Turn = alone): Promise<JoinResult> =>
  untilJoined(turn, async (asker, { situation, vault }) => {
    if (vault?.state !== 'ready' || !['needsKey', 'committed'].includes(situation)) return stoppedBy(situation);
    if (vault.generation !== key.generation || vault.keyId !== key.keyId) return { state: 'stopped', reason: 'moving' };
    if (password === undefined) return enter(asker, key, vault, null);
    const envelope = await envelopeOpenedBy(password);
    if (!envelope) return { state: 'needsPassword', ...await ownAt(situation) };
    return enter(asker, key, vault, envelope, { isTheAccounts: await opensWith(vault, password, asker.userId), isNeeded: true });
  });

/**
 * Join with the key that this device made for the account, where the server has it under a
 * password that nobody here knows. This vault keeps its own.
 */
export const joinWithOwnKey = (turn: Turn = alone, watch?: JoinWatch): Promise<JoinResult> =>
  untilJoined(turn, async (asker, { situation, vault }) => {
    const own = situation === 'committed' ? await openOwnKey() : null;
    if (vault?.state !== 'ready' || !own) return situation === 'committed' ? { state: 'needsPassword' } : stoppedBy(situation);
    return enter(asker, own, vault, null);
  }, watch);

/** For whoever shows how far it is */
export interface JoinWatch {
  /** This device is in the account, so nothing more is needed of the person. All that is there is read after that */
  onEntered?: () => void | Promise<void>;
  onPage?: OnPage;
}

/** Who waits for whom: `alone`, or nothing for whoever is alone already */
export type Turn = (run: () => Promise<Answer>) => Promise<Answer | 'taken'>;
/** For a move, which has the turn of a sync from its start to its end */
export const inThisTurn: Turn = run => run();

/** What keeps this device from entering the account, or undefined once it is in */
type Entering = (asker: Joiner, found: AccountSituation) => Promise<Answer | undefined>;

async function untilJoined(turn: Turn, enterIt: Entering, watch?: JoinWatch): Promise<JoinResult> {
  const last: Last = { vault: null };
  const answer = await tryToJoin(turn, enterIt, last, watch);
  // The account can be given another key after this device entered it, and what comes then may fail
  if (answer.state === 'joined') return answer;
  const device = await syncRepository.getSealedDevice();
  const isInNow = answer.state === 'stopped' && !!device && last.vault?.state === 'ready' && last.vault.generation === device.generation && last.vault.keyId === device.keyId;
  return { ...answer, isIn: !!device, ...(isInNow && { isInNow }) };
}

/** What the server last said of the account. Null if that is over, or it never said */
interface Last { vault: AccountSituation['vault'] }

async function tryToJoin(turn: Turn, enterIt: Entering, last: Last, watch?: JoinWatch): Promise<Answer> {
  try {
    const result = await turn(async () => {
      for (let tries = 1; ; tries++) {
        // Again each time, as this device is in another joining since
        const { userId, ...asker } = await ownConnection();
        if (!userId) return { state: 'stopped', reason: 'unknownUser' } as const;
        const found = await readSituation(asker);
        last.vault = found.vault;
        if (found.situation !== 'current') {
          const refusal = await enterIt({ ...asker, userId }, found);
          // For the key before this one it was right
          if (refusal) return refusal.state === 'wrongPassword' && tries > 1 ? { ...refusal, state: 'needsPassword' } as const : refusal;
        }
        await watch?.onEntered?.();
        const sync = await syncInTurn(asker.server, watch?.onPage);
        if (sync.stopped && Object.values(STOPS).includes(sync.stopped)) last.vault = null; // the account is another by now
        if (sync.stopped !== 'needsKey' || tries === MAX_TRIES) return await resultOf(sync);
      }
    });
    return result === 'taken' ? { state: 'syncIsRunning' } : result;
  } catch (error) {
    const stop = stopFor(error);
    return { state: 'stopped', reason: stop?.reason ?? 'failed', retryAfterSeconds: stop?.retryAfterSeconds, ...(!stop && { error }) };
  }
}

async function resultOf(sync: SealedOutcome): Promise<Answer> {
  const { stopped, retryAfterSeconds, error } = sync;
  if (stopped === 'needsKey') return { state: 'needsPassword' };
  const device = await syncRepository.getSealedDevice();
  if (!device || device.joinStage) return { state: 'stopped', reason: stopped ?? 'left', retryAfterSeconds, error, sync };
  return { state: 'joined', sync, ...(device.passwordChangedElsewhere && { passwordDiffers: true }) };
}

const stoppedBy = (situation: AccountSituation['situation']): Answer =>
  ({ state: 'stopped', reason: situation === 'newAccount' || situation === 'current' ? 'newAccount' : STOPS[situation] });

/** The key that this device made for the account, if it can still be read */
async function openOwnKey(): Promise<AccountKey | null> {
  try {
    const own = await syncRepository.openMove();
    return own && { syncKey: own.syncKey, generation: own.record.generation, keyId: own.record.keyId };
  } catch (error) {
    if (error instanceof CryptoError) return null;
    throw error;
  }
}

/** To be said wherever that key would do */
const ownAt = async (situation: AccountSituation['situation']): Promise<{ hasOwnKey?: true }> =>
  situation === 'committed' && await openOwnKey() ? { hasOwnKey: true } : {};

async function enterWithPassword(asker: Joiner, { situation, vault }: AccountSituation, password?: string): Promise<Answer | undefined> {
  if (vault?.state !== 'ready' || !['needsKey', 'committed'].includes(situation)) return stoppedBy(situation);
  const own = await ownAt(situation);
  if (password === undefined) return { state: 'needsPassword', ...own };

  const { generation, keyId } = vault;
  let syncKey: Uint8Array | undefined;
  try {
    syncKey = await unwrapSyncKey(vault.wrappedKey, password, asker.userId, generation);
  } catch (error) {
    if (!(error instanceof SealedDataError)) throw error;
    if (error.reason !== 'wrongPassword') return { state: 'stopped', reason: 'unreadableKey', ...own };
  }
  const envelope = await envelopeOpenedBy(password);
  if (syncKey) {
    // Of another key than the vault says, nothing that it holds would open
    if ((await deriveSyncKeys(syncKey)).keyId !== keyId) return { state: 'stopped', reason: 'unreadableKey', ...own };
    return enter(asker, { syncKey, generation, keyId }, vault, envelope);
  }
  // This vault's password, changed since this device gave the account its key. It is given that
  // again under this one. Any other password mustn't get that far: the key would be wrapped with it
  if (!own.hasOwnKey || !envelope) return { state: 'wrongPassword', ...own };
  const made = await putFirstKey(password);
  if (!made.isStored) return { state: 'wrongPassword', ...own };
  return enter(asker, made, made, envelope, { isNeeded: true });
}

/**
 * Store the key, with which this device is in the account.
 * @param found - What the server has of it, without the text if this device has just sent that
 * @param envelope - What the account's password opened of this vault. Null if it isn't the vault's own
 * @param isNeeded - Store nothing if it isn't the vault's any more
 */
async function enter(
  asker: Joiner,
  { syncKey, generation, keyId }: AccountKey,
  found: { keyUpdatedAt: string; wrappedKey?: string },
  envelope: Envelope | null,
  { isTheAccounts = true, isNeeded = false } = {}
): Promise<Answer | undefined> {
  const wrappedSyncKey = await storedKeyOf(syncKey);
  const move = await syncRepository.getMove();
  const owed = found.wrappedKey === undefined ? undefined : await owedOnJoining(move, { ...found, wrappedKey: found.wrappedKey });
  const isIn = await writeTogether([...JOINING_STORES, STORES.ENCRYPTION], async tx => {
    if (!await connectedIn(tx, asker)) throw new SyncStopped('left');
    const isOwn = !!envelope && await isEnvelopeIn(tx, envelope);
    if (isNeeded && !isOwn) return false;
    const isInStep = isOwn && isTheAccounts;
    const isSame = (await moveIn(tx))?.owedWrappedKey === move?.owedWrappedKey;
    if (!isInStep && !isSame) return 'again'; // the password was changed meanwhile
    await joinIn(tx, {
      wrappedSyncKey, generation, keyId, keyUpdatedAt: found.keyUpdatedAt, joinStage: 'prepare',
      ...(!isInStep && (owed ?? { passwordChangedElsewhere: true })),
    });
    return true;
  });
  if (isIn === 'again') return enter(asker, { syncKey, generation, keyId }, found, envelope, { isTheAccounts, isNeeded });
  return isIn ? undefined : { state: 'needsPassword', hasOwnKey: true }; // only its own is given again like that
}
