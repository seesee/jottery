/**
 * What the account that this device syncs needs from the person, and what is done when they say
 * so: upgrading it, giving the password of a key that another device made, uploading again after
 * the server's notes were deleted. docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "What
 * the user sees".
 *
 * With a server that doesn't offer the new kind of sync this shows nothing and changes nothing. To
 * know that, it asks for the vault once as the app is unlocked, and when the settings are opened.
 *
 * No password is kept here. The one that was typed to unlock is tried first, and then forgotten.
 */

import { get, writable } from 'svelte/store';
import { isLocked, syncStopped } from '../stores/appStore';
import { reloadVault } from '../stores/storeHelpers';
import type { AccountNotes, MoveRecord, PasswordCase } from '../types';
import { verifyUnlockPassword } from './initService';
import { keyManager } from './keyManager';
import { SealedDataError, unwrapSyncKey } from './sealedFormat';
import { inThisTurn, join, joinWith, joinWithOwnKey, type JoinResult, type JoinStop, type JoinWatch } from './sealedJoin';
import type { MovePurpose } from './sealedMove';
import { stopFor, SyncStopped } from './sealedRun';
import { checkServerPassword, ownConnection, putFirstKey, readSituation, rewrapSyncKey, type AccountSituation, type Asker } from './sealedVault';
import { alone, isMovedElsewhere } from './syncLock';
import { getServerStatus } from './syncClient';
import { syncRepository } from './syncRepository';
import { syncService } from './syncService';
import { shownName } from './syncTexts';
import { rejectedRemoteRecords } from './vaultHealthService';

// ---------------------------------------------------------------- What is shown

/** `none` includes everything that sorts itself out with the next sync */
export type AccountNeed =
  | { kind: 'none' }
  /** `isNew`: it wasn't offered before. `neverSynced`: this device can't know whether another has done it already */
  | { kind: 'upgrade'; isNew: boolean; neverSynced: boolean; /** Another device's name, if one is at it. Null if it has none */ begunBy?: string | null }
  /** A move of this device's own that was stopped, or that the app was closed in */
  /** `mayBeDone`: its commit was sent, and nobody knows what came of that */
  | { kind: 'unfinished'; purpose: MovePurpose; mayBeDone?: true }
  /**
   * The password of the account's key. `isIn`: this device is in the account already. Which device made
   * the key nobody can know: the server doesn't say, and one that was seen at it can have given up
   */
  | { kind: 'password'; why: 'upgraded' | 'replaced' | 'own'; isIn: boolean; hasOwnKey: boolean; trouble?: JoinStop; /** One was right, and the account has another key by now */ isAnother?: true }
  | { kind: 'emptied'; isPaused: boolean }
  /** `canDelete`: deleting the server's notes is the way back */
  | { kind: 'behind'; canDelete: boolean }
  | { kind: 'oldServer' };

const NONE: AccountNeed = { kind: 'none' };

/** Of a move as it is stored. A first key is none that anybody has to go on with */
export const unfinished = (record?: MoveRecord): AccountNeed | undefined =>
  record && record.purpose !== 'firstKey' ? { kind: 'unfinished', purpose: record.purpose, ...(record.isCommitSent && { mayBeDone: true }) } : undefined;

export const accountNeed = writable<AccountNeed>(NONE);
/**
 * A joining whose password was right. What is left takes as long as the account is large, and needs
 * nobody, so it goes on without its dialogue. `done`: it is over, or goes on by itself, and ended while that was hidden
 */
export type JoinView = { step: 'joining'; progress?: { read: number; of: number } } | { step: 'done'; tone: 'success' | 'info'; text: { key: string } };
export const joinView = writable<JoinView | null>(null);
/** Whether the encryption key can be replaced: this device is in the account, and the server lets accounts move */
export const canReplaceKey = writable(false);
/** Why this vault's password isn't the account's, for as long as it isn't */
export const passwordCase = writable<PasswordCase | undefined>(undefined);
/** The server is still to be sent its key under the password of now */
export const isPasswordOwed = writable(false);

/** For when the app locks */
export function forgetAccount(): void {
  accountNeed.set(NONE);
  joinView.set(null);
  isMovingElsewhere = false;
  canReplaceKey.set(false);
  passwordCase.set(undefined);
  isPasswordOwed.set(false);
  syncStopped.set(null);
}

// ---------------------------------------------------------------- One thing at a time

let line: Promise<unknown> = Promise.resolve();
/** Two at once could each make the account a first key, or ask for the same password */
function inLine<Result>(run: () => Promise<Result>): Promise<Result> {
  const turn = line.then(run, run);
  line = turn.catch(() => {});
  return turn;
}

/** So often, and so far apart, another window's sync is waited for */
const MAX_WAITS = 60;
let waitMs = 1000;
/** For tests, which don't wait */
export function setWait(ms: number): void {
  waitMs = ms;
}

/** Do something that needs the turn of a sync, as soon as it can be had */
export async function inTurnSoon<Result extends { state: string }>(run: () => Promise<Result>, isOver: () => boolean = () => get(isLocked)): Promise<Result> {
  for (let waits = 0; ; waits++) {
    const result = await run();
    if (result.state !== 'syncIsRunning' || waits === MAX_WAITS || isOver()) return result;
    await new Promise(resolve => setTimeout(resolve, waitMs));
  }
}

/**
 * An ordinary sync after a joining or a move. Those have the turn of one, so what the person wrote
 * meanwhile hasn't gone up, and a message of the server, which comes only once, started nothing.
 */
export async function syncAfterwards(): Promise<void> {
  if (!keyManager.isLocked()) await syncService.syncNow().catch(error => { console.warn('[Account] Could not sync afterwards:', error); });
}

// ---------------------------------------------------------------- Looking

const showCase = async (notes?: AccountNotes): Promise<void> => {
  const device = await syncRepository.getSealedDevice();
  const metadata = await syncRepository.getMetadata();
  const known = notes ?? metadata?.account;
  passwordCase.set(device?.passwordChangedElsewhere ? known?.passwordCase ?? 'cannotOpen' : undefined);
  isPasswordOwed.set(!!device?.owedKey || !!metadata?.serverKeyStale || !!(await syncRepository.getMove())?.owedWrappedKey);
};

/** Show whether the password is the account's, as it is stored. After this device's was changed */
export const showPassword = (): Promise<void> => showCase();

/**
 * Find out what the account is to this device, do what needs no answer, and show what does.
 * @param password - The one that unlocked this vault, where it has just been typed
 */
export function lookAtAccount(password?: string): Promise<AccountNeed> {
  return inLine(() => look(password));
}

async function look(password?: string): Promise<AccountNeed> {
  let asker: Asker;
  let found: AccountSituation;
  try {
    asker = await ownConnection();
    found = await readSituation(asker);
  } catch (error) {
    const stop = stopFor(error);
    if (!stop) throw error;
    if (stop.reason === 'left' || stop.reason === 'locked') {
      accountNeed.set(NONE);
    } else {
      await showCase(); // what is known goes on being shown while the server can't be asked
    }
    return get(accountNeed);
  }
  const need = await needOf(asker, found, password);
  if (!keyManager.isLocked()) accountNeed.set(need);
  return need;
}

/** What this device had begun goes on in another window, so there is nothing to carry on with yet */
let isMovingElsewhere = false;
/** Whether a sync that ended well can have changed what is shown */
export const isLookDue = (): boolean => get(accountNeed).kind !== 'none' || isMovingElsewhere;

async function needOf(asker: Asker, found: AccountSituation, password?: string): Promise<AccountNeed> {
  const { situation, vault, highestGeneration } = found;
  const metadata = await syncRepository.getMetadata();
  const isJoined = asker.joining !== undefined;
  const move = vault?.move;
  const begunBy = move && !move.mine ? move.device && shownName(move.device) || null : undefined;
  // Of an account that was never sealed, where that is off: today's sync goes on as it always has
  const isEmptied = situation === 'serverEmpty' && (!!vault?.sealedSync || isJoined || highestGeneration > 0);
  const notes = await syncRepository.changeAccountNotes(before => ({
    ...before,
    // What isn't asked any more, or has anything again, isn't to be waited for
    emptied: isEmptied ? before.emptied : undefined,
  }), asker);
  canReplaceKey.set(situation === 'current' && !!vault?.sealedSync);

  const begun = unfinished(await syncRepository.getMove());
  isMovingElsewhere = false;
  if (begun && (situation === 'current' || situation === 'needsUpgrade')) {
    await showCase(notes);
    isMovingElsewhere = await isMovedElsewhere();
    return isMovingElsewhere ? NONE : begun;
  }

  switch (situation) {
    case 'current':
      if (password !== undefined) await checkPassword(asker, password);
      await showCase();
      return NONE;
    case 'needsKey':
    case 'committed':
      return joinOrAsk(asker, situation, password);
    case 'needsUpgrade':
      if (!vault?.sealedSync) return NONE;
      await showCase(notes);
      return { kind: 'upgrade', isNew: !notes.isOffered, neverSynced: !metadata?.lastSyncAt, ...(begunBy !== undefined && { begunBy }) };
    case 'newAccount':
      if (!vault?.sealedSync || password === undefined) return NONE;
      await giveFirstKey(password);
      return NONE;
    case 'serverEmpty': {
      if (!isEmptied) return NONE;
      const { emptied } = await syncRepository.changeAccountNotes(before => ({ ...before, emptied: before.emptied ?? 'asked' }), asker);
      return { kind: 'emptied', isPaused: emptied === 'paused' };
    }
    case 'lowerGeneration':
      return { kind: 'behind', canDelete: vault?.state !== 'legacy' };
    case 'oldServer':
      return isJoined || highestGeneration > 0 ? { kind: 'oldServer' } : NONE;
  }
}

/** Is this vault's password the account's? If the server can't be asked, that stays as it was */
async function checkPassword(asker: Asker, password: string): Promise<void> {
  try {
    if (await checkServerPassword(password) === 'inStep') return void await rememberCase(asker, undefined);
    const { vault } = await readSituation(asker);
    const { userId } = await syncRepository.getMetadata() ?? {};
    if (vault?.state !== 'ready' || !userId) return;
    const isDamaged = await unwrapSyncKey(vault.wrappedKey, password, userId, vault.generation)
      .then(() => true, (error: unknown) => error instanceof SealedDataError && error.reason !== 'wrongPassword');
    await rememberCase(asker, isDamaged ? 'damaged' : 'cannotOpen');
  } catch (error) {
    if (!stopFor(error)) throw error;
  }
}

/** That it was changed elsewhere is known only once, and says more than that it doesn't open */
const rememberCase = (asker: Asker, found: PasswordCase | undefined) => syncRepository.changeAccountNotes(before => ({
  ...before, passwordCase: found === 'cannotOpen' ? before.passwordCase === 'changedElsewhere' ? 'changedElsewhere' : found : found,
}), asker);

// ---------------------------------------------------------------- Joining

/** Read everything again, and say what the sync of it came to. Not for one that never began */
async function shown(result: JoinResult): Promise<JoinResult> {
  if (result.state === 'syncIsRunning') return result;
  await reloadVault();
  if ('sync' in result && result.sync) await syncService.showOutcome(result.sync);
  else if (result.state === 'stopped' && result.isIn) setStopped(result);
  if (result.state === 'joined') await rememberJoined(result);
  return result;
}

/** This device is in the account now, whoever brought it there */
export async function rememberJoined({ passwordDiffers }: Pick<Extract<JoinResult, { state: 'joined' }>, 'passwordDiffers'>): Promise<void> {
  rejectedRemoteRecords.set([]); // what version 1's server sent is nothing to the account now
  await remember(before => ({ ...before, passwordCase: passwordDiffers ? 'changedElsewhere' : undefined }));
  await showCase();
}

const OF_JOINING = ['newAccount', 'unknownUser', 'unreadableKey'] as const;
function setStopped({ reason, retryAfterSeconds }: { reason: JoinStop; retryAfterSeconds?: number }): void {
  if (!(OF_JOINING as readonly string[]).includes(reason)) syncStopped.set({ reason: reason as SyncStopped['reason'], retryAfterSeconds });
}

/** What is left to ask after a try, which is nothing if this device is in and has the key */
async function needAfter(asker: Asker, situation: 'needsKey' | 'committed', result?: JoinResult): Promise<AccountNeed> {
  if (result?.state === 'joined') return NONE;
  if (result?.state === 'stopped' && result.isInNow) return NONE;
  const isIn = result ? result.isIn : asker.joining !== undefined;
  const why = situation === 'committed' ? 'own' : asker.joining !== undefined ? 'replaced' : 'upgraded';
  return {
    kind: 'password', why, isIn, hasOwnKey: !!(result && 'hasOwnKey' in result && result.hasOwnKey),
    ...(result?.state === 'stopped' && { trouble: result.reason }),
  };
}

async function joinOrAsk(asker: Asker, situation: 'needsKey' | 'committed', password?: string): Promise<AccountNeed> {
  if (password === undefined) return needAfter(asker, situation);
  return needAfter(asker, situation, await shown(await inTurnSoon(() => join(password))));
}

/** With a password that the person typed for it. What is left is in `accountNeed`, and how far it is in `joinView` */
export function joinAccount(password: string): Promise<JoinResult> {
  return inLine(async () => settle(await shown(await inTurnSoon(() => join(password, alone, watched()))))).then(result => {
    if (result.state === 'joined') void syncAfterwards();
    return result;
  });
}

/** How far it is. Once the app has locked nobody is shown that */
function watched(): JoinWatch {
  let progress: { read: number; of: number } | undefined;
  const tell = () => { if (!keyManager.isLocked()) joinView.set({ step: 'joining', ...(progress && { progress }) }); };
  return {
    // Again, if the account was given another key meanwhile
    onEntered: async () => {
      progress = undefined;
      // Known now, and the password can be changed before the end, or there is none
      if ((await syncRepository.getSealedDevice())?.passwordChangedElsewhere) await rememberJoined({ passwordDiffers: true });
      tell();
    },
    onPage: (count, remaining) => {
      const read = (progress?.read ?? 0) + count;
      progress = { read, of: read + remaining };
      tell();
    },
  };
}

/** Show what is left, without asking the server again for what it has just said */
async function settle(result: JoinResult): Promise<JoinResult> {
  if (keyManager.isLocked()) return result;
  const need = get(accountNeed);
  if (result.state === 'joined') {
    await look();
  } else if (result.state === 'stopped' && result.isInNow) {
    accountNeed.set(NONE);
  } else if (need.kind === 'password') {
    accountNeed.set({
      ...need, isIn: result.isIn, hasOwnKey: 'hasOwnKey' in result ? !!result.hasOwnKey : need.hasOwnKey,
      trouble: result.state === 'stopped' ? result.reason : undefined, isAnother: result.state === 'needsPassword' || need.isAnother ? true : undefined,
    });
  }
  return result;
}

// ---------------------------------------------------------------- One password for the account and this device

export type OwnPasswordAnswer = 'done' | 'wrongPassword' | { stopped: JoinStop };

/**
 * Make this vault's password the account's, over whatever another device has given it. Only for the
 * button that says so: it is the one call that replaces a key without looking at it.
 */
export function useOwnPassword(password: string): Promise<OwnPasswordAnswer> {
  let hasJoined = false;
  return inLine<OwnPasswordAnswer>(async () => {
    if (!await verifyUnlockPassword(password)) return 'wrongPassword';
    try {
      const asker = await ownConnection();
      const { situation } = await readSituation(asker);
      if (situation !== 'current') {
        const result = await settle(await shown(await inTurnSoon(() => joinWithOwnKey(alone, watched()))));
        if (result.state === 'stopped') return { stopped: result.reason };
        if (result.state !== 'joined') return { stopped: result.state === 'syncIsRunning' ? 'alreadySyncing' : 'needsKey' };
        hasJoined = true;
      }
      if (await checkServerPassword(password) !== 'inStep') await rewrapSyncKey(password, { replace: true });
      await rememberCase(await ownConnection(), undefined);
      await showCase();
      return 'done';
    } catch (error) {
      const stop = stopFor(error);
      if (!stop) throw error;
      await showCase();
      return { stopped: stop.reason };
    }
  }).finally(() => { if (hasJoined) void syncAfterwards(); });
}

// ---------------------------------------------------------------- The first key

/** In one turn with the joining, so that nobody else makes one meanwhile. Undefined: the account has another by now */
async function giveFirstKey(password: string): Promise<JoinResult | undefined> {
  const result = await inTurnSoon(async () => {
    const joined = await alone(async (): Promise<JoinResult | { state: 'isTaken' }> => {
      try {
        const made = await putFirstKey(password);
        return made.isStored ? await joinWith(made, password, inThisTurn) : { state: 'isTaken' };
      } catch (error) {
        const stop = stopFor(error);
        return { state: 'stopped', isIn: await syncRepository.isJoined(), reason: stop?.reason ?? 'failed', retryAfterSeconds: stop?.retryAfterSeconds, ...(!stop && { error }) };
      }
    });
    return joined === 'taken' ? { state: 'syncIsRunning' as const, isIn: false } : joined;
  });
  return result.state === 'isTaken' ? undefined : shown(result);
}

export type UploadAnswer = JoinResult | { state: 'wrongPassword'; isIn: boolean };

/** Upload this device's notes to an account that was emptied. If another device was first, this one joins what it made */
export function uploadAgain(password: string): Promise<UploadAnswer> {
  return inLine<UploadAnswer>(async () => {
    if (!await verifyUnlockPassword(password)) return { state: 'wrongPassword', isIn: false };
    const result = await giveFirstKey(password);
    if (!result) {
      const joined = await shown(await inTurnSoon(() => join(password)));
      // Whatever came of it, it is another question by now than whether to upload
      if (!keyManager.isLocked()) await look();
      return joined;
    }
    if (result.state === 'joined' || result.isIn) await look();
    return result;
  }).then(result => {
    if (result.state === 'joined') void syncAfterwards();
    return result;
  });
}

/** Where the account's own page lists its devices. Undefined without a connection */
export async function devicesPage(): Promise<string | undefined> {
  const endpoint = await syncRepository.getMetadata().then(metadata => metadata?.syncEndpoint, () => undefined);
  return endpoint && `${endpoint.replace(/\/+$/, '')}/user`;
}

/** How much an account from before the upgrade has, for the screen that offers it. Undefined if the server doesn't say */
export async function countServerNotes(): Promise<number | undefined> {
  try {
    const { server } = await ownConnection();
    const count = (await getServerStatus(server.endpoint, server.apiKey)).noteCount;
    return Number.isSafeInteger(count) && count >= 0 ? count : undefined;
  } catch {
    return undefined;
  }
}

// ---------------------------------------------------------------- Answers that are remembered

async function remember(change: (notes: AccountNotes) => AccountNotes): Promise<void> {
  const metadata = await syncRepository.getMetadata();
  if (metadata) await syncRepository.changeAccountNotes(change, metadata);
}

/** The upgrade stays in the settings. Today's sync goes on */
export async function upgradeLater(): Promise<void> {
  await remember(notes => ({ ...notes, isOffered: true }));
  accountNeed.update(need => need.kind === 'upgrade' ? { ...need, isNew: false } : need);
}

export async function keepPaused(): Promise<void> {
  await remember(notes => ({ ...notes, emptied: 'paused' }));
  accountNeed.update(need => need.kind === 'emptied' ? { ...need, isPaused: true } : need);
}

export const rememberMoveStopped = (isMoveStopped: boolean): Promise<void> =>
  remember(({ isMoveStopped: _before, ...notes }) => ({ ...notes, ...(isMoveStopped && { isMoveStopped }) }));

/**
 * For deleting the server's notes: the generation that the account is to end above, or this device
 * would go on refusing a server that was put back to an old backup. Undefined for an account that was never sealed
 */
export async function generationToPass(): Promise<number | undefined> {
  try {
    const { highestGeneration, vault } = await readSituation();
    return highestGeneration > 0 && vault && vault.state !== 'legacy' ? highestGeneration : undefined;
  } catch (error) {
    if (!stopFor(error)) throw error;
    const { userId } = await syncRepository.getMetadata() ?? {};
    const seen = userId ? (await syncRepository.getSeenAccount(userId)).generation : 0;
    return seen > 0 ? seen : undefined;
  }
}
